//! The connectivity chip's power domain, which Radio asks the supervisor to switch
//! (services/radio): its power in the SPM, its bus and reset, the pins to the radio, and where
//! its processor finds the memory that belongs to it. The sequences are Motorola's kernel's. The
//! processor stays in reset until Radio has put its firmware in place.

use super::{millis, CHIP, CLOCK, GPIO, INFRA, MCU, OSCILLATOR, RESET, SPM, WATCHDOG};
use crate::registers::Registers;
use crate::ticks;

// Radio's requests.
const ON: u32 = 0x4059;
const PREPARE: u32 = 0x405a;
const RUN: u32 = 0x405b;
const OFF: u32 = 0x4054;
pub fn is_request(key: u32) -> bool {
    matches!(key, ON | PREPARE | RUN | OFF)
}

// What came of one, as Radio reports it.
const DONE: u32 = 1;
const NOT_NOW: u32 = 2;
const NO_CLOCK_CONTROL: u32 = 3;
const NO_POWER: u32 = 4;
const STILL_ON: u32 = 5;
const NO_BUS: u32 = 7;
const NO_CLOCK: u32 = 8;
const OTHER_CHIP: u32 = 9;
const NOT_ISOLATED: u32 = 10;
const OTHER_MCU: u32 = 12;
const NOT_MAPPED: u32 = 13;
const NO_MEMORY: u32 = 15;

/// The domain's power control in the SPM, and its two acknowledgements.
const CONTROL: usize = 0x32c;
const POWERED: usize = 0x180;
const POWERED_2ND: usize = 0x184;
/// The bus protection: three bits towards the chip, one from it.
const TO_CHIP: u32 = 1 << 13 | 1 << 14 | 1 << 16;
const FROM_CHIP: u32 = 1 << 18;
/// Where the processor's memory and its peripherals are for the rest of the chip.
const MAP: usize = 0x380;
const PERIPHERALS: usize = 0x388;
/// The radio's pins.
const PINS_1: (usize, u32) = (0x3f0, 0x0000_0077);
const PINS_2: (usize, u32) = (0x3e0, 0x7777_7770);

/// What was there before, and goes back at the end.
#[derive(Clone, Copy)]
struct Before {
    control: u32,
    reset: u32,
    pins_1: u32,
    pins_2: u32,
    to_chip: u32,
    from_chip: u32,
    clock_control: u32,
    // From `prepare`:
    map: u32,
    peripherals: u32,
    oscillator: u32,
    rom: u32,
    interrupt: u32,
    uart_gate: u32,
}
pub struct Domain {
    before: Before,
    pub powered: bool,
    running: bool,
    mapped: bool,
    /// The registers as the last switch on and `prepare` found them, for Radio's status.
    pub found: [u32; 7],
}
/// Radio's answer: what came of it, and what it saw of the domain, the clock and the chip.
#[derive(Default)]
pub struct Seen {
    pub result: u32,
    pub power: u32,
    pub chip: u32,
    pub clock: u32,
}

/// Bit 0 and 1: the two acknowledgements.
fn powered() -> u32 {
    SPM.get(POWERED) >> 1 & 1 | SPM.get(POWERED_2ND) & 2
}
/// Whether the bits of `mask` become `expected` within 10 ms.
pub fn comes(register: Registers, offset: usize, mask: u32, expected: u32) -> bool {
    let start = ticks();
    loop {
        if register.get(offset) & mask == expected {
            return true;
        }
        if ticks().wrapping_sub(start) >= millis(10) {
            return false;
        }
    }
}
/// The connectivity processor's reset: bit 12 the processor, bit 9 its bus. The key is in the
/// top byte.
fn hold(before: u32) -> u32 {
    0x8800_1000 | before & 0x00ff_ffff
}

