//! The four queues to the data path's hardware (GSI). Each is a ring of places in memory, and
//! beside it a ring where the hardware says which of them it is done with.
use super::super::{machine, shared::copy, shared::Shared};
use super::chip::GSI;

/// Radio's memory for them, and where the hardware sees it.
const MEMORY: usize = 0xc698_0000;
const SEEN: u64 = 0x1000_0000;
pub const BYTES: usize = 0x8_0000;

/// What is where in it.
const EVENTS: usize = 0x4000;
const SENT: usize = 0x8000;
const RECEIVED: usize = SENT + SEND_BUFFERS as usize * BUFFER;
pub const SCRATCH: usize = RECEIVED + 128 * BUFFER;
const OTHERS: usize = SCRATCH + 0x4000;
const _: () = assert!(OTHERS + 16 * BUFFER == BYTES);

pub const BUFFER: usize = 2048;
const SEND_BUFFERS: u16 = 88;

const TRANSFER: u32 = 2 << 16;
const COMMAND: u32 = 3 << 16;
const TOGETHER: u32 = 1;
/// Say when it is done.
const LAST: u32 = 1 << 9;

const CHANNEL: usize = 0x1_c000;
const EVENT: usize = 0x1_d000;
const BELL: usize = 0x1_e000;
const EVENT_BELL: usize = 0x1_e100;
const CHANNEL_COMMAND: usize = 0x1_f008;
const EVENT_COMMAND: usize = 0x1_f010;
const ALLOCATE: u32 = 0;
const START: u32 = 1 << 24;
/// A channel's state in its first word, and the states it gets to.
const STATE: u32 = 0xf << 20;
const ALLOCATED: u32 = 1 << 20;
const STARTED: u32 = 2 << 20;

/// The hardware's channels, each with the ring of its number.
#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(usize)]
pub enum Channel {
    /// Packets for the modem.
    Send = 0,
    /// Commands for the data path itself.
    Commands = 1,
    /// Whatever the data path has no place for.
    Others = 2,
    /// Packets from the modem.
    Receive = 3,
}

pub fn seen(at: usize) -> u64 {
    SEEN + at as u64
}
fn words() -> &'static [Shared<u64>] {
    // SAFETY: the memory is Radio's (devices.rs), and all in it is `Shared`.
    unsafe { machine::page::<[Shared<u64>; BYTES / 8]>(MEMORY) }
}
pub fn clear(at: usize, bytes: usize) {
    words()[at / 8..(at + bytes) / 8].iter().for_each(|word| word.set(0));
}
pub fn put(at: usize, values: &[u64]) {
    words()[at / 8..].iter().zip(values).for_each(|(word, value)| word.set(*value));
}

/// One piece in memory that goes by words.
#[repr(align(8))]
pub struct Piece(pub [u8; BUFFER]);
impl Piece {
    fn shared(&mut self) -> &[Shared<u8>] {
        // SAFETY: nothing else reaches it for as long, and a `Shared<u8>` is a byte.
        unsafe { &*(&raw mut self.0 as *const [Shared<u8>; BUFFER]) }
    }
}

pub struct Ring {
    channel: Channel,
    /// The next place to fill, the first one the hardware is not done with, and the next event.
    head: u16,
    tail: u16,
    event: u16,
}
impl Ring {
    /// All zeros, as everything here is until it starts: so it takes no room in the image.
    const NONE: Self = Ring { channel: Channel::Send, head: 0, tail: 0, event: 0 };
    fn places(&self) -> u16 {
        if matches!(self.channel, Channel::Others) { 16 } else { 128 }
    }
    fn after(&self, place: u16) -> u16 {
        (place + 1) % self.places()
    }
    /// From one place to another, forward.
    fn way(&self, from: u16, to: u16) -> u16 {
        (to + self.places() - from) % self.places()
    }
    /// How many places the hardware is not done with.
    pub fn busy(&self) -> u16 {
        self.way(self.tail, self.head)
    }
    fn is_busy(&self, place: u16) -> bool {
        self.way(self.tail, place) < self.busy()
    }
    fn at(&self) -> usize {
        self.channel as usize * 0x1000
    }
    fn events_at(&self) -> usize {
        EVENTS + self.at()
    }
    fn put(&mut self, address: u64, what: u16, flags: u32) {
        put(self.at() + self.head as usize * 16, &[address, (flags as u64) << 32 | what as u64]);
        self.head = self.after(self.head);
    }
    /// The hardware may look at what is new in the ring.
    pub fn ring(&self) {
        machine::barrier();
        self.point(BELL, self.at(), self.head);
    }
    /// The events up to here were read.
    fn read(&self) {
        self.point(EVENT_BELL, self.events_at(), (self.event + self.places() - 1) % self.places());
    }
    /// The hardware takes the low half as the sign.
    fn point(&self, bell: usize, ring: usize, place: u16) {
        let (bell, at) = (bell + self.channel as usize * 8, seen(ring + place as usize * 16));
        GSI.put(bell + 4, (at >> 32) as u32);
        GSI.put(bell, at as u32);
    }
    /// Where the hardware will write its next event, as it says.
    fn place(&self) -> Option<u16> {
        let at = GSI.get(EVENT + self.channel as usize * 0x80 + 0x10).checked_sub(seen(self.events_at()) as u32)?;
        Some((at / 16) as u16).filter(|_| at < self.places() as u32 * 16)
    }
    /// The next event up to `end`: the place in the ring, and how many bytes.
    fn next(&mut self, end: u16) -> Option<(u16, usize)> {
        if self.event == end {
            return None;
        }
        let event = &words()[(self.events_at() + self.event as usize * 16) / 8..][..2];
        self.event = self.after(self.event);
        let place = event[0].get().checked_sub(seen(self.at())).filter(|at| *at < self.places() as u64 * 16);
        Some((place.map_or(self.tail, |at| (at / 16) as u16), event[1].get() as u16 as usize))
    }

