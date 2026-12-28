//! The queues to the modem, in memory that both see (GLINK), and the one channel on them that
//! carries everybody's packets, "IPCRTR". The modem says for how many packets it has room, and
//! this side for eight.
use super::packets::{self, KIND_DATA};
use super::queues::*;
use super::report::note;
use super::smem::{locked, Heap, Item};
use super::{machine, Address};

/// The items in the memory: where the queues are read and written, theirs and ours.
const PLACES: u32 = 478;
const SENT: u32 = 479;
const RECEIVED: u32 = 480;
const QUEUE: u32 = 16384;
const BELL: u32 = 12;

const NAME: &str = "IPCRTR";
/// The channel's number on this side.
const OURS: u32 = 1;
/// The longest packet, and how many of them the modem may send before it hears that one is read.
pub const LONGEST: usize = 8192;
pub const ROOMS: u32 = 8;

/// Room for a packet that the modem has: its number, for how long a one (0: there is none), and
/// whether nothing is in it.
#[derive(Clone, Copy)]
struct Room {
    number: u32,
    bytes: u32,
    free: bool,
}
/// What the page tells of the link.
pub struct Counts {
    /// A packet found no room at the modem, or none in the queue.
    pub no_room: bool,
    pub full: bool,
    /// Channels that the modem opened for others, and the name of the first.
    pub others: u32,
    pub other: super::text::Text<15>,
}
pub struct Link {
    heap: Option<Heap>,
    queues: Queues,
    /// The modem's number for the channel.
    theirs: u32,
    rooms: [Room; 64],
    /// It was asked for more room.
    asked: bool,
    /// Its channel for telling of restarts.
    restarts: Option<u32>,
    /// While several packets go: how far the queue was written, and whether the modem wants a ring.
    waits: Option<u32>,
    wanted: bool,
    /// The channel is open.
    runs: bool,
    pub counts: Counts,
}
impl Link {
    pub const NEW: Self = Link {
        heap: None,
        queues: Queues { places: [0; 2], send: Item { at: 0, bytes: 0 }, receive: Item { at: 0, bytes: 0 }, bell: Some(BELL) },
        theirs: 0,
        rooms: [Room { number: 0, bytes: 0, free: false }; 64],
        asked: false,
        restarts: None,
        waits: None,
        wanted: false,
        runs: false,
        counts: Counts { no_room: false, full: false, others: 0, other: super::text::Text::EMPTY },
    };
    /// The heap that the modem and this side share, and in it the item with this side's signals.
    /// The queues' items are made with it: the modem looks for them once it hears of the signals.
    pub fn begin(&mut self, signals: (u32, u32)) -> Option<Item> {
        let Ok(heap) = Heap::open(|of| matches!(of, 1 | 0x1_0000)) else {
            note("modem: SMEM partition unavailable ", 0);
            return None;
        };
        let items = locked(|| {
            let own = |(number, bytes)| heap.own(number, bytes);
            Some((own(signals)?, own((PLACES, 32))?, own((SENT, QUEUE))?))
        });
        let Some((signals, places, send)) = items.flatten() else {
            note("modem: cannot reserve SMEM queues ", 0);
            return None;
        };
        // Four words: this side's queue is read up to the first and written up to the second.
        self.queues = Queues { places: [places.at, places.at + 8], send, ..self.queues };
        self.heap = Some(heap);
        Some(signals)
    }
    /// Something else in the same heap.
    pub fn item(&self, number: u32) -> Option<Item> {
        self.heap.as_ref()?.find(number).ok()?
    }
    /// Open the channel. The modem makes its queue meanwhile.
    pub fn open(&mut self) -> bool {
        machine::put(self.queues.places[0] + 4, 0);
        machine::put(self.queues.places[1], 0);
        if !self.queues.send(VERSION, 1, 0, &[]) {
            note("modem: cannot send GLINK version ", 0);
            return false;
        }
        let (mut asked, mut opened) = (false, false);
        let end = machine::ticks() + 3 * machine::frequency();
        while machine::ticks() < end {
            machine::nap();
            let m = match self.next() {
                Ok(Some(m)) => m,
                Err(Broken::Message) => {
                    note("modem: GLINK message without end ", 0);
                    return false;
                }
                _ => continue,
            };
            let link = self.queues;
            let done = match m.what {
                VERSION if m.channel == 1 => link.send(VERSION_TAKEN, 1, 0, &[]),
                VERSION_TAKEN if m.channel == 1 => {
                    asked = asked || link.open(OURS, NAME);
                    asked
                }
                OPEN if m.channel != 0 && m.names(NAME) => {
                    let done = link.send(OPENED, m.channel, 0, &[]);
                    if done {
                        self.theirs = m.channel;
                    }
                    done
                }
                OPEN if m.channel != 0 => {
                    self.other(&m);
                    true
                }
                OPENED if m.channel == OURS && asked => {
                    opened = true;
                    true
                }
                RING_WHEN_READ => true,
                _ => {
                    note("modem: GLINK paused at command ", (m.channel << 16 | m.what) as u64);
                    return false;
                }
            };
            if done {
                self.queues.taken(&m);
            }
            if opened && self.theirs != 0 {
                note("modem: IPCRTR open, modem channel ", self.theirs as u64);
                self.runs = (1..=ROOMS).all(|number| self.offer(number));
                return self.runs;
            }
        }
        note("modem: GLINK timeout, peer SMP2P bytes ", self.item(super::signals::THEIRS).map_or(0, |item| item.bytes) as u64);
        false
    }
    pub fn runs(&self) -> bool {
        self.runs
    }
    pub fn close(&mut self) {
        self.runs = false;
    }

