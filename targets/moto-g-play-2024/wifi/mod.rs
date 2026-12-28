//! Wi-Fi. A program on one of the modem's processors has the radio and speaks to it. This side
//! starts it (firmware.rs, start.rs), talks to it over pipes in memory (rings.rs) with commands
//! (commands.rs) and packets (frames.rs), looks for networks (scan.rs) and joins them (station.rs,
//! keys.rs).
use super::outside::networks;
use super::report::{count, event, note, page, Event};
use super::scan::passive_scan::AccessPoint;
use core::cell::RefCell;

mod commands;
pub mod firmware;
pub mod frames;
pub mod keys;
mod rings;
pub mod scan;
mod start;
mod station;

use commands::{word, Parts};
use frames::{Frame, Frames, Link};
use keys::{Exchange, Keys, Mail};
use rings::{Rings, To};
use scan::Scan;
use start::Start;
use station::{Network, Stage, Station};
pub use rings::LONGEST;

/// A device's address.
pub type Address = [u8; 6];

/// How a link is.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Joins,
    Up,
    Lost,
    /// The keys were not agreed on, in time or at all.
    NoKeys,
    WrongKey,
}
/// Frames in a row without an answer that end a link.
const UNANSWERED: u32 = 16;
/// Every so many seconds the access point hears that the phone is there.
const STAY: u32 = 30;

pub struct Wifi {
    rings: Rings,
    start: Start,
    scan: Scan,
    station: Station,
    frames: Frames,
    keys: Keys,
    unanswered: u32,
    stays: bool,
}
impl Wifi {
    pub const fn new(queue: &'static mut frames::Queue) -> Self {
        Wifi {
            rings: Rings::NEW,
            start: Start::NEW,
            scan: Scan::NEW,
            station: Station::NEW,
            frames: Frames::new(queue),
            keys: Keys::NEW,
            unanswered: 0,
            stays: false,
        }
    }
    /// The program runs.
    pub fn open(&mut self) {
        self.rings.open();
    }
    /// Something came from it.
    pub fn ready(&self) -> bool {
        self.rings.ready()
    }
    pub fn own(&self) -> Address {
        self.start.own.unwrap_or([0; 6])
    }
    fn link(&self) -> Link {
        Link { own: self.own(), access_point: self.station.at() }
    }
    /// Packets can come and go.
    pub fn online(&self) -> bool {
        self.station.joined() && self.keys.allowed
    }

    /// `room` is for one message.
    pub fn poll(&mut self, mail: &RefCell<Mail>, room: &mut [u8; LONGEST]) {
        if !self.rings.is_open() {
            return;
        }
        let link = self.link();
        self.start.poll(&mut self.rings);
        if self.start.ready() {
            let joined = self.online();
            self.scan.poll(link.own, joined, &mut self.rings);
        }
        self.station.poll(link.own, &mut self.rings);
        self.keys.poll(&self.station, link, &mut self.rings, &mut self.frames, mail);
        for pipe in 0..rings::PIPES {
            if let Some(bytes) = self.rings.next(pipe, room) {
                self.hear(&room[..bytes]);
            }
        }
    }
    /// Once it is joined, the access point hears of the phone now and then.
    pub fn stay(&mut self) {
        if self.start.stays && self.online() && !self.stays {
            self.stays = self.rings.send(To::Commands, commands::stay(STAY).get());
            if self.stays {
                count(|wifi| &wifi.keepalive_submissions);
                page().wifi.keepalive_interval.set(STAY);
            }
        }
    }

