//! Packets to and from the network. Wi-Fi's program puts what comes into buffers in the memory
//! that both see, each behind a long description of how it came, and takes what goes from there
//! (Qualcomm's host to target transport, HTT).
use super::rings::{self, seen, unseen, Rings, To};
use super::Address;
use super::super::machine::barrier;
use super::super::qmi::{u16_at, u32_at};
use super::super::report::{count, page};
use super::super::shared::{load, store};

// What is where in the memory.
/// Where the free buffers are, as a ring, and up to where this side filled it.
const FREE: usize = 0x10_0000;
const FILLED: usize = 0x10_1000;
const BUFFERS: usize = 0x11_0000;
/// The descriptions of what goes, and the 16 frames that go.
const PLACES: usize = 0x19_0000;
const GOING: usize = 0x1c_0000;

/// The buffers for what comes. One place in their ring stays empty.
const COUNT: usize = 256;
const BUFFER: usize = 2048;
/// Where in a buffer the frame is, and the parts of its description before, in words.
const FRAME: usize = 90;
const ATTENTION: usize = 1;
const MPDU: usize = 4;
const MSDU: usize = 7;
const END: usize = 12;
const PARTS: [u16; 10] = [74, FRAME as u16, 27, 37, MPDU as u16, 26, MSDU as u16, END as u16, ATTENTION as u16, 2];

/// The places for descriptions, how many words each has, and how many frames may go at once.
const DESCRIPTIONS: u32 = 1056;
const DESCRIPTION: usize = 18;
const SLOTS: u32 = 16;
/// The type of the packets with which keys are agreed.
pub const KEYS: u16 = 0x888e;

/// The program hears where the descriptions of what goes will be.
pub fn give_places(rings: &mut Rings) -> bool {
    rings::clear(PLACES, DESCRIPTIONS as usize * 4 * DESCRIPTION);
    let mut message = [0; 16];
    message[0] = 6 | 1 << 16 | (4 * DESCRIPTION as u32) << 24;
    message[1] = seen(PLACES);
    message[9] = (DESCRIPTIONS - 1) << 16;
    message[15] = 1;
    rings.send(To::Packets, &message)
}
/// And where the buffers are for what comes, and what it should tell of each frame.
pub fn give_buffers(rings: &mut Rings) -> bool {
    for i in 0..COUNT {
        let buffer = BUFFERS + i * BUFFER;
        rings::clear(buffer, BUFFER);
        rings::set(FREE + 8 * i, if i < COUNT - 1 { seen(buffer) } else { 0 });
        rings::set(FREE + 8 * i + 4, 0);
    }
    rings::set(FILLED, COUNT as u32 - 1);
    barrier();
    let mut message = [2 | 1 << 8, seen(FILLED), 0, seen(FREE), 0, (COUNT | BUFFER << 16) as u32, 0xffff, 0, 0, 0, 0, 0];
    for (to, part) in message[7..].iter_mut().zip(PARTS.chunks(2)) {
        *to = part[0] as u32 | (part[1] as u32) << 16;
    }
    rings.send(To::Packets, &message)
}

/// Whom this phone talks to.
#[derive(Clone, Copy)]
pub struct Link {
    pub own: Address,
    pub access_point: Address,
}
/// A packet that came, as Ethernet has it, within the frame that it came in.
pub struct Packet {
    from: u16,
    end: u16,
    frame: [u8; LONGEST + 20],
}
/// The longest packet with its addresses and type.
pub const LONGEST: usize = 1518;
/// Several may come at once, and what finds no place has to be sent again.
const QUEUE: usize = 32;

pub type Queue = [Packet; QUEUE];
pub const EMPTY: Queue = [const { Packet { from: 0, end: 0, frame: [0; LONGEST + 20] } }; QUEUE];

pub struct Frames {
    /// The next place in the ring of free buffers.
    next: usize,
    /// The frames that go, a bit for each, and the first of the descriptions that they use. Each
    /// link has its own: the program may still tell of a frame of the one before.
    going: u32,
    first: u32,
    queue: &'static mut Queue,
    /// How many were put there and taken.
    put: u32,
    taken: u32,
}
/// Whether the program took a frame that it sent, or nobody answered it.
pub const TAKEN: u32 = 0;
pub const NO_ANSWER: u32 = 2;

impl Frames {
    pub const fn new(queue: &'static mut Queue) -> Self {
        Frames { next: COUNT - 1, going: 0, first: 0, queue, put: 0, taken: 0 }
    }

