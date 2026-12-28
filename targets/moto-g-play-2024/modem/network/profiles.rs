//! The operators' settings the modem came with (QMI's persistent device configuration): which of
//! them it uses, and whether one is T-Mobile's. Nothing is changed, this is for the diagnosis.
use super::super::qmi::{self, u16_at, u32_at, Writer};
use super::handoff::Cell;
use super::{names, result, Address, Desk, Line, Message, Radio, Status, Text};

pub const SERVICE: u32 = 0x24;
pub const PORT: u32 = 0x7006;

const TELL: u16 = 0x20;
const CHOSEN: u16 = 0x22;
const LIST: u16 = 0x24;
const ABOUT: u16 = 0x28;

/// Two kinds of them: for the phone's hardware, and for an operator.
const HARDWARE: usize = 0;
const OPERATOR: usize = 1;

/// How the kind and the number of a question are written differs from modem to modem. The first
/// way is the usual one; the others are tried in turn.
enum Value {
    Kind(u8),
    /// In one byte, where the usual is four.
    ShortKind(u8),
    Question,
    /// Say it in as many messages as it takes.
    Several,
}
use Value::{Kind, Question, Several, ShortKind};
const CHOSEN_WAYS: [&[Value]; 5] =
    [&[Kind(1), Question], &[Kind(1)], &[ShortKind(1)], &[ShortKind(1), Question], &[Question, Kind(0x11)]];
const LIST_WAYS: [&[Value]; 7] = [
    &[Question, Kind(0x11)],
    &[Kind(1), Question],
    &[Kind(1)],
    &[Question, ShortKind(0x11)],
    &[ShortKind(1)],
    &[],
    &[Question, Kind(0x11), Several],
];
const SEVERAL: u8 = 6;

type Id = Text<32>;
#[derive(Clone, Copy)]
struct Entry {
    kind: u8,
    id: Id,
}
/// The one that is used, of each kind.
struct Chosen {
    asked: bool,
    /// It said, or will not say.
    done: bool,
    way: u8,
    until: u64,
    error: u16,
    known: bool,
    /// Another is to be used after the next start.
    waits: bool,
}
pub struct Profiles {
    pub line: Line,
    /// Nothing is asked before then.
    retry: u64,
    question: u32,
    /// The kind the last question was about.
    kind: usize,
    tells: bool,
    chosen: [Chosen; 2],
    chosen_agreed: bool,
    id: Id,
    about_asked: bool,
    about_short: bool,
    about_done: bool,
    list_asked: bool,
    list_done: bool,
    list_way: u8,
    list_agreed: bool,
    list_until: u64,
    several: bool,
    hardware_listed: bool,
    hardware: u8,
    long_kind: bool,
    listed: [Entry; 32],
    count: usize,
    /// So many of them were asked about.
    looked_at: usize,
    error: u16,
}

