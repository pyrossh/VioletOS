//! The card (QMI's user identity service): whether there is one and it is open, and who it is.
use super::super::qmi::{u16_at, u32_at};
use super::{result, Address, Desk, Line, Message, Radio, Sim, Status, Text, BOTH};
use super::handoff::Cell;

pub const SERVICE: u32 = 0xb;
pub const PORT: u32 = 0x7005;

const READ: u16 = 0x20;
const PIN: u16 = 0x26;
const CARD: u16 = 0x2f;
const SLOTS: u16 = 0x47;

/// Which of the card's programs reads: the phone's own, or one by name.
const OWN: u8 = 0;
const NAMED: u8 = 4;

/// Files on the card: which, where, and as much of it as is wanted.
struct File {
    id: u16,
    path: &'static [u8],
    bytes: u16,
}
const NUMBER: File = File { id: 0x2fe2, path: &[0, 0x3f], bytes: 10 };
const SUBSCRIBER: File = File { id: 0x6f07, path: &[0, 0x3f, 0xff, 0x7f], bytes: 9 };
/// How many digits the operator's number has.
const OPERATOR: File = File { id: 0x6fad, path: &[0, 0x3f, 0xff, 0x7f], bytes: 4 };

/// What the card's program for phones says of itself.
struct Program {
    kind: u8,
    state: u8,
    lock: u8,
    error: u8,
    name: Text<32>,
}
pub struct Card {
    pub line: Line,
    /// Nothing is asked before then.
    retry: u64,
    look_again: u64,
    pin: Text<15>,
    pin_tried: bool,
    slots: bool,
    known: bool,
    /// The files that were read, or that it has not.
    number: bool,
    subscriber: bool,
    operator: bool,
    /// Which of them is asked for.
    file: u16,
    /// So often the subscriber was asked for while the card was not ready.
    early: u8,
    /// As its file says, if it does.
    operator_digits: Option<usize>,
    program: Program,
}

/// Digits two to a byte, the lower half first. 15 ends them.
fn digits<const N: usize>(halves: impl Iterator<Item = u8>) -> Option<Text<N>> {
    let mut text = Text::EMPTY;
    for half in halves.take_while(|half| *half != 15) {
        if half > 9 {
            return None;
        }
        if text.push(b'0' + half).is_none() {
            break;
        }
    }
    Some(text)
}
fn halves(bytes: &[u8]) -> impl Iterator<Item = u8> + '_ {
    bytes.iter().flat_map(|byte| [byte & 15, byte >> 4])
}
fn number(bytes: &[u8]) -> Option<Text<23>> {
    digits(halves(bytes)).filter(|number| number.get().len() >= 10)
}
/// A count of bytes, then the digits. The first half byte says how many there are.
fn subscriber(bytes: &[u8]) -> Option<Text<15>> {
    let (count, rest) = bytes.split_first()?;
    let bytes = rest.get(..*count as usize).filter(|bytes| (1..=8).contains(&bytes.len()))?;
    digits(halves(bytes).skip(1)).filter(|number| number.get().len() >= 6)
}

impl Program {
    const NONE: Self = Program { kind: 0, state: 0, lock: 0, error: 0, name: Text::EMPTY };
}
/// Whether there is a card, how often a PIN may be tried yet, and its program for phones.
fn read_card(value: &[u8]) -> Option<(u8, u8, Program)> {
    let first = u16_at(value, 0)?;
    let named = |low: u8, high: u8| first != 0xffff && first == u16::from_le_bytes([low, high]);
    let (mut there, mut tries, mut program) = (0, 0, Program::NONE);
    let mut best = -1;
    let mut rest = &value[9..];
    for slot in 0..value[8] {
        let (&[state, _, _, _, error, programs], more) = rest.split_first_chunk()?;
        rest = more;
        if slot == 0 {
            (there, program.error) = (state, error);
        }
        for place in 0..programs {
            let (&[kind, ready, lock, _, _, _, name], more) = rest.split_first_chunk()?;
            let (name, more) = more.split_at_checked(name as usize)?;
            let (&[_, _, left, _, _, _, _], more) = more.split_first_chunk()?;
            rest = more;
            let phone = matches!(kind, 1 | 2);
            // The one that is to be used, if it says so in the right order; a phone's, best ready.
            let score = match () {
                _ if named(place, slot) => 4 + phone as i32,
                _ if named(slot, place) && phone => 3,
                _ if phone => 2 + (ready == 7) as i32,
                _ => (slot == 0 && place == 0) as i32,
            };
            if score > best {
                (best, there, tries) = (score, state, left);
                program = Program { kind, state: ready, lock, error, name: Text::cut(name.iter().copied()) };
            }
        }
    }
    Some((there, tries, program))
}
/// Whether a card is in the slot that is used, and its number.
fn read_slots(value: &[u8]) -> Option<(u32, &[u8])> {
    let (count, mut rest) = value.split_first()?;
    let mut first = None;
    for _ in 0..*count {
        let (head, more) = rest.split_first_chunk::<10>()?;
        let (number, more) = more.split_at_checked(head[9] as usize)?;
        rest = more;
        let slot = (u32_at(head, 0)?, &number[..number.len().min(12)]);
        if u32_at(head, 4)? == 1 {
            return Some(slot);
        }
        first = first.or(Some(slot));
    }
    first
}

