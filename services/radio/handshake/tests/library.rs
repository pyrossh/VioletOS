//! The handshake as a library of the computer's, for test_handshake.py, which is the other side of it.
#![allow(dead_code)]
#[path = "../mod.rs"]
mod handshake;
use handshake::access_point::AccessPoint;
use handshake::{Begin, Heard, Link, Station, Way};
use std::slice;
use std::sync::Mutex;

/// What the handshake did with the driver.
#[derive(Default)]
struct Driver {
    sent: Vec<u8>,
    drawn: u8,
    /// By a key's number, and 6 for the pairwise one: how often one was installed, and the last.
    keys: [(u32, Vec<u8>); 7],
}
impl Driver {
    fn install(&mut self, number: usize, key: &[u8], from: &[u8]) -> bool {
        let slot = &mut self.keys[number];
        *slot = (slot.0 + 1, [key, from].concat());
        true
    }
}
impl Link for Driver {
    fn random(&mut self, out: &mut [u8]) -> bool {
        self.drawn += 1;
        (0..).zip(out).for_each(|(at, byte)| *byte = self.drawn.wrapping_mul(31).wrapping_add(at));
        true
    }
    fn send(&mut self, packet: &[u8]) -> bool {
        self.sent = packet.to_vec();
        true
    }
    fn pairwise(&mut self, key: &[u8; 16]) -> bool {
        self.install(6, key, &[])
    }
    fn group(&mut self, number: u8, key: &[u8; 16], from: &[u8; 6]) -> bool {
        self.install(number.into(), key, from)
    }
    fn integrity(&mut self, number: u8, key: &[u8; 16], from: &[u8; 6]) -> bool {
        self.install(number.into(), key, from)
    }
}

struct World {
    driver: Driver,
    station: Option<Station>,
    host: AccessPoint,
}
static WORLD: Mutex<Option<World>> = Mutex::new(None);
fn world<T>(run: impl FnOnce(&mut World) -> T) -> T {
    let mut world = WORLD.lock().unwrap();
    run(world.get_or_insert_with(|| World { driver: Driver::default(), station: None, host: AccessPoint::IDLE }))
}
unsafe fn bytes<'a>(at: *const u8, size: usize) -> &'a [u8] {
    slice::from_raw_parts(at, size)
}

/// A station on a new driver, or 0 if there is none for this.
#[no_mangle]
unsafe extern "C" fn station_open(
    way: u8, protects: bool, own: &[u8; 6], access_point: &[u8; 6], secret: &[u8; 32],
    theirs: *const u8, theirs_size: usize, their_more: *const u8, their_more_size: usize,
    ours: *const u8, ours_size: usize, our_more: *const u8, our_more_size: usize,
) -> bool {
    world(|world| {
        world.driver = Driver::default();
        world.station = Way::new(way).and_then(|way| {
            Station::new(&Begin {
                way,
                own,
                access_point,
                secret,
                theirs: bytes(theirs, theirs_size),
                their_more: bytes(their_more, their_more_size),
                ours: bytes(ours, ours_size),
                our_more: bytes(our_more, our_more_size),
                protects,
            })
        });
        world.station.is_some()
    })
}
/// 1: there are keys. 0: nothing. -2: refused. -1: the link must end.
#[no_mangle]
unsafe extern "C" fn station_hear(packet: *const u8, size: usize) -> i32 {
    let mut packet = bytes(packet, size).to_vec();
    world(|World { driver, station, .. }| match station.as_mut().unwrap().hear(&mut packet, driver) {
        Heard::Done => 1,
        Heard::Nothing => 0,
        Heard::Refused => -2,
        Heard::GaveUp => -1,
    })
}
#[no_mangle]
extern "C" fn station_disable() -> u8 {
    world(|world| world.station.as_ref().unwrap().disable())
}
/// The access point's side, on a new driver.
#[no_mangle]
extern "C" fn host_start(own: &[u8; 6], phone: &[u8; 6], secret: &[u8; 32], now: u32) -> bool {
    world(|World { driver, host, .. }| {
        *driver = Driver::default();
        host.start(own, phone, secret, now, driver)
    })
}
#[no_mangle]
unsafe extern "C" fn host_hear(packet: *const u8, size: usize, now: u32) -> bool {
    let mut packet = bytes(packet, size).to_vec();
    world(|World { driver, host, .. }| host.hear(&mut packet, now, driver))
}
#[no_mangle]
extern "C" fn host_poll(now: u32, second: u32) -> bool {
    world(|World { driver, host, .. }| host.poll(now, second, driver))
}
/// The step, how often its packet went, what came, what was signed wrong: a byte (the first two: half) each.
#[no_mangle]
extern "C" fn host_report() -> u32 {
    world(|world| world.host.report())
}
/// The last packet that was sent since the last call.
#[no_mangle]
unsafe extern "C" fn sent(out: *mut u8) -> usize {
    let packet = world(|world| std::mem::take(&mut world.driver.sent));
    slice::from_raw_parts_mut(out, packet.len()).copy_from_slice(&packet);
    packet.len()
}
/// How often key `number` was installed, and the last one.
#[no_mangle]
unsafe extern "C" fn installed(number: usize, out: *mut u8) -> u32 {
    let (times, key) = world(|world| world.driver.keys[number].clone());
    slice::from_raw_parts_mut(out, key.len()).copy_from_slice(&key);
    times
}
