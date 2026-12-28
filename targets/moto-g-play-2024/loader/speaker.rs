//! The two amplifiers (AW88261) on their bus, and the pins their sound comes over. They stay muted
//! until something plays.
use super::console::line;
use super::ext4::le16;
use super::machine::{get, put};
use super::payload;
#[path = "../amplifier.rs"]
#[allow(dead_code)] // Power lets them play
mod amplifier;
#[path = "../se2.rs"]
mod se2;
use amplifier::change;

const BUS: se2::Bus = se2::Bus { sda: 0x0050_6000, scl: 0x0050_7000, branch: 0x0141_f3a4, vote: 0x0147_900c, engine: 0x04a8_8000 };
const RIGHT: u8 = 0x34;
const LEFT: u8 = 0x35;

fn read(address: u8, register: u8) -> Option<u16> {
    BUS.word(address, register).map(u16::swap_bytes)
}
fn write(address: u8, register: u8, value: u16) -> bool {
    BUS.write_be_word(address, register, value)
}

/// Which chips are there.
pub fn log() {
    for address in [RIGHT, LEFT] {
        line("speaker: I2C address ", address as u64);
        for (register, what) in [(0, "speaker: amplifier ID "), (1, "speaker: system status ")] {
            line(what, BUS.configure().then(|| read(address, register)).flatten().map_or(!0, |v| v as u32) as u64);
        }
    }
}

fn settings(address: u8) -> &'static [u8] {
    if address == LEFT {
        payload::left_speaker()
    } else {
        payload::right_speaker()
    }
}
/// How the factory set this phone's speakers for music, muted, and this chip's own correction.
fn configure(address: u8) -> bool {
    if !read(address, 4).is_some_and(|v| v & 3 == 3) {
        return false;
    }
    let good = settings(address).chunks_exact(4).all(|pair| {
        let (register, value) = (le16(pair, 0) as u8, le16(pair, 2));
        let value = match register {
            4 => value | 0x4103,    // off
            8 => value & !(1 << 6), // it tells nothing back
            0x50 => return true,    // below
            _ => value,
        };
        write(address, register, value)
    });
    // Ten bits with a sign, of each twice.
    let trim = |a, b| Some((((read(address, a)? & read(address, b)?) << 6) as i16 as i32) >> 6);
    let (true, Some(current), Some(voltage)) = (good, trim(0x78, 0x7c), trim(0x79, 0x7d)) else { return false };
    let Ok(correction) = u16::try_from(8192 * (1000 + current) / (1000 + voltage)) else { return false };
    write(address, 0x50, correction) && read(address, 0x50) == Some(correction)
}

/// Whether it hears the sound's clock: its state, while it is muted.
fn clock(address: u8) -> Option<u16> {
    if !BUS.configure() || read(address, 0)? != 0x2113 || !configure(address) {
        return None;
    }
    let before = read(address, 4).filter(|v| v & 3 == 3)?;
    let mut state = None;
    if write(address, 4, (before | 0x102) & !1) {
        (0..100).any(|_| {
            state = read(address, 1).or(state);
            hears(state)
        });
    }
    let restored = write(address, 4, before) && read(address, 4) == Some(before);
    state.filter(|_| restored)
}
fn hears(state: Option<u16>) -> bool {
    state.is_some_and(|v| v & 0x11 == 0x11)
}
/// Both do.
pub fn clocks_run() -> bool {
    let both = [LEFT, RIGHT].map(clock);
    for (what, state) in ["speaker: left running clock status ", "speaker: right running clock status "].into_iter().zip(both) {
        line(what, state.map_or(!0, |v| v as u32) as u64);
    }
    both.into_iter().all(hears)
}

pub fn silence() {
    for address in [RIGHT, LEFT] {
        change(address, 4, 0x4103, 0x4103);
        change(address, 8, 1 << 6, 0);
    }
}

/// The sound's pins are the audio DSP's, and have registers of their own.
const fn pin(number: usize) -> usize {
    0x0a7c_0000 + 4096 * number
}
/// The four pins to the amplifiers, as the bootloader left them. They can be set only while the
/// audio DSP keeps their part of the chip on.
pub struct Pins([u32; 4]);
impl Pins {
    fn set(to: [u32; 4]) -> u32 {
        (0..4).fold(0, |good, i| {
            put(pin(6 + i), to[i]);
            good | ((get(pin(6 + i)) == to[i]) as u32) << i
        })
    }
    /// They carry sound from now on: 8 mA, and no pull.
    pub fn take() -> Self {
        let before = [6, 7, 8, 9].map(|i| get(pin(i)));
        line("speaker: pin configuration ", Self::set(before.map(|v| v & !0x3ff | 1 << 9 | 3 << 6 | 2 << 2)) as u64);
        Pins(before)
    }
    pub fn give_back(self) {
        line("speaker: restored pins ", Self::set(self.0) as u64);
    }
}
