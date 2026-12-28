//! The pages open apps' sockets have in common with the network bridge ("NET2"), as Radio sees
//! them. runtime/open/net.rs has the other side; tools/test_net_layout.py checks that the two and
//! the emulator's relay agree.
//!
//! Page 0 says what is served: words 0-5 (`MAGIC` and what follows it), and from byte 0x40 the
//! system VPN's mailboxes (tunnel.rs). From page 1 a header of 512 bytes for each slot: 16 words,
//! a name of up to 253 bytes and its NUL from byte 64, and the word `PENDING`. Then the rings: a
//! send ring and after it a receive ring for each slot, the first few slots' from 0x5000 and the
//! rest from 0x43000 (the Bluetooth pages sit between the two runs).
//!
//! Each word has one writer. The runtime's: `COMMAND_SEQ`, `COMMAND`, `ADDRESS`, `PORT`,
//! `TX_HEAD` (queued to send in all), `RX_TAIL` (read in all), `SHUT`, `OWNER` and the name.
//! Radio's: the rest. A command is taken when `DONE_SEQ` follows `COMMAND_SEQ`; until then
//! Radio's words are the slot's previous use's, and the runtime reads nothing from the ring.
//!
//! A datagram in a ring is a u16 with the length of what follows, the other computer's address
//! (u32) and port (u16), the length of a name (u8) and the name, then the payload, all of it
//! little-endian. A name comes only from an app: it is resolved instead of the address.
use core::sync::atomic::{fence, AtomicU32, Ordering};

pub const MAGIC: u32 = 0x3254_454e;
pub const SLOTS: usize = 32;
const HEADERS: usize = 0x1000;
const HEADER: usize = 512;
/// Where a header's name is, and its room.
const NAME_AT: usize = 64;
pub const NAME: usize = 256;
const RINGS_A: usize = 0x5000;
const RINGS_B: usize = 0x4_3000;

// Page 0's words.
pub const ONLINE: usize = 1;
pub const SERVED: usize = 2;
pub const TX_BYTES: usize = 3;
pub const RX_BYTES: usize = 4;
/// How much of the pages the supervisor mapped, by its word.
pub const EXTENT: usize = 5;
/// What a supervisor mapped that says nothing: 49 pages.
const LEGACY_EXTENT: usize = 0x3_1000;
/// Where the VPN's part of page 0 begins, in bytes.
const VPN: usize = 0x40;

// A header's words.
pub const COMMAND_SEQ: usize = 0;
pub const COMMAND: usize = 1;
pub const DONE_SEQ: usize = 2;
pub const STATE: usize = 3;
pub const ERROR: usize = 4;
pub const ADDRESS: usize = 5;
pub const PORT: usize = 6;
pub const TX_HEAD: usize = 7;
pub const TX_TAIL: usize = 8;
pub const RX_HEAD: usize = 9;
pub const RX_TAIL: usize = 10;
pub const SHUT: usize = 11;
/// The socket's own port and address; of an accepted connection, the other side's.
pub const LOCAL_PORT: usize = 12;
pub const LOCAL_IP: usize = 13;
/// Who the socket is for: 0 the runtime itself, else an app.
pub const OWNER: usize = 14;
/// Connections that wait for an accept.
pub const WAITING: usize = 15;
/// Something was sent that the other side has not confirmed.
pub const PENDING: usize = (NAME_AT + NAME) / 4;

pub const CMD_CONNECT: u32 = 1;
pub const CMD_CLOSE: u32 = 2;
pub const CMD_UDP: u32 = 3;
pub const CMD_LISTEN: u32 = 4;
pub const CMD_ACCEPT: u32 = 5;

pub const IDLE: u32 = 0;
pub const CONNECTING: u32 = 1;
pub const OPEN: u32 = 2;
pub const PEER_CLOSED: u32 = 3;
pub const FAILED: u32 = 4;

/// How the pages are divided on a board.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Layout {
    pub tx: usize,
    pub rx: usize,
    /// Slots whose rings are in the first run.
    pub first: usize,
    /// The most a supervisor maps.
    pub most: usize,
}
/// The Moto G Pure's (`wide_sockets` in net.rs).
pub const PURE: Layout = Layout { tx: 8192, rx: 65536, first: 3, most: 0x30_0000 };
/// The Moto G Play's (`fogona_wide_sockets`).
pub const PLAY: Layout = Layout { tx: 65536, rx: 262_144, first: 0, most: 0x100_0000 };

impl Layout {
    const fn rings(&self, slot: usize) -> usize {
        let each = self.tx + self.rx;
        if slot < self.first { RINGS_A + slot * each } else { RINGS_B + (slot - self.first) * each }
    }
    /// The slots that lie wholly inside the bytes a supervisor says it mapped.
    pub fn slots(&self, extent: u32) -> usize {
        let extent = extent as usize;
        let said = extent % 0x1000 == 0 && (LEGACY_EXTENT..=self.most).contains(&extent);
        let extent = if said { extent } else { LEGACY_EXTENT };
        (0..SLOTS).take_while(|slot| self.rings(*slot) + self.tx + self.rx <= extent).count()
    }
}