    /// A message: the part of the program that it is from, how long it is, and what is in it.
    fn hear(&mut self, all: &[u8]) {
        let Some((&[part, flags, low, high, trailer, ..], message)) = all.split_first_chunk::<8>() else { return };
        let bytes = u16::from_le_bytes([low, high]) as usize;
        // Behind it may be something about how many more may go.
        let less = if flags & 2 != 0 { trailer as usize } else { 0 };
        let Some(message) = message.get(..bytes).filter(|message| message.len() >= 2 + less).map(|m| &m[..m.len() - less]) else {
            return;
        };
        if part == 0 {
            self.start.hear(message, &mut self.rings);
        } else if self.start.talks() && Some(part) == self.rings.packets {
            self.packets(message);
        } else if self.start.talks() && Some(part) == self.rings.commands {
            self.happened(message);
        }
    }
    fn packets(&mut self, message: &[u8]) {
        let joined = self.station.joined();
        match message {
            [0, _, _, _, ..] => self.start.version(),
            [7, _, _, _, ..] => {
                let (online, mut streak) = (self.online(), self.unanswered);
                self.frames.went(message, |how| {
                    if how == frames::NO_ANSWER {
                        count(|wifi| &wifi.tx_no_ack);
                    }
                    if online && streak < UNANSWERED {
                        match how {
                            frames::TAKEN => streak = 0,
                            frames::NO_ANSWER => streak += 1,
                            _ => {}
                        }
                    }
                });
                self.unanswered = streak;
                if online && streak == UNANSWERED {
                    event(Event::LinkLost, 0);
                    self.station.stage = Stage::Lost;
                }
            }
            [0x12, _, _, _, _, _, _, _, ..] if self.start.has_buffers() => {
                let (link, open) = (self.link(), self.station.open());
                let keys = &mut self.keys;
                self.frames.came(message, |frames, frame| {
                    if joined {
                        came(frames, keys, &frame, link, open);
                    }
                });
            }
            _ => {}
        }
    }

    /// Something happened. The number says what, and the parts what about it.
    fn happened(&mut self, message: &[u8]) {
        let Some((&[a, b, c, _], parts)) = message.split_first_chunk::<4>() else { return };
        let parts = Parts(parts);
        // The first part of this kind with at least so many bytes.
        let part = |kind: u32, least: usize| { parts }.find(|(is, part)| *is == kind && part.len() >= least).map(|(_, part)| part);
        let address = |part: &[u8]| -> Address { core::array::from_fn(|i| part[4 + i]) };
        match u32::from_le_bytes([a, b, c, 0]) {
            0x1 => self.start.describe(parts),
            0x4009 => self.start.begin(&mut self.rings),
            0x2 if self.start.runs(parts) => self.scan.runs(),
            0x3001 => self.scan.hear(parts),
            0x5001 => part(40, 16).into_iter().for_each(|part| self.station.tuned(word(part, 3))),
            0x5002 if { parts }.any(|(is, part)| is == 41 && part.len() >= 4 && word(part, 0) == 0) => self.station.stopped(),
            0x5003 => {
                if let Some(part) = part(42, 24) {
                    let (at, joined) = (self.station.at(), self.station.joined());
                    self.keys.installed(at, address(part), core::array::from_fn(|i| word(part, i)), joined);
                }
            }
            // The access point does not answer the program any more.
            0x6001 => {
                if part(43, 12).is_some_and(|part| address(part) == self.station.at()) && self.keys.allowed {
                    count(|wifi| &wifi.kickout);
                    event(Event::LinkLost, 0);
                    self.keys.allowed = false;
                    self.station.stage = Stage::Lost;
                }
            }
            0x7001 => {
                let Some((bytes, dbm)) = part(44, 24).map(|part| (word(part, 4) as usize, word(part, 1))) else { return };
                // How much it is above the noise, which is at -95 dBm.
                let dbm = if (1..95).contains(&dbm) { dbm as i32 - 95 } else { 0 };
                let frame = part(17, 24).and_then(|part| part.get(..bytes)).filter(|_| (24..=768).contains(&bytes));
                frame.into_iter().for_each(|frame| self.heard(frame, dbm));
            }
            _ => {}
        }
    }
    /// A frame from an access point that is no packet.
    fn heard(&mut self, frame: &[u8], dbm: i32) {
        // One tells of itself, or answers who asks.
        if matches!(frame[0], 0x80 | 0x50) {
            if frame[0] == 0x80 {
                count(|wifi| &wifi.beacons);
            }
            let looks = matches!(self.station.stage, Stage::Free | Stage::Joined) && self.scan.listens() && !self.scan.done;
            if looks {
                networks::heard(frame, dbm, self.online().then(|| self.station.at()));
            }
            return;
        }
        if self.station.joined() && frame.len() >= 26 && matches!(frame[0], 0xc0 | 0xa0) {
            let (at, own) = (self.station.at(), self.own());
            let ours = frame[4..10] == own || frame[4..10] == [255; 6];
            if frame[10..16] == at && frame[16..22] == at && ours {
                let why = u16::from_le_bytes([frame[24], frame[25]]) as u32;
                count(|wifi| &wifi.peer_disconnect);
                event(Event::LinkLost, why);
                note("wlan: AP disconnected station, reason ", why as u64);
                self.station.stage = Stage::Lost;
            }
            return;
        }
        if !self.station.answered(frame, self.own()) {
            count(|wifi| &wifi.assoc_fail);
        }
    }

