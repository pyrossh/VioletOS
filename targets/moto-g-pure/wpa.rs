//! Radio's Wi-Fi link: its keys, and the network on it.
use super::handshake::access_point::{self, Step};
use super::handshake::{Heard, Station};
use super::keys::{self, Driver};
use super::{passive_scan::AccessPoint, radio_io, wlan_axi::Axi};
use crate::protocol::*;
use core::slice;

/// The joined access point's keys, and the phone's own as an access point. Radio is one thread, and
/// neither is used while the driver works for it.
static mut STATION: Option<Station> = None;
static mut HOST: access_point::AccessPoint = access_point::AccessPoint::IDLE;
fn joined() -> &'static mut Option<Station> {
    unsafe { &mut *core::ptr::addr_of_mut!(STATION) }
}
fn host() -> &'static mut access_point::AccessPoint {
    unsafe { &mut *core::ptr::addr_of_mut!(HOST) }
}
fn driver(axi: &mut Axi) -> Driver<'_> {
    Driver { axi, random: |out| unsafe { radio_random(out.as_mut_ptr(), out.len()) == 0 } }
}

#[no_mangle]
pub(super) unsafe extern "C" fn radio_random(out: *mut u8, n: usize) -> i32 {
    static mut LAST: [u8; 16] = [0; 16];
    for chunk in slice::from_raw_parts_mut(out, n).chunks_mut(16) {
        let r = Message::new(GET, 0x405c, 0).call(7);
        let block: [u8; 16] = r.data[..16].try_into().unwrap();
        if r.op != OK || r.value != 16 || block == [0; 16] || LAST == block {
            return -1;
        }
        LAST = block;
        chunk.copy_from_slice(&block[..chunk.len()]);
    }
    0
}

/// A network's key from an app (SSID, its length, PMK), kept for this boot only.
static mut APP_KEY: ([u8; 32], usize, [u8; 32]) = ([0; 32], 0, [0; 32]);

/// Keep `pmk` for `ssid`; it wins over the USB-provisioned profile for that name.
pub fn remember_key(ssid: &[u8], pmk: &[u8; 32]) {
    let n = ssid.len().min(32);
    unsafe {
        let key = &mut *core::ptr::addr_of_mut!(APP_KEY);
        key.0 = [0; 32];
        key.0[..n].copy_from_slice(&ssid[..n]);
        key.1 = n;
        key.2 = *pmk;
    }
}

fn app_key(ssid: &[u8]) -> Option<[u8; 32]> {
    let key = unsafe { &*core::ptr::addr_of!(APP_KEY) };
    (key.1 != 0 && key.1 == ssid.len() && key.0[..key.1] == *ssid).then_some(key.2)
}

/// Whether a PSK for `ssid` is at hand (from an app or provisioned over USB),
/// for choosing between SAE and PSK on a transition-mode access point.
pub fn have_key(ssid: &[u8]) -> bool {
    app_key(ssid).is_some() || profile_key(ssid).is_some()
}

/// The WPA2-Personal handshake with the network's PSK.
pub fn authorize(axi: &mut Axi, ap: &AccessPoint) -> Result<(), u32> {
    let mut profile = Message::result(0);
    if let Some(pmk) = app_key(&ap.ssid[..ap.ssid_len]) {
        profile.data = pmk;
    } else {
        let mut q = Message::new(GET, 0x405d, ap.ssid_len as u32);
        q.put_text(&ap.ssid[..ap.ssid_len]);
        profile = q.call(7);
        if profile.op != OK {
            return Err(50);
        }
    }
    let link = AccessPoint { akm: if ap.akm == 6 { 6 } else { 2 }, ..*ap };
    let result = keys::agree(&mut driver(axi), &link, &profile.data, joined());
    crypto::wipe(&mut profile.data);
    result
}