    /// What comes next, if it is there. It stays in the queue until it is `taken`.
    pub fn next(&mut self) -> Result<Option<Message>, Broken> {
        if self.queues.receive.bytes == 0 {
            let Some(item) = self.item(RECEIVED).filter(|item| item.bytes >= 16 && item.bytes % 8 == 0) else {
                return Ok(None);
            };
            self.queues.receive = item;
        }
        self.queues.next()
    }
    pub fn taken(&mut self, m: &Message) {
        self.queues.taken(m);
        self.wanted |= m.what == RING_WHEN_READ;
    }
    /// It is about the channel.
    pub fn is_ours(&self, m: &Message) -> bool {
        m.channel == self.theirs
    }
    pub fn is_restarts(&self, m: &Message) -> bool {
        self.restarts == Some(m.channel)
    }
    /// Another channel opens. Nobody here talks on one, but of a restart the modem wants to tell.
    pub fn other(&mut self, m: &Message) {
        if m.names("glink_ssr") {
            self.restarts = Some(m.channel);
            self.queues.send(OPENED, m.channel, 0, &[]);
        }
        let counts = &mut self.counts;
        counts.others = counts.others.saturating_add(1).min(0xff);
        if counts.other.get().is_empty() {
            let name = m.name().take_while(|c| *c != 0).take(15);
            counts.other = super::text::Text::cut(name.map(|c| if matches!(c, b' '..=b'~') { c } else { b'.' }));
        }
    }
    pub fn closed(&self, m: &Message) -> bool {
        self.queues.send(CLOSED, m.channel, 0, &[])
    }

    /// The modem has room for more packets.
    pub fn offered(&mut self, m: &Message) {
        for i in 0..m.value {
            let bytes = m.word(2 * i);
            let new = Room { bytes, number: m.word(2 * i + 1), free: bytes != 0 };
            let same = self.rooms.iter().position(|room| room.bytes != 0 && room.number == new.number);
            if let Some(at) = same.or_else(|| self.rooms.iter().position(|room| room.bytes == 0)) {
                self.rooms[at] = new;
            }
        }
        self.asked = false;
    }
    /// It read a packet, and may have room for another there.
    pub fn read(&mut self, m: &Message) {
        if let Some(room) = self.rooms.iter_mut().find(|room| room.bytes != 0 && room.number == m.value) {
            room.free = m.what == DONE_AGAIN;
            if !room.free {
                room.bytes = 0;
            }
        }
    }
    /// It may be asked for room again.
    pub fn ask_again(&mut self) {
        self.asked = false;
    }
    /// It has no more room than this side says.
    pub fn no_more(&self) -> bool {
        self.queues.send(OFFER_ANSWER, OURS, 0, &[])
    }
    pub fn free(&self) -> u32 {
        self.rooms.iter().filter(|room| room.free).count() as u32
    }
    /// This side has read the packet in the room with this number, and then has room there again.
    pub fn done(&self, number: u32) -> bool {
        self.queues.send(DONE, OURS, number, &[])
    }
    pub fn offer(&self, number: u32) -> bool {
        self.queues.offer(OURS, LONGEST as u32, number)
    }

