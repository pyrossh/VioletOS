//! VioletOS draws 720 x 1600 pixels; this panel has 1080 x 2424. The picture is shown one and a
//! half times as large in both directions: of each two pixels, the first, the mean of both, and
//! the second, and the same with the rows. The 24 rows left over stay dark and are all above it:
//! so the camera's hole (rows 44 to 128) lies in the system's band (rows 24 to 132), never over
//! an app.

use core::arch::aarch64::*;

pub const W: usize = 720;
pub const H: usize = 1600;
pub const OUT_W: usize = 1080;
pub const OUT_H: usize = 2424;
/// Pixels from one of the panel's rows to the next.
pub const STRIDE: usize = 1088;
/// Dark rows above the picture.
pub const TOP: usize = 24;
const _: () = assert!(OUT_W * 2 == W * 3 && (OUT_H - TOP) * 2 == H * 3 && W % 8 == 0 && H % 2 == 0);

/// The panel's rows that show the picture's rows y0 to y1 (both even).
pub const fn rows(y0: usize, y1: usize) -> (usize, usize) {
    (TOP + y0 / 2 * 3, TOP + y1 / 2 * 3)
}

/// Bring those rows of `out` up to date with the picture.
pub fn draw(picture: &[u32], out: &mut [u32], y0: usize, y1: usize) {
    assert!(y0 % 2 == 0 && y1 % 2 == 0 && y0 <= y1 && y1 <= H && picture.len() >= W * H && out.len() >= STRIDE * OUT_H);
    for y in (y0..y1).step_by(2) {
        let from = picture[y * W..(y + 2) * W].as_ptr();
        let to = out[(TOP + y / 2 * 3) * STRIDE..][..3 * STRIDE].as_mut_ptr();
        // Eight pixels of two rows become twelve of three.
        for i in 0..W / 8 {
            unsafe {
                let a = vld2q_u32(from.add(8 * i));
                let b = vld2q_u32(from.add(W + 8 * i));
                let upper = [a.0, mean(a.0, a.1), a.1];
                let lower = [b.0, mean(b.0, b.1), b.1];
                let to = to.add(12 * i);
                vst3q_u32(to, uint32x4x3_t(upper[0], upper[1], upper[2]));
                vst3q_u32(
                    to.add(STRIDE),
                    uint32x4x3_t(mean(upper[0], lower[0]), mean(upper[1], lower[1]), mean(upper[2], lower[2])),
                );
                vst3q_u32(to.add(2 * STRIDE), uint32x4x3_t(lower[0], lower[1], lower[2]));
            }
        }
    }
}

/// Of each colour, rounded up.
#[inline(always)]
unsafe fn mean(a: uint32x4_t, b: uint32x4_t) -> uint32x4_t {
    vreinterpretq_u32_u8(vrhaddq_u8(vreinterpretq_u8_u32(a), vreinterpretq_u8_u32(b)))
}