    /// One frame with this in it. `clear`: before there are keys, or without any. False if there
    /// is no room for it now.
    pub fn send(&mut self, rings: &mut Rings, link: Link, to: &[u8], kind: [u8; 2], data: &[u8], clear: bool) -> bool {
        let slot = self.going.trailing_ones();
        if data.len() > BUFFER - 32 {
            return false;
        }
        if slot == SLOTS {
            count(|wifi| &wifi.tx_busy);
            return false;
        }
        let (at, number) = (GOING + slot as usize * BUFFER, self.first + slot);
        let mut head = [0; 32];
        head[..2].copy_from_slice(&[8, if clear { 1 } else { 0x41 }]);
        head[4..10].copy_from_slice(&link.access_point);
        head[10..16].copy_from_slice(&link.own);
        head[16..22].copy_from_slice(to);
        head[24..27].copy_from_slice(&[0xaa, 0xaa, 3]);
        head[30..].copy_from_slice(&kind);
        store(&head, rings::bytes(at, 32));
        store(data, rings::bytes(at + 32, data.len()));
        let bytes = 32 + data.len();
        let place = PLACES + number as usize * 4 * DESCRIPTION;
        rings::clear(place, 4 * DESCRIPTION);
        rings::set(place + 24, seen(at));
        rings::set(place + 28, (bytes as u32) << 16);
        // The frame's beginning goes along, so that the program can see at once what it is.
        let mut begin = [0; 52];
        let some = bytes.min(50);
        head.iter().chain(data).zip(&mut begin[..some]).for_each(|(from, to)| *to = *from);
        let flags = 0x21 | if clear { 4 } else { 0 };
        let mut message = [0; 18];
        message[..5].copy_from_slice(&[1 | flags << 8 | 0xc00 << 16, bytes as u32 | number << 16, seen(place), 0, 0xffff]);
        for (to, piece) in message[5..].iter_mut().zip(begin.chunks_exact(4)) {
            *to = u32_at(piece, 0).unwrap_or(0);
        }
        if !rings.send(To::Packets, &message[..5 + some.div_ceil(4)]) {
            count(|wifi| &wifi.tx_busy);
            return false;
        }
        self.going |= 1 << slot;
        count(|wifi| &wifi.tx_submitted);
        page().wifi.tx_slots.set(self.going);
        true
    }
    /// Nothing goes any more, and the next link uses other descriptions.
    pub fn stop(&mut self) {
        self.forget();
        self.first = (self.first + SLOTS) % 1024;
    }
    pub fn forget(&mut self) {
        self.going = 0;
        page().wifi.tx_slots.set(0);
    }

    /// The next packet that came.
    pub fn take(&mut self) -> Option<&[u8]> {
        if self.is_empty() {
            return None;
        }
        let packet = &self.queue[self.taken as usize % QUEUE];
        self.taken = self.taken.wrapping_add(1);
        Some(&packet.frame[packet.from as usize..packet.end as usize])
    }
    pub fn is_empty(&self) -> bool {
        self.put == self.taken
    }
    pub fn clear(&mut self) {
        (self.put, self.taken) = (0, 0);
    }

    /// The program is done with frames that went.
    pub fn went(&mut self, message: &[u8], mut each: impl FnMut(u32)) {
        let all = message[2] as usize;
        let Some(numbers) = message.get(4..4 + 2 * all) else { return };
        for number in numbers.chunks_exact(2) {
            let slot = (u16::from_le_bytes([number[0], number[1]]) as u32).wrapping_sub(self.first);
            if slot < SLOTS && self.going >> slot & 1 != 0 {
                self.going &= !(1 << slot);
                page().wifi.tx_slots.set(self.going);
                each(message[1] as u32 & 7);
            }
        }
    }
    /// Frames came. The buffers go back at once, also while nobody wants what is in them.
    pub fn came(&mut self, message: &[u8], mut each: impl FnMut(&mut Self, Frame)) {
        let Some(all) = u16_at(message, 6).map(usize::from) else { return };
        let Some(list) = message.get(8..8 + 12 * all).filter(|_| all <= COUNT) else { return };
        // Ordinary frames, in order, for this phone.
        let ordinary = message[4] == 0 && message[1] & !0x1f == 0;
        for entry in list.chunks_exact(12) {
            let (address, high) = (u32_at(entry, 0).unwrap_or(0), u32_at(entry, 4));
            let at = unseen(address).and_then(|at| at.checked_sub(BUFFERS)).filter(|at| at % BUFFER == 0 && at / BUFFER < COUNT);
            let (Some(at), Some(0)) = (at, high) else { continue };
            let at = BUFFERS + at;
            let bytes = u16_at(entry, 8).unwrap_or(0) as usize;
            if (32..=BUFFER - 4 * FRAME).contains(&bytes) {
                let frame = Frame { at, bytes, ordinary, attention: rings::word(at + 4 * ATTENTION) };
                if frame.attention & (OVERFLOW | NOT_READ | WRONG_SUM) == 0 {
                    each(self, frame);
                }
            }
            rings::set(at + 4 * ATTENTION, 0);
            rings::set(FREE + 8 * self.next, address);
            rings::set(FREE + 8 * self.next + 4, 0);
            self.next = (self.next + 1) % COUNT;
        }
        barrier();
        rings::set(FILLED, self.next as u32);
        barrier();
    }
    /// A packet from the network. `open`: the network has no keys.
    pub fn queue(&mut self, frame: &Frame, own: Address, to: &Address, head: usize, open: bool) {
        if self.put.wrapping_sub(self.taken) as usize >= QUEUE {
            count(|wifi| &wifi.rx_queue_full);
            return;
        }
        // What Ethernet has before the data takes the place of the frame's own head.
        let from = head - 6;
        if to[0] & 1 == 0 && *to != own || frame.bytes - from > LONGEST {
            return;
        }
        if !open && frame.protection() == Protection::Refused {
            return;
        }
        let packet = &mut self.queue[self.put as usize % QUEUE];
        load(rings::bytes(frame.at + 4 * FRAME, frame.bytes), &mut packet.frame);
        packet.frame.copy_within(16..22, from + 6);
        packet.frame[from..from + 6].copy_from_slice(to);
        (packet.from, packet.end) = (from as u16, frame.bytes as u16);
        self.put = self.put.wrapping_add(1);
        count(|wifi| &wifi.rx_delivered);
    }
}

