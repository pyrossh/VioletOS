//! Draws a scene on the processor: small, on the cores there are for it, and then enlarged.
use crate::glsl::vec2;
use crate::scenes::{Push, Scene};
use std::time::Duration;

/// The GPU's picture size, and the smaller ones for a processor that is too slow for it.
const SIZES: [(usize, usize); 3] = [(192, 384), (144, 288), (96, 192)];
/// A size is given up when this many pictures in a row take longer than `SLOW`.
const PATIENCE: u32 = 8;
const SLOW: Duration = Duration::from_millis(33);

pub struct Painter {
    size: usize,
    slow: u32,
    threads: usize,
    small: Vec<u32>,
}

impl Default for Painter {
    fn default() -> Self {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 4);
        Self { size: 0, slow: 0, threads, small: Vec::new() }
    }
}

impl Painter {
    pub fn size(&self) -> (usize, usize) {
        SIZES[self.size]
    }

    /// The scene in a picture `width` wide that fills `out`. `push.size` is the painter's own.
    pub fn paint(&mut self, scene: Scene, push: &Push, out: &mut [u32], width: usize) {
        let (w, h) = self.size();
        let push = Push { size: vec2(w as f32, h as f32), ..*push };
        self.small.resize(w * h, 0);
        rows(self.threads, &mut self.small, w, |y, row| {
            for (x, pixel) in row.iter_mut().enumerate() {
                let c = scene(&push, vec2((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32));
                let part = |v: f32| (v * 255.0 + 0.5) as u32; // (saturates; NaN is 0)
                *pixel = 0xff00_0000 | part(c.x).min(255) << 16 | part(c.y).min(255) << 8 | part(c.z).min(255);
            }
        });
        enlarge(self.threads, &self.small, (w, h), out, width);
    }

    /// How long the last picture took, all of it: too long too often, and the next ones are smaller.
    pub fn took(&mut self, time: Duration) {
        self.slow = if time > SLOW { self.slow + 1 } else { 0 };
        if self.slow >= PATIENCE && self.size + 1 < SIZES.len() {
            self.size += 1;
            self.slow = 0;
        }
    }
}

/// Calls `draw` with every row of `out`, the rows dealt out to the threads in turn:
/// the parts of a picture differ in cost.
fn rows(threads: usize, out: &mut [u32], width: usize, draw: impl Fn(usize, &mut [u32]) + Sync) {
    if threads == 1 {
        return out.chunks_exact_mut(width).enumerate().for_each(|(y, row)| draw(y, row));
    }
    let mut hands: Vec<Vec<(usize, &mut [u32])>> = (0..threads).map(|_| Vec::new()).collect();
    for (y, row) in out.chunks_exact_mut(width).enumerate() {
        hands[y % threads].push((y, row));
    }
    let deal = |hand: Vec<(usize, &mut [u32])>| hand.into_iter().for_each(|(y, row)| draw(y, row));
    std::thread::scope(|s| {
        let mine = hands.pop();
        for hand in hands {
            s.spawn(|| deal(hand));
        }
        mine.into_iter().for_each(deal);
    });
}

/// `small` over all of `out`, smoothly.
fn enlarge(threads: usize, small: &[u32], (w, h): (usize, usize), out: &mut [u32], width: usize) {
    let height = out.len() / width;
    // Where the middle of pixel `i` of `n` is among `m`: the one before it, the one after, and the weight of that.
    let place = |i: usize, n: usize, m: usize| {
        let at = ((2 * i + 1) * m * 128 / n).saturating_sub(128);
        let first = (at >> 8).min(m - 1);
        (first, (first + 1).min(m - 1), (at & 255) as u32)
    };
    let across: Vec<_> = (0..width).map(|x| place(x, width, w)).collect();
    rows(threads, out, width, |y, row| {
        let (above, below, down) = place(y, height, h);
        let (above, below) = (&small[above * w..][..w], &small[below * w..][..w]);
        for (pixel, &(left, right, part)) in row.iter_mut().zip(&across) {
            let mix = violet::canvas::mix_w;
            *pixel = mix(mix(above[left], above[right], part), mix(below[left], below[right], part), down);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glsl::Vec3;

    fn push() -> Push {
        Push { size: vec2(0.0, 0.0), time: 0.0, game: [0.0; 12] }
    }

    #[test]
    fn a_picture_is_enlarged_whole_and_in_place() {
        fn corners(_: &Push, uv: crate::glsl::Vec2) -> Vec3 {
            Vec3 { x: f32::from(uv.x > 0.5), y: f32::from(uv.y > 0.5), z: 2.0 }
        }
        let mut out = vec![0; 720 * 1450];
        Painter::default().paint(corners, &push(), &mut out, 720);
        assert_eq!(out[0], 0xff00_00ff);
        assert_eq!(out[719], 0xffff_00ff);
        assert_eq!(out[720 * 1449], 0xff00_ffff);
        assert_eq!(out[720 * 1450 - 1], 0xffff_ffff);
        // The edges stay in the middle.
        assert!(out[350] == 0xff00_00ff && out[370] == 0xffff_00ff);
        assert!(out[720 * 715] == 0xff00_00ff && out[720 * 735] == 0xff00_ffff);
    }

    #[test]
    fn a_slow_processor_gets_smaller_pictures_and_never_none() {
        let mut painter = Painter::default();
        for _ in 0..PATIENCE - 1 {
            painter.took(SLOW * 2);
        }
        painter.took(SLOW / 2);
        assert_eq!(painter.size(), SIZES[0], "one quick picture starts the count again");
        for _ in 0..PATIENCE * 10 {
            painter.took(SLOW * 2);
        }
        assert_eq!(painter.size(), SIZES[2]);
    }
}
