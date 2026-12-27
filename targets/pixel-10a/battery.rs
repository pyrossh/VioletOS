//! The battery: how full and how warm it is, and whether it is being charged. Read from its gauge
//! and its charger (both in the MAX77779), which work on their own; nothing in them is written.

use super::i2c;
use super::regs::Regs;

/// Three chips in one, by their addresses on the bus.
const GAUGE: u8 = 0x36;
const CHIP: u8 = 0x66;
const CHARGER: u8 = 0x69;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Charging {
    #[default]
    Unknown,
    Unplugged,
    Charging,
    Full,
    /// Plugged in, and the charger does not charge.
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Battery {
    pub percent: Option<u8>,
    /// Thousandths of a degree Celsius.
    pub temperature_mc: Option<i32>,
    pub charging: Charging,
}

fn gauge(r: &mut impl Regs, register: u8) -> Option<u16> {
    i2c::read(r, GAUGE, register).map(u16::from_le_bytes)
}

pub fn read(r: &mut impl Regs) -> Battery {
    let mut b = Battery { charging: charging(r), ..Battery::default() };
    // One of the gauges known, its figures ready (register 0x3d), and a battery there (0x00).
    let ready = gauge(r, 0x21).is_some_and(|name| matches!(name >> 8, 0x51 | 0x62 | 0x63))
        && gauge(r, 0x3d).is_some_and(|v| v & 3 == 0)
        && gauge(r, 0x00).is_some_and(|v| v & 1 << 3 == 0);
    if ready {
        b.percent = gauge(r, 0x07).map(|v| (v >> 8) as u8).filter(|p| *p <= 100);
        // Before its firmware 1.15 the temperature is not to be trusted.
        if i2c::read(r, CHIP, 0x62).is_some_and(|version: [u8; 2]| version >= [1, 15]) {
            b.temperature_mc = gauge(r, 0x1b).map(|v| (v as i16 as i32) * 1000 / 256);
        }
    }
    b
}

fn charging(r: &mut impl Regs) -> Charging {
    let (Some([inputs]), Some([details])) = (i2c::read(r, CHARGER, 0xb6), i2c::read(r, CHARGER, 0xb8)) else {
        return Charging::Unknown;
    };
    // A good input: by the cable (bit 6) or without one (bit 5).
    if inputs & (1 << 6 | 1 << 5) == 0 {
        return Charging::Unplugged;
    }
    match details & 0xf {
        0..=3 => Charging::Charging,
        4 => Charging::Full,
        _ => Charging::Paused,
    }
}