    /// Look for networks: again, if `begin` and the last time is over. Whether it is done, or None
    /// if it went wrong.
    pub fn look(&mut self, begin: bool) -> Option<bool> {
        if begin {
            self.scan.want();
            if (self.scan.done || self.scan.failed) && matches!(self.station.stage, Stage::Free | Stage::Joined) {
                self.scan.again();
            }
        }
        (!self.scan.failed).then_some(self.scan.done)
    }
    pub fn looks(&self) -> bool {
        self.scan.listens()
    }

    /// Join this network with the key that both know.
    pub fn join(&mut self, ap: &AccessPoint, secret: &[u8; 32]) -> bool {
        let Some(mhz) = super::scan::frequency(ap).filter(|_| self.station.stage == Stage::Free && ap.ssid_len != 0) else {
            return false;
        };
        self.station.network = Some(Network { ap: *ap, mhz });
        self.station.stage = Stage::Tune;
        self.keys.begin(secret);
        true
    }
    pub fn state(&self) -> State {
        match self.keys.exchange {
            Exchange::Failed if self.keys.wrong() => State::WrongKey,
            Exchange::Failed => State::NoKeys,
            _ if self.station.stage == Stage::Lost => State::Lost,
            _ if self.keys.allowed => State::Up,
            _ => State::Joins,
        }
    }
    fn stop_staying(&mut self) {
        (self.stays, self.unanswered) = (false, 0);
        page().wifi.keepalive_interval.set(0);
    }
    /// Leave the network, one step each time. True once nothing of it is left. `runs`: the program
    /// still does.
    pub fn leave(&mut self, runs: bool, mail: &RefCell<Mail>) -> bool {
        if self.station.network.is_none() {
            return true;
        }
        if self.station.leave() {
            self.stop_staying();
            super::outside::exchange::close();
            self.keys.stop();
            mail.borrow_mut().clear();
            self.frames.clear();
        }
        if !runs {
            self.frames.forget();
        } else if !self.station.give_back(&mut self.rings, || event(Event::StopTimeout, 0)) {
            return false;
        } else if self.station.was_tuned() {
            // Only now it is done with the frames.
            self.frames.stop();
        }
        self.keys.clear();
        self.station.free();
        true
    }
    /// The modem is gone, and the program with it.
    pub fn lost(&mut self) {
        self.stop_staying();
        self.keys.lost(Exchange::New);
        self.station.stage = Stage::Lost;
    }

    /// One packet as Ethernet has it. False if it cannot go now.
    pub fn send(&mut self, packet: &[u8]) -> bool {
        if !self.online() || !(14..=frames::LONGEST).contains(&packet.len()) {
            return false;
        }
        let (link, clear) = (self.link(), self.station.open());
        self.frames.send(&mut self.rings, link, &packet[..6], [packet[12], packet[13]], &packet[14..], clear)
    }
    pub fn take(&mut self) -> Option<&[u8]> {
        self.frames.take()
    }
    pub fn has_packets(&self) -> bool {
        !self.frames.is_empty()
    }
}

/// A frame from the network.
fn came(frames: &mut Frames, keys: &mut Keys, frame: &Frame, link: Link, open: bool) {
    let begin = frame.begin();
    let address = |at: usize| -> Address { core::array::from_fn(|i| begin[at + i]) };
    let (to, by, from) = (address(4), address(10), address(16));
    // A packet, from the access point.
    if begin[0] & 0xc != 8 || begin[1] & 3 != 2 || by != link.access_point || keys.exchange == Exchange::New {
        return;
    }
    let head = if begin[0] & 0x80 != 0 { 26 } else { 24 };
    if frame.bytes < head + 8 || begin[head..head + 6] != [0xaa, 0xaa, 3, 0, 0, 0] {
        return;
    }
    if u16::from_be_bytes([begin[head + 6], begin[head + 7]]) != frames::KEYS {
        if keys.allowed {
            frames.queue(frame, link.own, &to, head, open);
        }
        return;
    }
    let mut packet = [0; 768];
    let bytes = frame.bytes - head - 8;
    if !open && to == link.own && from == link.access_point && (4..=packet.len()).contains(&bytes) {
        frame.load(head + 8, &mut packet[..bytes]);
        keys.hear(&mut packet[..bytes]);
    }
}
