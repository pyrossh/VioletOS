//! What the GPU needs of the power processor for its top speed. The supervisor asks for it with one
//! word on the shared page, on or off. Radio votes for it, because Radio has the one channel to
//! that processor. As long as it is held, Radio's own votes for the same four never go below it.
//!
//! A vote that is refused or not answered leaves a supply that nobody knows: then the page does not
//! say "ready", which keeps the GPU slow, and the votes go out again later, three times at most.
use super::handoff::{VOTES, VOTES_VERSION};
use super::machine::{barrier, frequency, ticks};
use super::report::page;
use super::rpm::{Answer, Resource};

/// The levels of two supplies, the memory's clock and the way to it, for 1,114.8 MHz.
const NEEDS: [(Resource, u64); 4] = [
    (Resource(b"rwmx", 0), 128),
    (Resource(b"rwcx", 0), 416),
    (Resource(b"clk2", 0), 2_042_969),
    (Resource(b"bslv", 0), 4_185_000_000),
];
const TRIES: u32 = 3;
const PAUSE_MS: u64 = 5000;

// What the page says of them.
const SENT: u32 = 1;
const READY: u32 = 2;
const FAILED: u32 = 4;

/// The four that go out now, one after the other: up for the GPU, or back to what Radio wants.
pub struct Votes {
    up: bool,
    values: [u64; 4],
}
impl Votes {
    pub fn each(&self) -> impl Iterator<Item = (usize, Resource, u64)> + '_ {
        (0..4).map(|i| if self.up { i } else { 3 - i }).map(|i| (i, NEEDS[i].0, self.values[i]))
    }
}

pub struct Floors {
    held: bool,
    status: u32,
    tries: u32,
    /// How often it was tried to let them go.
    gives: u32,
    next_ms: u64,
    /// What Radio itself wanted last of the four.
    own: [u64; 4],
    /// The last vote for each: its number, the answer, and when it began and ended.
    sent: [(u32, u32, u64, u64); 4],
}
impl Floors {
    pub const NONE: Self = Floors { held: false, status: 0, tries: 0, gives: 0, next_ms: 0, own: [0; 4], sent: [(0, 0, 0, 0); 4] };

    /// The supervisor wants something else than there is, and it is time to try.
    pub fn wanted(&mut self, now_ms: u64) -> Option<Votes> {
        if !cfg!(fogona_gpu_governor) {
            return None;
        }
        let (want, ready) = (page().votes_wanted.get() == 1, self.status & (READY | FAILED) == READY);
        if want {
            self.gives = 0;
        }
        let tries = match want {
            true if !ready => &mut self.tries,
            false if self.held && cfg!(fogona_gpu_vote_release) => &mut self.gives,
            _ => return None,
        };
        if *tries >= TRIES || now_ms < self.next_ms {
            return None;
        }
        *tries += 1;
        self.next_ms = now_ms + PAUSE_MS;
        Some(Votes { up: want, values: if want { NEEDS.map(|(_, value)| value) } else { self.own } })
    }
    /// Held before the first goes up, and not ready before the first goes down.
    pub fn begin(&mut self, votes: &Votes) {
        if votes.up {
            (self.held, self.status) = (true, SENT);
        } else {
            self.status &= !READY;
        }
        self.show();
    }
    pub fn sent(&mut self, which: usize, number: u32, answer: Answer, begin: u64) -> bool {
        self.sent[which] = (number, answer as u32, begin, ticks());
        answer == Answer::Taken
    }
    pub fn end(&mut self, votes: &Votes, good: bool) {
        match (votes.up, good) {
            (true, true) => (self.status, self.tries) = (self.status | READY, 0),
            (true, false) => self.status |= FAILED,
            (false, true) => (self.held, self.status) = (false, 0),
            (false, false) => {}
        }
        self.show();
    }

    /// What Radio may ask for when it wants this much for itself.
    pub fn above(&mut self, what: Resource, value: u64) -> u64 {
        let Some(i) = NEEDS.iter().position(|need| need.0 == what) else { return value };
        self.own[i] = value;
        if self.held { value.max(NEEDS[i].1) } else { value }
    }
    /// How such a vote went.
    pub fn voted(&mut self, what: Resource, answer: Answer) {
        if self.held && answer != Answer::Taken && NEEDS.iter().any(|need| need.0 == what) {
            self.status = (self.status | FAILED) & !READY;
            self.show();
        }
    }
    fn show(&self) {
        let to = &page().votes;
        let serial = to.serial.get().wrapping_add(1) | 1;
        to.serial.set(serial);
        barrier();
        to.magic.set(VOTES);
        to.version.set(VOTES_VERSION);
        to.size.set(size_of_val(to) as u32);
        to.status.set(self.status);
        to.tries.set(self.tries);
        to.frequency.set(frequency());
        for (to, (number, answer, begin, end)) in to.sent.iter().zip(self.sent) {
            to.sequence.set(number);
            to.status.set(answer);
            to.begin.set(begin);
            to.end.set(end);
        }
        barrier();
        to.serial.set(serial.wrapping_add(1));
    }
}
