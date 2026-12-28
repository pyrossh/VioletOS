//! The sound chip's headphones and its microphone, which is the phone's own. The loader woke the
//! chip and set up its buses (loader/codec.rs).
use super::super::machine::{barrier, change, get, put, wait_us};
use super::super::wcd937x::{Chip, ANSWERS};

/// The part of the main chip that makes the sound for the headphones, and the one that takes it
/// from the microphone.
const OUT: usize = 0x0a60_0000;
const IN: usize = 0x0a62_0000;
/// Two channels.
const SIDES: [usize; 2] = [0, 1];

impl Chip {
    /// Bit 8 is set if the chip answered; bit 4: something is plugged in.
    pub fn plug(&mut self) -> u32 {
        self.read(0x3019).map_or(0, |value| 256 | value)
    }
    /// What of the headphone amplifiers it says went wrong.
    pub fn complaints(&mut self) -> u32 {
        [0x346e, 0x346f, 0x3470].into_iter().zip([0, 8, 16]).fold(0, |all, (register, at)| all | self.read(register).unwrap_or(0) << at)
    }

    /// The supply is on. False if the chip does not follow; `headphones_off` is right then too.
    pub fn headphones_on(&mut self) -> bool {
        wait_us(1000);
        for (at, mask, value) in [(0x200, 1, 1), (0x208, 7, 0), (0x20c, 63, 0x1c), (0x21c, 15, 0), (0x220, 255, 0xc0)] {
            change(OUT + at, mask, value);
        }
        for side in SIDES {
            let (path, compander) = (OUT + 0x400 + 0x80 * side, OUT + 0x800 + 0x40 * side);
            change(OUT + 0x180 + side * 8, 15, 5 + side as u32);
            change(path, 0x3f, 0x34); // muted until everything has power
            change(path + 0x40, 1, 1);
            change(path + 0x0c, 3, 3);
            change(path + 0x10, 3, 3);
            // Both writes move on to the table's next place.
            for step in LOUDNESS {
                for (at, value) in [(0x20, step & 255), (0x24, step >> 8)] {
                    put(OUT + at + side * 20, value as u32);
                    barrier();
                }
            }
            change(path + 0x34, 7, 2);
            change(compander, 3, 0);
            change(path + 4, 0x4a, 0);
            change(path + 8, 1, 0);
            change(path + 0x14, 255, 0xfa); // 6 dB less than all; Audio sets the volume
        }
        for (register, mask, value, settles_us) in POWER_UP {
            if self.change(register, mask, value).is_none() {
                return false;
            }
            wait_us(settles_us);
        }
        for at in [0x400, 0x480, 0x418, 0x498] {
            change(OUT + at, 16, 0);
        }
        true
    }
    pub fn headphones_off(&mut self) {
        SIDES.into_iter().for_each(|side| change(OUT + 0x400 + 0x80 * side, 16, 16));
        for (register, mask, value, settles_us) in [
            (0x3465, 7, 0, 0),
            (0x3466, 7, 0, 0),
            (0x3009, 0xc0, 0, 20_100),
            (0x30d2, 0x50, 0x50, 0),
            (0x3009, 0x30, 0, 0),
            (0x3008, 64, 0, 610),
            (0x3008, 128, 0, 510),
            (0x3414, 3, 0, 0),
            (0x3008, 1, 0, 0),
            (0x3408, 3, 0, 0),
            (0x3409, 11, 0, 0),
        ] {
            let _ = self.change(register, mask, value);
            wait_us(settles_us);
        }
        SIDES.into_iter().for_each(|side| change(OUT + 0x400 + 0x80 * side, 32, 0));
    }

