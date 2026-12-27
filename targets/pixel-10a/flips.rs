//! Which of the panel's two buffers is shown, and what is out of date in each. A buffer is drawn
//! into only while the panel does not read it: once another has been taken at a frame's start.

use super::scale::H;

/// Rows are followed 32 at a time, a bit each.
const ROWS: usize = 32;
pub const ALL: u64 = (1 << H / ROWS) - 1;

fn bands(y0: usize, y1: usize) -> u64 {
    let (from, to) = (y0.min(H) / ROWS, y1.min(H).div_ceil(ROWS));
    if from < to {
        (1 << to) - (1 << from)
    } else {
        0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Work {
    pub buffer: usize,
    /// Make all of it black first.
    pub black: bool,
    /// Then the picture's rows to draw.
    stale: u64,
}

impl Work {
    /// The rows to draw, as (first, end) of each run.
    pub fn rows(&self) -> impl Iterator<Item = (usize, usize)> {
        let mut left = self.stale;
        core::iter::from_fn(move || {
            if left == 0 {
                return None;
            }
            let from = left.trailing_zeros();
            let to = from + (left >> from).trailing_ones();
            left &= !((1u64 << to) - (1 << from));
            Some((from as usize * ROWS, to as usize * ROWS))
        })
    }
}

pub struct Flips {
    /// The rows changed in the picture since each buffer was brought up to date.
    stale: [u64; 2],
    /// Buffers with nothing but black in them, and those with who knows what.
    black: [bool; 2],
    unknown: [bool; 2],
    front: usize,
    /// The other buffer was given to the panel, which has not taken it yet.
    waiting: bool,
    /// The screen is off: black, whatever is drawn.
    off: bool,
}

impl Flips {
    pub const fn new(front: usize) -> Self {
        Self { stale: [ALL; 2], black: [false; 2], unknown: [true; 2], front, waiting: false, off: false }
    }
    /// The picture's rows y0 to y1 were drawn.
    pub fn changed(&mut self, y0: usize, y1: usize) {
        let b = bands(y0, y1);
        self.stale[0] |= b;
        self.stale[1] |= b;
    }
    pub fn turn(&mut self, on: bool) {
        self.off = !on;
    }
    pub fn waiting(&self) -> bool {
        self.waiting
    }
    /// The panel reads the buffer it was given last.
    pub fn taken(&mut self) {
        if core::mem::take(&mut self.waiting) {
            self.front = 1 - self.front;
        }
    }
    /// What to draw now, if anything, to be given to the panel and `given`.
    pub fn next(&self) -> Option<Work> {
        let f = self.front;
        let fine = if self.off { self.black[f] } else { self.stale[f] == 0 && !self.unknown[f] };
        if self.waiting || fine {
            return None;
        }
        let buffer = 1 - f;
        let black = !self.black[buffer] && (self.off || self.unknown[buffer]);
        Some(Work { buffer, black, stale: if self.off { 0 } else { self.stale[buffer] } })
    }
    pub fn given(&mut self, w: &Work) {
        self.unknown[w.buffer] = false;
        self.black[w.buffer] = self.off;
        self.stale[w.buffer] = if self.off { ALL } else { 0 };
        self.waiting = true;
    }
}