fn write<'a>(m: Writer<'a>, way: &[Value], kind: usize, question: u32) -> Writer<'a> {
    way.iter().fold(m, |m, value| match value {
        Kind(number) => m.value(*number, &(kind as u32).to_le_bytes()),
        ShortKind(number) => m.value(*number, &[kind as u8]),
        Question => m.value(0x10, &question.to_le_bytes()),
        Several => m.value(0x12, &[1]),
    })
}
/// How it went, if a later message says so.
fn error(m: &Message) -> Option<u16> {
    let value = |number: u8, value: &[u8]| match number {
        1 => u16_at(value, 0),
        2 => u16_at(value, 2).map(|error| if value[..2] == [0; 2] { 0 } else { error }),
        _ => None,
    };
    m.values.filter_map(|(number, v)| value(number, v)).last()
}
fn last<'a>(m: &Message<'a>, wanted: u8) -> Option<&'a [u8]> {
    m.values.filter(|(number, _)| *number == wanted).last().map(|found| found.1)
}
fn id(bytes: Option<&[u8]>) -> Id {
    Text::cut(bytes.unwrap_or(&[]).iter().copied())
}
/// The one that is used, and the one that will be.
fn read_chosen(m: &Message) -> (Id, Id) {
    let [a, b, c] = [0x10, 0x11, 0x12].map(|number| last(m, number).filter(|value| !value.is_empty()));
    // Before them comes the question's number, if there are three.
    let (used, waits) = match (a, c) {
        (Some(_), None) => (a, b),
        _ => (b, c),
    };
    (id(used), id(waits))
}
/// A list of them, if it is one: each kind in four bytes or in one, and nothing behind the last.
fn read_list(value: Option<&[u8]>) -> Option<Entries<'_>> {
    let (count, rest) = value?.split_first()?;
    [4, 1].into_iter().map(|kind| Entries { kind, left: *count, rest }).find(|entries| {
        let mut all = entries.clone();
        (&mut all).count() == *count as usize && all.rest.is_empty()
    })
}
/// The list in a message, and whether there is more. Some modems have the two the other way around,
/// and a single zero may be either.
fn read_found<'a>(m: &Message<'a>) -> Option<(Entries<'a>, bool)> {
    let (more, list) = (last(m, 0x11), last(m, 0x12));
    let yes = |more: Option<&[u8]>| more.and_then(|more| more.first()).is_some_and(|more| *more != 0);
    let length = |value: Option<&[u8]>| value.map_or(0, <[u8]>::len);
    let usual = read_list(list).map(|entries| (entries, yes(more)));
    let other = read_list(more).map(|entries| (entries, yes(list)));
    if length(list) == 1 && length(more) > 1 { other.or(usual) } else { usual.or(other) }
}
#[derive(Clone)]
struct Entries<'a> {
    /// The bytes of a kind.
    kind: usize,
    left: u8,
    rest: &'a [u8],
}
impl Iterator for Entries<'_> {
    type Item = Entry;
    fn next(&mut self) -> Option<Entry> {
        self.left = self.left.checked_sub(1)?;
        let (head, rest) = self.rest.split_at_checked(self.kind + 1)?;
        let (name, rest) = rest.split_at_checked(head[self.kind] as usize)?;
        self.rest = rest;
        Some(Entry { kind: head[0], id: id(Some(name)) })
    }
}
fn contains(text: &[u8], part: &[u8]) -> bool {
    text.windows(part.len()).any(|window| window.eq_ignore_ascii_case(part))
}

impl Chosen {
    const NEW: Self = Chosen { asked: false, done: false, way: 0, until: 0, error: 0, known: false, waits: false };
}
impl Profiles {
    pub const NEW: Self = Profiles {
        line: Line::new(PORT),
        retry: 0,
        question: 1,
        kind: HARDWARE,
        tells: false,
        chosen: [Chosen::NEW; 2],
        chosen_agreed: false,
        id: Text::EMPTY,
        about_asked: false,
        about_short: false,
        about_done: false,
        list_asked: false,
        list_done: false,
        list_way: 0,
        list_agreed: false,
        list_until: 0,
        several: false,
        hardware_listed: false,
        hardware: 0,
        long_kind: false,
        listed: [Entry { kind: 0, id: Text::EMPTY }; 32],
        count: 0,
        looked_at: 0,
        error: 0,
    };

