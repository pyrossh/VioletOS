//! The network by name, for the rest of Radio on either handset (wlan/ of the Moto G Play, radio.rs and
//! wpa.rs of the Moto G Pure), which has the other side of `Outside`.
use super::super::tls::{self, https};
use super::cellular::Bearer;
use super::clat::Clat;
use super::clock::Clock;
use super::page::Page;
use super::streams::{Lent, Line, CONNECTIONS};
use super::{Memory, Net, Outside};
use crate::protocol::{ticks, ticks_per_ms};
use core::mem::MaybeUninit;
use core::ptr::addr_of_mut;
use smoltcp::iface::SocketStorage;

#[cfg(fogona_wide_sockets)]
use super::PLAY as BOARD;
#[cfg(not(fogona_wide_sockets))]
use super::PURE as BOARD;

/// Where the supervisor maps the pages apps' sockets are in.
const SOCKETS: *mut u8 = 0x0b00_0000 as *mut u8;

static mut MEMORY: Memory = Memory::new();
// Not even `EMPTY`, or `None`: those are not all zeros, and would be in the image.
static mut LINES: MaybeUninit<[Option<Line>; CONNECTIONS]> = MaybeUninit::uninit();
static mut STORAGE: MaybeUninit<[SocketStorage<'static>; CONNECTIONS]> = MaybeUninit::uninit();
static mut BUFFERS: [u8; BOARD.buffers()] = [0; BOARD.buffers()];
static mut NET: MaybeUninit<Net> = MaybeUninit::uninit();
static mut MADE: bool = false;

extern "C" {
    fn radio_l2_send(frame: *const u8, bytes: usize) -> i32;
    fn radio_l2_recv(frame: *mut u8, bytes: usize) -> i32;
    fn radio_random(out: *mut u8, bytes: usize) -> i32;
    fn radio_unix_time() -> u32;
    #[cfg(fogona_wide_sockets)]
    fn radio_l3_ready() -> i32;
    #[cfg(fogona_wide_sockets)]
    fn radio_l3_send(mux: u8, packet: *const u8, bytes: usize) -> i32;
}
struct Radio;
impl Outside for Radio {
    fn now(&self) -> u32 {
        static mut CLOCK: Clock = Clock::NEW;
        unsafe { (*addr_of_mut!(CLOCK)).at(ticks(), ticks_per_ms) }
    }
    fn random(&self, bytes: &mut [u8]) {
        // Numbers others could guess are worse than none.
        assert!(unsafe { radio_random(bytes.as_mut_ptr(), bytes.len()) } == 0);
    }
    fn wifi_send(&self, frame: &[u8]) -> bool {
        unsafe { radio_l2_send(frame.as_ptr(), frame.len()) == 0 }
    }
    fn wifi_receive(&self, frame: &mut [u8]) -> Option<usize> {
        usize::try_from(unsafe { radio_l2_recv(frame.as_mut_ptr(), frame.len()) }).ok()
    }
    #[cfg(fogona_wide_sockets)]
    fn cell_ready(&self) -> bool {
        unsafe { radio_l3_ready() != 0 }
    }
    #[cfg(fogona_wide_sockets)]
    fn cell_send(&self, mux: u8, packet: &[u8]) -> bool {
        unsafe { radio_l3_send(mux, packet.as_ptr(), packet.len()) == 0 }
    }
    #[cfg(not(fogona_wide_sockets))]
    fn cell_ready(&self) -> bool {
        false
    }
    #[cfg(not(fogona_wide_sockets))]
    fn cell_send(&self, _: u8, _: &[u8]) -> bool {
        false
    }
}

/// Radio has one thread, and nothing of `Outside` comes back here: one caller at a time.
fn net() -> &'static mut Net {
    unsafe {
        if !MADE {
            make();
        }
        &mut *addr_of_mut!(NET).cast::<Net>()
    }
}
/// On its own: only the first call should have this much on Radio's stack.
#[cold]
#[inline(never)]
unsafe fn make() {
    let lent = Lent::new(addr_of_mut!(LINES).cast(), addr_of_mut!(STORAGE).cast(), addr_of_mut!(BUFFERS).cast());
    let net = Net::new(&Radio, &BOARD, Page::new(SOCKETS, BOARD.page), &mut *addr_of_mut!(MEMORY), lent);
    addr_of_mut!(NET).cast::<Net>().write(net);
    MADE = true;
}
unsafe fn address(mac: *const u8) -> [u8; 6] {
    mac.cast::<[u8; 6]>().read()
}

#[no_mangle]
extern "C" fn open_sockets_poll(_pages: *mut u8, online: u32) {
    net().poll_sockets(online);
}
#[no_mangle]
extern "C" fn open_sockets_active() -> u32 {
    core::mem::take(&mut net().sockets.active)
}

