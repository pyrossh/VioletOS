//! The kernel's operations on the secure monitor's capability, which only the supervisor holds.
//! The monitor's arguments are fixed in the kernel (platform/sel4/board/wifi/table.h and
//! power.h): the supervisor picks one of these operations and, for some, a register, a step or a
//! length. The kernel refuses anything else.

/// Read register `a` (0-3) of memory region `b`, by the monitor's one reader or the other.
pub const REGION_READ: u32 = 0x4d1;
pub const REGION_READ_OFFSET: u32 = 0x4d2;
/// Program the radio's region: step `a` (0, 1), by the reader's interface `b`.
pub const REGION_SET: u32 = 0x4d3;
/// Four words of the random number generator.
pub const RANDOM: u32 = 0x4d4;
/// Question `a` of QUERIES: the monitor's four words.
pub const QUERY: u32 = 0x4d5;
pub const QUERIES: u32 = 9;
/// Which of the SPM's FIRMWARES the monitor runs.
pub const FIRMWARE: u32 = 0x4d6;
pub const FIRMWARES: u32 = 5;
/// Sleep for `a` seconds, in way `b` (0-4).
pub const SLEEP: u32 = 0x4d7;
/// Start the SPM's resident firmware: step `a` (0, 1).
pub const SPM_START: u32 = 0x4d8;
/// Power every other core off for a sleep, and on again.
pub const PARK: u32 = 0x4d9;
pub const UNPARK: u32 = 0x4da;
/// The words of a park's and an unpark's answer: the cores (a bit each) parked now, those that
/// did not park because they were in the kernel, those that did not answer, and those that did
/// not come back.
pub const PARK_BUSY: usize = 1;
pub const PARK_STUCK: usize = 2;
pub const PARK_LOST: usize = 3;

/// The words of an answer (the others are 0), and how many there are: -1 if the kernel refused.
#[derive(Clone, Copy)]
pub struct Answer {
    pub count: i32,
    pub words: [u32; 4],
}
impl Answer {
    pub fn whole(&self) -> bool {
        self.count == 4
    }
    /// An answer to RANDOM, if it is one: a monitor that fails returns one status word, and the
    /// other words are what they were. Those are never to be taken for random numbers.
    pub fn random(&self) -> Option<[u32; 4]> {
        let [_, a, b, c] = self.words;
        (self.whole() && a != 0 && b != 0 && c != 0 && !(a == b && b == c)).then_some(self.words)
    }
}
pub trait Monitor {
    fn operate(&mut self, operation: u32, arguments: &[u32]) -> Answer;
}
