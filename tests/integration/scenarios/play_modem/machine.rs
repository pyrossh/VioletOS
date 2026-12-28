//! Radio's memory by its addresses, and a clock that moves on while the driver waits. Each test
//! has its own.
use super::phone::{self, path};
use super::Shared;
use std::cell::Cell;

/// The memory that the processors share, the lock on it, the bells, the power processor's memory,
/// Wi-Fi's pipes, its buffers, the page, the data path's rings, the modem's files, its firmware,
/// and the window through which it reads and writes them.
const MEMORY: [(usize, usize); 11] = [
    (0x4600_0000, 0x20_0000),
    (0x0034_3000, 0x1000),
    (0x0f11_1000, 0x1000),
    (0x045f_0000, 0x7000),
    (0x0ca4_0000, 0x1_0000),
    (0xc660_0000, 0x20_0000),
    (PAGE, 0x1000),
    (0xc698_0000, 0x8_0000),
    (0xc6a0_0000, 0x60_0000),
    (0xc700_0000, 0x80_0000),
    (0xc5c0_1000, 0x20_0000),
];
pub const PAGE: usize = 0xc680_2000;
const BELLS: usize = 0x0f11_1008;

thread_local! {
    // Never freed: the driver keeps references to it for good.
    static PLACES: [*mut u8; 11] = MEMORY.map(|(_, bytes)| Box::leak(vec![0u64; bytes / 8].into_boxed_slice()).as_mut_ptr() as *mut u8);
    static NOW: Cell<u64> = const { Cell::new(1 << 40) };
    /// How often other processors were rung for: a count for each bell.
    static RINGS: Cell<[u32; 32]> = const { Cell::new([0; 32]) };
}

fn place(at: usize, bytes: usize) -> *mut u8 {
    let found = MEMORY.iter().position(|(from, all)| (*from..from + all).contains(&at) && at + bytes <= from + all);
    let i = found.unwrap_or_else(|| panic!("nothing is at {at:#x}"));
    PLACES.with(|places| places[i].wrapping_add(at - MEMORY[i].0))
}
pub fn get(at: usize) -> u32 {
    assert_eq!(at % 4, 0);
    if path::is_register(at) {
        return phone::PATH.with_borrow_mut(|path| path.get(at));
    }
    unsafe { (place(at, 4) as *const u32).read_volatile() }
}
pub fn put(at: usize, v: u32) {
    assert_eq!(at % 4, 0);
    if path::is_register(at) {
        return phone::PATH.with_borrow_mut(|path| path.put(at, v));
    }
    if at == BELLS {
        let mut rings = RINGS.get();
        rings.iter_mut().enumerate().for_each(|(bit, count)| *count += v >> bit & 1);
        RINGS.set(rings);
    }
    unsafe { (place(at, 4) as *mut u32).write_volatile(v) }
}
pub fn change(at: usize, clear: u32, set: u32) {
    put(at, get(at) & !clear | set)
}
pub fn bytes(at: usize, count: usize) -> &'static [Shared<u8>] {
    unsafe { core::slice::from_raw_parts(place(at, count) as *const Shared<u8>, count) }
}
pub unsafe fn page<T>(at: usize) -> &'static T {
    unsafe { &*(place(at, size_of::<T>()) as *const T) }
}
pub fn barrier() {}
pub fn frequency() -> u64 {
    19_200_000
}
pub fn ticks() -> u64 {
    NOW.get()
}
pub fn until(_: u64, mut so: impl FnMut() -> bool) -> bool {
    (0..1000).any(|_| so())
}
pub fn wait_us(_: u64) {}
/// The driver waits: the others go on.
pub fn nap() {
    phone::act();
}

// For the tests.

pub fn pass(ms: u64) {
    NOW.set(NOW.get() + ms * (frequency() / 1000));
}
pub fn rings(bell: usize) -> u32 {
    RINGS.get()[bell]
}
pub fn load(at: usize, count: usize) -> Vec<u8> {
    bytes(at, count).iter().map(Shared::get).collect()
}
pub fn store(at: usize, all: &[u8]) {
    bytes(at, all.len()).iter().zip(all).for_each(|(to, byte)| to.set(*byte));
}
/// Zeros of the test's own, for something whose words may all be zero.
pub fn zeros<T>() -> &'static mut T {
    // SAFETY: as said above.
    Box::leak(unsafe { Box::new_zeroed().assume_init() })
}
/// These bytes, where something else writes them too.
pub fn shared(bytes: &[u8]) -> &'static [Shared<u8>] {
    let all: &'static mut [u8] = Vec::leak(bytes.to_vec());
    // SAFETY: a `Shared` byte is a byte, and nobody else has these.
    unsafe { &*(all as *mut [u8] as *const [Shared<u8>]) }
}