#[no_mangle]
extern "C" fn station_net_poll() {
    net().poll();
}
/// Frames the last look for them found: Radio sleeps only when there were none.
#[no_mangle]
extern "C" fn station_net_frames() -> u32 {
    net().links.wifi.frames
}
#[no_mangle]
unsafe extern "C" fn station_net_begin_join(mac: *const u8) -> i32 {
    net().enter(address(mac), false);
    1
}
/// 1: the phone has its address, 0: not yet, -1: the network is lost.
#[no_mangle]
extern "C" fn station_net_join_step() -> i32 {
    net().joined().map_or(-1, i32::from)
}
#[no_mangle]
unsafe extern "C" fn station_net_join(mac: *const u8) -> i32 {
    net().join(address(mac)) as i32
}
#[no_mangle]
unsafe extern "C" fn station_net_host(mac: *const u8, wait_ms: u32) -> i32 {
    net().host(address(mac), wait_ms) as i32
}
#[no_mangle]
extern "C" fn station_net_close() {
    net().leave();
}
#[no_mangle]
extern "C" fn station_net_has_address() -> i32 {
    net().links.wifi.joined().is_some() as i32
}
#[no_mangle]
extern "C" fn station_net_leased() -> i32 {
    let wifi = &net().links.wifi;
    (wifi.hosting && wifi.leased && !wifi.lost) as i32
}
/// The joined network for Settings (runtime/protocol.rs `PROFILE_LINK`): the network's bits, the
/// phone's address, the router's and the resolver's, and the phone's on Wi-Fi.
#[no_mangle]
unsafe extern "C" fn station_net_link(out: *mut u8) -> i32 {
    let mut link = [0; 19];
    let wifi = &net().links.wifi;
    let known = wifi.joined().zip(wifi.dhcp.lease);
    if let Some((own, lease)) = known {
        link[0] = own.network;
        for (at, ip) in [(1, own.ip), (5, own.router), (9, lease.names[0])] {
            link[at..at + 4].copy_from_slice(&ip.to_be_bytes());
        }
        link[13..].copy_from_slice(&wifi.ethernet.mac);
    }
    out.cast::<[u8; 19]>().write(link);
    known.is_some() as i32
}
#[no_mangle]
unsafe extern "C" fn station_net_relay_password(password: *const u8, bytes: u32) {
    net().set_password(core::slice::from_raw_parts(password, bytes as usize));
}
#[no_mangle]
unsafe extern "C" fn station_net_phone_time(out: *mut u32) -> i32 {
    let time = net().relayed_time();
    if let Some(time) = time {
        out.write(time);
    }
    time.is_some() as i32
}
/// What the HTTPS goes over.
struct Connection;
impl https::Line for Connection {
    fn read(&mut self, out: &mut [u8]) -> Option<usize> {
        net().read(out)
    }
    fn write(&mut self, bytes: &[u8]) -> Option<usize> {
        net().write(bytes)
    }
}
/// Fetch a UUID over HTTPS: Radio's test that everything works.
#[no_mangle]
unsafe extern "C" fn station_net_uuid(out: *mut u8) -> i32 {
    let mut seed = [0; 32];
    let ready = net().call(https::HOST.as_bytes()) && radio_random(seed.as_mut_ptr(), seed.len()) == 0;
    // Nobody signs in to a network meanwhile.
    let uuid = if ready { https::uuid(&mut Connection, &mut *tls::shared(), https::ROOT, &seed, radio_unix_time().into()) } else { None };
    tls::wipe(&mut seed);
    net().hang_up();
    if let Some(uuid) = uuid {
        out.cast::<[u8; 36]>().write(uuid);
    }
    uuid.is_some() as i32
}

#[no_mangle]
unsafe extern "C" fn cell_netif_apply_config(bearer: *const Bearer) -> i32 {
    net().configure(*bearer) as i32
}
#[no_mangle]
extern "C" fn cell_netif_close() {
    net().close_cell();
}
#[no_mangle]
extern "C" fn cell_netif_sync_route(wifi: i32, _hosting: i32) -> i32 {
    net().choose(wifi != 0) as i32
}
#[no_mangle]
extern "C" fn cell_netif_poll() {
    net().poll();
}
#[no_mangle]
unsafe extern "C" fn cell_netif_rx_l3(mux: u8, packet: *const u8, bytes: u16) -> i32 {
    net().from_cell(mux, core::slice::from_raw_parts(packet, bytes.into())) as i32 - 1
}
#[no_mangle]
extern "C" fn cell_netif_is_online() -> i32 {
    net().links.cell.bearer.is_some() as i32
}
#[no_mangle]
extern "C" fn cell_netif_is_default() -> i32 {
    (net().way() == Some(super::links::Way::Cell)) as i32
}
#[no_mangle]
extern "C" fn cell_netif_clat_active() -> i32 {
    net().links.cell.clat.is_some() as i32
}
/// Packets from and to the modem since this was last asked.
#[no_mangle]
extern "C" fn cell_netif_rx_frames() -> u32 {
    core::mem::take(&mut net().links.cell.received)
}
#[no_mangle]
extern "C" fn cell_netif_tx_frames() -> u32 {
    core::mem::take(&mut net().links.cell.sent)
}
#[no_mangle]
extern "C" fn cell_netif_active_ipv4_host() -> u32 {
    net().links.cell.address().unwrap_or(0)
}
/// The translator, as `CELLULAR` 4 tells of it: its prefix and the phone's address there. What it
/// returns has whether there is one, the prefix's bits, and whether that address is the phone's own.
#[no_mangle]
unsafe extern "C" fn cell_netif_translator(out: *mut u8) -> u32 {
    let clat: Option<Clat> = net().links.cell.clat;
    clat.map_or(0, |clat| {
        out.cast::<[[u8; 16]; 2]>().write([clat.prefix.bytes, clat.source]);
        1 | u32::from(clat.prefix.bits) << 8 | u32::from(clat.shared) << 16
    })
}
