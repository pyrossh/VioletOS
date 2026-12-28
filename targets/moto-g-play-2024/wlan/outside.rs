//! What Radio's driver asks of code that is not its own, and what that asks of the driver: the
//! network stack (lwIP, targets/moto-g-pure/ip) has the packets, hostap's supplicant agrees on
//! the keys of a network. All of it is C, and runs on Radio's one thread.
use super::wlan::meter;
use super::{poll_sound, DRIVER};
use core::ffi::c_void;
use core::slice;
use entropy::Drbg;

pub use super::wlan::networks;

#[path = "../../../services/radio/bearssl.rs"]
mod bearssl;
#[path = "../../../runtime/open/entropy.rs"]
mod entropy;
pub mod exchange;

/// The audio processor has its turn whenever the modem has.
pub fn sound() {
    poll_sound();
}

static mut RANDOM: Option<Drbg> = None;

/// The loader's random bytes, from which all others here come.
pub fn seed(seed: [u8; 64]) {
    let mut random = Drbg::new(bearssl::sha256);
    random.seed(&seed);
    // SAFETY: Radio is one thread, and nobody holds it.
    unsafe { RANDOM = Some(random) };
}
#[no_mangle]
unsafe extern "C" fn radio_random(out: *mut u8, bytes: usize) -> i32 {
    // SAFETY: Radio is one thread, and `fill` calls nobody who comes here.
    let (random, out) = unsafe { (&mut *&raw mut RANDOM, slice::from_raw_parts_mut(out, bytes)) };
    if random.as_mut().is_some_and(|random| random.fill(out)) { 0 } else { -1 }
}

extern "C" {
    fn cell_netif_rx_l3(connection: u8, packet: *const u8, bytes: u16) -> i32;
    fn cell_netif_set_io(
        send: Option<unsafe extern "C" fn(u8, *const u8, u16) -> i32>,
        take: Option<unsafe extern "C" fn(*mut u8, *mut u8, u16, *mut u16) -> i32>,
        ready: Option<unsafe extern "C" fn() -> i32>,
    );
}
/// Whether a packet of the mobile network may still go, or come, today.
pub fn admit(bytes: usize, going: bool) -> bool {
    !cfg!(fogona_meter) || meter::admit(bytes as u32, going)
}
/// A packet from the mobile network.
pub fn packet(connection: u8, packet: &[u8]) -> bool {
    u16::try_from(packet.len()).is_ok_and(|bytes| unsafe { cell_netif_rx_l3(connection, packet.as_ptr(), bytes) == 0 })
}
unsafe extern "C" fn send_mobile(connection: u8, packet: *const u8, bytes: u16) -> i32 {
    let packet = unsafe { slice::from_raw_parts(packet, bytes as usize) };
    if DRIVER.send_mobile(connection, packet) { 0 } else { -1 }
}
unsafe extern "C" fn mobile_ready() -> i32 {
    DRIVER.data().ready() as i32
}
/// The network stack knows the way to the mobile network.
pub fn connect() {
    unsafe { cell_netif_set_io(Some(send_mobile), None, Some(mobile_ready)) }
}

/// A frame of the network stack's for the access point.
#[no_mangle]
unsafe extern "C" fn radio_l2_send(frame: *const u8, bytes: usize) -> i32 {
    if DRIVER.send(unsafe { slice::from_raw_parts(frame, bytes) }) { 0 } else { -1 }
}
/// The next that came: how long it is, 0 if there is none, -1 without a network.
#[no_mangle]
unsafe extern "C" fn radio_l2_recv(to: *mut u8, most: usize) -> i32 {
    DRIVER.take(unsafe { slice::from_raw_parts_mut(to, most) }).map_or(-1, |bytes| bytes as i32)
}

// What the supplicant gives while it runs.

#[no_mangle]
unsafe extern "C" fn radio_send_eapol(_: *mut c_void, packet: *const u8, bytes: usize) -> i32 {
    let packet = unsafe { slice::from_raw_parts(packet, bytes) };
    if DRIVER.mail().borrow_mut().send(packet) { 0 } else { -1 }
}
#[no_mangle]
unsafe extern "C" fn radio_set_ccmp(_: *mut c_void, pair: i32, number: i32, key: *const [u8; 16], from: *const u8, bytes: usize) -> i32 {
    let from = if bytes == 0 { &[] } else { unsafe { slice::from_raw_parts(from, bytes) } };
    let Ok(number) = u8::try_from(number) else { return -1 };
    if DRIVER.mail().borrow_mut().key(number, pair == 0, from, unsafe { &*key }) { 0 } else { -1 }
}
/// Nothing here protects frames of management.
#[no_mangle]
unsafe extern "C" fn radio_set_igtk(_: *mut c_void, _: i32, _: *const u8, _: *const u8) -> i32 {
    -1
}
