//! The phone's three keys: pins that read low while pressed.

use super::regs::{Pin, Regs};

/// Their block of pins (pixel_devices.h).
pub const PINS: u32 = 0x154d_0000;
pub const POWER: Pin = Pin { bank: PINS + 0x80, n: 0 };
pub const VOLUME_DOWN: Pin = Pin { bank: PINS + 0x80, n: 1 };
pub const VOLUME_UP: Pin = Pin { bank: PINS + 0xa0, n: 2 };

/// The loader's: inputs, pulled as the phone's device tree says. The services may only look.
pub fn prepare(r: &mut impl Regs) {
    for (key, pull) in [(POWER, Pin::UP), (VOLUME_DOWN, Pin::NONE), (VOLUME_UP, Pin::NONE)] {
        key.pull(r, pull);
        key.set_function(r, Pin::INPUT);
    }
}

pub fn held(r: &mut impl Regs, key: Pin) -> bool {
    !key.high(r)
}
