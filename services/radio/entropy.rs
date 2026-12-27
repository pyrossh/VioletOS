//! What the TLS client (tls.c) asks the virtual phone for: random bytes, from QEMU's virtio device,
//! and the time, which run.py writes beside it.
use crate::protocol::{ticks, ticks_per_ms};

const DEVICE: usize = 0x0900_3000;
const CLOCK: usize = 0x0900_4000;
/// The device's own page of memory, and where that is for it.
const DMA: usize = 0x0900_5000;
const PHYSICAL: u32 = 0x4920_2000;
const RANDOM: usize = 64; // The word the bytes come to
const BYTES: u32 = 32;

fn get(offset: usize) -> u32 {
    // SAFETY: a register of the device, mapped for Radio alone, as in every access below.
    unsafe { ((DEVICE + offset) as *const u32).read_volatile() }
}
fn set(offset: usize, value: u32) {
    unsafe { ((DEVICE + offset) as *mut u32).write_volatile(value) }
}
fn shared(word: usize) -> *mut u32 {
    (DMA + 4 * word) as *mut u32
}
fn fence() {
    unsafe { core::arch::asm!("dmb sy", options(nostack, preserves_flags)) }
}

/// One request of one buffer, on a device started afresh.
fn random(out: &mut [u8; BYTES as usize]) -> bool {
    if get(0) != 0x7472_6976 || get(4) != 2 || get(8) != 4 {
        return false;
    }
    set(0x70, 0);
    if get(0x70) != 0 {
        return false;
    }
    set(0x70, 1);
    set(0x70, 3);
    set(0x14, 1); // Version 1 of the standard, and nothing else
    if get(0x10) & 1 == 0 {
        return false;
    }
    set(0x24, 1);
    set(0x20, 1);
    set(0x24, 0);
    set(0x20, 0);
    set(0x70, 11);
    if get(0x70) & 8 == 0 {
        return false;
    }
    set(0x30, 0);
    if get(0x34) < 2 || get(0x44) != 0 {
        return false;
    }
    // SAFETY: within its page, which the device leaves alone until the queue is ready.
    unsafe {
        (0..128).for_each(|word| shared(word).write_volatile(0));
        shared(0).write_volatile(PHYSICAL + 4 * RANDOM as u32);
        shared(2).write_volatile(BYTES);
        shared(3).write_volatile(2); // The device writes it
        shared(8).write_volatile(1 << 16); // One buffer offered: the first
    }
    set(0x38, 2);
    for (register, at) in [(0x80, 0), (0x90, 32), (0xa0, 48)] {
        set(register, PHYSICAL + at);
        set(register + 4, 0);
    }
    fence();
    set(0x44, 1);
    set(0x70, 15);
    set(0x50, 0);
    let start = unsafe { ticks() };
    while unsafe { shared(12).read_volatile() } >> 16 == 0 {
        if unsafe { ticks().wrapping_sub(start) > ticks_per_ms * 1000 } {
            return false;
        }
    }
    fence();
    if unsafe { shared(14).read_volatile() } != BYTES {
        return false;
    }
    for (i, bytes) in out.chunks_exact_mut(4).enumerate() {
        unsafe {
            bytes.copy_from_slice(&shared(RANDOM + i).read_volatile().to_le_bytes());
            shared(RANDOM + i).write_volatile(0);
        }
    }
    true
}

#[no_mangle]
unsafe extern "C" fn radio_entropy(seed: *mut [u8; BYTES as usize]) -> i32 {
    random(&mut *seed) as i32
}
#[no_mangle]
extern "C" fn radio_unix_time() -> u32 {
    unsafe { (CLOCK as *const u32).read_volatile() }
}
