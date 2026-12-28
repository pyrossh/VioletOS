//! The pipes to Wi-Fi's program and from it (Qualcomm's copy engine). Each is a ring of places in
//! memory that both sides see, with a buffer for each place, and registers that say how far each
//! side is.
use super::super::machine::{self, barrier, get, put};
use super::super::shared::{load, Shared};

/// Radio's memory for all of Wi-Fi, and where the hardware sees it.
const MEMORY: usize = 0xc660_0000;
const SEEN: u32 = 0xa000_0000;
/// The registers of each pipe, and those for all of them behind the twelfth.
const REGISTERS: usize = 0x0ca4_0000;
const PIPE: usize = 0x1000;
const ALL: usize = REGISTERS + 0xc000;

// What is where in the memory. The rings are at the beginning, one page each.
/// The hardware writes here how far it is in each.
const READ: usize = 0xf000;
const RECEIVED: usize = 0x1_0000;
const SENT: usize = 0xd_0000;

const PLACES: usize = 16;
pub const LONGEST: usize = 4096;

// The registers of a pipe.
const SEND_RING: usize = 0x00;
const SEND_SIZE: usize = 0x08;
const RECEIVE_RING: usize = 0x0c;
const RECEIVE_SIZE: usize = 0x14;
const CONTROL: usize = 0x18;
const SEND_WRITTEN: usize = 0x3c;
const RECEIVE_WRITTEN: usize = 0x40;
const SEND_READ: usize = 0x44;
const RECEIVE_READ: usize = 0x48;
const SEND_MARK: usize = 0x4c;
const RECEIVE_MARK: usize = 0x50;

/// The pipes that bring something. Without the first two nothing goes.
const INCOMING: [usize; 4] = [1, 2, 9, 10];

/// Where something in the memory is for the hardware.
pub fn seen(at: usize) -> u32 {
    SEEN + at as u32
}
pub fn unseen(address: u32) -> Option<usize> {
    address.checked_sub(SEEN).map(|at| at as usize)
}
pub fn bytes(at: usize, count: usize) -> &'static [Shared<u8>] {
    machine::bytes(MEMORY + at, count)
}
pub fn word(at: usize) -> u32 {
    get(MEMORY + at)
}
pub fn set(at: usize, value: u32) {
    put(MEMORY + at, value);
}
pub fn clear(at: usize, count: usize) {
    (at..at + count).step_by(4).for_each(|at| set(at, 0));
}
/// A place in a ring: where the buffer is, and how long what is in it.
fn fill(pipe: usize, place: usize, address: u32, bytes: usize) {
    let at = pipe * PIPE + 16 * place;
    [address, 0, bytes as u32, 0].into_iter().enumerate().for_each(|(i, word)| set(at + 4 * i, word));
}

/// What a message is for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum To {
    /// The program itself: which of its parts are there.
    Program,
    /// Its commands.
    Commands,
    /// Packets.
    Packets,
}
impl To {
    fn pipe(self) -> usize {
        match self {
            To::Program => 0,
            To::Commands => 3,
            To::Packets => 4,
        }
    }
}
pub struct Rings {
    /// The pipes that bring something, a bit for each.
    open: u32,
    /// How far this side is in each.
    next: [usize; 12],
    /// The program's numbers for its two parts, once it said so.
    pub commands: Option<u8>,
    pub packets: Option<u8>,
}
impl Rings {
    pub const NEW: Self = Rings { open: 0, next: [0; 12], commands: None, packets: None };

    pub fn open(&mut self) {
        clear(READ, 48);
        barrier();
        put(ALL + 4, seen(READ));
        put(ALL + 8, 0);
        for pipe in [0, 1, 2, 3, 4, 9, 10] {
            machine::change(REGISTERS + pipe * PIPE + CONTROL, 1 << 19, 1 << 19);
        }
        let outgoing = [To::Program, To::Commands, To::Packets].iter().all(|to| open_outgoing(to.pipe()));
        if outgoing && INCOMING[..2].iter().all(|pipe| open_incoming(*pipe)) {
            let more = INCOMING[2..].iter().filter(|pipe| open_incoming(**pipe));
            self.open = INCOMING[..2].iter().chain(more).fold(0, |open, pipe| open | 1 << pipe);
        }
    }
    pub fn is_open(&self) -> bool {
        self.open != 0
    }

