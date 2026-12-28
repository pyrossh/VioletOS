//! Single bits between this processor and the modem (SMP2P): each side has a page of words with a
//! name, which only it writes, and rings when one of its words is new. The modem's say that it
//! crashed, or that it wants to use the data path. This side's say whether the data path has its
//! clock.
use super::machine::{barrier, get, put, ticks};
use super::queues::ring;
use super::report::page;
use super::smem::Item;

/// The item in the shared memory with this side's words and how long it is, and the modem's.
pub const OURS: (u32, u32) = (428, 340);
pub const THEIRS: u32 = 435;
const BELL: u32 = 14;

const MARK: u32 = u32::from_le_bytes(*b"$SMP");
/// Each word has a name of 16 letters before it, and there are five words before the first.
const FIRST: u32 = 5;
const ENTRY: u32 = 5;
type Name = [u32; 4];
const fn name(letters: &[u8; 16]) -> Name {
    let mut words = [0; 4];
    let mut i = 0;
    while i < 16 {
        words[i / 4] |= (letters[i] as u32) << (8 * (i % 4));
        i += 1;
    }
    words
}
const KERNEL_HERE: Name = name(b"master-kernel\0\0\0");
const KERNEL_THERE: Name = name(b"slave-kernel\0\0\0\0");
const DATA_PATH: Name = name(b"ipa\0\0\0\0\0\0\0\0\0\0\0\0\0");
/// Where this side's word for the data path is.
const DATA_WORD: u32 = FIRST + ENTRY + 4;

/// The modem's kernel stopped.
const STOPPED: u32 = 1;

pub struct Signals {
    ours: Option<Item>,
    /// The words about the data path: this side's, and the modem's as it was last.
    data: u32,
    pub theirs: u32,
    next: u64,
}
impl Signals {
    pub const NEW: Self = Signals { ours: None, data: 0, theirs: 0, next: 0 };

    /// The modem sees this side's words.
    pub fn begin(&mut self, item: Item) {
        self.ours = Some(item);
        let all = [0, 0, 1 << 16, 2 << 16 | 16, 0].into_iter();
        let all = all.chain(KERNEL_HERE).chain([0]).chain(DATA_PATH).chain([self.data]);
        (0..).step_by(4).zip(all).for_each(|(at, word)| put(item.at + at, word));
        put(item.at, MARK);
        // Its version. Before that it is not there.
        barrier();
        put(item.at + 4, 1);
        ring(BELL);
    }
    /// The data path has its clock, or not.
    pub fn data_clock(&mut self, on: bool) {
        self.data = if on { 3 } else { 1 };
        self.tell();
    }
    fn tell(&self) {
        if let Some(item) = self.ours {
            put(item.at + 4 * DATA_WORD as usize, self.data);
            ring(BELL);
        }
    }
    /// It is time to look at the modem's.
    pub fn due(&mut self) -> bool {
        let now = ticks();
        let due = now >= self.next;
        if due {
            self.next = now + super::machine::frequency() / 10;
        }
        due
    }
    /// The modem's words. True if it stopped.
    pub fn look(&mut self, item: Item) -> bool {
        let word = |i: u32| get(item.at + 4 * i as usize);
        if item.bytes < 40 || word(0) != MARK || word(1) & 0xff != 1 {
            return false;
        }
        let count = word(3) >> 16;
        if count > item.bytes / 20 - 1 {
            return false;
        }
        barrier();
        let find = |name: Name| {
            let is = |at: &u32| (0..3).all(|i| word(at + i) == name[i as usize]) && word(at + 3) & 0xff == 0;
            (0..count).map(|i| FIRST + ENTRY * i).find(is).map(|at| word(at + 4))
        };
        if let Some(value) = find(DATA_PATH).filter(|value| *value != self.theirs) {
            self.theirs = value;
            self.tell();
        }
        let Some(kernel) = find(KERNEL_THERE) else { return false };
        let page = page();
        if page.modem_sampled.get() != 0 && kernel != page.modem_state.get() {
            page.modem_changes.set(page.modem_changes.get().wrapping_add(1));
        }
        page.modem_state.set(kernel);
        page.modem_sampled.set(1);
        kernel & STOPPED != 0
    }
}
