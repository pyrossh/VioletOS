//! The keys of a network. Outside code (hostap's) agrees on them with the access point, in
//! packets that this passes to and fro, and Wi-Fi's program gets them. Then anything may go.
use super::super::machine::{frequency, ticks};
use super::super::outside::exchange::{self, Heard};
use super::super::report::{count, event, note, page, Event};
use super::frames::{self, Frames, Link};
use super::rings::{Rings, To};
use super::station::Station;
use super::{commands, Address};
use core::cell::RefCell;

/// Nobody finds this in the memory any more.
pub fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: it is a place of its own. The compiler must not leave this out.
        unsafe { (byte as *mut u8).write_volatile(0) }
    }
}

/// A key: which of the four, whether for frames to all, and with which frame it begins.
struct Key {
    number: u8,
    to_all: bool,
    from: [u8; 8],
    key: [u8; 16],
}
/// What the exchange gives while it runs: a packet for the access point, and keys. It calls back
/// for that, in the middle of what Wi-Fi does with it, so it is apart from the rest.
pub struct Mail {
    packet: [u8; 768],
    bytes: usize,
    keys: [Key; 4],
    /// How many of the keys wait. The first is the next.
    waiting: usize,
}
impl Mail {
    pub const EMPTY: Self = Mail {
        packet: [0; 768],
        bytes: 0,
        keys: [const { Key { number: 0, to_all: false, from: [0; 8], key: [0; 16] } }; 4],
        waiting: 0,
    };
    /// False if there is one already.
    pub fn send(&mut self, packet: &[u8]) -> bool {
        let good = self.bytes == 0 && (4..=self.packet.len()).contains(&packet.len());
        if good {
            self.packet[..packet.len()].copy_from_slice(packet);
            self.bytes = packet.len();
        }
        good
    }
    pub fn key(&mut self, number: u8, to_all: bool, from: &[u8], key: &[u8; 16]) -> bool {
        if number > 3 || from.len() > 8 || self.waiting == self.keys.len() {
            return false;
        }
        let place = &mut self.keys[self.waiting];
        (place.number, place.to_all, place.from, place.key) = (number, to_all, [0; 8], *key);
        place.from[..from.len()].copy_from_slice(from);
        self.waiting += 1;
        true
    }
    fn sent(&mut self) {
        wipe(&mut self.packet);
        self.bytes = 0;
    }
    fn taken(&mut self) {
        wipe(&mut self.keys[0].key);
        self.keys[..self.waiting].rotate_left(1);
        self.waiting -= 1;
    }
    pub fn clear(&mut self) {
        self.sent();
        self.keys.iter_mut().for_each(|key| wipe(&mut key.key));
        self.waiting = 0;
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Exchange {
    New,
    Runs,
    Done,
    Failed,
}
pub struct Keys {
    pub exchange: Exchange,
    /// What both sides know, until the exchange has it.
    secret: [u8; 32],
    ready: bool,
    due: u64,
    /// The access point refused what the phone knows, or began again and again, so it does not
    /// know the same.
    refused: bool,
    begun: u32,
    /// How many keys the program got, and has.
    given: u32,
    installed: u32,
    /// Anything may go.
    pub allowed: bool,
    group: Group,
}
impl Keys {
    pub const NEW: Self = Keys {
        exchange: Exchange::New,
        secret: [0; 32],
        ready: false,
        due: 0,
        refused: false,
        begun: 0,
        given: 0,
        installed: 0,
        allowed: false,
        group: Group::NEW,
    };
    pub fn begin(&mut self, secret: &[u8; 32]) {
        (self.secret, self.ready) = (*secret, true);
    }
    /// The access point does not know the phone's key.
    pub fn wrong(&self) -> bool {
        self.refused || self.begun >= 3
    }
    /// The link is gone.
    pub fn lost(&mut self, exchange: Exchange) {
        (self.allowed, self.exchange) = (false, exchange);
        self.group.waits = 0;
    }
    /// The phone leaves the network. Why the keys were not agreed on stays known until it did.
    pub fn stop(&mut self) {
        wipe(&mut self.secret);
        (self.ready, self.given, self.installed) = (false, 0, 0);
        self.lost(Exchange::Failed);
    }
    pub fn clear(&mut self) {
        wipe(&mut self.secret);
        *self = Keys { group: Group { waits: 0, ..self.group }, ..Self::NEW };
    }

    pub fn poll(&mut self, station: &Station, link: Link, rings: &mut Rings, frames: &mut Frames, mail: &RefCell<Mail>) {
        let Some(network) = station.network.as_ref().filter(|_| station.joined() && self.ready) else { return };
        let ap = &network.ap;
        if self.exchange == Exchange::Failed {
            return;
        }
        if ap.open {
            self.exchange = Exchange::Done;
        }
        if self.exchange == Exchange::New {
            if ap.rsne_len == 0 || station.wish.get().is_empty() {
                self.exchange = Exchange::Failed;
                return;
            }
            let runs = exchange::open(&exchange::Begin {
                own: &link.own,
                access_point: &link.access_point,
                name: &ap.ssid[..ap.ssid_len],
                theirs: &ap.rsne[..ap.rsne_len],
                ours: station.wish.get(),
                secret: &self.secret,
                more: &ap.rsnxe[..ap.rsnxe_len],
            });
            wipe(&mut self.secret);
            self.exchange = if runs { Exchange::Runs } else { Exchange::Failed };
            self.due = ticks() + 8 * frequency();
            note("wlan WPA2: supplicant initialized ", runs as u64);
        }
        if self.exchange == Exchange::Runs && ticks() >= self.due {
            self.exchange = Exchange::Failed;
            if !self.refused {
                count(|wifi| &wifi.eapol_fail);
            }
            note("wlan WPA2: key exchange timed out ", 1);
            return;
        }
        if !ap.open {
            exchange::poll();
        }
        self.pass(link, rings, frames, &mut mail.borrow_mut());
        let has_keys = self.given >= 2 && mail.borrow().waiting == 0 && self.installed == self.given;
        let ready = self.exchange == Exchange::Done && mail.borrow().bytes == 0 && (has_keys || ap.open);
        if ready && !self.allowed && rings.send(To::Commands, commands::allow(link.access_point).get()) {
            self.allowed = true;
            if !ap.open {
                count(|wifi| &wifi.eapol_ok);
            }
            note("wlan WPA2: key exchange complete and peer authorized ", 1);
        }
    }
    /// What the exchange gave goes to the access point and to the program.
    fn pass(&mut self, link: Link, rings: &mut Rings, frames: &mut Frames, mail: &mut Mail) {
        let packet = &mail.packet[..mail.bytes];
        if !packet.is_empty() && frames.send(rings, link, &link.access_point, frames::KEYS.to_be_bytes(), packet, !self.allowed) {
            // It is about a new key for the group.
            if self.allowed && packet.len() >= 7 && packet[1] == 3 && packet[6] & 8 == 0 {
                event(Event::GroupAnswered, 0);
            }
            mail.sent();
        }
        if mail.waiting == 0 {
            return;
        }
        let Key { number, to_all, from, key } = &mail.keys[0];
        let command = commands::key(link.access_point, *number as u32, *to_all, *from, key);
        if rings.send(To::Commands, command.get()) {
            self.group.given(*number as u32, *to_all, self.allowed);
            mail.taken();
            self.given += 1;
        }
    }
    /// A packet of the exchange from the access point.
    pub fn hear(&mut self, packet: &[u8]) {
        let heard = exchange::hear(packet);
        if self.exchange == Exchange::Runs {
            if heard == Heard::GaveUp && !core::mem::replace(&mut self.refused, true) {
                count(|wifi| &wifi.eapol_fail);
            }
            // The first of the four packets, again if it did not like the second.
            let first = packet.len() >= 99 && packet[1] == 3 && u16::from_be_bytes([packet[5], packet[6]]) & 0x3c8 == 0x88;
            if heard == Heard::Nothing && first {
                self.begun += 1;
                count(|wifi| &wifi.eapol_m1);
            }
        }
        match heard {
            Heard::Done => self.exchange = Exchange::Done,
            Heard::GaveUp => self.exchange = Exchange::Failed,
            _ => {}
        }
    }
    /// The program has a key, or it could not take it.
    pub fn installed(&mut self, at: Address, from: Address, part: [u32; 6], joined: bool) {
        let [device, _, _, number, flags, result] = part;
        if self.group.installed(number, flags, device, at == from) {
            let good = self.allowed && joined && self.exchange == Exchange::Done && result == 0;
            if good {
                page().wifi.gtk_install_seen.set(1);
            }
        }
        if self.installed < self.given {
            if result == 0 {
                self.installed += 1;
            } else {
                count(|wifi| &wifi.key_install_fail);
                self.exchange = Exchange::Failed;
            }
        }
    }
}

/// Whether the program ever took a new key for the group: USB shows that. It says which of the
/// four it took, but not when it was sent. So only the first key ever with a number counts, and
/// not one that came with the network itself.
pub struct Group {
    used: u32,
    waits: u32,
}
impl Group {
    pub const NEW: Self = Group { used: 0, waits: 0 };
    pub fn given(&mut self, number: u32, to_all: bool, allowed: bool) {
        if to_all {
            let bit = 1 << number;
            let new = allowed && self.used & bit == 0;
            self.waits = self.waits & !bit | if new { bit } else { 0 };
            self.used |= bit;
        }
    }
    /// The program says that it has the key with this number. True if that is a new one's first use.
    pub fn installed(&mut self, number: u32, flags: u32, device: u32, same: bool) -> bool {
        let known = number < 4 && flags == 1 && device == 0 && same && self.waits >> number & 1 != 0;
        if known {
            self.waits &= !(1 << number);
        }
        known
    }
}
