//! Where the phone is (QMI's location service): the modem looks for it as long as an app that
//! shows it asks, and what it found for one app never goes to another.
use super::qmi::{self, u32_at, u64_at, Message, Writer};
use super::{result, Address, Radio};

pub const SERVICE: u32 = 0x10;
pub const PORT: u32 = 0x7003;

const TELL: u16 = 0x21;
const START: u16 = 0x22;
const STOP: u16 = 0x23;
const POSITION: u16 = 0x24;
/// An app that did not ask for so long, or a place as old as that, counts no more. In seconds.
const LEASE: u64 = 5;

pub struct Location {
    at: Option<Address>,
    /// The app that asks, 0 if none, and until when.
    owner: u32,
    until: u64,
    /// The modem looks for this one.
    active: Option<u32>,
    session: u8,
    /// The modem tells what it finds.
    tells: bool,
    /// The question it did not answer yet, and its number.
    waiting: Option<u16>,
    transaction: u16,
    retry: u64,
    /// Latitude and longitude in degrees, each eight bytes, and when they were found.
    place: Option<([u8; 16], u64)>,
}
impl Location {
    pub const NEW: Self = Location {
        at: None,
        owner: 0,
        until: 0,
        active: None,
        session: 0,
        tells: false,
        waiting: None,
        transaction: 0,
        retry: 0,
        place: None,
    };
    /// The modem's service is there, or gone.
    pub fn service(&mut self, at: Option<Address>) {
        if self.at != at {
            *self = Location { at, ..Self::NEW };
        }
    }

    pub fn is_at(&self, at: Address) -> bool {
        self.at == Some(at)
    }

    /// An app wants to know, or none does (0). None: the modem has no such service. Some(None):
    /// not found yet. `second`: how many ticks it has.
    pub fn query(&mut self, owner: u32, now: u64, second: u64) -> Option<Option<[u8; 16]>> {
        if owner != self.owner {
            self.place = None;
        }
        (self.owner, self.until) = (owner, now.wrapping_add(LEASE * second));
        if owner == 0 || self.at.is_none() {
            return None;
        }
        let fresh = |place: &([u8; 16], u64)| self.active == Some(owner) && now.wrapping_sub(place.1) <= LEASE * second;
        Some(self.place.filter(fresh).map(|place| place.0))
    }

    pub fn poll(&mut self, now: u64, second: u64, radio: &impl Radio) {
        if self.owner != 0 && now >= self.until {
            (self.owner, self.place) = (0, None);
        }
        let Some(to) = self.at.filter(|_| now >= self.retry) else { return };
        let wanted = self.owner != 0;
        let question = match self.active {
            Some(owner) if owner != self.owner => STOP,
            _ if wanted && !self.tells => TELL,
            None if wanted => START,
            // The same again until it answers.
            _ => match self.waiting {
                Some(question) => question,
                None => return,
            },
        };
        let transaction = if self.waiting == Some(question) { self.transaction } else { self.transaction.wrapping_add(1) };
        let begins = question == START && self.active.is_none();
        let session = if begins { self.session % 255 + 1 } else { self.session };
        let mut out = [0; 32];
        let m = Writer::new(&mut out, qmi::REQUEST, transaction, question);
        let m = match question {
            TELL => m.value(1, &1u64.to_le_bytes()),
            STOP => m.value(1, &[session]),
            // Again and again, once a second at the most.
            _ => m.value(1, &[session]).value(0x10, &1u32.to_le_bytes()).value(0x13, &1000u32.to_le_bytes()),
        };
        if !m.finish().is_some_and(|bytes| radio.send(PORT, to, &out[..bytes])) {
            return;
        }
        (self.waiting, self.transaction, self.retry) = (Some(question), transaction, now + second);
        if begins {
            (self.session, self.active, self.place) = (session, Some(self.owner), None);
        }
    }

    pub fn hear(&mut self, from: Address, message: &[u8], now: u64) {
        let Some(m) = Message::exactly(message).filter(|_| self.at == Some(from)) else { return };
        if m.kind == qmi::RESPONSE && Some(m.id) == self.waiting && m.transaction == self.transaction {
            let Some(result) = result(&m) else { return };
            self.waiting = None;
            match m.id {
                TELL => self.tells = result.is_ok(),
                STOP if result.is_ok() => (self.active, self.place) = (None, None),
                START if result.is_err() => (self.active, self.place) = (None, None),
                _ => {}
            }
            if result.is_ok() {
                self.retry = now;
            }
        } else if m.kind == qmi::INDICATION && m.id == POSITION && now < self.until {
            let wanted = self.owner != 0 && self.active == Some(self.owner);
            if let Some(place) = self.read(&m).filter(|_| wanted) {
                self.place = Some((place, now));
            }
        }
    }
    fn read(&self, m: &Message) -> Option<[u8; 16]> {
        let values = m.values.numbered::<0x24>()?;
        let value = |number: usize, bytes: usize| values[number].filter(|value| value.len() == bytes);
        let found = u32_at(value(1, 4)?, 0) == Some(0) && value(2, 1)? == [self.session];
        // Not from where the network's towers are.
        let satellites = value(0x23, 4).is_none_or(|by| by[0] & 1 != 0);
        let (latitude, longitude) = (value(0x10, 8)?, value(0x11, 8)?);
        // Within 90 and 180 degrees, and numbers: compared as they are written, without the
        // processor's registers for such numbers.
        let within = |value: &[u8], most: f64| u64_at(value, 0).is_some_and(|bits| bits & (u64::MAX >> 1) <= most.to_bits());
        (found && satellites && within(latitude, 90.0) && within(longitude, 180.0)).then(|| {
            let mut place = [0; 16];
            place[..8].copy_from_slice(latitude);
            place[8..].copy_from_slice(longitude);
            place
        })
    }
}
