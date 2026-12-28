//! Looking for networks: the phone listens on every channel for a while.
use super::super::machine::{frequency, ticks};
use super::super::report::{event, now_ms, page, Event};
use super::super::outside::networks;
use super::commands::{self, word, Parts, ASKER};
use super::rings::{Rings, To};
use super::Address;

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    /// The program does not run yet.
    Waits,
    /// It has to hear of the channels, then of this phone, then it may listen.
    Channels,
    Device,
    Go,
    Listens,
}
pub struct Scan {
    stage: Stage,
    /// Somebody wanted to know of networks at some time.
    wanted: bool,
    /// The program knows this phone.
    known: bool,
    number: u32,
    due: u64,
    pub done: bool,
    pub failed: bool,
    times: Times,
}
impl Scan {
    pub const NEW: Self =
        Scan { stage: Stage::Waits, wanted: false, known: false, number: ASKER, due: 0, done: false, failed: false, times: Times::NONE };

    pub fn runs(&mut self) {
        (self.stage, self.due) = (Stage::Channels, ticks() + frequency() / 4);
    }
    pub fn listens(&self) -> bool {
        self.stage == Stage::Listens
    }
    pub fn want(&mut self) {
        self.wanted = true;
    }
    pub fn again(&mut self) {
        networks::forget();
        (self.done, self.failed) = (false, false);
        self.number = 0xa000 | (self.number + 1) & 0xfff;
        self.stage = if self.known { Stage::Go } else { Stage::Channels };
        self.due = ticks();
    }
    /// `joined`: the phone has a network, which it should not leave for longer than it must. An
    /// access point tells of itself every 102.4 ms.
    pub fn poll(&mut self, own: Address, joined: bool, rings: &mut Rings) {
        if !self.wanted || ticks() < self.due {
            return;
        }
        let (command, next) = match self.stage {
            Stage::Channels => (commands::channels(), Stage::Device),
            Stage::Device => (commands::device(own), Stage::Go),
            Stage::Go => (commands::scan(self.number, if joined { 120 } else { 150 }), Stage::Listens),
            Stage::Waits | Stage::Listens => return,
        };
        if !rings.send(To::Commands, command.get()) {
            return;
        }
        self.stage = next;
        self.known |= next == Stage::Go;
        if next == Stage::Listens {
            self.times = Times::NONE;
        }
        self.due = ticks() + frequency() / 10;
    }
    pub fn hear(&mut self, parts: Parts) {
        for (_, part) in parts.filter(|(kind, part)| *kind == 0x24 && part.len() >= 24) {
            let [what, why, _, asker, number, device] = core::array::from_fn(|i| word(part, i));
            if asker != ASKER || number != self.number {
                continue;
            }
            let whole = what == COMPLETED && why == 0;
            if device == 0 {
                self.times.see(what, now_ms() as u32);
                if whole {
                    page().wifi.last_scan_sample.set(self.times.sample(networks::count()));
                }
            }
            if what & (COMPLETED | GIVEN_UP | PREEMPTED | NOT_STARTED) != 0 {
                self.done |= whole;
                self.failed |= !whole;
                event(if self.failed { Event::ScanFailed } else { Event::ScanDone }, why);
            }
        }
    }
}

// What happens to a scan.
const STARTED: u32 = 1;
const COMPLETED: u32 = 2;
const HOME: u32 = 4;
const ARRIVED: u32 = 8;
const GIVEN_UP: u32 = 16;
const PREEMPTED: u32 = 32;
const NOT_STARTED: u32 = 64;
const LEFT: u32 = 256;

/// How long a scan and its visits to the channels took, in ms.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Times {
    begin: Option<u32>,
    arrived: Option<u32>,
    whole: bool,
    took: u16,
    visits: u16,
    longest: u16,
}
impl Times {
    pub const NONE: Self = Times { begin: None, arrived: None, whole: false, took: 0, visits: 0, longest: 0 };

    pub fn see(&mut self, what: u32, ms: u32) {
        let since = |from: u32| ms.wrapping_sub(from).min(0xffff) as u16;
        match what {
            STARTED => *self = Times { begin: Some(ms), ..Self::NONE },
            GIVEN_UP | PREEMPTED | NOT_STARTED => *self = Self::NONE,
            // Without a word that it left the one before, that visit does not count.
            ARRIVED if self.begin.is_some() => self.arrived = Some(ms),
            LEFT | HOME => {
                if let Some(arrived) = self.arrived.take() {
                    self.longest = self.longest.max(since(arrived));
                    self.visits = self.visits.saturating_add(1);
                }
            }
            COMPLETED => {
                if let Some(begin) = self.begin.take() {
                    (self.whole, self.took, self.arrived) = (true, since(begin), None);
                }
            }
            _ => {}
        }
    }
    /// All in one word, so that who reads it never gets half of it.
    pub fn sample(&self, networks: u8) -> u64 {
        let [took, visits, longest] = [self.took, self.visits, self.longest].map(u64::from);
        self.whole as u64 | (networks as u64) << 8 | took << 16 | visits << 32 | longest << 48
    }
}
