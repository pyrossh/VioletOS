//! What Radio reaches by address: the memory it shares with the phone's other processors, and
//! their registers. All of it is uncached, and has the address here that it has for them.
#![allow(dead_code)]
use super::shared::Shared;
use core::arch::asm;

pub fn get(at: usize) -> u32 {
    unsafe { (at as *const u32).read_volatile() }
}
/// The other side sees it at some time. What it must not see before is behind a `barrier`.
pub fn put(at: usize, v: u32) {
    unsafe { (at as *mut u32).write_volatile(v) }
}
/// Give the bits of `mask` a new value.
pub fn change(at: usize, mask: u32, v: u32) {
    put(at, get(at) & !mask | v & mask);
    barrier();
}
/// Shared memory, byte by byte.
pub fn bytes(at: usize, count: usize) -> &'static [Shared<u8>] {
    // SAFETY: every caller names memory that is mapped in Radio for as long as it runs
    // (devices.rs), and a `Shared` may change at any time.
    unsafe { core::slice::from_raw_parts(at as *const Shared<u8>, count) }
}
/// A page of such words.
///
/// # Safety
/// It is mapped there, and all in `T` is `Shared`.
pub unsafe fn page<T>(at: usize) -> &'static T {
    unsafe { &*(at as *const T) }
}
/// Everything before this is done before anything after it.
pub fn barrier() {
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) }
}

/// The counter, read twice: the big cores may give a torn value as its low half wraps.
pub fn ticks() -> u64 {
    let (a, b): (u64, u64);
    unsafe { asm!("isb", "mrs {}, cntvct_el0", "mrs {}, cntvct_el0", out(reg) a, out(reg) b, options(nomem, nostack)) };
    if (a ^ b) >> 32 & 1 != 0 { a } else { b }
}
pub fn frequency() -> u64 {
    let hz: u64;
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) hz, options(nomem, nostack)) };
    hz
}
/// Wait until it is so, for that long at most. False if it never was.
pub fn until(us: u64, mut so: impl FnMut() -> bool) -> bool {
    let end = ticks() + frequency() * us / 1_000_000;
    loop {
        if so() {
            return true;
        }
        if ticks() >= end {
            return false;
        }
    }
}
pub fn wait_us(us: u64) {
    until(us, || false);
}
/// Let the other programs run for a millisecond.
pub fn nap() {
    extern "C" {
        fn delay_ms(ms: u32);
    }
    unsafe { delay_ms(1) }
}
