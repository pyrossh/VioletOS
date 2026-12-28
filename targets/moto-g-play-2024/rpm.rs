//! The power processor (RPM): it turns supplies and clocks on and off for all of the phone's
//! processors, each of which votes for what it needs. Radio has this side's one channel to it, in
//! queues in that processor's own memory.
use super::gpu_votes::Floors;
use super::queues::*;
use super::report::{note, page};
use super::{handoff, machine, machine::get, smem::Item};

const MEMORY: usize = 0x045f_0000;
/// Where in it the list of the queues is, with everybody's.
const LIST: usize = 0x6f00;
const BELL: u32 = 0;
const NAME: &str = "rpm_requests";
/// Its number on this side.
const OURS: u32 = 1;

const fn word(letters: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*letters)
}

/// A supply or a clock: its kind, and its number among those.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Resource(pub &'static [u8; 4], pub u32);
impl Resource {
    /// What a vote for it is in: µV, kHz, or bytes in a second.
    fn unit(&self) -> &'static [u8; 4] {
        match self.0 {
            b"clk1" | b"clk2" | b"ipa\0" => b"KHz\0",
            b"rwmx" | b"rwcx" => b"vfl\0",
            b"ldoa" => b"uv\0\0",
            _ => b"bw\0\0",
        }
    }
}
#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(u32)]
pub enum Answer {
    Taken = 1,
    Refused = 2,
    /// None in time, or none that makes sense.
    Missing = 3,
}
use Answer::*;

/// What a vote is about: the time that this side is awake, or asleep.
const AWAKE: u32 = 0;
const ASLEEP: u32 = 1;

/// The clock of the mobile data path, and the ways between it, the processors and the memory.
const DATA_PATH: Resource = Resource(b"ipa\0", 0);
const WAYS: [(Resource, u64); 13] = [
    (Resource(b"clk1", 0), 75_000),
    (Resource(b"clk1", 1), 75_000),
    (Resource(b"clk1", 2), 100_000),
    (Resource(b"clk2", 0), 200_000),
    (Resource(b"bmas", 59), 100_000_000),
    (Resource(b"bmas", 0), 80_000_000),
    (Resource(b"bslv", 24), 100_000_000),
    (Resource(b"bslv", 0), 100_000_000),
    (Resource(b"bslv", 26), 80_000_000),
    (Resource(b"bmas", 3), 100_000_000),
    (Resource(b"bslv", 25), 80_000_000),
    (Resource(b"bmas", 21), 80_000_000),
    (Resource(b"bslv", 2), 80_000_000),
];
/// The clocks among them stay as they are when the data path goes off.
const CLOCKS: usize = 4;
/// Those that have their own bits in what USB shows. The others have one for all.
const SHOWN: usize = 9;

/// What Wi-Fi's radio needs, in µV, and the headphones' amplifier.
const WIFI: [(u32, u32); 6] = [(8, 704_000), (16, 1_800_000), (17, 1_304_000), (23, 3_200_000), (4, 880_000), (18, 1_232_000)];
const HEADPHONES: (u32, u32) = (14, 1_800_000);