    /// False if the chip does not follow; `microphone_off` is right then too.
    pub fn microphone_on(&mut self) -> bool {
        for (at, mask, value) in [
            (0x90, 1, 1), (0, 1, 1), (0x42c, 0x3f, 0x0a), (4, 3, 1), (0x100, 15, 1), (0x104, 3, 1), (0x404, 0x86, 0),
            (0x40c, 255, 0), (0x400, 0x3f, 0x31),
        ] {
            change(IN + at, mask, value);
        }
        let on = [
            (0x3409, 0xf0, 0xf0), (0x3408, 0x18, 0x18), (0x306c, 1, 1), (0x306f, 1, 1), (0x3072, 1, 1), (0x3022, 0xff, 0x64),
            (0x3457, 3, 2), (0x300f, 64, 64), (0x3011, 64, 64), (0x300e, 0x9f, 0x8c), (0x300f, 0xc0, 0x80), (0x3010, 128, 128),
        ]
        .into_iter()
        .all(|(register, mask, value)| self.change(register, mask, value).is_some());
        if !on || !self.microphone_port(1) {
            return false;
        }
        change(IN + 0x400, 16, 0);
        true
    }
    pub fn microphone_off(&mut self) {
        change(IN + 0x400, 0x30, 0x10);
        self.microphone_port(0);
        for (register, mask) in [(0x300e, 128), (0x300f, 128), (0x3010, 128), (0x3022, 0xc0), (0x3408, 0x18), (0x3409, 0xf0)] {
            let _ = self.change(register, mask, 0);
        }
        change(IN + 0x88, 1, 0);
    }
    /// The microphone's part of the bus's frames. Both sides learn it in the half of their
    /// registers that is not in use, and then change over to it together.
    fn microphone_port(&mut self, on: u32) -> bool {
        let half = 1 ^ get(ANSWERS + 0x104c) & 1;
        let (chip, bus) = (0x120 + half * 16, ANSWERS + 0x1124 + half as usize * 64);
        for (register, value) in [(chip, on), (chip + 2, 3), (chip + 4, 1), (chip + 5, 0), (chip + 8, 0)] {
            self.send(ANSWERS, 1, register, value);
        }
        put(bus, on << 24 | 0x103);
        put(bus + 4, 0);
        put(bus + 16, 0xf0);
        put(ANSWERS + 0x101c + half as usize * 64, if on == 1 { 0x5_000f } else { 0x2f_0008 });
        barrier();
        self.send(ANSWERS, 15, 0x60 + half * 16, if on == 1 { 15 } else { 8 });
        wait_us(2000);
        get(ANSWERS + 0x104c) & 1 == half
    }
}

/// How loud each step of the headphones' amplifiers is.
const LOUDNESS: [u16; 25] = [
    0x40, 0x4c, 0x5a, 0x6b, 0x7f, 0x97, 0xb3, 0xd5, 0xfd, 0x12d, 0x166, 0x1a7, 0x1f8, 0x257, 0x2c7, 0x34b, 0x3e9, 0x4a3, 0x57d,
    0x690, 0x7d1, 0x949, 0xb00, 0xd01, 0xf59,
];
/// Register, bits, value, and how long that takes.
const POWER_UP: [(u32, u32, u32, u64); 29] = [
    // Clocks, supply and companders.
    (0x3409, 11, 11, 0),
    (0x3408, 3, 3, 0),
    (0x3008, 1, 1, 0),
    (0x340d, 64, 0, 0),
    (0x340e, 64, 0, 0),
    (0x344e, 12, 12, 0),
    (0x30d9, 128, 0, 0),
    (0x3414, 3, 0, 0),
    (0x30d3, 0x3f, 0x26, 0),
    (0x30d6, 0x3f, 0x26, 0),
    // The voltages of the amplifiers, and then they themselves.
    (0x3008, 14, 0, 0),
    (0x30a8, 0xf0, 0x70, 0),
    (0x30af, 0xe0, 0xa0, 110),
    (0x3099, 2, 2, 0),
    (0x3098, 255, 0x1c, 0),
    (0x30a5, 0xe0, 0xe0, 0),
    (0x3008, 64, 64, 110),
    (0x30af, 0xe0, 0xe0, 510),
    (0x30c7, 255, 0xaa, 110),
    (0x3008, 128, 128, 510),
    (0x3098, 255, 0x3a, 510),
    (0x30d2, 0x50, 0, 0), // nothing pulls the plug down before they start
    (0x3009, 12, 12, 0),
    (0x3009, 0x30, 0x30, 110),
    (0x3465, 0x17, 0x13, 0),
    (0x3466, 0x17, 0x13, 0),
    (0x3009, 0xc0, 0xc0, 20_100),
    (0x313a, 2, 2, 0),
    (0x3008, 2, 2, 0),
];
