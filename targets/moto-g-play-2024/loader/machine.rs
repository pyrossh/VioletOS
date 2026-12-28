//! The phone as the loader finds it: one core, no translation and no caches, so that memory is as
//! slow as a device, and a word that is not aligned stops the core.
use core::arch::asm;
use core::cell::UnsafeCell;

/// The phone's memory begins and ends here for everything the loader is told by others.
pub const MEMORY: core::ops::Range<u64> = 0x4000_0000..0xc000_0000;

/// What only the first core uses, one call at a time.
pub struct Only<T>(UnsafeCell<T>);
// SAFETY: the others run no Rust here (head.S), and interrupts are off.
unsafe impl<T> Sync for Only<T> {}
impl<T> Only<T> {
    pub const fn new(value: T) -> Self {
        Only(UnsafeCell::new(value))
    }
    /// SAFETY: nobody else holds it: no two calls of this overlap.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn get(&self) -> &mut T {
        &mut *self.0.get()
    }
}

/// Everything before this is done before anything after it.
pub fn barrier() {
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) }
}

pub fn get(at: usize) -> u32 {
    let v = unsafe { (at as *const u32).read_volatile() };
    barrier();
    v
}
pub fn put(at: usize, v: u32) {
    barrier();
    unsafe { (at as *mut u32).write_volatile(v) };
    barrier();
}
pub fn get64(at: usize) -> u64 {
    let v = unsafe { (at as *const u64).read_volatile() };
    barrier();
    v
}
pub fn put64(at: usize, v: u64) {
    barrier();
    unsafe { (at as *mut u64).write_volatile(v) };
    barrier();
}
/// Give the bits of `mask` a new value.
pub fn change(at: usize, mask: u32, v: u32) {
    put(at, get(at) & !mask | v & mask);
}

/// Memory by its address.
/// SAFETY: it is memory, nothing else uses it meanwhile, and the slice is dropped before its owner
/// or its contents change behind it.
pub unsafe fn memory(at: u64, bytes: usize) -> &'static mut [u8] {
    core::slice::from_raw_parts_mut(at as *mut u8, bytes)
}
/// The same as 64-bit words, for tables.
/// SAFETY: as `memory`, and `at` is aligned.
pub unsafe fn words(at: u64, count: usize) -> &'static mut [u64] {
    core::slice::from_raw_parts_mut(at as *mut u64, count)
}
/// Nothing is left there.
pub fn clear(at: u64, bytes: usize) {
    // SAFETY: only for memory that is the loader's to give (every caller names a region of its own).
    unsafe { memory(at, bytes) }.fill(0);
    barrier();
}

/// The counter, read twice: the big cores may give a torn value as its low half wraps.
pub fn ticks() -> u64 {
    let (a, b): (u64, u64);
    unsafe { asm!("isb", "mrs {}, cntpct_el0", "mrs {}, cntpct_el0", out(reg) a, out(reg) b, options(nomem, nostack)) };
    if (a ^ b) >> 32 & 1 != 0 {
        a
    } else {
        b
    }
}
pub fn frequency() -> u64 {
    let hz: u64;
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) hz, options(nomem, nostack)) };
    if hz == 0 {
        19_200_000
    } else {
        hz
    }
}
/// Wait until it is so, for that long at most. False if it never was.
pub fn until(us: u64, mut so: impl FnMut() -> bool) -> bool {
    let (from, most) = (ticks(), (frequency() * us / 1_000_000).max(1));
    loop {
        if so() {
            return true;
        }
        if ticks() - from >= most {
            return false;
        }
    }
}
pub fn wait_us(us: u64) {
    until(us, || false);
}
pub fn level() -> u64 {
    let el: u64;
    unsafe { asm!("mrs {}, CurrentEL", out(reg) el, options(nomem, nostack)) };
    el >> 2 & 3
}

const LINE: usize = 64;
macro_rules! lines {
    ($(#[$note:meta])* $name:ident, $op:literal) => {
        $(#[$note])*
        pub fn $name(from: u64, to: u64) {
            (from & !(LINE as u64 - 1)..to).step_by(LINE).for_each(|at| unsafe { asm!(concat!("dc ", $op, ", {}"), in(reg) at, options(nostack)) });
            barrier();
        }
    };
}
lines!(
    /// What the caches hold of it is forgotten.
    forget, "ivac"
);
lines!(
    /// It goes to memory first.
    flush, "civac"
);

/// Ask the secure firmware for something: its answer, and the first value behind it. `shape` says
/// what the arguments are, as Qualcomm counts them.
pub fn secure(call: u32, shape: u64, of: [u64; 4]) -> (u64, u64) {
    let (mut call, mut value, mut cookie) = (call as u64, 0, 0);
    // An answer of 1 asks to go on, with what it left in x6.
    for _ in 0..32 {
        unsafe {
            asm!("dsb sy", "smc #0", inout("x0") call, inout("x1") shape => value, inout("x2") of[0] => _, inout("x3") of[1] => _,
                 inout("x4") of[2] => _, inout("x5") of[3] => _, inout("x6") cookie, inout("x7") 0u64 => _,
                 out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _, out("x13") _, out("x14") _, out("x15") _, out("x16") _, out("x17") _)
        };
        if call != 1 {
            break;
        }
    }
    (call, value)
}
/// Whether it does what it was asked: else its answer, the one or the other.
pub fn refusal((error, value): (u64, u64)) -> Option<u64> {
    [error, value].into_iter().find(|&v| v != 0)
}