    /// False if there is no room for it now.
    pub fn send(&mut self, to: To, message: &[u32]) -> bool {
        let number = match to {
            To::Program => Some(0),
            To::Commands => self.commands,
            To::Packets => self.packets,
        };
        let Some(number) = number else { return false };
        let (pipe, bytes) = (to.pipe(), 4 * message.len());
        let registers = REGISTERS + pipe * PIPE;
        let place = self.next[pipe];
        let next = (place + 1) % PLACES;
        let read = get(registers + SEND_READ) as usize % PLACES;
        let used = (place + PLACES - read) % PLACES;
        // One command after the other. Some places for packets stay free.
        let most = match to {
            To::Program => PLACES - 2,
            To::Commands => 0,
            To::Packets => PLACES - 3,
        };
        if used > most || bytes > LONGEST - 8 {
            return false;
        }
        let at = SENT + pipe.saturating_sub(2) * 0x1_0000 + place * LONGEST;
        let head = [number as u32 | (bytes as u32) << 16, (place as u32) << 8];
        for (at, word) in (at..).step_by(4).zip(head.iter().chain(message)) {
            set(at, *word);
        }
        fill(pipe, place, seen(at), bytes + 8);
        barrier();
        put(registers + SEND_WRITTEN, next as u32);
        self.next[pipe] = next;
        true
    }

    fn waiting(&self, pipe: usize) -> usize {
        if self.open >> pipe & 1 == 0 { 0 } else { word(pipe * PIPE + 16 * self.next[pipe] + 8) as usize & 0xffff }
    }
    /// Something came.
    pub fn ready(&self) -> bool {
        INCOMING.iter().any(|pipe| self.waiting(*pipe) != 0)
    }
    /// The next message of the pipe with this number among those that bring something, copied: how
    /// long it is.
    pub fn next(&mut self, which: usize, to: &mut [u8; LONGEST]) -> Option<usize> {
        let pipe = INCOMING[which];
        let bytes = self.waiting(pipe);
        if bytes == 0 {
            return None;
        }
        barrier();
        let (place, buffer) = (self.next[pipe], buffer(pipe, self.next[pipe]));
        // One that is too long says nothing.
        let good = if bytes <= LONGEST { bytes } else { 0 };
        load(self::bytes(buffer, good), to);
        fill(pipe, place, seen(buffer), 0);
        barrier();
        put(REGISTERS + pipe * PIPE + RECEIVE_WRITTEN, place as u32);
        self.next[pipe] = (place + 1) % PLACES;
        Some(good)
    }
}
pub const PIPES: usize = INCOMING.len();

fn buffer(pipe: usize, place: usize) -> usize {
    RECEIVED + pipe * 0x1_0000 + place * LONGEST
}
fn open_outgoing(pipe: usize) -> bool {
    let at = REGISTERS + pipe * PIPE;
    if get(at + SEND_WRITTEN) != 0 || get(at + SEND_READ) != 0 {
        return false;
    }
    (0..PLACES).for_each(|place| fill(pipe, place, 0, 0));
    barrier();
    let longest = if pipe == To::Packets.pipe() { 256 } else { LONGEST as u32 };
    put(at + SEND_RING, seen(pipe * PIPE));
    put(at + SEND_RING + 4, 0);
    put(at + SEND_SIZE, PLACES as u32);
    machine::change(at + CONTROL, 0xffff, longest);
    put(at + SEND_MARK, PLACES as u32);
    barrier();
    get(at + SEND_SIZE) == PLACES as u32
}
fn open_incoming(pipe: usize) -> bool {
    let at = REGISTERS + pipe * PIPE;
    if get(at + RECEIVE_WRITTEN) != 0 || get(at + RECEIVE_READ) != 0 {
        return false;
    }
    (0..PLACES).for_each(|place| fill(pipe, place, seen(buffer(pipe, place)), 0));
    barrier();
    put(at + RECEIVE_RING, seen(pipe * PIPE));
    put(at + RECEIVE_RING + 4, 0);
    put(at + RECEIVE_SIZE, PLACES as u32);
    put(at + RECEIVE_MARK, PLACES as u32);
    put(at + RECEIVE_WRITTEN, PLACES as u32 - 1);
    barrier();
    get(at + RECEIVE_SIZE) == PLACES as u32
}