    pub fn ask<R: Radio>(&mut self, to: Address, status: &Status, desk: &mut Desk<R>) {
        let now = desk.now;
        if !self.line.free(now, 3000) || now < self.retry {
            return;
        }
        let about_done = self.id.get().is_empty() || self.about_done;
        let chosen_done = self.chosen[OPERATOR].done || now >= self.chosen[OPERATOR].until;
        let all_seen = status.profile_fits || self.looked_at >= self.count;
        if !self.tells {
            // It tells what it found in messages of their own.
            let sent = self.line.ask(to, desk, TELL, |m| m.value(0x10, &[1]));
            self.pause(1500, now, sent);
        } else if !self.chosen[OPERATOR].asked {
            self.ask_chosen(OPERATOR, 1000, 100, to, desk);
        } else if self.chosen[OPERATOR].done && !self.id.get().is_empty() && !self.about_asked {
            self.about_asked = self.ask_about(OPERATOR as u8, self.id, !self.about_short, 200, to, desk);
        } else if !self.list_asked && chosen_done {
            self.list_until = now + 800;
            self.list_asked = self.ask_list(OPERATOR, 800, to, desk);
        } else if !self.list_done && self.several && now >= self.list_until {
            (self.list_done, self.retry) = (true, 0);
        } else if !self.list_done && self.list_agreed && !self.several && now >= self.list_until {
            // It said there is more, and nothing came.
            (self.several, self.list_way, self.list_until) = (true, SEVERAL, now + 800);
            self.ask_list(OPERATOR, 800, to, desk);
            self.retry = now + 800;
        } else if self.list_done && self.list_agreed && status.profiles == 0 && !self.hardware_listed {
            self.hardware_listed = self.ask_list(HARDWARE, 1500, to, desk);
        } else if self.list_done && about_done && !all_seen {
            let Entry { kind, id } = self.listed[self.looked_at];
            self.ask_about(kind, id, self.long_kind || !self.about_short, 300, to, desk);
        } else if self.list_done && about_done && chosen_done && !self.chosen[HARDWARE].asked {
            self.ask_chosen(HARDWARE, 800, 800, to, desk);
        } else if self.chosen[HARDWARE].asked && !self.chosen[HARDWARE].done && now >= self.chosen[HARDWARE].until {
            (self.chosen[HARDWARE].done, self.retry) = (true, 0);
        } else if self.chosen[HARDWARE].done && !self.hardware_listed && self.list_agreed {
            self.hardware_listed = self.ask_list(HARDWARE, 800, to, desk);
        }
    }
    /// The next question comes so much later, or at once if this one could not go.
    fn pause(&mut self, pause: u64, now: u64, sent: bool) {
        self.retry = if sent { now + pause } else { 0 };
    }
    fn next(&mut self) -> u32 {
        self.question = self.question.wrapping_add(1);
        self.question
    }
    fn ask_chosen<R: Radio>(&mut self, kind: usize, patience: u64, pause: u64, to: Address, desk: &mut Desk<R>) {
        let (question, now) = (self.next(), desk.now);
        self.kind = kind;
        let chosen = &mut self.chosen[kind];
        chosen.until = now + patience;
        chosen.asked = self.line.ask(to, desk, CHOSEN, |m| write(m, CHOSEN_WAYS[chosen.way as usize], kind, question));
        let asked = chosen.asked;
        self.pause(pause, now, asked);
    }
    fn ask_list<R: Radio>(&mut self, kind: usize, pause: u64, to: Address, desk: &mut Desk<R>) -> bool {
        let question = self.next();
        self.kind = kind;
        let way = LIST_WAYS[self.list_way as usize];
        let sent = self.line.ask(to, desk, LIST, |m| write(m, way, kind, question));
        self.pause(pause, desk.now, sent);
        sent
    }
    fn ask_about<R: Radio>(&mut self, kind: u8, id: Id, long: bool, pause: u64, to: Address, desk: &mut Desk<R>) -> bool {
        let question = self.next();
        let (kind, id) = ([kind, 0, 0, 0], id.get());
        let kind = if long { &kind[..] } else { &kind[..1] };
        let sent = self.line.ask(to, desk, ABOUT, |m| {
            m.pieces(1, &[kind, &[id.len() as u8], id]).value(0x10, &question.to_le_bytes())
        });
        self.pause(pause, desk.now, sent);
        sent
    }

    pub fn hear<R: Radio>(&mut self, m: &Message, status: &mut Status, desk: &mut Desk<R>) {
        if self.line.answered(m).is_some() {
            match result(m).unwrap_or(Err(0xffff)) {
                Ok(()) => self.agreed(m, status),
                Err(error) => self.refused(m.id, error, desk),
            }
        } else if m.kind == qmi::INDICATION {
            self.told(m, status, desk);
        }
    }
    fn refused<R: Radio>(&mut self, question: u16, error: u16, desk: &mut Desk<R>) {
        (self.error, self.retry) = (error, 0);
        desk.failed("cell: PDC resp err ", (question as u32) << 16 | error as u32);
        match question {
            TELL => self.tells = true,
            CHOSEN => {
                let chosen = &mut self.chosen[self.kind];
                chosen.error = error;
                if chosen.way as usize + 1 < CHOSEN_WAYS.len() {
                    (chosen.way, chosen.asked) = (chosen.way + 1, false);
                } else {
                    chosen.done = true;
                }
            }
            ABOUT if !self.about_done && !self.id.get().is_empty() => {
                if self.about_short {
                    self.about_done = true;
                } else {
                    (self.about_short, self.about_asked) = (true, false);
                }
            }
            ABOUT => self.seen(),
            _ if self.kind == OPERATOR && self.list_way < SEVERAL => {
                (self.list_way, self.list_asked) = (self.list_way + 1, false);
            }
            _ => self.list_done = true,
        }
    }
    /// It says already, or will in a message of its own.
    fn agreed(&mut self, m: &Message, status: &mut Status) {
        self.error = 0;
        match m.id {
            TELL => (self.tells, self.retry) = (true, 0),
            CHOSEN => {
                let (used, waits) = read_chosen(m);
                let chosen = &mut self.chosen[self.kind];
                chosen.waits |= !waits.get().is_empty();
                if self.kind == OPERATOR {
                    self.chosen_agreed = true;
                    self.long_kind |= matches!(chosen.way, 0 | 1 | 4);
                }
                if !used.get().is_empty() {
                    (chosen.done, chosen.known, self.retry) = (true, true, 0);
                    if self.kind == OPERATOR {
                        (self.id, status.profile_chosen) = (used, true);
                    }
                }
            }
            LIST if self.kind == OPERATOR => {
                self.list_agreed = true;
                self.long_kind |= matches!(self.list_way, 0..=2 | SEVERAL);
            }
            _ => {}
        }
    }
    fn seen(&mut self) {
        self.looked_at = (self.looked_at + 1).min(self.count);
    }

