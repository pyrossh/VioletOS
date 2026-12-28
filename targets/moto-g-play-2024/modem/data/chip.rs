//! The modem's data path (IPA 4.2): its registers and its own memory, and how it is set up. It
//! takes packets with a header each from Radio's rings to the modem and back.
use super::super::machine;
use super::rings::{clear, put, seen, Channel, SCRATCH};
use super::{Data, Radio};

pub struct Registers(usize);
pub const IPA: Registers = Registers(0x0584_0000);
/// The part that reads and writes the rings.
pub const GSI: Registers = Registers(0x0580_4000);
impl Registers {
    pub fn get(&self, at: usize) -> u32 {
        machine::get(self.0 + at)
    }
    pub fn put(&self, at: usize, value: u32) {
        machine::put(self.0 + at, value);
        machine::barrier();
    }
    /// Wait a little until these bits are so.
    pub fn until(&self, at: usize, mask: u32, value: u32) -> bool {
        (0..10_000).any(|_| self.get(at) & mask == value)
    }
}

/// The data path's memory within its registers, and what is where in it (ipa_data-v4.2.c).
const MEMORY: usize = 0x7000;
pub const V4_FILTERS: u32 = 0x290;
pub const V6_FILTERS: u32 = 0x318;
pub const V4_ROUTES: u32 = 0x3a0;
pub const V6_ROUTES: u32 = 0x428;
pub const HEADERS: (u32, u32) = (0x4a8, 0x140);
pub const CONTEXTS: (u32, u32) = (0x5f0, 0x200);
pub const QUOTAS: (u32, u32) = (0xa50, 0x60);
pub const MODEM: (u32, u32) = (0xbf0, 0x140c);
const TABLE: u32 = 0x78;
/// Where it is if it does not say, and how much.
const USUAL_PLACE: u32 = 0x5000;
const USUAL_BYTES: u32 = 0x20a8;

/// The data path's ends, by their numbers.
pub const FROM_RADIO: u32 = 1;
pub const COMMANDS: u32 = 6;
pub const OTHERS: u32 = 8;
pub const TO_RADIO: u32 = 9;
/// Where the modem hears of packets that found no way.
const STATUS_TO_MODEM: u32 = 10;

// The registers there are for each end.
const CFG: usize = 0x808;
const NAT: usize = 0x80c;
const HDR: usize = 0x810;
const HDR_EXT: usize = 0x814;
const HDR_MASK: usize = 0x818;
const MODE: usize = 0x820;
const AGGR: usize = 0x824;
const HOL_EN: usize = 0x82c;
const DEAGGR: usize = 0x834;
const RSRC_GRP: usize = 0x838;
const SEQ: usize = 0x83c;
const STATUS: usize = 0x840;
pub fn end(number: u32, register: usize) -> usize {
    register + number as usize * 0x70
}
/// Packets have their connection's number at byte 1 of the header and their length at byte 2.
const FRAMED: u32 = 4 | 1 << 6 | 2 << 20;
const ENDS: [(u32, &[(usize, u32)]); 4] = [
    // What is said here comes out at the other end of the processor's own.
    (COMMANDS, &[(CFG, 0), (MODE, 1 | OTHERS << 4), (AGGR, 0), (HOL_EN, 0), (DEAGGR, 0), (RSRC_GRP, 0), (SEQ, 0), (STATUS, 0)]),
    (OTHERS, &[(CFG, 0), (AGGR, 0), (HOL_EN, 0), (RSRC_GRP, 0), (STATUS, 0)]),
    (
        FROM_RADIO,
        &[
            (CFG, 0),
            (NAT, 0),
            (HDR, FRAMED),
            (HDR_EXT, 1 | 1 << 1 | 1 << 3 | 2 << 10),
            (HDR_MASK, 0x00ff_0000),
            (MODE, 0),
            (AGGR, 2 | 6 << 2),
            (HOL_EN, 0),
            (DEAGGR, 0),
            (RSRC_GRP, 0),
            (SEQ, 0x806),
            (STATUS, 1 | STATUS_TO_MODEM << 1),
        ],
    ),
    (
        TO_RADIO,
        &[
            (CFG, 0),
            (HDR, FRAMED | 1 << 7 | 1 << 19),
            (HDR_EXT, 1 | 1 << 1 | 1 << 3),
            (HDR_MASK, 0xff00_0000),
            (AGGR, 0),
            (HOL_EN, 0),
            (RSRC_GRP, 0),
            (STATUS, 0),
        ],
    ),
];

const GSI_STATUS: usize = 0x1_f000;
const GSI_ERROR: usize = 0x1_f200;