pub struct Rpm {
    link: Queues,
    /// Its number for the channel. 0: not open.
    theirs: u32,
    /// How opening it went: 1 good, 2 there is nothing to open, 3 it did not answer.
    opening: u32,
    /// The last message that means nothing here.
    unknown: u32,
    /// Of the last request.
    number: u32,
    /// How the data path's votes went, two bits for each.
    data_path: u32,
    floors: Floors,
}
impl Rpm {
    pub const fn new() -> Self {
        let none = Item { at: 0, bytes: 0 };
        let link = Queues { places: [0; 2], send: none, receive: none, bell: Some(BELL) };
        Rpm { link, theirs: 0, opening: 0, unknown: 0, number: 0, data_path: 0, floors: Floors::NONE }
    }
    /// Its two queues. Each has its two places right before it.
    fn find(&mut self) -> bool {
        let list = MEMORY + LIST;
        if get(list) != word(b"0trg") || get(list + 4) > 20 {
            return false;
        }
        for entry in (0..get(list + 4) as usize).map(|i| list + 8 + 12 * i) {
            let [name, at, bytes] = [0, 4, 8].map(|i| get(entry + i));
            let end = LIST as u32 - 8;
            if bytes < 32 || (at | bytes) % 8 != 0 || at > end || bytes > end - at {
                continue;
            }
            let at = MEMORY + at as usize;
            let queue = Item { at: at + 8, bytes };
            match &name.to_le_bytes() {
                b"r2pa" => (self.link.places[0], self.link.send) = (at, queue),
                b"pa2r" => (self.link.places[1], self.link.receive) = (at, queue),
                _ => {}
            }
        }
        self.link.send.bytes != 0 && self.link.receive.bytes != 0
    }
    /// Read what comes for so long, until `see` has what it is about.
    fn hear<T>(&mut self, ms: u64, mut see: impl FnMut(&Queues, &Message) -> Option<T>) -> Option<T> {
        let end = machine::ticks() + machine::frequency() * ms / 1000;
        while machine::ticks() < end {
            machine::nap();
            let Ok(Some(m)) = self.link.next() else { continue };
            if !matches!(m.what, VERSION..=OPENED | DONE | DATA | CLOSED..=RING_WHEN_READ | SIGNALS) {
                self.unknown = m.what;
                note("RPM GLINK unhandled command ", m.what as u64);
            }
            let seen = see(&self.link, &m);
            self.link.taken(&m);
            if seen.is_some() {
                return seen;
            }
        }
        None
    }
    /// Open the channel, if it is not open yet.
    fn open(&mut self, ms: u64) -> bool {
        if self.theirs != 0 {
            self.opening = 1;
            return true;
        }
        // It has this channel open from the Radio before this one, and a second time stops it.
        if page().ready.get() == handoff::LEFT || !self.find() {
            self.opening = 2;
            return false;
        }
        self.opening = 3;
        if !self.link.send(VERSION, 1, 0, &[]) {
            return false;
        }
        let (mut asked, mut opened, mut theirs) = (false, false, 0);
        let good = self.hear(ms, |link, m| {
            let sent = match m.what {
                VERSION if m.channel == 1 => link.send(VERSION_TAKEN, 1, 0, &[]),
                VERSION_TAKEN if m.channel == 1 && !asked => {
                    asked = link.open(OURS, NAME);
                    true
                }
                OPEN if m.names(NAME) => {
                    theirs = m.channel;
                    link.send(OPENED, theirs, 0, &[])
                }
                OPENED if m.channel == OURS => {
                    opened = true;
                    true
                }
                _ => true,
            };
            if sent { (asked && opened && theirs != 0).then_some(true) } else { Some(false) }
        });
        if good != Some(true) {
            return false;
        }
        (self.theirs, self.opening) = (theirs, 1);
        true
    }
    /// One request, and what it says to it.
    fn ask(&mut self, when: u32, what: Resource, settings: &[(&[u8; 4], u64)], ms: u64) -> Answer {
        self.number += 1;
        let (theirs, number) = (self.theirs, self.number);
        let long = |name: &[u8; 4]| if name == b"bw\0\0" { 2 } else { 1 };
        let count: usize = settings.iter().map(|(name, _)| 2 + long(name)).sum();
        let bytes = 4 * count as u32;
        let head = [bytes + 28, 0, word(b"req\0"), bytes + 20, number, when, word(what.0), what.1, bytes];
        let words = settings.iter().flat_map(|(name, value)| {
            let all = [word(name), 4 * long(name) as u32, *value as u32, (*value >> 32) as u32];
            all.into_iter().take(2 + long(name))
        });
        if !self.link.send_words(DATA, OURS, 0, head.len() + count, head.into_iter().chain(words)) {
            return Missing;
        }
        self.hear(ms, |_, m| (m.what == DATA && m.channel == theirs).then(|| read(m, number)).flatten()).unwrap_or(Missing)
    }
    fn vote(&mut self, when: u32, what: Resource, value: u64, ms: u64) -> Answer {
        if when == ASLEEP {
            return self.ask(when, what, &[(what.unit(), value)], ms);
        }
        let value = self.floors.above(what, value);
        let answer = self.ask(when, what, &[(what.unit(), value)], ms);
        self.floors.voted(what, answer);
        answer
    }
    fn supply(&mut self, (number, volts): (u32, u32), on: bool) -> bool {
        let volts = if on { volts as u64 } else { 0 };
        self.ask(AWAKE, Resource(b"ldoa", number), &[(b"uv\0\0", volts), (b"swen", on as u64)], 3000) == Taken
    }