impl Domain {
    pub const NEW: Domain = Domain {
        before: Before {
            control: 0, reset: 0, pins_1: 0, pins_2: 0, to_chip: 0, from_chip: 0, clock_control: 0,
            map: 0, peripherals: 0, oscillator: 0, rom: 0, interrupt: 0, uart_gate: 0,
        },
        powered: false,
        running: false,
        mapped: false,
        found: [0; 7],
    };
    /// Nothing of it is on or changed: its memory window may be programmed.
    pub fn idle(&self) -> bool {
        !(self.powered || self.running || self.mapped)
    }
    /// `memory`: the chip's window is programmed (radio_window.rs).
    pub fn request(&mut self, key: u32, memory: bool) -> Seen {
        match key {
            RUN => Seen { result: self.run(), ..Seen::default() },
            PREPARE => self.prepare(),
            _ => self.switch(key == ON, memory),
        }
    }
    /// Off, if it is on.
    pub fn off(&mut self) {
        if self.powered {
            self.switch(false, false);
        }
    }

    fn switch(&mut self, on: bool, memory: bool) -> Seen {
        let now = Before {
            control: SPM.get(CONTROL),
            reset: WATCHDOG.get(RESET) & 0x00ff_ffff,
            pins_1: GPIO.get(PINS_1.0),
            pins_2: GPIO.get(PINS_2.0),
            to_chip: INFRA.get(0x220) & TO_CHIP,
            from_chip: INFRA.get(0x250) & FROM_CHIP,
            ..self.before
        };
        let mut seen = Seen { power: powered(), ..Seen::default() };
        seen.result = if on { self.switch_on(now, memory, &mut seen.power) } else { self.switch_off() };
        seen
    }
    fn switch_on(&mut self, now: Before, memory: bool, power: &mut u32) -> u32 {
        self.found = [now.control, SPM.get(0), SPM.get(POWERED), SPM.get(POWERED_2ND), INFRA.get(0x228), 0, 0];
        if !self.idle() {
            return NOT_NOW;
        }
        if !memory {
            return NO_MEMORY;
        }
        self.before = now;
        if now.control & 31 != 0x12 || *power != 0 {
            return NOT_NOW;
        }
        self.before.clock_control = SPM.get(0) & 0xffff;
        if self.before.clock_control & 1 == 0 {
            SPM.write(0, 0x0b16_0001 | self.before.clock_control);
            if SPM.get(0) & 1 == 0 {
                return NO_CLOCK_CONTROL;
            }
        }
        GPIO.write(PINS_1.0, now.pins_1 & !PINS_1.1 | 0x11);
        GPIO.write(PINS_2.0, now.pins_2 & !PINS_2.1 | 0x1111_1110);
        WATCHDOG.write(RESET, hold(now.reset));
        SPM.write(CONTROL, now.control | 4);
        if !comes(SPM, POWERED, 2, 2) {
            SPM.write(CONTROL, now.control);
            if !comes(SPM, POWERED, 2, 0) {
                return STILL_ON;
            }
            self.restore();
            return NO_POWER;
        }
        SPM.write(CONTROL, now.control | 12);
        let start = ticks();
        loop {
            *power = powered();
            if *power == 3 || ticks().wrapping_sub(start) >= millis(10) {
                break;
            }
        }
        let mut result = NO_POWER;
        if *power == 3 {
            SPM.clear(CONTROL, 16);
            SPM.clear(CONTROL, 2);
            SPM.set(CONTROL, 1);
            // The bus out of its reset, while the processor stays in its own: the two gate
            // different clock domains.
            WATCHDOG.write(RESET, hold(WATCHDOG.get(RESET)) & !(1 << 9));
            INFRA.write(0x2a4, 1 << 14 | 1 << 16);
            INFRA.write(0x2a4, 1 << 13);
            INFRA.write(0x2ac, FROM_CHIP);
            if comes(INFRA, 0x228, TO_CHIP, 0) && comes(INFRA, 0x250, FROM_CHIP, 0) {
                self.powered = true;
                return DONE;
            }
            if !self.isolate() {
                return NOT_ISOLATED;
            }
            result = NO_BUS;
        }
        if self.power_down() { result } else { STILL_ON }
    }
    fn switch_off(&mut self) -> u32 {
        if !self.powered {
            return NOT_NOW;
        }
        if self.mapped {
            self.forget_firmware();
        }
        self.running = false;
        if !self.isolate() {
            return NOT_ISOLATED;
        }
        if self.power_down() { DONE } else { STILL_ON }
    }
    /// The bus protection as before, then the domain cut off. If the protection does not come,
    /// the domain stays powered and the processor in reset.
    fn isolate(&mut self) -> bool {
        let Before { to_chip, from_chip, .. } = self.before;
        INFRA.write(0x2a0, to_chip & 1 << 13);
        INFRA.write(0x2a8, from_chip);
        INFRA.write(0x2a0, to_chip & !(1 << 13));
        if !comes(INFRA, 0x228, TO_CHIP, to_chip) || !comes(INFRA, 0x250, FROM_CHIP, from_chip) {
            return false;
        }
        SPM.set(CONTROL, 2);
        SPM.set(CONTROL, 16);
        SPM.clear(CONTROL, 1);
        true
    }
    fn power_down(&mut self) -> bool {
        SPM.write(CONTROL, self.before.control | 8);
        SPM.write(CONTROL, self.before.control);
        let start = ticks();
        while powered() != 0 {
            if ticks().wrapping_sub(start) >= millis(10) {
                return false;
            }
        }
        // The memory stays mapped until the domain has acknowledged that it is off.
        if self.mapped {
            INFRA.write(PERIPHERALS, self.before.peripherals);
            INFRA.write(MAP, self.before.map);
            self.mapped = false;
        }
        self.restore();
        true
    }
    fn restore(&mut self) {
        self.powered = false;
        let before = self.before;
        WATCHDOG.write(RESET, 0x8800_0000 | before.reset);
        GPIO.change(PINS_2.0, PINS_2.1, before.pins_2 & PINS_2.1);
        GPIO.change(PINS_1.0, PINS_1.1, before.pins_1 & PINS_1.1);
        if before.clock_control & 1 == 0 {
            SPM.write(0, 0x0b16_0000 | before.clock_control);
        }
    }

