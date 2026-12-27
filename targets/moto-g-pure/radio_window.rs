//! The one window of memory the connectivity chip may reach: region 25 of the memory controller's
//! protection, 7 MiB at 0x42000000 with both of the radio's buffers. The secure monitor programs
//! it, in two steps whose values are the kernel's (platform/sel4/board/wifi/table.h). When it
//! may be read or programmed, and what the monitor's answers mean, is decided here. Region 29 is
//! the secure firmware's: only read.
//!
//! The monitor gives a region's start and end in units of 64 KiB from the start of memory.

use super::monitor::{Monitor, REGION_READ, REGION_READ_OFFSET, REGION_SET};

const RADIO: u32 = 25;
const SECURE: u32 = 29;
const FIRST: u32 = (0x4200_0000 - 0x4000_0000) >> 16;
const LAST: u32 = FIRST + (0x70_0000 >> 16) - 1;

/// Which of the monitor's two readers to ask: the first, and the second if that has no answer;
/// or one alone.
pub const AUTO: u32 = 0;
pub const PRIMARY: u32 = 1;
pub const BY_OFFSET: u32 = 2;

/// What `Window::request` found: the window is programmed as it must be,
pub const READY: u32 = 1;
/// something else is in its region,
const FOREIGN: u32 = 0x10;
/// the secure firmware's region cannot be, or is in the way,
const OVERLAPS: u32 = 0x11;
/// the monitor did not do it,
const FAILED: u32 = 0x20;
/// the reader has no answer,
const NO_READER: u32 = 0x40;
const NO_OFFSET_READER: u32 = 0x42;
/// the kernel refused a call,
pub const REFUSED: u32 = 0x43;
/// it is free, and was not to be programmed.
const FREE: u32 = 0x50;

/// Three bits for each of eight domains: read and write for all, but in the first half for
/// domains 0 and 2.
const fn permissions(upper: bool) -> u32 {
    let (mut bits, mut domain) = (0, 0);
    while domain < 8 {
        if upper || domain != 0 && domain != 2 {
            bits |= 5 << (3 * domain);
        }
        domain += 1;
    }
    bits
}

#[derive(PartialEq)]
enum State {
    Free,
    Ready,
    Foreign,
    /// Every read answered -1.
    Silent,
}

pub struct Window {
    /// The registers of the radio's region and of the secure one, as last read: start, end, and
    /// the two halves of the permissions.
    pub seen: [[u32; 4]; 2],
    refused: bool,
}
impl Window {
    pub const NEW: Window = Window { seen: [[0; 4]; 2], refused: false };

    /// A call whose answer is one word.
    fn ask(&mut self, m: &mut impl Monitor, operation: u32, a: u32, b: u32) -> u32 {
        let answer = m.operate(operation, &[a, b]);
        if answer.count != 1 {
            // This supervisor and the kernel disagree: never an answer of the monitor's.
            self.refused = true;
            return u32::MAX;
        }
        answer.words[0]
    }
    fn read(&mut self, m: &mut impl Monitor, which: usize, by_offset: bool) {
        let operation = if by_offset { REGION_READ_OFFSET } else { REGION_READ };
        for i in 0..4 {
            self.seen[which][i] = self.ask(m, operation, i as u32, [RADIO, SECURE][which]);
        }
    }
    fn state(&self) -> State {
        let [start, end, low, high] = self.seen[0];
        match (start & end & low & high, start | end | low | high) {
            (u32::MAX, _) => State::Silent,
            (_, 0) => State::Free,
            _ if start == FIRST && end == LAST && low & 0x7fff_ffff == permissions(false) && high == permissions(true) => State::Ready,
            _ => State::Foreign,
        }
    }
    /// Look at the window and, with `prepare`, program it if it is free.
    pub fn request(&mut self, m: &mut impl Monitor, prepare: bool, reader: u32) -> u32 {
        self.refused = false;
        let found = self.look(m, prepare, reader);
        if self.refused { REFUSED } else { found }
    }
    fn look(&mut self, m: &mut impl Monitor, prepare: bool, reader: u32) -> u32 {
        let mut by_offset = reader == BY_OFFSET;
        self.read(m, 0, by_offset);
        if reader == AUTO && self.state() == State::Silent {
            by_offset = true;
            self.read(m, 0, by_offset);
        }
        self.read(m, 1, by_offset);
        let state = self.state();
        match state {
            State::Silent => return if by_offset { NO_OFFSET_READER } else { NO_READER },
            State::Foreign => return FOREIGN,
            _ => {}
        }
        // A malformed or overlapping reservation of the secure firmware's: before either write.
        let [start, end, low, high] = self.seen[1];
        if start > end || end > 0xbfff || low == u32::MAX || high == u32::MAX || start <= LAST && end >= FIRST {
            return OVERLAPS;
        }
        if state == State::Ready {
            return READY;
        }
        if !prepare {
            return FREE;
        }
        // The upper permissions first; then the lower ones, with the bit that locks the region.
        if self.ask(m, REGION_SET, 0, by_offset as u32) != 0 {
            return FAILED;
        }
        self.read(m, 0, by_offset);
        if self.seen[0] != [FIRST, LAST, 0, permissions(true)] || self.ask(m, REGION_SET, 1, by_offset as u32) != 0 {
            return FAILED;
        }
        self.read(m, 0, by_offset);
        if self.state() == State::Ready { READY } else { FAILED }
    }
}
