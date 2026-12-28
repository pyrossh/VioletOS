//! GLINK: two queues in the shared memory, one to another processor and one from it, and channels
//! on them. Nothing here trusts what the other side writes.
#![allow(dead_code)]
use super::machine::{barrier, get, put};
use super::smem::Item;

// What a message is about.
pub const VERSION: u32 = 0;
pub const VERSION_TAKEN: u32 = 1;
pub const OPEN: u32 = 2;
pub const CLOSE: u32 = 3;
pub const OPENED: u32 = 4;
/// Room for messages: how long, and a number for it.
pub const OFFERS: u32 = 5;
pub const DONE: u32 = 6;
pub const ASK_OFFER: u32 = 7;
pub const OFFER_ANSWER: u32 = 8;
pub const DATA: u32 = 9;
pub const CLOSED: u32 = 11;
pub const MORE_DATA: u32 = 12;
pub const RING_WHEN_READ: u32 = 13;
/// And the room is offered again.
pub const DONE_AGAIN: u32 = 14;
pub const SIGNALS: u32 = 15;

/// Let another processor know that there is something for it.
pub fn ring(bit: u32) {
    barrier();
    put(0x0f11_1008, 1 << bit);
    barrier();
}

#[derive(Clone, Copy)]
pub struct Queues {
    /// Two words for this side's queue and two for the other side's: how far it is read and written.
    pub places: [usize; 2],
    pub send: Item,
    pub receive: Item,
    /// None: who sends rings, once for several messages.
    pub bell: Option<u32>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Broken {
    /// Where the queues are read and written makes no sense.
    Places,
    Message,
}
/// A whole one, which is in the queue until it is `taken`.
#[derive(Clone, Copy)]
pub struct Message {
    pub what: u32,
    pub channel: u32,
    pub value: u32,
    /// The queue it is in, where, and how many bytes of it.
    pub queue: Item,
    at: u32,
    pub bytes: u32,
}
impl Message {
    /// Of what comes after the first two words.
    pub fn word(&self, i: u32) -> u32 {
        get(self.queue.at + ((self.at + 8 + 4 * i) % self.queue.bytes) as usize)
    }
    /// The bytes behind so many of these words.
    pub fn load(&self, skip: u32, to: &mut [u8]) {
        for (i, piece) in (skip..).zip(to.chunks_mut(4)) {
            piece.copy_from_slice(&self.word(i).to_le_bytes()[..piece.len()]);
        }
    }
    /// The name of a channel that opens.
    pub fn name(&self) -> impl Iterator<Item = u8> + '_ {
        (0..self.value & 0xffff).map(|i| (self.word(i / 4) >> (8 * (i % 4))) as u8)
    }
    /// The name of a channel that opens is this one. A zero may end it.
    pub fn names(&self, name: &str) -> bool {
        self.name().eq(name.bytes()) || self.name().eq(name.bytes().chain([0]))
    }
}

impl Queues {
    /// False if there is no room for it now.
    pub fn send(&self, what: u32, channel: u32, value: u32, body: &[u32]) -> bool {
        self.send_words(what, channel, value, body.len(), body.iter().copied())
    }
    /// How many bytes the queue still takes.
    pub fn room(&self) -> u32 {
        let (read, written, all) = (get(self.places[0]), get(self.places[0] + 4), self.send.bytes);
        if (read | written) % 8 != 0 || read >= all || written >= all {
            return 0;
        }
        if written < read { read - written } else { all - written + read }
    }
    /// The same with a body of so many words.
    pub fn send_words(&self, what: u32, channel: u32, value: u32, count: usize, body: impl Iterator<Item = u32>) -> bool {
        let (free, written, room) = (self.room(), get(self.places[0] + 4), self.send.bytes);
        let words = 2 + count.next_multiple_of(2);
        // The other side may still have to ask for a ring.
        if free < 4 * words as u32 + 16 {
            return false;
        }
        let all = [channel << 16 | what, value].into_iter().chain(body.take(count)).chain([0]);
        let mut at = written;
        for word in all.take(words) {
            put(self.send.at + at as usize, word);
            at = (at + 4) % room;
        }
        barrier();
        put(self.places[0] + 4, at);
        self.bell.into_iter().for_each(ring);
        true
    }
    /// Open a channel by a name of at most 31 letters.
    pub fn open(&self, channel: u32, name: &str) -> bool {
        let mut words = [0; 8];
        for (i, c) in name.bytes().enumerate() {
            words[i / 4] |= (c as u32) << (8 * (i % 4));
        }
        let bytes = name.len() + 1;
        self.send(OPEN, channel, bytes as u32, &words[..bytes.div_ceil(4)])
    }
    pub fn offer(&self, channel: u32, bytes: u32, number: u32) -> bool {
        self.send(OFFERS, channel, 1, &[bytes, number])
    }
    /// The next one: Ok(None) if it is not there yet.
    pub fn next(&self) -> Result<Option<Message>, Broken> {
        let queue = self.receive;
        let (at, written) = (get(self.places[1]), get(self.places[1] + 4));
        if at == written {
            return Ok(None);
        }
        if (at | written) % 8 != 0 || at >= queue.bytes || written >= queue.bytes {
            return Err(Broken::Places);
        }
        barrier();
        let there = (written + queue.bytes - at) % queue.bytes;
        let word = |i: u32| get(queue.at + ((at + 4 * i) % queue.bytes) as usize);
        let (first, value) = (word(0), word(1));
        let what = first & 0xffff;
        let bytes = match what {
            OPEN if !(1..=32).contains(&(value & 0xffff)) => return Err(Broken::Message),
            OPEN => 8 + (value & 0xffff).next_multiple_of(8),
            OFFERS if value > 256 => return Err(Broken::Message),
            OFFERS => 8 + 8 * value,
            DATA | MORE_DATA if there < 16 => return Ok(None),
            DATA | MORE_DATA if word(2) > queue.bytes - 16 => return Err(Broken::Message),
            DATA | MORE_DATA => 16 + word(2).next_multiple_of(8),
            _ => 8,
        };
        Ok((bytes <= there).then_some(Message { what, channel: first >> 16, value, queue, at, bytes }))
    }
    /// Its place in the queue is free.
    pub fn taken(&self, m: &Message) {
        barrier();
        put(self.places[1], (m.at + m.bytes) % m.queue.bytes);
        if m.what == RING_WHEN_READ {
            self.bell.into_iter().for_each(ring);
        }
    }
}

