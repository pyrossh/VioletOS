//! The clock page: how an app tells the time without a call.
//!
//! The counter of the ARM generic timer is readable by every program (the
//! kernels are built with KernelArmExportVCNTUser). What an app cannot know is
//! the counter's frequency and what to add for the time of day, so the
//! process manager keeps both in a page every app may read and none may
//! change (system/procmgr/server.rs `clock`); the Open Runtime says what to
//! write there, at the start and when the network sets the clock. The app is
//! told the page's address as it starts (native_ops.rs START_CLOCK) and reads
//! it in apps/lib/native/src/abi.rs.
//!
//! The data has a sequence number: the writer makes it odd, writes, then
//! makes it even; a reader takes the data only between two looks at the same
//! even number.
//!
//! Pure code, used by all three programs.

/// Offsets in the page, and how many bytes of it are used.
pub const SEQUENCE: usize = 0;
pub const HZ: usize = 8;
pub const WALL: usize = 16;
pub const BYTES: usize = 24;

const SECOND: u64 = 1_000_000_000;

/// Nanoseconds since the counter started (exact, no scaling).
pub fn ns(counter: u64, hz: u64) -> u64 {
    (counter / hz).wrapping_mul(SECOND).wrapping_add((counter % hz) * SECOND / hz)
}

/// The virtual counter. Read twice: on a Cortex-A73 (erratum 858921, the
/// Moto G Play 2024's fast cores) a read just as the low half wraps can come
/// back wrong, and then the two differ in bit 32 and the first is right.
#[cfg(target_arch = "aarch64")]
#[inline]
pub fn counter() -> u64 {
    let (first, second): (u64, u64);
    unsafe {
        core::arch::asm!("isb", "mrs {a}, cntvct_el0", "mrs {b}, cntvct_el0", a = out(reg) first, b = out(reg) second, options(nomem, nostack, preserves_flags));
    }
    if (first ^ second) & 1 << 32 != 0 { first } else { second }
}
/// The counter's frequency in Hz, as the firmware (or QEMU) programmed it.
#[cfg(target_arch = "aarch64")]
pub fn frequency() -> u64 {
    let hz: u64;
    unsafe { core::arch::asm!("mrs {f}, cntfrq_el0", f = out(reg) hz, options(nomem, nostack, preserves_flags)) };
    hz & 0xffff_ffff
}

/// Write the frequency `hz` and the wall-clock base `wall` (nanoseconds since
/// 1970 when the counter was 0) at `at` while the app may be reading them on
/// another core.
///
/// # Safety
/// `at` must point to BYTES writable bytes, 8-byte aligned, that only this
/// writer writes.
pub unsafe fn publish(at: *mut u8, hz: u64, wall: u64) {
    use core::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};
    let sequence = AtomicU32::from_ptr(at.add(SEQUENCE) as *mut u32);
    let odd = sequence.load(Ordering::Relaxed).wrapping_add(1) | 1;
    sequence.store(odd, Ordering::Relaxed);
    fence(Ordering::Release);
    AtomicU64::from_ptr(at.add(HZ) as *mut u64).store(hz, Ordering::Relaxed);
    AtomicU64::from_ptr(at.add(WALL) as *mut u64).store(wall, Ordering::Relaxed);
    sequence.store(odd.wrapping_add(1), Ordering::Release);
}

/// The data at `at` (`hz` is 0 if it was never written), or None while it is
/// being written.
///
/// # Safety
/// `at` must point to BYTES readable bytes, 8-byte aligned.
pub unsafe fn read(at: *const u8) -> Option<(u64, u64)> {
    use core::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};
    let sequence = AtomicU32::from_ptr(at.add(SEQUENCE) as *mut u32);
    let word = |offset: usize| AtomicU64::from_ptr(at.add(offset) as *mut u64).load(Ordering::Relaxed);
    let before = sequence.load(Ordering::Acquire);
    let data = (word(HZ), word(WALL));
    fence(Ordering::Acquire);
    (before % 2 == 0 && sequence.load(Ordering::Relaxed) == before).then_some(data)
}