// What the program says of a frame in the word "attention".
const NO_PEER: u32 = 1 << 3 | 1 << 4;
const NO_DATA: u32 = 1 << 7 | 1 << 8 | 1 << 9;
const PIECE: u32 = 1 << 13;
const OVERFLOW: u32 = 1 << 16;
const LENGTH: u32 = 1 << 17 | 1 << 26 | 1 << 27;
const IN_CLEAR: u32 = 1 << 24;
const WRONG_CODE: u32 = 1 << 28;
const NOT_READ: u32 = 1 << 29;
const WRONG_SUM: u32 = 1 << 30;
const DONE: u32 = 1 << 31;
/// In the other words.
const FIRST: u32 = 1 << 14;
const LAST: u32 = 1 << 15;
const END_WRONG: u32 = 1 << 18;
const PROTECTED: u32 = 1 << 13;

/// What the description says of a frame's keys. The program must not pass on what came in the
/// clear or with others' keys, but if it says so, the frame is not for anybody.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Protection {
    /// It does not say enough, or says two things.
    Unknown,
    Good,
    Refused,
}
pub fn protection(ordinary: bool, attention: u32, mpdu: u32, msdu: u32, end: u32) -> Protection {
    use Protection::*;
    let odd = NO_PEER | NO_DATA | PIECE | OVERFLOW | LENGTH | WRONG_SUM;
    let whole = end & (FIRST | LAST | END_WRONG) == FIRST | LAST;
    // The frame is as it came through the air (1), not as Ethernet.
    if !ordinary || attention & (DONE | odd) != DONE || !whole || msdu >> 8 & 3 != 1 {
        return Unknown;
    }
    let in_clear = attention & IN_CLEAR != 0;
    match (mpdu >> 28, mpdu & PROTECTED != 0) {
        (11.., _) => Unknown,
        // Its key's kind is 7: none.
        (7, false) => Refused,
        (_, false) => if in_clear { Refused } else { Unknown },
        (7, true) => Unknown,
        (_, true) if in_clear => Unknown,
        (6, true) if attention & NOT_READ != 0 => Refused,
        (6, true) if attention & WRONG_CODE != 0 => Unknown,
        (6, true) => Good,
        _ => Refused,
    }
}

/// A frame in one of the buffers.
pub struct Frame {
    at: usize,
    pub bytes: usize,
    ordinary: bool,
    attention: u32,
}
impl Frame {
    /// Its first bytes.
    pub fn begin(&self) -> [u8; 36] {
        let mut begin = [0; 36];
        load(rings::bytes(self.at + 4 * FRAME, 36), &mut begin);
        begin
    }
    pub fn load(&self, from: usize, to: &mut [u8]) {
        load(rings::bytes(self.at + 4 * FRAME + from, to.len()), to);
    }
    fn protection(&self) -> Protection {
        let word = |i: usize| rings::word(self.at + 4 * i);
        let what = if self.ordinary && self.attention & DONE != 0 {
            protection(true, self.attention, word(MPDU), word(MSDU + 2), word(END + 4))
        } else {
            Protection::Unknown
        };
        let wifi = &page().wifi;
        let all = match what {
            Protection::Unknown => &wifi.rx_wpa2_unclassified,
            Protection::Good => &wifi.rx_wpa2_ccmp_confirmed,
            Protection::Refused => &wifi.rx_wpa2_rejected,
        };
        all.set(all.get().saturating_add(1));
        what
    }
}