#[derive(Clone, Copy)]
pub struct Page {
    base: *mut u8,
    pub layout: Layout,
}

impl Page {
    /// # Safety
    /// From `base`, at a page's boundary, as many bytes as word `EXTENT` says are there for as
    /// long as the program runs, and nobody has them but the bridge.
    pub const unsafe fn new(base: *mut u8, layout: Layout) -> Self {
        Self { base, layout }
    }
    /// The word at this byte.
    pub fn at(&self, byte: usize) -> &AtomicU32 {
        assert!(byte % 4 == 0 && byte < RINGS_A);
        // SAFETY: it is inside the first pages, which every supervisor maps (`new`), and both
        // sides use it as one aligned word.
        unsafe { AtomicU32::from_ptr(self.base.add(byte).cast()) }
    }
    pub fn word(&self, word: usize) -> u32 {
        self.at(word * 4).load(Ordering::Acquire)
    }
    pub fn set_word(&self, word: usize, value: u32) {
        self.at(word * 4).store(value, Ordering::Release);
    }
    pub fn get(&self, slot: usize, word: usize) -> u32 {
        self.word((HEADERS + slot * HEADER) / 4 + word)
    }
    pub fn set(&self, slot: usize, word: usize, value: u32) {
        self.set_word((HEADERS + slot * HEADER) / 4 + word, value);
    }
    /// Bytes of the first pages (a name, a mailbox).
    pub fn read(&self, byte: usize, to: &mut [u8]) {
        assert!(byte + to.len() <= RINGS_A);
        // SAFETY: inside the first pages, as above.
        unsafe { self.base.add(byte).copy_to_nonoverlapping(to.as_mut_ptr(), to.len()) }
    }
    pub fn write(&self, byte: usize, bytes: &[u8]) {
        assert!(byte + bytes.len() <= RINGS_A);
        // SAFETY: as in `read`.
        unsafe { self.base.add(byte).copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) }
    }
    /// A slot's name; nothing if it has none.
    pub fn name<'a>(&self, slot: usize, room: &'a mut [u8; NAME]) -> &'a [u8] {
        self.read(HEADERS + slot * HEADER + NAME_AT, room);
        let end = room[..NAME - 1].iter().position(|byte| *byte == 0).unwrap_or(NAME - 1);
        &room[..end]
    }

    /// The runtime has given the slot another command since Radio last took one: what its send
    /// ring holds may be the next use's. What was read from the ring before this is asked was the
    /// present use's if the answer is no: the serial changes before anything of the next is queued.
    pub fn superseded(&self, slot: usize) -> bool {
        fence(Ordering::Acquire);
        self.get(slot, COMMAND_SEQ) != self.get(slot, DONE_SEQ)
    }
    /// Copy out of a slot's send ring, from this place in the stream.
    pub fn from_ring(&self, slot: usize, from: u32, to: &mut [u8]) {
        let (ring, size) = (self.layout.rings(slot), self.layout.tx);
        let at = from as usize % size;
        let first = to.len().min(size - at);
        assert!(slot < SLOTS && to.len() <= size);
        // SAFETY: the slot is one of those served, so its rings are mapped (`slots`).
        unsafe {
            self.base.add(ring + at).copy_to_nonoverlapping(to.as_mut_ptr(), first);
            self.base.add(ring).copy_to_nonoverlapping(to.as_mut_ptr().add(first), to.len() - first);
        }
    }
    /// Copy into a slot's receive ring.
    pub fn to_ring(&self, slot: usize, from: u32, bytes: &[u8]) {
        let (ring, size) = (self.layout.rings(slot) + self.layout.tx, self.layout.rx);
        let at = from as usize % size;
        let first = bytes.len().min(size - at);
        assert!(slot < SLOTS && bytes.len() <= size);
        // SAFETY: as in `from_ring`.
        unsafe {
            self.base.add(ring + at).copy_from_nonoverlapping(bytes.as_ptr(), first);
            self.base.add(ring).copy_from_nonoverlapping(bytes.as_ptr().add(first), bytes.len() - first);
        }
    }
    /// How much a slot's receive ring takes now.
    pub fn room(&self, slot: usize) -> usize {
        let held = self.get(slot, RX_HEAD).wrapping_sub(self.get(slot, RX_TAIL)) as usize;
        self.layout.rx.saturating_sub(held)
    }

    /// Say what is served, unless it is said already: how many slots.
    pub fn begin(&self) -> usize {
        let extent = self.word(EXTENT);
        let slots = self.layout.slots(extent);
        if self.word(0) != MAGIC || self.word(SERVED) as usize != slots {
            // The VPN keeps the mode it was last told, and what was done, when Radio starts again.
            (0..VPN / 4).chain(HEADERS / 4..(HEADERS + SLOTS * HEADER) / 4).for_each(|word| self.set_word(word, 0));
            let served = [(EXTENT, extent), (SERVED, slots as u32), (TX_BYTES, self.layout.tx as u32), (RX_BYTES, self.layout.rx as u32)];
            served.into_iter().chain([(0, MAGIC)]).for_each(|(word, value)| self.set_word(word, value));
        }
        slots
    }
}
