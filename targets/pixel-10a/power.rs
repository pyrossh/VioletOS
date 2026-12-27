//! The Pixel 10a's power driver: the power key, and switching off and restarting, which the
//! phone's firmware does; and the battery (battery.rs). The clocks and supplies stay as the
//! bootloader set them, and the charger works on its own.

use crate::process::policy::{Board, DvfsStep, Opp, Reading, Snapshot, Zone};
use crate::protocol::*;
use core::sync::atomic::{AtomicI32, Ordering::Relaxed};

#[path = "battery.rs"]
mod battery;
#[path = "i2c.rs"]
#[allow(dead_code)] // the loader turns the bus on
mod i2c;
#[path = "keys.rs"]
mod keys;
#[path = "mapped.rs"]
mod mapped;
#[path = "regs.rs"]
mod regs;

use battery::{Battery, Charging};
use mapped::Mapped;
use regs::Regs;

/// supervisor.rs.
static PAGES: [(u32, usize); 2] = [(keys::PINS, 0x0900_1000), (i2c::PORT, 0x0900_2000)];
/// The battery is asked at most this often.
const EVERY_US: u64 = 5_000_000;
/// How full it is, or -1.
static PERCENT: AtomicI32 = AtomicI32::new(-1);

extern "C" {
    // runtime/transport.rs
    fn firmware_call(capability: u32, registers: *mut [u64; 8]) -> i32;
}

pub fn read() -> Message {
    match u32::try_from(battery_percent()) {
        Ok(percent) => Message::result(percent),
        Err(_) => Message::error(OFFLINE),
    }
}
pub fn key() -> Message {
    Message::result(keys::held(&mut Mapped(&PAGES), keys::POWER) as u32)
}
pub fn command(value: u32) -> Message {
    match value {
        // Asleep the screen is off and the processors wait; the Open Runtime does both.
        0 | 1 => Message::result(value),
        2 | 3 => {
            // PSCI's SYSTEM_OFF and SYSTEM_RESET, the two calls Power has (supervisor.rs).
            let (capability, function) = if value == 2 { (14, 0x8400_0008) } else { (16, 0x8400_0009) };
            unsafe { firmware_call(capability, &mut [function, 0, 0, 0, 0, 0, 0, 0]) };
            // Neither comes back, if it worked within a second.
            Mapped(&PAGES).us(1_000_000);
            Message::error(OFFLINE)
        }
        _ => Message::error(INVALID),
    }
}
pub fn battery_percent() -> i32 {
    PERCENT.load(Relaxed)
}
pub fn radio_rails(_: bool) -> Message {
    Message::error(OFFLINE)
}

/// The battery's temperatures, as on the Moto G Play: at the last one the phone is switched off.
pub const ZONE: Zone = Zone { warm: 42_000, hot: 47_000, critical: 60_000, hysteresis: 3_000 };

pub struct Hardware {
    battery: Battery,
    asked: Option<u64>,
    /// It has told a temperature before: from then on none is a failure.
    warmth: bool,
}
impl Hardware {
    pub fn start() -> Self {
        Hardware { battery: Battery::default(), asked: None, warmth: false }
    }
    pub fn start_point(&self) -> usize {
        0
    }
}
impl Board for Hardware {
    fn temperature(&mut self) -> Reading {
        let now = mapped::now() / mapped::per_us();
        if self.asked.is_none_or(|t| now.wrapping_sub(t) >= EVERY_US) {
            self.asked = Some(now);
            self.battery = battery::read(&mut Mapped(&PAGES));
            PERCENT.store(self.battery.percent.map_or(-1, i32::from), Relaxed);
        }
        match self.battery.temperature_mc {
            Some(mc) => {
                self.warmth = true;
                Reading::Ok(mc)
            }
            None if self.warmth => Reading::Failed,
            None => Reading::Absent,
        }
    }
    fn charge(&mut self, _: Option<i32>, _: u64) -> [u32; 2] {
        // From what kind of source is not known here (3), only that there is one.
        const SOURCE: u32 = 3 << 4;
        let state = match self.battery.charging {
            Charging::Unknown => POWER_CHARGE_NONE,
            Charging::Unplugged => POWER_CHARGE_UNPLUGGED,
            Charging::Charging => POWER_CHARGE_CHARGING | SOURCE,
            Charging::Full => POWER_CHARGE_FULL | SOURCE,
            Charging::Paused => POWER_CHARGE_IDLE | SOURCE,
        };
        [state, 0]
    }
    fn load_percent(&mut self) -> Option<u32> {
        None
    }
    fn opps(&self) -> &'static [Opp] {
        &[]
    }
    fn apply(&mut self, _: DvfsStep) -> bool {
        false
    }
    fn power(&mut self, value: u32) -> bool {
        command(value).op == OK
    }
    fn screen_peripherals(&mut self, _: bool) {}
    fn publish(&mut self, _: &Snapshot) {}
}
