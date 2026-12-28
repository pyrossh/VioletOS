//! How Wi-Fi's program begins once its pipes are open: which parts of it take what, what it says
//! of itself, and where the buffers for packets are.
use super::super::machine::ticks;
use super::super::report::page;
use super::commands::{self, word, Parts};
use super::rings::{Rings, To};
use super::{frames, Address};

/// What the program and this side agreed about its parts.
#[derive(Clone, Copy, PartialEq)]
enum Parted {
    Not,
    /// The part for packets was asked for, then the one for commands.
    Packets { credit: u8 },
    Commands,
    Done,
}
/// How far the part for packets is.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Packets {
    New,
    VersionAsked,
    VersionKnown,
    HasPlaces,
    HasBuffers,
    Ready,
}
pub struct Start {
    parted: Parted,
    packets: Packets,
    /// What it said of its interface, and its antennas.
    interface: Option<([u32; 6], u32)>,
    begun: bool,
    /// The phone's own address, once it runs.
    pub own: Option<Address>,
    /// It can tell the access point now and then that the phone is there.
    pub stays: bool,
}
impl Start {
    pub const NEW: Self =
        Start { parted: Parted::Not, packets: Packets::New, interface: None, begun: false, own: None, stays: false };

    /// Its parts are known: it takes commands, and tells of what happens.
    pub fn talks(&self) -> bool {
        self.parted == Parted::Done
    }
    pub fn has_buffers(&self) -> bool {
        self.packets >= Packets::HasBuffers
    }
    /// Packets can come and go.
    pub fn ready(&self) -> bool {
        self.packets == Packets::Ready
    }

    /// What it says of its parts.
    pub fn hear(&mut self, message: &[u8], rings: &mut Rings) {
        let Some([a, b, c, d, e, f, g, _]) = message.first_chunk::<8>().copied() else { return };
        let half = |a, b| u16::from_le_bytes([a, b]);
        let (what, second, part) = (half(a, b), half(c, d), (1..16).contains(&f).then_some(f));
        match (self.parted, what) {
            // How many messages may be on their way, and how long they are.
            (Parted::Not, 1) if second != 0 && half(e, f) != 0 && g != 0 => {
                if rings.send(To::Program, &[0x0300_0002, 8]) {
                    self.parted = Parted::Packets { credit: second.min(0xff) as u8 };
                }
            }
            (Parted::Packets { credit }, 3) if second == 0x300 => {
                rings.packets = part.filter(|_| e == 0).or(rings.packets);
                if rings.send(To::Program, &[0x0100_0002, 8 | (credit as u32) << 8]) {
                    self.parted = Parted::Commands;
                }
            }
            (Parted::Commands, 3) if second == 0x100 && e == 0 && part.is_some() => {
                rings.commands = part;
                if rings.send(To::Program, &[5, 0, 0]) {
                    self.parted = Parted::Done;
                }
            }
            _ => {}
        }
    }

    /// The next step of the part for packets.
    pub fn poll(&mut self, rings: &mut Rings) {
        let (done, next) = match self.packets {
            Packets::New if self.own.is_some() => (rings.send(To::Packets, &[0]), Packets::VersionAsked),
            Packets::VersionKnown => (frames::give_places(rings), Packets::HasPlaces),
            Packets::HasPlaces => (frames::give_buffers(rings), Packets::HasBuffers),
            // So many packets may come in one message.
            Packets::HasBuffers => (rings.send(To::Packets, &[5 | 64 << 8 | 3 << 16]), Packets::Ready),
            _ => return,
        };
        if done {
            self.packets = next;
        }
    }
    pub fn version(&mut self) {
        if self.packets == Packets::VersionAsked {
            self.packets = Packets::VersionKnown;
        }
    }

    /// What it says of itself.
    pub fn describe(&mut self, parts: Parts) {
        let mut abilities = false;
        for (kind, part) in parts {
            // The first list of words has a bit for each thing it can do, four to a word.
            if kind == 0x10 && !core::mem::replace(&mut abilities, true) {
                self.stays = word(part, 29 / 4) >> (29 % 4) & 1 != 0;
                page().wifi.keepalive_capability.set(if self.stays { 2 } else { 1 });
            }
            let known = part.len() >= 80 && word(part, 1) == 0x0100_0000 && word(part, 3) == 0x5f41_4351 && word(part, 4) == 0x4c4d;
            let antennas = word(part, 9);
            if kind == 0x20 && known && word(part, 18) == 0 && (1..=3).contains(&antennas) {
                self.interface = Some((core::array::from_fn(|i| word(part, i + 1)), antennas));
            }
        }
    }
    /// It said all of itself: now it may begin.
    pub fn begin(&mut self, rings: &mut Rings) {
        if let Some((interface, antennas)) = self.interface.filter(|_| !self.begun) {
            self.begun = rings.send(To::Commands, commands::begin(interface, antennas).get());
        }
    }
    /// It runs. True if that is new.
    pub fn runs(&mut self, parts: Parts) -> bool {
        for (_, part) in parts.filter(|(kind, part)| *kind == 0x23 && part.len() >= 36 && word(part, 8) == 0) {
            if !self.begun || self.own.is_some() {
                continue;
            }
            let mut own: Address = core::array::from_fn(|i| part[24 + i]);
            // One of its own if the chip has none.
            if own == [0; 6] || own[0] & 1 != 0 {
                let time = ticks().to_le_bytes();
                own = [2, time[0], time[1], time[2], time[3], time[4]];
            }
            self.own = Some(own);
            return true;
        }
        false
    }
}
