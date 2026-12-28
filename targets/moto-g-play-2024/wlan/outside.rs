//! What Radio's driver asks of code that is not its own, and what that asks of the driver: the
//! network stack (services/radio/ip) has the packets, services/radio/handshake agrees on the keys
//! of a network. All of it runs on Radio's one thread.
use super::wlan::meter;
use super::{poll_sound, DRIVER};
use core::slice;
use entropy::Drbg;

pub use super::wlan::networks;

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
    let mut random = Drbg::new(crypto::sha256);
    random.seed(&seed);
    // SAFETY: Radio is one thread, and nobody holds it.
    unsafe { RANDOM = Some(random) };
}
fn random(out: &mut [u8]) -> bool {
    // SAFETY: Radio is one thread, and `fill` calls nobody who comes here.
    let random = unsafe { &mut *&raw mut RANDOM };
    random.as_mut().is_some_and(|random| random.fill(out))
}
#[no_mangle]
unsafe extern "C" fn radio_random(out: *mut u8, bytes: usize) -> i32 {
    if random(unsafe { slice::from_raw_parts_mut(out, bytes) }) { 0 } else { -1 }
}

extern "C" {
    fn cell_netif_rx_l3(connection: u8, packet: *const u8, bytes: u16) -> i32;
}
/// Whether a packet of the mobile network may still go, or come, today.
pub fn admit(bytes: usize, going: bool) -> bool {
    !cfg!(fogona_meter) || meter::admit(bytes as u32, going)
}
/// A packet from the mobile network.
pub fn packet(connection: u8, packet: &[u8]) -> bool {
    u16::try_from(packet.len()).is_ok_and(|bytes| unsafe { cell_netif_rx_l3(connection, packet.as_ptr(), bytes) == 0 })
}
/// A packet of the network stack's for the mobile network: 0 if it goes.
#[no_mangle]
unsafe extern "C" fn radio_l3_send(connection: u8, packet: *const u8, bytes: usize) -> i32 {
    if DRIVER.send_mobile(connection, unsafe { slice::from_raw_parts(packet, bytes) }) { 0 } else { -1 }
}
/// Whether packets can go there now.
#[no_mangle]
extern "C" fn radio_l3_ready() -> i32 {
    DRIVER.data().ready() as i32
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
