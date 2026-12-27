//! What the glass shows when nothing else can: a row of marks, one for each step of the start,
//! and what stopped the supervisor. They are drawn into the first 64 KiB of the framebuffer, the
//! only part that is mapped this early, 720 pixels a row.
use super::SCREEN;
use crate::layout::OPEN_RT;
use crate::memory::{check_failed, stop_caller, Words};
use crate::registers::arrived;
use crate::{last_fault, open_fault};

pub const GREEN: u32 = 0xff38_df82;
pub const YELLOW: u32 = 0xffff_d030;
pub const RED: u32 = 0xffff_3030;
const WIDTH: usize = 720;

/// In rows 16 to 21.
pub fn mark(step: usize, color: u32) {
    let Some(pixels) = SCREEN.words() else { return };
    for y in 16..22 {
        for x in 16 + step * 40..16 + step * 40 + 28 {
            unsafe { pixels.set(y * WIDTH + x, color) };
        }
    }
    arrived();
}

/// 0 to F: five columns of seven dots, the topmost in bit 0 (src/glyphs.h).
static DIGITS: [[u8; 5]; 16] = [
    [62, 81, 73, 69, 62], [0, 66, 127, 64, 0], [98, 81, 73, 73, 70], [34, 65, 73, 73, 54],
    [24, 20, 18, 127, 16], [39, 69, 69, 69, 57], [60, 74, 73, 73, 48], [1, 113, 9, 5, 3],
    [54, 73, 73, 73, 54], [6, 73, 73, 41, 30], [126, 17, 17, 17, 126], [127, 73, 73, 73, 54],
    [62, 65, 65, 65, 34], [127, 65, 65, 34, 28], [127, 73, 73, 73, 65], [127, 9, 9, 9, 1],
];
/// In rows 1 to 14, two pixels a dot.
fn number(pixels: Words, x: usize, value: u32, digits: usize) {
    for digit in 0..digits {
        let columns = &DIGITS[(value >> (4 * (digits - 1 - digit)) & 15) as usize];
        for y in 0..14 {
            for column in 0..12 {
                let on = columns.get(column / 2).is_some_and(|dots| dots >> (y / 2) & 1 != 0);
                unsafe { pixels.set((1 + y) * WIDTH + x + 12 * digit + column, if on { !0 } else { 0xff00_0000 }) };
            }
        }
    }
}
/// The generation; who faulted, the fault's label and its first two words (a VM fault's are pc and
/// address); the call the kernel refused and why; and where the supervisor stopped.
pub fn stopped() {
    let Some(pixels) = SCREEN.words() else { return };
    let (last, open, failed, caller) = unsafe { (last_fault, open_fault, check_failed, stop_caller) };
    let (who, fault) = if last[0] != 0 || open[0] == 0 { (last[0], last) } else { (OPEN_RT as u32, open) };
    number(pixels, 16, root!(generation), 4);
    number(pixels, 76, who, 2);
    number(pixels, 112, fault[1], 2);
    number(pixels, 148, fault[2], 8);
    number(pixels, 256, fault[3], 8);
    number(pixels, 364, failed[0], 4);
    number(pixels, 424, failed[1], 8);
    number(pixels, 532, caller as u32, 8);
}