    /// Give the channel its rings and start it. False if the hardware does not follow.
    pub fn start(&mut self, channel: Channel) -> bool {
        *self = Ring { channel, ..Ring::NONE };
        let number = channel as usize;
        let (channel, event, bytes) = (CHANNEL + number * 0x80, EVENT + number * 0x80, self.places() as u32 * 16);
        let id = number as u32;

        GSI.put(EVENT_COMMAND, ALLOCATE | id);
        if !GSI.until(event, STATE, ALLOCATED) {
            return false;
        }
        let ring = seen(self.events_at());
        GSI.put(event, 2 | 1 << 16 | 16 << 24);
        GSI.put(event + 4, bytes);
        GSI.put(event + 8, ring as u32);
        GSI.put(event + 0xc, (ring >> 32) as u32);
        for word in [0x20, 0x24, 0x28, 0x2c, 0x30, 0x34] {
            GSI.put(event + word, 0);
        }
        self.read();

        GSI.put(CHANNEL_COMMAND, ALLOCATE | id);
        if !GSI.until(channel, STATE, ALLOCATED) {
            return false;
        }
        let ring = seen(self.at());
        let sends = matches!(self.channel, Channel::Send | Channel::Commands) as u32;
        GSI.put(channel, 2 | sends << 3 | id << 14 | 16 << 24);
        GSI.put(channel + 4, bytes);
        GSI.put(channel + 8, ring as u32);
        GSI.put(channel + 0xc, (ring >> 32) as u32);
        GSI.put(channel + 0x5c, if self.channel == Channel::Commands { 15 } else { 1 << 10 });
        // How much it may fetch ahead (ipa_data-v4.2.c), in bytes, and when it fetches more.
        let ahead = [8, 20, 6, 6][number];
        GSI.put(channel + 0x60, 0);
        GSI.put(channel + 0x64, 0);
        GSI.put(channel + 0x68, ahead * 16 << 16);
        let last = GSI.get(channel + 0x6c);
        GSI.put(channel + 0x6c, last & 0xffff | 32 << 16);

        GSI.put(CHANNEL_COMMAND, START | id);
        GSI.until(channel, STATE, STARTED)
    }

    /// For the diagnosis: how far the hardware read and may read the ring, the same of the events,
    /// and both states.
    pub fn look(&self) -> ([u32; 4], [u32; 2]) {
        let number = self.channel as usize;
        let (channel, event) = (CHANNEL + number * 0x80, EVENT + number * 0x80);
        let place = |register: usize, ring: usize| {
            let at = GSI.get(register);
            match at.checked_sub(seen(ring) as u32) {
                Some(bytes) if bytes < self.places() as u32 * 16 => bytes / 16,
                _ if at == 0 => 0xfe,
                _ => 0xff,
            }
        };
        let places = [
            place(channel + 0x10, self.at()),
            place(channel + 0x18, self.at()),
            place(event + 0x10, self.events_at()),
            place(event + 0x18, self.events_at()),
        ];
        (places, [channel, event].map(|register| GSI.get(register) >> 20 & 15))
    }
}

/// The ring of commands for the data path.
pub struct Commands {
    pub ring: Ring,
    pub done: u32,
}
impl Commands {
    pub const NEW: Self = Commands { ring: Ring::NONE, done: 0 };
    /// Have them done, one after another, and wait a little for the last. Each has a number and
    /// its words in the scratch memory. False if there is no room for them.
    pub fn run(&mut self, commands: &[(u16, usize)]) -> bool {
        if (self.ring.busy() as usize + commands.len()) >= self.ring.places() as usize {
            return false;
        }
        let before = self.ring.place();
        for (i, (number, at)) in commands.iter().enumerate() {
            self.ring.put(seen(SCRATCH + at), *number, COMMAND | if i + 1 == commands.len() { LAST } else { TOGETHER });
        }
        self.ring.ring();
        for _ in 0..100_000 {
            let now = self.ring.place();
            if now.is_some() && now != before {
                break;
            }
        }
        self.settle();
        true
    }
    pub fn settle(&mut self) {
        self.done += self.ring.settle(|_| {});
    }
}
impl Ring {
    /// Take back the places the hardware is done with. How many they are.
    fn settle(&mut self, mut done: impl FnMut(usize)) -> u32 {
        let Some(end) = self.place().filter(|end| *end != self.event) else { return 0 };
        machine::barrier();
        let mut count = 0;
        while let Some((place, _)) = self.next(end) {
            while self.is_busy(place) {
                done(self.tail as usize);
                self.tail = self.after(self.tail);
                count += 1;
            }
        }
        self.read();
        count
    }
}