impl Card {
    pub const NEW: Self = Card {
        line: Line::new(PORT),
        retry: 0,
        look_again: 0,
        pin: Text::EMPTY,
        pin_tried: false,
        slots: false,
        known: false,
        number: false,
        subscriber: false,
        operator: false,
        file: 0,
        early: 0,
        operator_digits: None,
        program: Program::NONE,
    };
    pub fn pin(&mut self, pin: Text<15>) {
        (self.pin, self.pin_tried) = (pin, false);
    }
    /// Another card, or none: what was read of the last one is nothing any more.
    fn another(&mut self, status: &mut Status) {
        (self.slots, self.number, self.subscriber, self.operator) = (false, false, false, false);
        (self.early, self.pin_tried, self.operator_digits) = (0, false, None);
        (status.iccid, status.imsi, status.mcc, status.mnc) = (Text::EMPTY, Text::EMPTY, Text::EMPTY, Text::EMPTY);
    }

    pub fn ask<R: Radio>(&mut self, to: Address, status: &mut Status, desk: &mut Desk<R>) {
        let (now, sim) = (desk.now, status.sim);
        if !self.line.free(now, 3000) || now < self.retry {
            return;
        }
        let nobody = status.imsi.get().is_empty();
        let locked = sim == Sim::Pin && !self.pin.get().is_empty() && !self.pin_tried;
        if !self.slots {
            self.retry = now + 1500;
            self.line.ask(to, desk, SLOTS, |m| m);
        } else if locked {
            self.retry = now + 1500;
            let (name, pin) = (self.program.name.get(), self.pin.get());
            self.pin_tried = self.line.ask(to, desk, PIN, |m| {
                m.pieces(1, &[&[OWN, name.len() as u8], name]).pieces(2, &[&[1, pin.len() as u8], pin])
            });
        } else if !self.known {
            self.look(to, sim, desk);
        } else if !self.number && sim != Sim::Absent {
            self.read(to, &NUMBER, None, desk);
        } else if nobody && (sim == Sim::Ready && !self.subscriber || sim == Sim::Present && self.early < 2) {
            // Some cards say who they are before they are ready, if not one way then the other.
            let name = Some(self.program.name).filter(|name| sim == Sim::Present && self.early == 1 && !name.get().is_empty());
            self.early += (sim == Sim::Present) as u8;
            self.read(to, &SUBSCRIBER, name, desk);
        } else if sim == Sim::Ready && self.subscriber && !self.operator {
            self.read(to, &OPERATOR, None, desk);
        } else if !matches!(sim, Sim::Ready | Sim::Blocked) && now >= self.look_again {
            self.look(to, sim, desk);
        }
    }
    fn look<R: Radio>(&mut self, to: Address, sim: Sim, desk: &mut Desk<R>) {
        self.look_again = desk.now + if sim == Sim::Absent { 2000 } else { 1500 };
        self.retry = desk.now + 500;
        self.line.ask(to, desk, CARD, |m| m);
    }
    fn read<R: Radio>(&mut self, to: Address, file: &File, program: Option<Text<32>>, desk: &mut Desk<R>) {
        (self.file, self.retry) = (file.id, desk.now + 1000);
        let name = program.as_ref().map_or(&[][..], |name| name.get());
        let session = if name.is_empty() { OWN } else { NAMED };
        self.line.ask(to, desk, READ, |m| {
            m.pieces(1, &[&[session, name.len() as u8], name])
                .pieces(2, &[&file.id.to_le_bytes(), &[file.path.len() as u8], file.path])
                .pieces(3, &[&[0; 2], &file.bytes.to_le_bytes()])
        });
    }

