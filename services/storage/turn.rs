//! Whose turn it is with the window that the file bridge (services/files) and
//! Storage share, and what the bridge asks.
//!
//! The bridge reaches Storage through Runtime, whose Storage lane makes the
//! call while the bridge goes on serving. Runtime is only the doorbell: its
//! message says that there is something to do. What it is lies in a page
//! beside the window, which the supervisor maps into the bridge and Storage
//! and nowhere else. So Runtime cannot name other sectors, have an app's
//! bytes in the window taken for a request or for an answer, or have a
//! request done twice or after its time. Nor does the bridge take its word
//! that Storage is done, or cannot do it: it looks here. All that is left to
//! Runtime is not to ring.
//!
//! Only who has the turn touches the window and the words, and hands it over
//! by writing the turn last (release); the other side reads it first
//! (acquire), as they run on different cores. What Storage has not begun the
//! bridge can take back: one of the two gets it, never both (compare-and-swap).
//!
//! tests/tla/Window.tla goes through every order of this, with a Runtime that
//! lies. No heap and no IPC: both sides and the host tests include this file.
use core::sync::atomic::{AtomicU32, Ordering::*};

/// What is asked, or what came of it: an operation of Runtime's APPSTORE as
/// its message would have it (op, value, arg).
pub type Words = [u32; 3];

/// The start of the page, which the supervisor hands over zeroed.
#[repr(C)]
#[derive(Default)]
pub struct Turn {
    turn: AtomicU32,
    words: [AtomicU32; 3],
}

/// The bridge's: nothing is asked.
const FREE: u32 = 0;
/// The request is in the window, whole. Whoever comes first gets it.
const ASKED: u32 = 1;
/// Storage's: it works on the request.
const TAKEN: u32 = 2;
/// The bridge's: what came of the request is there, and not looked at yet.
const ANSWERED: u32 = 3;

impl Turn {
    fn read(&self) -> Words {
        [0, 1, 2].map(|i| self.words[i].load(Relaxed))
    }
    fn hand_over(&self, words: Words, turn: u32) {
        for (to, word) in self.words.iter().zip(words) {
            to.store(word, Relaxed);
        }
        self.turn.store(turn, Release);
    }

    /// The bridge: the request in the window is Storage's to do. False, and
    /// nothing is asked, if there is an earlier one it did not `finish`.
    #[must_use]
    pub fn ask(&self, words: Words) -> bool {
        let free = self.turn.load(Relaxed) == FREE;
        if free {
            self.hand_over(words, ASKED);
        }
        free
    }

    /// The bridge: the window is its own again when this returns. Some: Storage
    /// did what was asked, and this came of it. None: Storage had not begun,
    /// and will not (or nothing was asked). `wait` is called for as long as
    /// Storage works on it.
    pub fn finish(&self, mut wait: impl FnMut()) -> Option<Words> {
        loop {
            match self.turn.load(Acquire) {
                ASKED => {
                    if self.turn.compare_exchange(ASKED, FREE, Relaxed, Relaxed).is_ok() {
                        return None;
                    }
                }
                TAKEN => wait(),
                ANSWERED => {
                    let words = self.read();
                    self.turn.store(FREE, Relaxed);
                    return Some(words);
                }
                _ => return None,
            }
        }
    }

    /// Storage, when it is rung for: `work` does what the bridge asks, with the
    /// window its own meanwhile, and says what came of it. False if the bridge
    /// asks nothing.
    pub fn serve(&self, work: impl FnOnce(Words) -> Words) -> bool {
        let asked = self.turn.compare_exchange(ASKED, TAKEN, Acquire, Relaxed).is_ok();
        if asked {
            self.hand_over(work(self.read()), ANSWERED);
        }
        asked
    }
}