/// A table's place in memory, as another table has it.
pub fn table(at: usize) -> u64 {
    seen(SCRATCH + at) >> 3 << 7 | 1
}
// In the scratch memory: a table without rules, and the ones the data path starts with.
pub const EMPTY: usize = 0x1000;
const ROUTES: usize = 0x1400;
const FILTERS: usize = 0x1500;
const USUAL_ROUTE: usize = 0x1600;

impl Data {
    /// Set the hardware up. If its rings' part does not run yet, the next call goes on with it.
    pub fn set_up(&mut self, around: &impl Radio) {
        if self.now.set_up {
            return;
        }
        if !self.now.begun {
            self.begin(around);
        }
        if GSI.get(GSI_STATUS) & 1 == 0 {
            return;
        }
        self.step(6, around);
        for (number, values) in ENDS {
            values.iter().for_each(|(register, value)| IPA.put(end(number, *register), *value));
        }

        self.step(7, around);
        // Nothing interrupts Radio: it looks by itself.
        IPA.put(0x300c, 0);
        IPA.put(0x3010, !0);
        for register in [0x180, 0x088, 0x098, 0x09c, 0x0b8, 0x0bc, 0x108, 0x120] {
            GSI.put(0x1_f000 + register, 0);
        }
        for register in [0x0a0, 0x0a4, 0x0c0, 0x110, 0x128] {
            GSI.put(0x1_f000 + register, !0);
        }
        GSI.put(GSI_ERROR, 0);

        for (i, channel) in [Channel::Send, Channel::Commands, Channel::Others, Channel::Receive].into_iter().enumerate() {
            self.step(8 + i as u8, around);
            let ring = match channel {
                Channel::Send => &mut self.sender.ring,
                Channel::Commands => &mut self.commands.ring,
                Channel::Others => &mut self.others.ring,
                Channel::Receive => &mut self.receiver.ring,
            };
            self.now.channels |= (ring.start(channel) as u32) << i;
        }
        for channel in 0..4 {
            self.now.modem_channels |= (start_for_modem(channel) as u32) << channel;
        }
        self.now.set_up = true;
        if self.now.channels != 0xf {
            return;
        }

        self.step(0xc, around);
        self.others.fill();
        self.receiver.fill();

        self.step(0xd, around);
        prepare_memory();
        self.start_tables();
        self.now.runs = true;
        around.note("ipa: hw init ok ", 1);
    }

    fn begin(&mut self, around: &impl Radio) {
        self.step(1, around);
        self.memory_register = IPA.get(0x54);

        self.step(0x20, around);
        self.bcr = IPA.get(0x1d0);
        IPA.put(0x1d0, 0);

        self.step(3, around);
        let alter = |register: usize, change: fn(u32) -> u32| IPA.put(register, change(IPA.get(register)));
        IPA.put(0x44, 1 << 28 | 1 << 29);
        alter(0x3c, |v| v | 1 << 7 | 1 << 8 | 1 << 15);
        IPA.put(0x74, 8);
        IPA.put(0x78, 12);
        // No hashed tables.
        IPA.put(0x148, 0);
        IPA.put(HASHES, 0);
        IPA.put(0x240, 256);
        // Time in half milliseconds.
        IPA.put(0x1f0, 15 << 4);
        // Drop what does not get on (PA_MASK_EN off).
        alter(0x1fc, |v| v & !(1 << 12));
        IPA.put(0x1e8, self.memory().0 + CONTEXTS.0);
        // What has no way goes to `others`.
        IPA.put(0x48, OTHERS << 1);
        // Shares of its resources: least and most.
        for (i, (least, most)) in [(3, 63), (3, 3), (10, 10), (1, 1), (5, 5)].into_iter().enumerate() {
            IPA.put(0x400 + i * 0x20, least | most << 8);
        }
        for (i, (least, most)) in [(3, 3), (1, 63)].into_iter().enumerate() {
            IPA.put(0x500 + i * 0x20, least | most << 8);
        }

        self.step(5, around);
        GSI.until(GSI_STATUS, 1, 1);
        self.now.begun = true;
        around.note("ipa: gsi_stts ", GSI.get(GSI_STATUS) as u64);
    }

    /// Where the modem finds the data path's memory, and how much it is.
    pub fn memory(&self) -> (u32, u32) {
        let (at, bytes) = (self.memory_register >> 16, self.memory_register & 0xffff);
        (if self.memory_register == 0 { USUAL_PLACE } else { at * 8 }, if bytes == 0 { USUAL_BYTES } else { bytes * 8 })
    }
    /// Where commands find something there.
    pub fn local(&self, at: u32) -> u64 {
        ((self.memory_register >> 16) * 8 + at) as u64 & 0xffff
    }