    pub fn hear<R: Radio>(&mut self, m: &Message, status: &mut Status, desk: &mut Desk<R>) {
        if self.line.answered(m).is_none() {
            return;
        }
        let result = result(m).unwrap_or(Err(0));
        let find = |wanted: u8, least: usize| {
            m.values.clone().find(|(number, value)| *number == wanted && value.len() >= least).map(|found| found.1)
        };
        match m.id {
            SLOTS => {
                // A modem that does not know this goes on with the card.
                self.slots = true;
                let Some((slot, iccid)) = result.ok().and_then(|()| read_slots(find(0x10, 1)?)) else { return };
                status.slot_used = slot == 2;
                if let Some(iccid) = number(iccid).filter(|_| status.iccid.get().is_empty()) {
                    (status.iccid, self.number) = (iccid, true);
                }
                desk.note("cell: UIM slot card_status ", slot.min(255));
            }
            CARD => match result.and_then(|()| find(0x10, 9).and_then(read_card).ok_or(0)) {
                Ok((there, tries, program)) => {
                    let before = status.sim;
                    (self.known, status.sim_known) = (true, true);
                    (status.pin_tries, status.slot_used) = (tries, there == 1);
                    status.sim = match (there, program.state) {
                        (0, _) => Sim::Absent,
                        (2, _) => Sim::Failed,
                        (_, 7) => Sim::Ready,
                        (_, 2) => Sim::Pin,
                        (_, 3 | 5) => Sim::Blocked,
                        _ => Sim::Present,
                    };
                    self.program = program;
                    if status.sim == Sim::Absent || matches!(before, Sim::Absent | Sim::Failed) {
                        self.another(status);
                    } else if status.sim == Sim::Ready && before != Sim::Ready && status.imsi.get().is_empty() {
                        (self.subscriber, self.operator) = (false, false);
                    }
                    if status.sim != before {
                        desk.note("cell: UIM sim_state ", status.sim as u32);
                    }
                }
                Err(error) => desk.failed("cell: UIM GET_CARD_STATUS err ", error),
            },
            PIN => match result {
                Ok(()) => {
                    self.known = false;
                    desk.note("cell: UIM PIN verified ", 1u32);
                }
                Err(error) => {
                    status.pin_tries = m.values.filter(|(n, value)| *n == 0x10 && value.len() >= 2).last().map_or(0, |left| left.1[0]);
                    desk.failed("cell: UIM PIN verify err ", error);
                }
            },
            _ => {
                let bytes = |value: &'_ [u8]| u16_at(value, 0).filter(|bytes| *bytes <= 32).map(|bytes| 2..2 + bytes as usize);
                let found = find(0x11, 2).and_then(|value| value.get(bytes(value)?));
                self.file(result.and_then(|()| found.ok_or(0)), status, desk);
            }
        }
    }
    /// What is in the file that was asked for.
    fn file<R: Radio>(&mut self, found: Result<&[u8], u16>, status: &mut Status, desk: &mut Desk<R>) {
        let (error, bytes) = (found.err().unwrap_or(0), found.unwrap_or(&[]));
        if self.file == NUMBER.id {
            self.number = true;
            match number(bytes) {
                Some(iccid) => {
                    status.iccid = iccid;
                    desk.note("cell: UIM EF_ICCID bytes ", bytes.len() as u32);
                }
                None => desk.failed("cell: UIM EF_ICCID err ", error),
            }
        } else if self.file == SUBSCRIBER.id {
            let imsi = subscriber(bytes);
            self.subscriber |= status.sim == Sim::Ready || imsi.is_some();
            match imsi {
                Some(imsi) => {
                    status.imsi = imsi;
                    self.split(status);
                    desk.note("cell: UIM EF_IMSI bytes ", bytes.len() as u32);
                }
                None => desk.failed("cell: UIM EF_IMSI err ", error),
            }
        } else {
            self.operator = true;
            self.operator_digits = bytes.get(3).map(|byte| (byte & 15) as usize).filter(|n| matches!(n, 2 | 3)).or(self.operator_digits);
            if !status.imsi.get().is_empty() {
                self.split(status);
                // T-Mobile's name for its network, and what test cards are used with.
                if status.apn.get().is_empty() && matches!(status.mcc.get(), b"310" | b"001") {
                    (status.apn, status.family) = (Text::of(b"fast.t-mobile.com"), BOTH);
                    status.changed();
                }
            }
            desk.note("cell: UIM MNC len ", status.mnc.get().len() as u32);
        }
    }
    /// A subscriber's number begins with the country's and the operator's.
    fn split(&self, status: &mut Status) {
        let (country, rest) = status.imsi.get().split_at(3);
        let long = matches!(country, b"302" | b"310" | b"311" | b"312" | b"313" | b"314" | b"315" | b"316");
        let digits = self.operator_digits.unwrap_or(if long { 3 } else { 2 });
        (status.mcc, status.mnc) = (Text::cut(country.iter().copied()), Text::cut(rest.iter().take(digits).copied()));
    }

    pub fn show(&self, status: &Status, to: &Cell) {
        let Program { kind, state, lock, error, .. } = self.program;
        to.sim_state.set(u32::from_le_bytes([status.sim as u8, state, error & 15 | lock << 4, kind]));
    }
}
