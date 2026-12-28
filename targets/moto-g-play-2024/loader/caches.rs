//! The big copies and sums with translation and caches on: 75 MB take minutes without. Only what a
//! step says that it needs is there at all meanwhile, so that no guess of the processor's touches
//! what belongs to the secure firmware or the hypervisor.
use super::console::die;
use super::machine::{forget, level, Only};
use super::pages::{Tables, CODE, DATA, DEVICE, KINDS, UNCACHED};
use core::arch::asm;
use core::ops::Range;

pub static TABLES: Only<Tables> = Only::new(Tables::new());

/// Two translations of 48 bits, over cached memory; the second one is the kernel's.
pub fn translation() -> u64 {
    let memory: u64;
    unsafe { asm!("mrs {}, id_aa64mmfr0_el1", out(reg) memory, options(nomem, nostack)) };
    let wide_ids = if memory >> 4 & 15 == 2 { 1 << 36 } else { 0 };
    let one = |shift: u32| (16 | 1 << 8 | 1 << 10 | 3 << 12) << shift;
    one(0) | one(16) | 2 << 30 | (memory & 15).min(5) << 32 | wide_ids
}
/// No second one.
const FIRST_ONLY: u64 = 1 << 23;

/// What it is afterwards, and what to write back on the way there: head.S goes there without a
/// single write of its own.
#[repr(C)]
struct Leave {
    control: u64,
    kinds: u64,
    translation: u64,
    tables: u64,
    count: u64,
    rest: u64,
    memory: [[u64; 2]; 8],
}
extern "C" {
    fn caches_off(to: &Leave);
    static _start: [u8; 0];
    static _image_end: [u8; 0];
}
pub fn image() -> Range<u64> {
    unsafe { _start.as_ptr() as u64.._image_end.as_ptr() as u64 }
}

/// Do `work` with the caches on for `cached`. It may also use the devices, the log, and what is
/// `uncached`, where a device or the secure firmware looks.
pub fn with<T>(cached: &[Range<u64>], uncached: &[Range<u64>], work: impl FnOnce() -> T) -> T {
    let read = || {
        let (control, kinds, translation, tables): (u64, u64, u64, u64);
        unsafe { asm!("mrs {}, sctlr_el1", "mrs {}, mair_el1", "mrs {}, tcr_el1", "mrs {}, ttbr0_el1", out(reg) control, out(reg) kinds, out(reg) translation, out(reg) tables) };
        Leave { control, kinds, translation, tables, count: 0, rest: 0, memory: [[0; 2]; 8] }
    };
    // The bootloader starts this at EL1. Elsewhere it is slow, but right.
    if level() != 1 {
        return work();
    }
    let mut leave = read();
    // SAFETY: held only until the tables are made.
    let tables = unsafe { TABLES.get() };
    tables.clear();
    let mut good = tables.map(0, 0x4000_0000, DEVICE) && tables.map(0xaf00_0000, 0xaf01_0000, UNCACHED) && tables.map(image().start, image().end, CODE);
    for r in cached {
        good &= tables.map(r.start, r.end, DATA);
    }
    for r in uncached {
        good &= tables.map(r.start, r.end, UNCACHED);
    }
    // The image, with the stack and this, is the last.
    if !good || cached.len() >= leave.memory.len() {
        die("loader temp page table overflow");
    }
    for r in cached.iter().chain([&image()]).filter(|r| !r.is_empty()) {
        leave.memory[leave.count as usize] = [r.start, r.end];
        leave.count += 1;
        forget(r.start, r.end);
    }
    // On: translation and both caches. Off: writable memory never runs, big endian.
    let on = leave.control & !(1 << 19 | 1 << 25) | 1 | 1 << 2 | 1 << 12;
    unsafe {
        asm!("msr mair_el1, {}", "msr tcr_el1, {}", "msr ttbr0_el1, {}", "msr ttbr1_el1, xzr", "isb", "tlbi vmalle1", "ic iallu", "dsb sy", "isb", "msr sctlr_el1, {}", "isb",
             in(reg) KINDS, in(reg) translation() | FIRST_ONLY, in(reg) tables.root(), in(reg) on);
    }
    let result = work();
    unsafe { caches_off(&leave) };
    result
}