/// The ring and the buffers for packets to the modem.
pub struct Sender {
    pub ring: Ring,
    /// The next buffer.
    buffer: u16,
    /// Several packets follow each other: the hardware hears of them at the end, or after some.
    pub together: bool,
    unheard: u16,
    piece: Piece,
    pub done: u32,
}
impl Sender {
    pub const NEW: Self =
        Sender { ring: Ring::NONE, buffer: 0, together: false, unheard: 0, piece: Piece([0; BUFFER]), done: 0 };
    pub fn room(&self) -> bool {
        self.ring.busy() < SEND_BUFFERS - 1
    }
    /// Where the next frame is made.
    pub fn piece(&mut self) -> &mut [u8] {
        &mut self.piece.0
    }
    /// Send as much of it. The place in the ring.
    pub fn send(&mut self, bytes: usize) -> usize {
        let (at, place) = (SENT + self.buffer as usize * BUFFER, self.ring.head as usize);
        copy(&self.piece.shared()[..bytes], machine::bytes(MEMORY + at, BUFFER));
        self.ring.put(seen(at), bytes as u16, TRANSFER | LAST);
        self.buffer = (self.buffer + 1) % SEND_BUFFERS;
        self.unheard += 1;
        if !self.together || self.unheard >= 16 {
            self.tell();
        }
        place
    }
    pub fn tell(&mut self) {
        if self.unheard > 0 {
            self.unheard = 0;
            self.ring.ring();
        }
    }
    pub fn settle(&mut self, done: impl FnMut(usize)) {
        self.done += self.ring.settle(done);
    }
}

/// A ring full of empty buffers, for the hardware to fill.
pub struct Receiver {
    pub ring: Ring,
    /// Which buffer is in which place.
    buffers: [u8; 128],
    /// The hardware may use them.
    open: bool,
    /// The events up to here are there, and so many of those were read since it was told.
    end: u16,
    unheard: u16,
    pub events: u32,
    /// Places it went past.
    pub lost: u32,
}
impl Receiver {
    pub const NEW: Self =
        Receiver { ring: Ring::NONE, buffers: [0; 128], open: false, end: 0, unheard: 0, events: 0, lost: 0 };
    fn buffer(&self, number: u8) -> usize {
        (if self.ring.channel == Channel::Others { OTHERS } else { RECEIVED }) + number as usize * BUFFER
    }
    fn give(&mut self, number: u8) {
        self.buffers[self.ring.head as usize] = number;
        self.ring.put(seen(self.buffer(number)), BUFFER as u16, TRANSFER | LAST);
    }
    /// Fill the ring. The hardware must not hear of it before the modem is ready: that restarts
    /// the phone.
    pub fn fill(&mut self) {
        (self.open, self.end, self.unheard) = (false, 0, 0);
        (0..self.ring.places() as u8 - 1).for_each(|number| self.give(number));
    }
    pub fn open(&mut self) {
        if !self.open {
            self.open = true;
            self.ring.ring();
        }
    }
    /// The next piece that arrived, if there is one: how long it is. It is copied to `piece`, if
    /// one is given and it fits, and its buffer goes back into the ring.
    pub fn next(&mut self, piece: Option<&mut Piece>) -> Option<usize> {
        if self.ring.event == self.end {
            self.end = self.ring.place()?;
            machine::barrier();
        }
        let (place, bytes) = self.ring.next(self.end)?;
        self.events += 1;
        if self.ring.is_busy(place) {
            self.lost += self.ring.way(self.ring.tail, place) as u32;
            if let Some(piece) = piece.filter(|_| bytes <= BUFFER) {
                let from = self.buffer(self.buffers[place as usize]);
                copy(&machine::bytes(MEMORY + from, BUFFER)[..bytes], piece.shared());
            }
        }
        while self.ring.is_busy(place) {
            let buffer = self.buffers[self.ring.tail as usize];
            self.ring.tail = self.ring.after(self.ring.tail);
            self.give(buffer);
        }
        self.unheard += 1;
        if self.unheard == 32 {
            self.settle();
        }
        Some(bytes)
    }
    /// The hardware may use the read events' places again, and the buffers.
    pub fn settle(&mut self) {
        if self.unheard > 0 {
            self.unheard = 0;
            self.ring.read();
            if self.open {
                self.ring.ring();
            }
        }
    }
}