    /// Wi-Fi's radio gets its supplies.
    pub fn wifi(&mut self) -> bool {
        if !self.open(5000) {
            note("RPM GLINK open failed ", 0);
            return false;
        }
        for rail in WIFI {
            note("RPM WLAN rail vote ", (rail.0 as u64) << 32 | rail.1 as u64);
            if !self.supply(rail, true) {
                note("RPM WLAN rail acknowledged ", 0);
                return false;
            }
        }
        note("RPM WLAN rail votes completed ", 1);
        true
    }
    /// The headphones' amplifier gets its supply. Not before Wi-Fi has its own.
    pub fn headphones(&mut self, on: bool) -> bool {
        self.theirs != 0 && self.supply(HEADPHONES, on)
    }
    /// The mobile data path gets its clock, and may read and write the memory as fast as it needs.
    pub fn data_path(&mut self, on: bool) -> bool {
        if !self.open(500) {
            self.data_path = 0;
            return false;
        }
        if !on {
            let off = self.vote(AWAKE, DATA_PATH, 0, 150) == Taken;
            self.vote(ASLEEP, DATA_PATH, 0, 150);
            for (way, _) in &WAYS[CLOCKS..] {
                self.vote(AWAKE, *way, 0, 150);
            }
            return off;
        }
        let (mut shown, mut others) = (0, 0);
        let mut fast = |i: u32, khz| {
            let answer = self.vote(AWAKE, DATA_PATH, khz, 500);
            shown |= (answer as u32) << (2 * i);
            (answer == Taken).then_some(khz)
        };
        let khz = fast(0, 100_000).or_else(|| fast(1, 80_000));
        if let Some(khz) = khz {
            shown |= (self.vote(ASLEEP, DATA_PATH, khz, 150) as u32) << 4;
            for (i, (way, value)) in WAYS.iter().enumerate() {
                let answer = self.vote(AWAKE, *way, *value, 150);
                match i.checked_sub(SHOWN) {
                    None => shown |= (answer as u32) << (6 + 2 * i),
                    Some(i) => {
                        others |= (answer as u32) << (2 * i);
                        shown |= ((answer != Taken) as u32) << 30;
                    }
                }
            }
        }
        self.data_path = shown;
        note("RPM IPA bridge diag  ", others as u64);
        note("RPM IPA clk+bus diag ", self.shown() as u64);
        khz.is_some()
    }
    /// How all this went, for USB: bits 24 and up are about the channel.
    pub fn shown(&self) -> u32 {
        self.data_path | ((self.theirs != 0) as u32) << 31 | self.opening << 28 | (self.unknown & 15) << 24
    }
    /// The supervisor may want the GPU's supplies up, or no longer. This waits for the answers.
    pub fn gpu(&mut self, now_ms: u64) {
        let Some(votes) = self.floors.wanted(now_ms) else { return };
        if !self.open(500) {
            return;
        }
        self.floors.begin(&votes);
        let good = votes.each().all(|(i, what, value)| {
            let begin = machine::ticks();
            let answer = self.ask(AWAKE, what, &[(what.unit(), value)], 500);
            self.floors.sent(i, self.number, answer, begin)
        });
        self.floors.end(&votes, good);
    }
}

/// What it says to the request with this number. None: this is about something else.
fn read(m: &Message, number: u32) -> Option<Answer> {
    let (bytes, list) = (m.word(0), m.word(3));
    if bytes < 20 || m.word(1) != 0 || m.word(2) != word(b"req\0") || list % 4 != 0 || list > bytes - 8 {
        return None;
    }
    let (mut at, end) = (4, 4 + list / 4);
    let (mut ours, mut refused) = (false, false);
    while at + 2 <= end {
        let (name, bytes) = (m.word(at), m.word(at + 1));
        at += 2;
        if bytes > 4 * (end - at) {
            return Some(Missing);
        }
        ours |= name == word(b"msg#") && bytes == 4 && m.word(at) == number;
        refused |= name == word(b"err\0");
        at += bytes.div_ceil(4);
    }
    ours.then_some(if refused { Refused } else { Taken })
}