    /// The processor's ROM, once the hardware is what it should be: its registers and the chip's
    /// ID are gated otherwise.
    fn prepare(&mut self) -> Seen {
        let mut seen = Seen { result: NOT_NOW, ..Seen::default() };
        if !self.powered || self.running || self.mapped {
            return seen;
        }
        seen.power = powered();
        if seen.power == 3 {
            seen.clock = CLOCK.get(0);
            seen.result = NO_CLOCK;
            if seen.clock & 0x7_0000 == 0x3_0000 {
                seen.chip = CHIP.get(0x10);
                seen.result = if seen.chip == 0x1002_0300 { self.map_firmware() } else { OTHER_CHIP };
            }
        }
        seen
    }
    fn map_firmware(&mut self) -> u32 {
        self.found[5] = MCU.get(0);
        self.found[6] = MCU.get(4);
        if self.found[6] & 0xffff != 0x8a00 {
            return OTHER_MCU;
        }
        self.before = Before {
            map: INFRA.get(MAP),
            peripherals: INFRA.get(PERIPHERALS),
            oscillator: OSCILLATOR.get(0x204),
            rom: MCU.get(0x114),
            interrupt: MCU.get(0x150),
            uart_gate: INFRA.get(0x90) & 1 << 31,
            ..self.before
        };
        self.mapped = true;
        INFRA.write(MAP, self.before.map & !0xfff | 0x42);
        INFRA.write(PERIPHERALS, self.before.peripherals & 0xf000_ffff | 0x10 << 16);
        if INFRA.get(MAP) & 0xfff == 0x42 && INFRA.get(PERIPHERALS) >> 16 & 0xfff == 0x10 { DONE } else { NOT_MAPPED }
    }
    /// The processor runs. The bus gate and the reset it shares with others stay the supervisor's.
    fn run(&mut self) -> u32 {
        if !self.powered || !self.mapped || self.running {
            return NOT_NOW;
        }
        INFRA.write(0x84, 1 << 31);
        WATCHDOG.write(RESET, 0x8800_0000 | WATCHDOG.get(RESET) & 0x00ff_efff);
        self.running = true;
        DONE
    }
    /// The processor back in reset, and what `prepare` and Radio changed as it was.
    fn forget_firmware(&self) {
        WATCHDOG.write(RESET, hold(WATCHDOG.get(RESET)));
        MCU.write(0x150, self.before.interrupt);
        OSCILLATOR.write(0x204, self.before.oscillator);
        MCU.write(0x114, self.before.rom);
        if self.before.uart_gate != 0 {
            INFRA.write(0x80, 1 << 31);
        }
    }
}
