//! Wi-Fi's own program runs on one of the modem's processors. Before it does, it asks for the
//! memory it may use, the rules of the country and the numbers of this very board, and how the two
//! sides talk later (Qualcomm's WLAN firmware service, WLFW).
use super::super::modem::{link::Link, Address};
use super::super::qmi::{u32_at, u64_at, Message, Writer, INDICATION, REQUEST, RESPONSE};
use super::super::report::note;
use super::super::shared::{load, Shared};

pub const SERVICE: u32 = 0x45;
/// This side speaks as two of Android's programs.
pub const DRIVER_PORT: u32 = 0x7001;
pub const DAEMON_PORT: u32 = 0x7002;

// The messages.
const REGISTER: u16 = 0x20;
const READY: u16 = 0x21;
const MODE: u16 = 0x22;
const PIPES: u16 = 0x23;
const ABILITIES: u16 = 0x24;
const FILE: u16 = 0x25;
const CALIBRATED: u16 = 0x26;
const MEMORY_READY: u16 = 0x2b;
const MEMORY: u16 = 0x2d;
const MEMORY_DONE: u16 = 0x2e;

/// The memory that the loader left for it.
const START: u64 = 0x5190_0000;
const BYTES: u32 = 0x10_0000;
const PIECE: usize = 6144;

/// How far it is, by the numbers that USB shows.
#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)]
#[repr(u32)]
pub enum Stage {
    New = 0,
    Registered = 2,
    MemoryKnown = 4,
    MemoryDone = 5,
    WaitsForMemory = 7,
    Daemon = 8,
    DaemonRegistered = 9,
    Files = 10,
    FilesDone = 11,
    WaitsUntilReady = 12,
    Ready = 13,
    PipesKnown = 14,
    Runs = 15,
    Failed = 16,
}
pub struct Firmware {
    pub stage: Stage,
    pub at: Option<Address>,
    /// The country's rules and the board's numbers, which it gets one after the other in pieces.
    pub files: Option<[&'static [Shared<u8>]; 2]>,
    file: usize,
    segment: usize,
    memory_ready: bool,
    transaction: u16,
    /// What was asked last, so that nothing is asked twice.
    asked: Option<(u32, usize, usize)>,
    /// Its radio was given power, or it was tried.
    powered: bool,
    piece: [u8; PIECE],
    request: [u8; PIECE + 64],
}
impl Firmware {
    pub const NEW: Self = Firmware {
        stage: Stage::New,
        at: None,
        files: None,
        file: 0,
        segment: 0,
        memory_ready: false,
        transaction: 0,
        asked: None,
        powered: false,
        piece: [0; PIECE],
        request: [0; PIECE + 64],
    };

