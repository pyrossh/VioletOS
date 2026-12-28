//! The exchange of keys with an access point: hostap's supplicant (targets/moto-g-pure/supplicant.c).
use core::ffi::c_void;
use core::ptr::{null, without_provenance_mut};

/// What both sides said of themselves, and the secret that both know.
pub struct Begin<'a> {
    pub own: &'a [u8; 6],
    pub access_point: &'a [u8; 6],
    pub name: &'a [u8],
    /// What the access point said that it can do, and what the phone then wished.
    pub theirs: &'a [u8],
    pub ours: &'a [u8],
    pub secret: &'a [u8; 32],
    /// What it said behind that.
    pub more: &'a [u8],
}
#[derive(Clone, Copy, PartialEq)]
pub enum Heard {
    /// There are keys.
    Done,
    Nothing,
    /// Anybody could have sent this. It does not count.
    Refused,
    GaveUp,
}

extern "C" {
    fn station_wpa_open(
        context: *mut c_void, own: *const u8, access_point: *const u8, name: *const u8, name_bytes: usize,
        theirs: *const u8, their_bytes: usize, ours: *const u8, our_bytes: usize, secret: *const u8,
        way: i32, protects: i32, earlier: *const u8, earlier_known: i32,
        more: *const u8, more_bytes: usize, our_more: *const u8, our_more_bytes: usize,
    ) -> i32;
    fn station_wpa_rx(packet: *const u8, bytes: usize) -> i32;
    fn station_wpa_poll();
    fn station_wpa_close();
}
/// WPA2 with a password.
const PASSWORD: i32 = 2;
/// It gives this back with whatever it sends, and takes a null for no network at all.
const CONTEXT: *mut c_void = without_provenance_mut(1);

pub fn open(begin: &Begin) -> bool {
    let Begin { own, access_point, name, theirs, ours, secret, more } = begin;
    // SAFETY: it reads all of it before it returns.
    let result = unsafe {
        station_wpa_open(
            CONTEXT, own.as_ptr(), access_point.as_ptr(), name.as_ptr(), name.len(),
            theirs.as_ptr(), theirs.len(), ours.as_ptr(), ours.len(), secret.as_ptr(),
            PASSWORD, 0, null(), 0,
            more.as_ptr(), more.len(), null(), 0,
        )
    };
    result == 0
}
/// A packet from the access point.
pub fn hear(packet: &[u8]) -> Heard {
    match unsafe { station_wpa_rx(packet.as_ptr(), packet.len()) } {
        1 => Heard::Done,
        -2 => Heard::Refused,
        -1 => Heard::GaveUp,
        _ => Heard::Nothing,
    }
}
/// It has times of its own.
pub fn poll() {
    unsafe { station_wpa_poll() }
}
pub fn close() {
    unsafe { station_wpa_close() }
}
