//! The hardware of the mobile data path (IPA): registers that must not be touched without its
//! clock, and four rings. It writes down what goes to the modem, and brings what comes from it.
use super::machine::load;
use super::{store, words};
use std::collections::BTreeMap;

const IPA: usize = 0x0584_0000;
const GSI: usize = 0x0580_4000;
const MEMORY: usize = 0xc698_0000;
/// Where the hardware sees that memory.
const SEEN: usize = 0x1000_0000;
/// The rings: packets to the modem, commands for the hardware itself, what has no way, and packets
/// from the modem.
const PLACES: [usize; 4] = [128, 128, 16, 128];
const SEND: usize = 0;
const COMMANDS: usize = 1;
const OTHERS: usize = 2;
const RECEIVE: usize = 3;

pub fn is_register(at: usize) -> bool {
    (IPA..IPA + 0x1_0000).contains(&at) || (GSI..GSI + 0x2_8000).contains(&at)
}
/// 64 bits that the hardware reads.
fn word(at: usize) -> u64 {
    u64::from_le_bytes(load(MEMORY + at - SEEN, 8).try_into().unwrap())
}

#[derive(Default)]
pub struct Path {
    pub clock: bool,
    registers: BTreeMap<usize, u32>,
    /// Each ring's channel and its events: 1 allocated, 2 runs.
    states: [[u32; 2]; 4],
    pub modem_channels: u32,
    /// How far each ring is read and written, and its events.
    read: [usize; 4],
    written: [usize; 4],
    events: [usize; 4],
    /// Radio rang for each so often.
    pub bells: [u32; 4],
    /// All that was written to registers, but the bells.
    pub puts: Vec<(usize, u32)>,
    /// The commands it was given: the number, and four words of each.
    pub commands: Vec<(u16, [u64; 4])>,
    /// The frames that went to the modem.
    pub frames: Vec<Vec<u8>>,
    /// It does not get on with what goes.
    pub holds: bool,
}
impl Path {
    pub fn get(&mut self, at: usize) -> u32 {
        assert!(self.clock, "a register is read without its clock: {at:#x}");
        let register = |at: usize| self.registers.get(&at).copied().unwrap_or(0);
        for i in 0..4 {
            let [channel, event] = [0x1_c000, 0x1_d000].map(|from| GSI + from + 0x80 * i);
            let ring = |place: usize| (SEEN + i * 0x1000 + place * 16) as u32;
            match at {
                _ if at == channel => return register(at) & !(15 << 20) | self.states[i][0] << 20,
                _ if at == event => return register(at) & !(15 << 20) | self.states[i][1] << 20,
                _ if at == channel + 0x10 => return ring(self.read[i]),
                _ if at == channel + 0x18 => return ring(self.written[i]),
                _ if at == event + 0x10 => return ring(self.events[i]) + 0x4000,
                _ => {}
            }
        }
        match at {
            // How much memory it has, and where; its rings' part runs.
            _ if at == IPA + 0x54 => 0x0a00_0415,
            _ if at == GSI + 0x1_f000 => 1,
            _ => register(at),
        }
    }
    pub fn put(&mut self, at: usize, v: u32) {
        assert!(self.clock, "a register is written without its clock: {at:#x}");
        const BELLS: usize = GSI + 0x1_e000;
        if (BELLS..BELLS + 0x200).contains(&at) {
            let ring = (at & 0xff) / 8;
            if at < BELLS + 0x100 && at % 8 == 0 {
                self.written[ring] = (v as usize - SEEN - ring * 0x1000) / 16;
                self.bells[ring] += 1;
                if ring == COMMANDS {
                    self.run();
                }
            }
            return;
        }
        self.puts.push((at, v));
        match at - GSI.min(at) {
            // A channel, or its events: it is there (0), it runs (1).
            0x1_f008 => self.states[v as usize & 0xff][0] = 1 + (v >> 24),
            0x1_f010 => self.states[v as usize & 0xff][1] = 1,
            // A channel for the modem.
            0x1_f018 => {
                self.modem_channels |= 1 << (v >> 5 & 31);
                self.registers.insert(GSI + 0x1_f100, 2);
            }
            0x1_f110 => _ = self.registers.insert(GSI + 0x1_f100, 0),
            _ => _ = self.registers.insert(at, v),
        }
    }
    /// The last value of one of the data path's own registers.
    pub fn now(&self, at: usize) -> Option<u32> {
        self.registers.get(&(IPA + at)).copied()
    }
    /// It is done with a place of a ring.
    fn done(&mut self, ring: usize, place: usize, bytes: usize) {
        let event = MEMORY + 0x4000 + ring * 0x1000 + self.events[ring] * 16;
        let all = [(SEEN + ring * 0x1000 + place * 16) as u64, bytes as u64 | 2 << 48 | (ring as u64) << 56];
        store(event, &all.map(u64::to_le_bytes).concat());
        self.events[ring] = (self.events[ring] + 1) % PLACES[ring];
        self.read[ring] = (place + 1) % PLACES[ring];
    }
    fn run(&mut self) {
        while self.read[COMMANDS] != self.written[COMMANDS] {
            let place = self.read[COMMANDS];
            let [at, how] = [0, 8].map(|i| word(SEEN + COMMANDS * 0x1000 + place * 16 + i));
            assert_eq!(how >> 48, 3, "a command");
            self.commands.push((how as u16, [0, 8, 16, 24].map(|i| word(at as usize + i))));
            self.read[COMMANDS] = (place + 1) % PLACES[COMMANDS];
            if how >> 41 & 1 != 0 {
                self.done(COMMANDS, place, 0);
            }
        }
    }
    pub fn act(&mut self) {
        while !self.holds && self.clock && self.states[SEND][0] == 2 && self.read[SEND] != self.written[SEND] {
            let place = self.read[SEND];
            let [at, how] = [0, 8].map(|i| word(SEEN + place * 16 + i));
            assert_eq!(how >> 32, 0x2_0200);
            self.frames.push(load(MEMORY + at as usize - SEEN, how as usize & 0xffff));
            self.done(SEND, place, 0);
        }
    }
    /// A piece comes from the modem, in the buffer behind so many that stay empty. False if there
    /// is none.
    pub fn arrive(&mut self, piece: &[u8], past: usize) -> bool {
        self.fill(RECEIVE, piece, past)
    }
    /// A piece that found no way.
    pub fn stray(&mut self, piece: &[u8]) -> bool {
        self.fill(OTHERS, piece, 0)
    }
    fn fill(&mut self, ring: usize, piece: &[u8], past: usize) -> bool {
        let ready = (self.written[ring] + PLACES[ring] - self.read[ring]) % PLACES[ring];
        if self.states[ring][0] != 2 || self.bells[ring] == 0 || ready <= past {
            return false;
        }
        let place = (self.read[ring] + past) % PLACES[ring];
        let [at, how] = [0, 8].map(|i| word(SEEN + ring * 0x1000 + place * 16 + i));
        assert_eq!(how, 0x2_0200 << 32 | 2048);
        store(MEMORY + at as usize - SEEN, piece);
        self.done(ring, place, piece.len());
        true
    }
    /// What a table in the memory holds: the first words behind its place.
    pub fn table(&self, at: u64, count: usize) -> Vec<u64> {
        assert_eq!(at & 1, 1, "a table is not in the hardware's own memory");
        let at = (at >> 7 << 3) as usize;
        (0..count).map(|i| word(at + 8 * i)).collect()
    }
    pub fn words(&self, at: u64, bytes: usize) -> Vec<u64> {
        words(&load(MEMORY + at as usize - SEEN, bytes)).chunks(2).map(|w| w[0] as u64 | (w[1] as u64) << 32).collect()
    }
}