    /// A packet of this kind. False if it cannot go now.
    pub fn send_kind(&mut self, kind: u32, from: u32, to: Address, body: &[u8]) -> bool {
        if body.len() > LONGEST {
            return false;
        }
        let (head, words) = packets::head(kind, from, to, body.len());
        let bytes = 4 * (head.len() + words) as u32;
        // The smallest that is long enough: a long packet needs a long one.
        let fits = self.rooms.iter().enumerate().filter(|(_, room)| room.free && room.bytes >= bytes);
        let Some(at) = fits.min_by_key(|(_, room)| room.bytes).map(|(at, _)| at) else {
            self.counts.no_room = true;
            return false;
        };
        let body = body.chunks(4).map(|piece| piece.iter().rev().fold(0, |word, byte| word << 8 | *byte as u32));
        let all = [bytes, 0].into_iter().chain(head).chain(body);
        let sent = self.queues.send_words(DATA, OURS, self.rooms[at].number, 2 + head.len() + words, all);
        self.rooms[at].free = !sent;
        self.counts.full |= !sent;
        sent
    }
    pub fn send(&mut self, from: u32, to: Address, body: &[u8]) -> bool {
        self.send_kind(KIND_DATA, from, to, body)
    }
    /// The same, and if there is no room for it the modem hears that some is wanted.
    pub fn send_or_ask(&mut self, from: u32, to: Address, body: &[u8]) -> bool {
        if self.send(from, to, body) {
            return true;
        }
        let bytes = 32 + body.len().next_multiple_of(4) as u32;
        if !self.asked && !self.rooms.iter().any(|room| room.free && room.bytes >= bytes) {
            self.asked = self.queues.send(ASK_OFFER, OURS, bytes, &[]);
        }
        false
    }

    /// Ring once for all that goes until `ring`.
    pub fn wait(&mut self) {
        (self.queues.bell, self.wanted) = (None, false);
        self.waits = Some(self.written());
    }
    pub fn ring(&mut self) {
        self.queues.bell = Some(BELL);
        if self.waits.take().is_some_and(|before| before != self.written()) || self.wanted {
            ring(BELL);
        }
    }
    fn written(&self) -> u32 {
        machine::get(self.queues.places[0] + 4)
    }
}

/// A packet that comes in pieces, until it is whole.
struct Part {
    /// The room it is in; 0: none.
    number: u32,
    bytes: usize,
    there: usize,
    packet: [u8; LONGEST],
}
/// The packets that come, copied here at once: the queue is slow memory.
pub struct Inbox {
    parts: [Part; 4],
    whole: [u8; LONGEST],
    /// How many pieces came behind a first one.
    pub pieces: u32,
}
impl Inbox {
    pub const NEW: Self =
        Inbox { parts: [const { Part { number: 0, bytes: 0, there: 0, packet: [0; LONGEST] } }; 4], whole: [0; LONGEST], pieces: 0 };

    /// The packet that is whole with this one of its pieces.
    pub fn add(&mut self, m: &Message) -> Option<&[u8]> {
        let (bytes, left) = (m.word(0) as usize, m.word(1) as usize);
        let more = m.what == MORE_DATA;
        if bytes > LONGEST {
            return None;
        }
        self.pieces = self.pieces.wrapping_add(more as u32);
        let known = self.parts.iter().position(|part| part.number == m.value);
        if !more {
            if let Some(at) = known {
                self.parts[at].number = 0;
            }
            if left > LONGEST - bytes {
                return None;
            }
            if left == 0 {
                m.load(2, &mut self.whole[..bytes]);
                return Some(&self.whole[..bytes]);
            }
            let part = self.parts.iter_mut().find(|part| part.number == 0)?;
            (part.number, part.bytes, part.there) = (m.value, bytes + left, bytes);
            m.load(2, &mut part.packet[..bytes]);
            return None;
        }
        let part = &mut self.parts[known?];
        let end = part.there + bytes;
        if left > LONGEST || end + left != part.bytes {
            part.number = 0;
            return None;
        }
        m.load(2, &mut part.packet[part.there..end]);
        part.there = end;
        if left != 0 {
            return None;
        }
        part.number = 0;
        Some(&part.packet[..end])
    }
    /// What is not whole will not be.
    pub fn clear(&mut self) {
        self.parts.iter_mut().for_each(|part| part.number = 0);
    }
}