/// Room that the other side has for one message: its number for it, and how long.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Offer {
    pub number: u32,
    pub bytes: u32,
}
struct List<const N: usize>([Offer; N], usize);
impl<const N: usize> List<N> {
    fn add(&mut self, offer: Offer) {
        if let Some(place) = self.0.get_mut(self.1) {
            *place = offer;
            self.1 += 1;
        }
    }
    fn take(&mut self, wanted: impl Fn(&Offer) -> bool) -> Option<Offer> {
        let at = self.0[..self.1].iter().position(wanted)?;
        self.1 -= 1;
        self.0.swap(at, self.1);
        Some(self.0[self.1])
    }
}

/// One channel, and the other side's room for messages on it.
pub struct Channel<const N: usize> {
    /// Its number here, and the other side's number for it (0: it did not open it).
    pub ours: u32,
    pub theirs: u32,
    /// The other side has seen that it is open here.
    pub opened: bool,
    /// Room was asked for.
    pub asked: bool,
    offers: List<N>,
    /// Those with a message in them.
    used: List<N>,
}
impl<const N: usize> Channel<N> {
    pub const fn new(ours: u32) -> Self {
        let none = Offer { number: 0, bytes: 0 };
        Channel { ours, theirs: 0, opened: false, asked: false, offers: List([none; N], 0), used: List([none; N], 0) }
    }
    pub fn can_send(&self) -> bool {
        self.opened && self.theirs != 0
    }
    pub fn count(&self) -> [u32; 2] {
        [self.offers.1 as u32, self.used.1 as u32]
    }
    pub fn add(&mut self, offer: Offer) {
        self.offers.add(offer);
    }
    /// The other side offers room. What has less than `least` bytes is of no use.
    pub fn offered(&mut self, m: &Message, least: u32) -> bool {
        let before = self.offers.1;
        for i in 0..m.value {
            let offer = Offer { bytes: m.word(2 * i), number: m.word(2 * i + 1) };
            if offer.bytes >= least {
                self.offers.add(offer);
            }
        }
        self.offers.1 > before
    }
    /// It is done with a message.
    pub fn done(&mut self, m: &Message) {
        if let Some(offer) = self.used.take(|o| o.number == m.value).filter(|_| m.what == DONE_AGAIN) {
            self.offers.add(offer);
        }
    }
    /// One message, whole. False if there is no room for it now, there or in the queue.
    pub fn send(&mut self, link: &Queues, message: &[u32]) -> bool {
        let bytes = 4 * message.len() as u32;
        if self.used.1 == N {
            return false;
        }
        let Some(offer) = self.offers.take(|o| o.bytes >= bytes) else { return false };
        let words = [bytes, 0].into_iter().chain(message.iter().copied());
        let sent = link.send_words(DATA, self.ours, offer.number, 2 + message.len(), words);
        if sent { self.used.add(offer) } else { self.offers.add(offer) }
        sent
    }
    /// Ask for room if there is none and nobody asked. True if this did.
    pub fn ask(&mut self, link: &Queues, bytes: u32) -> bool {
        let ask = self.offers.1 == 0 && !self.asked && link.send(ASK_OFFER, self.ours, bytes, &[]);
        self.asked |= ask;
        ask
    }
}