    /// The first tables: every packet from the modem goes to Radio, and nothing is filtered.
    fn start_tables(&mut self) {
        clear(SCRATCH, 0x3000);
        put(SCRATCH + USUAL_ROUTE, &[0x20 | (TO_RADIO as u64) << 16 | 1 << 47]);
        put(SCRATCH + ROUTES, &[table(EMPTY); 15]);
        put(SCRATCH + ROUTES + 8 * 8, &[table(USUAL_ROUTE)]);
        // The ends that filter, a bit each, and a table for each.
        put(SCRATCH + FILTERS, &[0x9b << 1]);
        put(SCRATCH + FILTERS + 8, &[table(EMPTY); 5]);

        let (at, bytes) = HEADERS;
        put(SCRATCH, &[seen(SCRATCH + EMPTY), bytes as u64 | self.local(at) << 12]);
        let tables = [
            (7, V4_ROUTES, TABLE, ROUTES),
            (8, V6_ROUTES, TABLE, ROUTES),
            (3, V4_FILTERS, 48, FILTERS),
            (4, V6_FILTERS, 48, FILTERS),
        ];
        let mut commands = [(9, 0); 5];
        for (i, (command, to, bytes, from)) in tables.into_iter().enumerate() {
            let at = (i + 1) * 0x20;
            put(SCRATCH + at, &[0, (bytes as u64) << 28 | self.local(to) << 40, seen(SCRATCH + from)]);
            commands[i + 1] = (command, at);
        }
        self.commands.run(&commands);
    }

    /// Look at the hardware for the diagnosis.
    pub fn look(&mut self) {
        let error = GSI.get(GSI_ERROR) & 0xffff;
        let (response, state, interrupts) = (IPA.get(MEMORY + 0xc) & 15, IPA.get(MEMORY + 0x1c) & 15, IPA.get(0x3008) & 0xff);
        self.seen.errors = error | response << 16 | state << 20 | interrupts << 24;
        (self.seen.places, self.seen.states) = ([0; 4], 0);
        let rings = [&self.sender.ring, &self.commands.ring, &self.others.ring, &self.receiver.ring];
        for (i, ring) in rings.into_iter().enumerate() {
            let (places, [channel, event]) = ring.look();
            for (word, place) in self.seen.places.iter_mut().zip(places) {
                *word |= place << (i * 8);
            }
            self.seen.states |= channel << (i * 4) | event << (16 + i * 4);
        }
    }
}
/// A register's number for the command that writes it: which tables to read again.
pub const HASHES: usize = 0x14c;

/// This version of the hardware wants the modem's channels made here, before the modem starts.
fn start_for_modem(channel: u32) -> bool {
    const ENABLED: usize = 0x1_f108;
    const HAPPENED: usize = 0x1_f100;
    const TAKEN: usize = 0x1_f110;
    const SCRATCH: usize = 0x1_f400;
    const COMMAND: usize = 0x1_f018;
    const DONE: u32 = 2;
    let enabled = GSI.get(ENABLED);
    GSI.put(ENABLED, enabled | DONE);
    GSI.put(TAKEN, DONE);
    GSI.put(SCRATCH, GSI.get(SCRATCH) & !0xe0);
    GSI.put(COMMAND, 2 | channel << 5 | 1 << 10);
    let done = GSI.until(HAPPENED, DONE, DONE);
    if done {
        GSI.put(TAKEN, DONE);
    }
    GSI.put(ENABLED, enabled);
    done
}

/// The modem checks the marks between the parts before it uses them.
fn prepare_memory() {
    const MARK: u32 = 0xdead_beef;
    let fill = |from: u32, words: u32, value: u32| (0..words).for_each(|i| IPA.put(MEMORY + (from + i * 4) as usize, value));
    let tables = [V4_FILTERS, V6_FILTERS, V4_ROUTES, V6_ROUTES].map(|at| (at, TABLE));
    let rest = [HEADERS, CONTEXTS, (0x7f0, 0x200), (0x9f8, 0x50), QUOTAS, MODEM];
    tables.iter().chain(&rest).for_each(|(at, bytes)| fill(*at, bytes / 4, 0));
    for before in [0x288, 0x290, 0x310, 0x318, 0x398, 0x3a0, 0x420, 0x428, 0x4a8, 0x5f0, 0x9f8, 0xa50] {
        fill(before - 8, 2, MARK);
    }
    fill(0x2000 - 4, 1, MARK);
}