/// The 4-way handshake after SAE or 802.1X, which made `pmk`, on the link `ap` describes (its `akm` and
/// `mfp` as join.rs chose them). Answers the Transition Disable bits the third packet had.
pub fn authorize_with(axi: &mut Axi, ap: &AccessPoint, pmk: &[u8; 32]) -> Result<u8, u32> {
    keys::agree(&mut driver(axi), ap, pmk, joined())?;
    Ok(joined().as_ref().map_or(0, Station::disable))
}

extern "C" {
    fn station_net_host(mac: *const u8, wait_ms: u32) -> i32;
    fn station_net_relay_password(p: *const u8, n: u32);
    fn station_net_leased() -> i32;
}
pub fn leased() -> bool {
    unsafe { station_net_leased() != 0 }
}
/// Drop the hosted IP network but keep the access point running.
pub unsafe fn close_net() {
    station_net_close();
    LINK_ERROR = false;
    TX_FAILURES = 0;
}
pub fn handshake_report() -> u32 {
    host().report()
}
/// Drive the access point's 4-way handshake with the associated phone.
/// A failed handshake waits for the phone to associate again.
pub fn authenticator_step(axi: &mut Axi, pmk: &[u8; 32], eapol: &mut [u8]) -> Result<(), u32> {
    let now = radio_io::now();
    if core::mem::take(&mut axi.new_client) {
        let (own, phone) = (axi.ap.bssid, axi.peer_address());
        host().start(&own, &phone, pmk, now, &mut driver(axi));
    }
    let good = if eapol.is_empty() {
        host().poll(now, unsafe { ticks_per_ms } * 1000, &mut driver(axi))
    } else {
        host().hear(eapol, now, &mut driver(axi))
    };
    if !good {
        axi.client_state = 0;
    }
    Ok(())
}
pub fn authenticated() -> bool {
    host().step == Step::Done
}
/// Read the provisioned pairwise master key for `ssid` from the supervisor.
pub fn profile_key(ssid: &[u8]) -> Option<[u8; 32]> {
    let mut q = Message::new(GET, 0x405d, ssid.len() as u32);
    q.put_text(ssid);
    let mut profile = q.call(7);
    if profile.op != OK {
        return None;
    }
    let key = profile.data[..32].try_into().ok();
    for byte in &mut profile.data {
        unsafe { core::ptr::write_volatile(byte, 0) };
    }
    key
}
/// Serve the phone's network on the access point and wait for its DHCP lease.
/// `password` is what the phone's SOCKS relay expects.
pub unsafe fn host_ip(dev: *mut Axi, password: &[u8]) -> bool {
    DEVICE = dev;
    LINK_ERROR = false;
    station_net_relay_password(password.as_ptr(), password.len() as u32);
    let mac = (*dev).ap.bssid;
    station_net_host(mac.as_ptr(), 0) != 0 && !LINK_ERROR
}
extern "C" {
    fn station_net_close();
    fn station_net_join(mac: *const u8) -> i32;
    fn station_net_poll();
    fn station_net_uuid(out: *mut u8) -> i32;
}
static mut DEVICE: *mut Axi = core::ptr::null_mut();
static mut LINK_ERROR: bool = false;
/// Transmit failures in a row. One full TX ring is not a dead link: TCP
/// sends again. Only a run of them (or a deauthentication) ends the link.
static mut TX_FAILURES: u32 = 0;
const TX_FAILURE_LIMIT: u32 = 32;
/// What the last join_ip saw (radio.rs records it on a stage-53 failure):
/// frames sent, sends that failed, frames received.
pub static mut JOIN_SENT: u32 = 0;
pub static mut JOIN_SEND_FAILED: u32 = 0;
pub static mut JOIN_RECEIVED: u32 = 0;
/// Whether the link was declared lost during it.
pub fn link_error() -> bool {
    unsafe { LINK_ERROR }
}
#[no_mangle]
unsafe extern "C" fn radio_l2_send(p: *const u8, n: usize) -> i32 {
    if DEVICE.is_null() {
        return -1;
    }
    if (*DEVICE).send_ip(slice::from_raw_parts(p, n)).is_err() {
        JOIN_SEND_FAILED += 1;
        TX_FAILURES += 1;
        if TX_FAILURES >= TX_FAILURE_LIMIT || !(*DEVICE).link_keyed() {
            LINK_ERROR = true;
        }
        return -1;
    }
    TX_FAILURES = 0;
    JOIN_SENT += 1;
    0
}
#[no_mangle]
unsafe extern "C" fn radio_l2_recv(p: *mut u8, n: usize) -> i32 {
    if DEVICE.is_null() || LINK_ERROR {
        return -1;
    }
    let mut key = [0; 1536];
    match (*DEVICE).poll_data(slice::from_raw_parts_mut(p, n), &mut key) {
        Ok((size, 0)) => {
            if size > 0 {
                JOIN_RECEIVED += 1;
            }
            size as i32
        }
        Ok((_, size)) if (*DEVICE).ap_mode => {
            host().hear(&mut key[..size], radio_io::now(), &mut driver(&mut *DEVICE));
            0
        }
        // A key frame after the handshake. Only if the handshake says that the link must go does it. A
        // frame it merely refuses (sent again, signed wrong, malformed) can be anybody's and is dropped.
        Ok((_, size)) if joined().as_mut().is_some_and(|station| station.hear(&mut key[..size], &mut driver(&mut *DEVICE)) != Heard::GaveUp) => 0,
        _ => {
            LINK_ERROR = true;
            -1
        }
    }
}
/// Unix time from the phone, kept as (seconds, tick at those seconds). The 32-bit tick
/// counter wraps every few minutes, so `tick_clock` re-anchors it on every loop pass.
static mut PHONE_CLOCK: Option<(u32, u32)> = None;
pub fn tick_clock() {
    unsafe {
        if let Some((secs, at)) = PHONE_CLOCK {
            let per_s = ticks_per_ms * 1000;
            let whole = radio_io::now().wrapping_sub(at) / per_s;
            if whole > 0 {
                PHONE_CLOCK = Some((secs + whole, at.wrapping_add(whole * per_s)));
            }
        }
    }
}
extern "C" {
    fn station_net_phone_time(out: *mut u32) -> i32;
}
/// Ask the phone's relay for the time. Returns true when it answered.
pub unsafe fn phone_time() -> bool {
    let mut secs = 0u32;
    if station_net_phone_time(&mut secs) != 1 || secs < 1_704_067_200 {
        return false;
    }
    PHONE_CLOCK = Some((secs, radio_io::now()));
    true
}
/// The best Unix time Radio has (0: none): `radio_unix_time`.
pub fn unix_time() -> u32 {
    radio_unix_time()
}
#[no_mangle]
extern "C" fn radio_unix_time() -> u32 {
    let r = Message::new(GET, 0x405e, 0).call(7);
    if r.op == OK && r.value != 0 {
        return r.value;
    }
    tick_clock();
    unsafe { PHONE_CLOCK.map_or(0, |(secs, _)| secs) }
}
pub unsafe fn join_ip(dev: *mut Axi) -> bool {
    DEVICE = dev;
    LINK_ERROR = false;
    TX_FAILURES = 0;
    JOIN_SENT = 0;
    JOIN_SEND_FAILED = 0;
    JOIN_RECEIVED = 0;
    let mac = (*dev).station;
    station_net_join(mac.as_ptr()) != 0 && !LINK_ERROR
}
pub unsafe fn close() {
    station_net_close();
    *joined() = None;
    if !DEVICE.is_null() {
        (*DEVICE).leave();
    }
    DEVICE = core::ptr::null_mut();
    LINK_ERROR = false;
    TX_FAILURES = 0;
}
pub unsafe fn poll() -> bool {
    station_net_poll();
    !LINK_ERROR
}
pub unsafe fn uuid(out: &mut [u8; 36]) -> bool {
    station_net_uuid(out.as_mut_ptr()) == 1
}
