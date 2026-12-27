//! The touch controller's bus: one of the chip's SPI ports (Samsung's, the S3C64xx kind), used by
//! hand in both directions at once. The loader gave it its clock (touch_power.rs).

use super::regs::Regs;

pub const PORT: u32 = 0x111d_0000;
const CHANNELS: u32 = PORT; // which directions run, and the queues' reset
const MODE: u32 = PORT + 0x08;
const SELECT: u32 = PORT + 0x0c;
const INTERRUPTS: u32 = PORT + 0x10;
const STATUS: u32 = PORT + 0x14;
const SEND: u32 = PORT + 0x18;
const RECEIVE: u32 = PORT + 0x1c;
const COUNT: u32 = PORT + 0x20;
const PENDING: u32 = PORT + 0x24;
const SWAP: u32 = PORT + 0x28;
const FEEDBACK: u32 = PORT + 0x2c;

const EMPTY_QUEUES: u32 = 1 << 5;
const BOTH_WAYS: u32 = 0b11;
const SELECTED: u32 = 0;
const NOT_SELECTED: u32 = 1;
const COUNTED: u32 = 1 << 16;
/// Bytes at a time, and the longest wait for the last of them.
const BYTES: u32 = 0x3ff << 19;
/// Its queues hold 64 bytes.
const AT_ONCE: usize = 60;

fn waiting(status: u32) -> u32 {
    status >> 15 & 0x1ff
}
fn unsent(status: u32) -> u32 {
    status >> 6 & 0x1ff
}

fn empty(r: &mut impl Regs) -> bool {
    r.w32(CHANNELS, EMPTY_QUEUES);
    let done = r.until(STATUS, 1, 1_000, |s| waiting(s) == 0 && unsent(s) == 0).is_some();
    r.w32(CHANNELS, 0);
    done
}

/// No interrupts, mode 0, bytes, nobody selected.
pub fn start(r: &mut impl Regs) -> bool {
    r.w32(SELECT, NOT_SELECTED);
    r.w32(INTERRUPTS, 0);
    r.w32(CHANNELS, 0);
    r.w32(MODE, BYTES);
    r.w32(COUNT, 0);
    r.w32(PENDING, 0x1f);
    r.w32(PENDING, 0);
    r.w32(SWAP, 0);
    r.w32(FEEDBACK, 0);
    empty(r)
}

/// Send `bytes` and put what came back in their place. False: the port got stuck.
pub fn exchange(r: &mut impl Regs, bytes: &mut [u8]) -> bool {
    let mut fine = true;
    for part in bytes.chunks_mut(AT_ONCE) {
        let n = part.len() as u32;
        fine &= empty(r);
        r.w32(COUNT, COUNTED | n);
        for &b in part.iter() {
            r.w32(SEND, b as u32);
        }
        r.w32(CHANNELS, BOTH_WAYS);
        r.w32(SELECT, SELECTED); // and it stays selected until the last part is through
        fine = fine && r.until(STATUS, 1, 5_000, |s| waiting(s) >= n).is_some();
        if !fine {
            break;
        }
        for b in part.iter_mut() {
            *b = r.r32(RECEIVE) as u8;
        }
        r.w32(CHANNELS, 0);
    }
    r.w32(SELECT, NOT_SELECTED);
    r.w32(CHANNELS, 0);
    r.w32(COUNT, 0);
    fine
}
