//! The exchange of keys with an access point (services/radio/handshake), whose packets and keys go through
//! the driver's `Mail`.
use super::super::super::handshake::{Link, Station};
pub use super::super::super::handshake::{Begin, Heard, Way};
use super::{random, DRIVER};

static mut STATION: Option<Station> = None;

/// Radio is one thread, and the driver does not come back here from `Driver`: one user at a time.
fn station() -> &'static mut Option<Station> {
    unsafe { &mut *&raw mut STATION }
}
struct Driver;
impl Link for Driver {
    fn random(&mut self, out: &mut [u8]) -> bool {
        random(out)
    }
    fn send(&mut self, packet: &[u8]) -> bool {
        DRIVER.mail().borrow_mut().send(packet)
    }
    fn pairwise(&mut self, key: &[u8; 16]) -> bool {
        DRIVER.mail().borrow_mut().key(0, false, &[], key)
    }
    fn group(&mut self, number: u8, key: &[u8; 16], from: &[u8; 6]) -> bool {
        DRIVER.mail().borrow_mut().key(number, true, from, key)
    }
    /// Nothing here protects frames of management.
    fn integrity(&mut self, _: u8, _: &[u8; 16], _: &[u8; 6]) -> bool {
        false
    }
}

pub fn open(begin: &Begin) -> bool {
    *station() = Station::new(begin);
    station().is_some()
}
/// A packet from the access point.
pub fn hear(packet: &mut [u8]) -> Heard {
    station().as_mut().map_or(Heard::GaveUp, |station| station.hear(packet, &mut Driver))
}
pub fn close() {
    *station() = None;
}
