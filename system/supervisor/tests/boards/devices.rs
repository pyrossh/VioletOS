//! Devices' registers that are plain memory, where memory.rs `place` looks for them on a host.
use crate::memory::place;
use crate::registers::Registers;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Once;

/// The first 128 KiB are for drivers that have their addresses as constants, and so is all from
/// BASE + 16 MiB on.
pub const BASE: u64 = 0x1000_0000;
const BYTES: usize = 1 << 26;
pub fn at(va: u64) -> Registers {
    extern "C" {
        fn mmap(at: *mut u8, bytes: usize, protection: i32, flags: i32, file: i32, offset: i64) -> *mut u8;
    }
    static ONCE: Once = Once::new();
    // Anonymous, private, at this address: nothing of ours is there.
    ONCE.call_once(|| unsafe {
        let flags = 2 | 0x10 | if cfg!(target_os = "macos") { 0x1000 } else { 0x20 };
        assert_eq!(mmap(place(BASE) as *mut u8, BYTES, 3, flags, -1, 0) as usize, place(BASE));
    });
    assert!((BASE..BASE + BYTES as u64).contains(&va));
    // SAFETY: mapped above, for good.
    unsafe { Registers::at(va) }
}
/// 8 KiB of registers that nobody else has, all 0.
pub fn new() -> Registers {
    static NEXT: AtomicU64 = AtomicU64::new(BASE + 0x2_0000);
    let va = NEXT.fetch_add(0x2000, Relaxed);
    assert!(va < BASE + (1 << 24));
    at(va)
}