    fn file(&self) -> &'static [Shared<u8>] {
        self.files.and_then(|files| files.get(self.file).copied()).unwrap_or_default()
    }
    /// Its next question goes out. `power` turns its radio on, once.
    pub fn poll(&mut self, link: &mut Link, power: impl FnOnce() -> bool) {
        let Some(to) = self.at else { return };
        if !core::mem::replace(&mut self.powered, true) && !power() {
            self.stage = Stage::Failed;
        }
        let what = (self.stage as u32, self.file, self.segment);
        if self.asked == Some(what) {
            return;
        }
        let Some(bytes) = self.write() else { return };
        let daemon = Stage::Daemon <= self.stage && self.stage <= Stage::FilesDone;
        let from = if daemon { DAEMON_PORT } else { DRIVER_PORT };
        let request = &self.request[..bytes];
        // The modem has room for a long one only if it is asked.
        if if bytes > 1024 { link.send_or_ask(from, to, request) } else { link.send(from, to, request) } {
            self.asked = Some(what);
            self.transaction = self.transaction.wrapping_add(1);
            note("modem: WLFW client/opcode ", (from as u64) << 32 | request[3] as u64);
        }
    }
    fn write(&mut self) -> Option<usize> {
        let id = match self.stage {
            Stage::New | Stage::Daemon => REGISTER,
            Stage::Registered => MEMORY,
            Stage::MemoryKnown => MEMORY_DONE,
            Stage::MemoryDone | Stage::DaemonRegistered => ABILITIES,
            Stage::Files => FILE,
            Stage::FilesDone => CALIBRATED,
            Stage::Ready => PIPES,
            Stage::PipesKnown => MODE,
            _ => return None,
        };
        let file = self.file();
        let m = Writer::new(&mut self.request, REQUEST, self.transaction.wrapping_add(1), id);
        match self.stage {
            Stage::New => m.value(0x10, &[1]).value(0x13, &[1]).value(0x15, b"LENK"),
            Stage::Daemon => m.value(0x10, &[1]).value(0x11, &[1]).value(0x12, &[1]).value(0x15, b"NOMD"),
            Stage::Registered => m.value(1, &START.to_le_bytes()).value(2, &BYTES.to_le_bytes()),
            Stage::Files => {
                let from = self.segment * PIECE;
                let rest = file.get(from..).filter(|rest| !rest.is_empty())?;
                let piece = &mut self.piece[..rest.len().min(PIECE)];
                load(rest, piece);
                m.value(1, &[1])
                    .value(0x10, &[0; 4])
                    .value(0x11, &(file.len() as u32).to_le_bytes())
                    .value(0x12, &(self.segment as u32).to_le_bytes())
                    .pieces(0x13, &[&(piece.len() as u16).to_le_bytes(), piece])
                    .value(0x14, &[(piece.len() == rest.len()) as u8])
                    .value(0x15, &[if self.file == 0 { 4 } else { 0 }])
            }
            Stage::FilesDone => m.value(1, &[0]),
            Stage::Ready => pipes(m),
            Stage::PipesKnown => m.value(1, &[0; 4]).value(0x10, &[0]),
            _ => m,
        }
        .finish()
    }

    /// What it says. True once it runs, and the pipes may be opened.
    pub fn hear(&mut self, from: Address, message: &[u8]) -> bool {
        let Some(m) = Message::exactly(message).filter(|_| self.at.is_some_and(|at| at.port == from.port)) else {
            return false;
        };
        if m.kind == INDICATION {
            note("modem: WLFW indication ", m.id as u64);
            self.memory_ready |= m.id == MEMORY_READY;
            if m.id == MEMORY_READY && self.stage == Stage::WaitsForMemory {
                self.stage = Stage::Daemon;
            }
            if m.id == READY && self.stage < Stage::Ready {
                self.stage = Stage::Ready;
            }
            return false;
        }
        if m.kind != RESPONSE || m.transaction != self.transaction {
            return false;
        }
        let mut values = m.values;
        let (mut result, mut memory) = (None, None);
        for (number, value) in &mut values {
            match number {
                2 if value.len() == 4 => result = u32_at(value, 0),
                3 => memory = Some(value),
                _ => {}
            }
        }
        if values.cut {
            return false;
        }
        note("modem: WLFW QMI result ", result.map_or(u32::MAX, |result| result) as u64);
        if result != Some(0) {
            self.stage = Stage::Failed;
            return false;
        }
        self.stage = match m.id {
            REGISTER if self.stage == Stage::Daemon => Stage::DaemonRegistered,
            REGISTER => Stage::Registered,
            MEMORY if memory.is_some_and(fits) => Stage::MemoryKnown,
            MEMORY => Stage::Failed,
            MEMORY_DONE => Stage::MemoryDone,
            ABILITIES if self.stage == Stage::DaemonRegistered => Stage::Files,
            ABILITIES if self.memory_ready => Stage::Daemon,
            ABILITIES => Stage::WaitsForMemory,
            FILE if (self.segment + 1) * PIECE < self.file().len() => {
                self.segment += 1;
                self.stage
            }
            FILE if self.file == 0 => {
                (self.file, self.segment) = (1, 0);
                self.stage
            }
            FILE => Stage::FilesDone,
            PIPES => Stage::PipesKnown,
            MODE => Stage::Runs,
            CALIBRATED if self.stage < Stage::Ready => Stage::WaitsUntilReady,
            _ => self.stage,
        };
        m.id == MODE
    }
}

