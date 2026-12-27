//! The bus to the battery's chips: one of the phone's I2C ports, for reading only. The bootloader
//! uses it for the same chips, so its speed and its pins are set already and stay as they are.

use super::regs::{open_gate, Regs};

/// The port (pixel_devices.h).
pub const PORT: u32 = 0x108d_0000;
/// Bit 0: I2C, 3: master, 6: receive, 7: send.
const CONTROL: u32 = PORT;
const QUEUES: u32 = PORT + 0x04;
/// What happened, and which of it counts. Bit 7: done; 8 to 11: given up, refused, nobody there, too slow.
const COUNTS: u32 = PORT + 0x20;
const HAPPENED: u32 = PORT + 0x24;
const DONE: u32 = 1 << 7;
const FAILED: u32 = 0xf << 8;
/// Bit 24: nothing received waits.
const LEVELS: u32 = PORT + 0x30;
const EMPTY: u32 = 1 << 24;
const SEND: u32 = PORT + 0x34;
const RECEIVE: u32 = PORT + 0x38;
/// Bit 31: the port runs a whole transfer by itself.
const MODE: u32 = PORT + 0x40;
/// Go (bit 31), stop afterwards (17), read (16), and how many bytes.
const RUN: u32 = PORT + 0x44;
const GO: u32 = 1 << 31;
const STOP: u32 = 1 << 17;
const READ: u32 = 1 << 16;
/// The chip's address, from bit 10 on.
const CHIP: u32 = PORT + 0x70;
/// The port's own reset.
const RESET: u32 = PORT + 0xc4;

/// Its clocks (USI6 in the block PERIC0): the port's, its registers', and its reset's.
const GATES: [u32; 3] = [0x1080_2098, 0x1080_209c, 0x1080_20e4];

/// The loader's: the port's clocks on, as they are when the bootloader has used it. Returns how
/// it was found (control word, timing), for the log.
pub fn prepare(r: &mut impl Regs) -> [u32; 4] {
    for gate in GATES {
        open_gate(r, gate);
    }
    // A register behind a gate just opened hangs the processor for the first microseconds.
    r.us(100);
    r.set(RESET, 1, 0);
    [CONTROL, PORT + 0x60, PORT + 0x64, PORT + 0x68].map(|pa| r.r32(pa))
}

/// Wait for the end of a transfer, at most 5 ms.
fn done(r: &mut impl Regs) -> bool {
    let end = r.until(HAPPENED, 5, 5_000, |v| v & (DONE | FAILED) != 0);
    r.w32(HAPPENED, end.unwrap_or(0));
    end.is_some_and(|v| v & FAILED == 0)
}

/// The `N` bytes from `register` on of the chip at `chip`; None if it did not answer.
pub fn read<const N: usize>(r: &mut impl Regs, chip: u8, register: u8) -> Option<[u8; N]> {
    let was = r.r32(HAPPENED);
    r.w32(HAPPENED, was);
    // What a transfer that was given up left behind.
    for _ in 0..64 {
        if r.r32(LEVELS) & EMPTY != 0 {
            break;
        }
        r.r32(RECEIVE);
    }
    r.w32(CHIP, (chip as u32) << 10);
    // Both queues on, each telling from one byte on.
    r.w32(QUEUES, 1 << 16 | 1 << 4 | 3);
    r.set(MODE, 1 << 31, 1 << 31);
    r.w32(COUNTS, 0xfc3);
    // First the register's number is sent, without a stop.
    r.set(CONTROL, 0xc9, 1 << 7 | 1 << 3 | 1);
    r.w32(RUN, GO | 1);
    r.w32(SEND, register as u32);
    let mut bytes = [0; N];
    let mut ok = done(r);
    if ok {
        r.set(CONTROL, 0xc9, 1 << 6 | 1 << 3 | 1);
        r.w32(RUN, GO | STOP | READ | N as u32);
        for b in &mut bytes {
            ok = ok && r.until(LEVELS, 5, 5_000, |v| v & EMPTY == 0).is_some();
            if ok {
                *b = r.r32(RECEIVE) as u8;
            }
        }
        ok = done(r) && ok;
    }
    r.w32(COUNTS, 0);
    ok.then_some(bytes)
}
