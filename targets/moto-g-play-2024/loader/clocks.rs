//! What the processor's clocks and temperatures are as the bootloader leaves them, for the log, and
//! the pins that may interrupt.
use super::console::{line, quote, say};
use super::machine::{get, put};

const SMALL: usize = 0x0f52_1000;
pub const BIG: usize = 0x0f52_3000;

/// The clock of one kind of core. The hardware picks a row of its table by itself.
pub fn log(name: &str, at: usize) {
    let on = get(at) & 1;
    let row = get(at + 0x920) & 0xff;
    let vote = get(at + 0x704);
    let speed = |row: u32| get(at + 0x110 + 0x20 * row as usize) & 0xff;
    // The table ends where a row repeats the one before.
    let (mut last, mut rows, mut least, mut most, mut now) = (0, 0, u32::MAX, 0, 0);
    for i in 0..12 {
        let v = speed(i);
        if v == 0 || v == last {
            break;
        }
        (last, rows, least, most) = (v, i + 1, least.min(v), most.max(v));
        if i == row {
            now = v;
        }
    }
    if now == 0 && row < 12 {
        now = speed(row);
    }
    let least = if rows == 0 { 0 } else { least };
    let mhz = |v: u32| (v * 192 / 10) as u64;
    let text = |what: &str, v: u64| {
        say("osm: ");
        quote(name.as_bytes());
        line(what, v);
    };
    text(" en/idx/len ", (on as u64) << 32 | (row as u64) << 16 | rows as u64);
    text(" vote       ", vote as u64);
    text(" mhz(c/n/x) ", mhz(now) << 32 | mhz(least) << 16 | mhz(most));
}

/// The temperature at a sensor, in thousandths of a degree.
fn heat(sensor: usize) -> Option<i32> {
    // 12 bits in tenths, below zero too, once bit 21 says that it is one.
    let v = (0..16).map(|_| get(0x0441_10a0 + 4 * sensor)).find(|v| v & 1 << 21 != 0)?;
    Some((((v << 20) as i32) >> 20) * 100)
}
pub fn log_all() {
    log("little", SMALL);
    log("big   ", BIG);
    line("tsens: srot_ver   ", get(0x0441_0000) as u64);
    for (what, sensors) in [("tsens: big_mc     ", 6..10), ("tsens: little_mc  ", 12..13)] {
        if let Some(most) = sensors.filter_map(heat).max() {
            line(what, most as u32 as u64);
        }
    }
}

/// Where a pin's registers are: what it does, what it is, and its interrupt.
pub fn pin(number: usize) -> usize {
    let part = match number {
        0..=7 | 12..=17 | 65..=71 | 80..=86 | 89 | 92..=97 => 0x50_0000,
        72..=79 | 98..=112 => 0x90_0000,
        _ => 0xd0_0000,
    };
    part + number * 4096
}
/// No pin interrupts any more: all of them share one, which is Touch's. Pins 14 to 17 belong to
/// the secure firmware.
pub fn quiet_pins() {
    let (mut off, mut cleared, mut said) = (0, 0, 0);
    for number in (0..=112).filter(|n| !(14..=17).contains(n)) {
        let at = pin(number);
        let (on, waiting) = (get(at + 8), get(at + 12));
        if (on | waiting) & 1 == 0 {
            continue;
        }
        if said < 16 {
            said += 1;
            line("tlmm: quiesce_pin ", (number as u64) << 48 | ((on & 0xffff) as u64) << 16 | (waiting & 0xffff) as u64);
        }
        if on & 1 != 0 {
            put(at + 8, on & !1);
            off += 1;
        }
        if waiting & 1 != 0 {
            put(at + 12, 0);
            cleared += 1;
        }
    }
    line("tlmm: quiesced    ", off << 32 | cleared);
}
/// How the SIM's pins are set, which the secure firmware does.
pub fn log_sim_pins() {
    let state = (0..4).fold(0, |all, i| {
        let at = pin(76 + i);
        all | ((get(at) >> 2 & 15 | (get(at + 4) & 1) << 4) as u64) << (8 * i)
    });
    line("tlmm: uim1_76_79 ", state);
}