/// The parts of the memory that it wants are within it, and apart from each other.
fn fits(list: &[u8]) -> bool {
    let Some((count @ 0..=2, list)) = list.split_first() else { return false };
    if list.len() != 13 * *count as usize {
        return false;
    }
    let end = START + BYTES as u64;
    let mut parts = [0..0, 0..0];
    for (part, value) in parts.iter_mut().zip(list.chunks(13)) {
        let (Some(from), Some(bytes)) = (u64_at(value, 0), u32_at(value, 8)) else { return false };
        let inside = (START..end).contains(&from) && bytes != 0 && bytes as u64 <= end - from;
        if !inside || (from | bytes as u64) % 4096 != 0 || value[12] > 1 {
            return false;
        }
        *part = from..from + bytes as u64;
    }
    let [a, b] = parts;
    a.is_empty() || b.is_empty() || a.end <= b.start || b.end <= a.start
}

/// What each of its twelve pipes is for: which way (1 to this side, 2 from it, 3 both, 4 within
/// the hardware), how many places its end has, the longest message, and what else it needs.
const WAYS: [[u32; 4]; 12] = [
    [2, 32, 2048, 0],
    [1, 32, 2048, 0],
    [1, 64, 2048, 0],
    [2, 32, 2048, 0],
    [2, 256, 256, 8],
    [2, 1024, 64, 8],
    [3, 32, 16384, 0],
    [4, 0, 0, 8],
    [1, 32, 2048, 0],
    [1, 32, 2048, 0],
    [1, 32, 2048, 0],
    [1, 32, 2048, 0],
];
/// Which of its services uses which pipe, from this side (2) and to it (1).
const SERVICES: [[u32; 3]; 21] = [
    [0x104, 2, 3],
    [0x104, 1, 2],
    [0x102, 2, 3],
    [0x102, 1, 2],
    [0x101, 2, 3],
    [0x101, 1, 2],
    [0x103, 2, 3],
    [0x103, 1, 2],
    [0x100, 2, 3],
    [0x100, 1, 2],
    [1, 2, 0],
    [1, 1, 2],
    [0xfe00, 2, 0],
    [0xfe00, 1, 2],
    [0x300, 2, 4],
    [0x300, 1, 1],
    [0x500, 2, 5],
    [0x301, 1, 9],
    [0x302, 1, 10],
    [0x600, 1, 11],
    [0, 0, 0],
];
/// The pipes' registers that it keeps a copy of in memory: a pipe and one of its registers.
const COPIES: [[u16; 2]; 12] =
    [[0, 0x3c], [3, 0x3c], [4, 0x3c], [5, 0x3c], [7, 0x3c], [1, 0x40], [2, 0x40], [7, 0x40], [8, 0x40], [9, 0x40], [10, 0x40], [11, 0x40]];

fn pipes(m: Writer) -> Writer {
    let ways = WAYS.iter().zip(0u32..).flat_map(|(way, i)| [i].into_iter().chain(*way)).flat_map(u32::to_le_bytes);
    let services = SERVICES.iter().flatten().copied().flat_map(u32::to_le_bytes);
    let copies = COPIES.iter().flatten().copied().flat_map(u16::to_le_bytes);
    let m = m.value(0x10, b"VioletOS");
    let m = list(m, 0x11, WAYS.len(), ways);
    let m = list(m, 0x12, SERVICES.len(), services);
    list(m, 0x13, COPIES.len(), copies)
}
fn list(m: Writer, number: u8, count: usize, bytes: impl Iterator<Item = u8>) -> Writer {
    let mut all = [0; 256];
    let mut end = 0;
    for (to, byte) in all.iter_mut().zip([count as u8].into_iter().chain(bytes)) {
        *to = byte;
        end += 1;
    }
    m.value(number, &all[..end])
}
