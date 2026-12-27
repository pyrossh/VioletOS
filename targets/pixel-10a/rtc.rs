//! The clock in the phone's power chip, which goes on while the phone is off; Android keeps UTC in
//! it. The loader reads it once, so the phone starts with the right time. It is never set here.

use super::acpm::{Channel, Error};
use super::regs::Regs;

/// How it counts: bit 0 in decimal digits, bit 1 to 24 hours.
const HOW: u16 = 0x200;
/// Bit 0 going up copies the time to the registers from TIME on.
const COPY: u16 = 0x201;
/// Seconds, minutes, hours, weekday, day, month, and the year after 2000.
const TIME: u16 = 0x206;

/// Seconds since 1970, if what the chip holds is a time.
pub fn unix_time(r: &mut impl Regs, chip: &mut Channel) -> Result<Option<u64>, Error> {
    let how = chip.read(r, HOW)?;
    chip.update(r, COPY, 1, 0)?;
    r.us(50);
    chip.update(r, COPY, 1, 1)?;
    r.us(1_000);
    let mut time = [0; 7];
    for (i, v) in time.iter_mut().enumerate() {
        *v = chip.read(r, TIME + i as u16)?;
    }
    // Counting any other way it was not Android that set it.
    Ok(if how & 3 == 2 { since_1970(time) } else { None })
}

fn since_1970([second, minute, hour, _, day, month, year]: [u8; 7]) -> Option<u64> {
    const BEFORE: [u64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let [second, minute, hour, day, month, year] =
        [second & 0x7f, minute & 0x7f, hour & 0x1f, day & 0x1f, month & 0xf, year & 0x7f].map(u64::from);
    if second > 59 || minute > 59 || hour > 23 || day == 0 || year > 99 {
        return None;
    }
    let before = BEFORE.get((month as usize).checked_sub(1)?)? + (month > 2 && year % 4 == 0) as u64;
    // 2000 began 10957 days after 1970, and up to 2099 each fourth year is a leap year.
    let days = 10_957 + 365 * year + (year + 3) / 4 + before + day - 1;
    Some(((days * 24 + hour) * 60 + minute) * 60 + second)
}
