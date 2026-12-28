//! The sound chip (WCD937x) hangs on two serial buses that belong to the audio DSP: once that has
//! turned on their clocks, the loader wakes the chip, sets up what notices headphones and the way
//! of the sound to them (services: audio_transport.c).
use super::clocks::pin;
use super::console::line;
use super::machine::{change, get, put, until, wait_us};

/// The bus the chip answers on, and the one it hears the sound on.
const ANSWERS: usize = 0x0a74_0000;
const HEARS: usize = 0x0a61_0000;

/// Every request has a number from 1 to 14, so that its answer is not taken for another's.
struct Chip(u32);
impl Chip {
    fn next(&mut self) -> u32 {
        self.0 = self.0 % 14 + 1;
        self.0
    }
    fn send(&mut self, bus: usize, device: u32, register: u32, value: u32) {
        let id = if device == 15 { 15 } else { self.next() };
        put(bus + 0x300, value << 24 | device << 20 | id << 16 | register);
        wait_us(250);
    }
    fn read(&mut self, register: u32) -> Option<u32> {
        let id = self.next();
        put(ANSWERS + 0x304, 1 << 24 | 1 << 20 | id << 16 | register);
        let mut value = None;
        until(2000, || {
            if get(ANSWERS + 0x30c) & 0x1f_0000 != 0 {
                let v = get(ANSWERS + 0x318);
                value = (v >> 8 & 15 == id).then_some(v & 255);
            }
            value.is_some()
        });
        value
    }
    fn change(&mut self, register: u32, mask: u32, value: u32) -> Option<()> {
        let old = self.read(register)?;
        let new = old & !mask | value & mask;
        if old != new {
            self.send(ANSWERS, 1, register, new);
            if (self.read(register)? ^ new) & mask != 0 {
                return None;
            }
        }
        Some(())
    }
    /// Turn it on, and what tells headphones from nothing.
    fn detector(&mut self) -> Option<()> {
        if self.read(0x3403)? != 10 {
            return None;
        }
        let (v16, v17, trim) = (self.read(0x34c0)?, self.read(0x34c1)?, self.read(0x34cd)?);
        self.change(0x3103, 0x8e, 0x80 | if v16 == 2 || v17 > 9 { trim & 14 } else { 14 })?;
        wait_us(1010);
        self.change(0x3103, 0x40, 0x40)?;
        wait_us(1010);
        for (register, mask, value) in [(0x312a, 0x10, 0), (0x3029, 0xf0, 0x80), (0x3001, 0x80, 0x80), (0x3001, 0x40, 0x40)] {
            self.change(register, mask, value)?;
        }
        wait_us(10_010);
        for (register, mask, value) in [(0x3001, 0x40, 0), (0x31b1, 31, 6), (0x3014, 0x9d, 0x9d), (0x3122, 15, 6), (0x3015, 1, 1), (0x3120, 0x83, 0x82)] {
            self.change(register, mask, value)?;
        }
        Some(())
    }
    /// The sound's way to it: both sides of the bus learn when each part of a frame comes, in the
    /// half of their registers that is not in use, and then change over to it together.
    fn ports(&mut self) -> bool {
        const NONE: u32 = 0xff;
        let half = 1 ^ get(HEARS + 0x104c) & 1;
        // 48 kHz: the sound itself, its loudness, and what saves power by it.
        for (i, [interval, period, offset, channels, last, start, stop]) in (0u32..).zip([[3, 3, 0, 1, 1, NONE, NONE], [1, 31, 0, 7, 0, 0x36, 0], [3, 31, 11, 4, 0, NONE, 1]]) {
            let chip = 0x120 + i * 256 + half * 16;
            let bus = HEARS + 0x1124 + i as usize * 256 + half as usize * 64;
            for (register, value) in [(chip, interval), (chip + 2, period), (chip + 4, offset), (chip + 5, offset), (0x103 + i * 256, channels), (chip + 8, last), (chip + 6, start), (chip + 7, stop)] {
                if value != NONE {
                    self.send(HEARS, 1, register, value);
                }
            }
            put(bus, interval << 24 | offset << 16 | offset << 8 | period);
            put(bus + 4, last);
            put(HEARS + 0x112c + i as usize * 256, channels);
            put(bus + 16, if start == NONE { 0xf0 } else { 0x63 });
            if stop != NONE {
                put(bus + 20, stop);
            }
        }
        put(HEARS + 0x101c + 64 * half as usize, 5 << 16 | 0xf);
        self.send(HEARS, 15, 0x60 + half * 16, 0xf);
        wait_us(2000);
        get(HEARS + 0x104c) & 1 == half
    }
}

/// Start one of the two buses: its clocks, its controller and the pins' hold.
fn start(clocks: usize, bus: usize, hold: usize) {
    change(clocks, 3, 3);
    change(clocks + 4, 3, 1);
    change(clocks + 8, 2, 2);
    change(clocks + 8, 1, 1);
    change(clocks + 8, 2, 0);
    change(hold, 2, 0);
    wait_us(505);
    put(bus + 0x101c, 47 << 16 | 1 << 3);
    put(bus + 0x500, 1);
    change(bus + 0x1048, 0x3e_0000, 0x3e_0000);
    for (at, v) in [(0x314, 3), (0x1044, 2), (4, 2), (4, 3)] {
        put(bus + at, v);
    }
    wait_us(35_000);
    change(bus + 0x314, 1 << 31, 1 << 31);
    line("codec: bus/state ", (bus as u64) << 32 | get(bus + 0x1090) as u64);
    line("codec: device ID ", (get(bus + 0x538) as u64) << 32 | get(bus + 0x53c) as u64);
}

/// Wake it. Bit 0: it is there, and the phone's own microphone works; bit 1: so do headphones.
pub fn wake() -> u32 {
    let reset = pin(92);
    put(reset + 4, 0);
    change(reset, 0x3ff, 1 << 9 | 7 << 6);
    wait_us(1200);
    put(reset + 4, 2);
    wait_us(5500);
    // The buses' pins: how strong, how fast, and that the data lines keep their level.
    change(0x0a95_a000, 0x3f3f, 0x3f3f);
    change(0x0a73_0000, 1, 1);
    change(0x0a73_0004, 3, 3);
    change(0x0a73_0004, 3, 1);
    change(0x0a73_0080, 2, 2);
    // The microphones' clocks.
    (0..3).for_each(|i| change(0x0a73_00d0 + 4 * i, 0xee, 0xcc));
    (0..6).for_each(|i| change(0x0a7c_0000 + 4096 * i, 0x3ff, 4 << 6 | 1 << 2 | if i % 3 != 0 { 2 } else { 0 }));
    start(0x0a60_0100, HEARS, 0x0a6a_9098);
    start(0x0a73_0000, ANSWERS, 0x0a7e_c100);
    let mut chip = Chip(0);
    let there = chip.detector().is_some();
    let works = there as u32 | if there && chip.ports() { 2 } else { 0 };
    line("codec: detector initialized ", works as u64);
    works
}