    fn told<R: Radio>(&mut self, m: &Message, status: &mut Status, desk: &mut Desk<R>) {
        if !matches!(m.id, CHOSEN | ABOUT | LIST) {
            return;
        }
        let error = error(m);
        let failed = error.unwrap_or(0);
        if failed != 0 {
            self.error = failed;
        }
        match m.id {
            CHOSEN => {
                let (used, waits) = read_chosen(m);
                let chosen = &mut self.chosen[self.kind];
                (chosen.done, self.retry) = (true, 0);
                if (error, used, waits) == (None, Text::EMPTY, Text::EMPTY) {
                    return desk.failed("cell: PDC sel ind parse fail ", 1u32);
                }
                if failed != 0 {
                    chosen.error = failed;
                }
                chosen.waits |= !waits.get().is_empty();
                let there = !used.get().is_empty();
                if self.kind == HARDWARE {
                    chosen.known |= failed == 0 && there;
                } else {
                    if there || !chosen.known {
                        (self.id, chosen.known) = (used, failed == 0 && there);
                        status.profile_chosen = chosen.known;
                    }
                    self.about_done |= self.id.get().is_empty();
                }
                desk.note("cell: PDC sel err/len ", (failed as u32) << 16 | used.get().len() as u32);
            }
            ABOUT => {
                let about_chosen = !self.about_done && !self.id.get().is_empty();
                if about_chosen || !self.about_done && error.is_none() {
                    self.about_done = true;
                } else {
                    self.seen();
                }
                if error.is_none() {
                    return;
                }
                self.retry = 0;
                let name: Text<47> = names::ascii(last(m, 0x12).unwrap_or(&[]));
                let fits = [&b"TMO"[..], b"T-Mobile", b"TMUS"].iter().any(|part| contains(name.get(), part));
                status.profile_fits |= fits;
                let first = status.profile.get().is_empty() && !name.get().is_empty();
                if about_chosen || first || fits && !status.profile_chosen {
                    status.profile = names::ascii(name.get());
                }
                let version = last(m, 0x11).filter(|value| value.len() == 4).and_then(|value| u32_at(value, 0)).unwrap_or(0);
                desk.note("cell: PDC config err/ver ", (failed as u32) << 16 | version & 0xffff);
            }
            _ => {
                let found = read_found(m);
                if error.is_none() && found.is_none() {
                    (self.list_done, self.retry) = (true, 0);
                    return desk.failed("cell: PDC list ind parse fail ", 1u32);
                }
                let more = found.as_ref().is_some_and(|found| found.1);
                let mut count = 0;
                for entry in found.into_iter().flat_map(|found| found.0).take(32) {
                    count += 1;
                    if self.kind == HARDWARE {
                        self.hardware = self.hardware.saturating_add(1);
                    } else if !entry.id.get().is_empty()
                        && self.count < self.listed.len()
                        && self.listed[..self.count].iter().all(|known| known.id != entry.id)
                    {
                        self.listed[self.count] = entry;
                        self.count += 1;
                        status.profiles += 1;
                    }
                }
                if !more {
                    (self.list_done, self.retry) = (true, 0);
                }
                desk.note("cell: PDC list err/count ", (failed as u32) << 16 | count);
            }
        }
    }

    /// `bands`: whether the modem was asked for its bands, and said.
    pub fn show(&self, bands: [bool; 2], status: &Status, to: &Cell) {
        let [hardware, operator] = &self.chosen;
        let bits = |bits: &[bool]| bits.iter().rev().fold(0, |word, bit| word << 1 | *bit as u32);
        let done = [status.profile_chosen, operator.done, self.list_done, self.chosen_agreed, self.list_agreed];
        to.pdc_info.set(
            status.profiles as u32 | bits(&done) << 16 | (self.list_way as u32) << 21 | (self.error as u32 & 0xff) << 24,
        );
        let more = [hardware.known, operator.waits, hardware.waits, hardware.done, bands[0], bands[1]];
        to.pdc_diag2.set(
            operator.error as u32 & 0xff | (hardware.error as u32 & 0xff) << 8 | bits(&more) << 16 | (self.hardware as u32) << 24,
        );
    }
}
