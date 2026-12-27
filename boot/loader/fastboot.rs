//! Bring-up evidence without a console (targets/moto-g-pure/README.md, "Boot path"): a build with
//! VIOLET_PROBE64_STAGE stops at that stage with a restart into LK's fastboot, which says "Reboot
//! mode set to fastboot". It sets the MT6357's fast-boot flag, RTC_PDN1 bit 13 (as Power's
//! `set_fastboot` and probe64/a64.S do), and resets.
use super::{alive, barrier, get, put, ticks, ticks_per_ms};

pub fn at(stage: u32) {
    // Not known to the compiler, which would leave out all that comes after it, and the build then finds no check.
    if core::hint::black_box(env!("VIOLET_PROBE64_STAGE")).parse() == Ok(stage) {
        restart();
    }
}

fn reset() -> ! {
    loop {
        put(0x1000_7014, 0x1209);
        barrier();
    }
}

/// The wrapper through which the processor reaches the power chip.
const COMMAND: usize = 0x1000_dc20;
const STATUS: usize = 0x1000_dc24;
const TAKEN: usize = 0x1000_dc28;
/// Wait until it is idle (0) or has an answer (6).
fn wait(want: u32) -> u32 {
    for _ in 0..4_000_000 {
        let status = get(STATUS);
        let state = status >> 16 & 7;
        if state == want {
            return status;
        }
        if want == 0 && state == 6 {
            put(TAKEN, 1); // An answer nobody took
        }
    }
    reset()
}
fn read(register: u32) -> u32 {
    wait(0);
    put(COMMAND, register << 15);
    let value = wait(6) & 0xffff;
    put(TAKEN, 1);
    value
}
fn write(register: u32, value: u32) {
    wait(0);
    put(COMMAND, 1 << 31 | register << 15 | value);
    wait(0);
}
/// Have the clock take what was written (RTC_WRTGR), and wait while it is busy (RTC_BBPU).
fn commit() {
    write(0x5c2, 1);
    for _ in 0..500 {
        if read(0x588) & 0x40 == 0 {
            return;
        }
        let start = ticks();
        alive();
        while ticks().wrapping_sub(start) < unsafe { ticks_per_ms } {}
    }
}
fn restart() -> ! {
    if get(0x1000_d0a0) & 1 != 0 && get(STATUS) & 1 << 22 != 0 && read(0x0a) >> 8 == 0x57 {
        for key in [0x586a, 0x9136] {
            write(0x5bc, key); // RTC_PROT
            commit();
        }
        write(0x5b4, read(0x5b4) | 0x2000);
        commit();
    }
    reset()
}
