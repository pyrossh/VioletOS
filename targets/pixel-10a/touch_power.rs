//! Wake the touchscreen: the loader does this once, before the kernel, so the Touch service gets
//! only the controller's own bus (touch.rs) and never the power chip, the clocks or the pins.

use super::acpm::{Channel, Error, Supply, SupplyError, PMIC};
use super::regs::{open_gate, powered, Pin, Regs, BY_ITSELF};

/// 3.3 V for the panel's sensor side and 1.8 V for the controller's logic.
pub const ANALOG: Supply = Supply { reg: 0x12e, from_mv: 1800, mv: 3300 };
pub const LOGIC: Supply = Supply { reg: 0x143, from_mv: 700, mv: 1800 };
/// The controller's reset (low: held) and its interrupt (low: a report waits).
pub const RESET: Pin = Pin { bank: 0x1084_0020, n: 1 };
pub const INTERRUPT: Pin = Pin { bank: 0x1506_0000, n: 0 };

/// The power of the block the bus is in (HSI0).
pub const POWER: u32 = 0x1546_2a84;
/// The bus's clock (USI2 in the block HSI0): taken from the 24.576 MHz oscillator and not divided,
/// which the port makes 6.1 MHz of; the controller takes up to 20.
const SOURCE: u32 = 0x1100_101c;
const OSCILLATOR: u32 = 1;
const DIVIDER: u32 = 0x1100_181c;
const CHANGING: u32 = 1 << 16;
/// Its gates: between source and divider, then for the reset, the port, and the port's registers.
const SOURCE_GATE: u32 = 0x1100_2120;
const GATES: [u32; 3] = [0x1100_20bc, 0x1100_20fc, 0x1100_2100];
/// Which of its three buses the block's port is (sysreg): 2 is SPI.
const MODE: u32 = 0x1102_101c;
const SPI: u32 = 2;
/// The port's own reset, and "keep the clock while idle".
const PORT_RESET: u32 = 0x111d_00c4;
const PORT_OPTION: u32 = 0x111d_00c8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The bootloader left the bus's block without power.
    Off,
    /// The power controller's table was not found or its answer did not come.
    Power(Error),
    Analog(SupplyError),
    Logic(SupplyError),
    /// The port did not keep its settings.
    Port,
}

/// The bus: its clocks on and the port in SPI mode, out of reset.
fn port(r: &mut impl Regs) -> Result<(), Problem> {
    r.set(SOURCE, BY_ITSELF | OSCILLATOR, OSCILLATOR);
    let source = r.until(SOURCE, 1, 10_000, |v| v & CHANGING == 0);
    open_gate(r, SOURCE_GATE);
    r.set(DIVIDER, BY_ITSELF | 0xf, 0);
    let divider = r.until(DIVIDER, 1, 10_000, |v| v & CHANGING == 0);
    if source.is_none() || divider.is_none() {
        return Err(Problem::Port);
    }
    for gate in GATES {
        open_gate(r, gate);
    }
    // A register behind a gate just opened hangs the processor for the first microseconds.
    r.us(100);
    if r.r32(MODE) & 0x7 != SPI {
        r.w32(MODE, SPI);
    }
    r.set(PORT_RESET, 1, 0);
    r.us(1);
    // Clock always on (bit 1), never stopped (bit 2).
    r.set(PORT_OPTION, 0x6, 0x2);
    if r.r32(MODE) & 0x7 != SPI || r.r32(PORT_RESET) & 1 != 0 {
        return Err(Problem::Port);
    }
    Ok(())
}

/// Supplies, reset and bus. On an error the controller is left held in reset, and the phone works
/// without touch (the buttons still do).
pub fn wake(r: &mut impl Regs) -> Result<(), Problem> {
    RESET.drive(r, false);
    RESET.set_function(r, Pin::OUTPUT);
    // An interrupt's pin only once all is well: by that touch.rs knows, whatever the last start left.
    INTERRUPT.set_function(r, Pin::INPUT);
    if !powered(r, POWER) {
        return Err(Problem::Off);
    }
    let mut chip = Channel::open(r, PMIC).map_err(Problem::Power)?;
    ANALOG.on(r, &mut chip).map_err(Problem::Analog)?;
    r.us(1_000);
    LOGIC.on(r, &mut chip).map_err(Problem::Logic)?;
    r.us(1_000);
    port(r)?;
    INTERRUPT.pull(r, Pin::NONE);
    INTERRUPT.set_function(r, Pin::INTERRUPT);
    RESET.drive(r, true);
    // The controller answers about 200 ms from here: touch.rs waits for it, not the loader.
    Ok(())
}
