//! How fast the graphics chip's clocks and the memory really run, and at which voltage: measured
//! once, for the log, in a developer's image (build.py FG_OBSERVE=1). It writes only what chooses
//! and counts a clock for measuring, and puts that back; no clock, supply or vote is changed.
use super::console::line;
use super::machine::{change, frequency, get, put, until, wait_us};

/// The phone's clocks, and the graphics chip's.
const PHONE: usize = 0x0140_0000;
const CHIP: usize = 0x0599_0000;
/// It counts edges for so many ticks of the oscillator.
const COUNTER: usize = PHONE + 0x6_2038;
const COUNTS: u32 = 1 << 20;
const EMPTY: u32 = 1 << 21;
const DONE: u32 = 1 << 25;
const COUNT: u32 = DONE - 1;

/// The log has these numbers.
#[derive(Clone, Copy, PartialEq)]
enum Fault {
    Refused = 0,
    Stopped = 2,
    Late = 4,
    Invalid = 5,
    NotRestored = 6,
}

fn count(ticks: u32) -> Result<u32, Fault> {
    let read = || {
        let v = get(COUNTER + 4);
        if v & DONE != 0 || get(COUNTER) & COUNTS == 0 {
            line("meter: raw ", v as u64);
        }
        v
    };
    change(COUNTER, COUNTS, 0);
    change(COUNTER, EMPTY, EMPTY);
    wait_us(1);
    change(COUNTER, EMPTY, 0);
    change(COUNTER, COUNTS - 1, ticks);
    change(COUNTER, COUNTS, COUNTS);
    let mut done = 0;
    if !until(100_000, || {
        done = read();
        done & DONE != 0
    }) {
        return Err(Fault::Late);
    }
    change(COUNTER, COUNTS, 0);
    // That it is done may not show any more once it stands. The count must be the same.
    let after = read() & COUNT;
    if after == done & COUNT && after != COUNT {
        Ok(after)
    } else {
        Err(Fault::Invalid)
    }
}

/// The clock with this number, in Hz, and what was counted in a short and in a long time.
fn measure(clock: u32) -> (Result<u64, Fault>, [u32; 2]) {
    let mut counted = [0; 2];
    let ready = frequency() == 19_200_000
        && get(PHONE + 0x7_9004) & 0x8000 != 0
        && get(CHIP + 0x1020) == 0x101
        && get(CHIP + 0x1124) == 0x505
        && [CHIP + 0x101c, CHIP + 0x1120, PHONE + 0x3_0004, CHIP + 0x1100].iter().all(|&at| get(at) & 1 == 0);
    if !ready || get(COUNTER) & (COUNTS | EMPTY) != 0 {
        return (Err(Fault::Refused), counted);
    }
    // The chip has a choice of its own, whose half the phone's counter then gets.
    let phones = clock == 0xf1;
    let way = [
        (CHIP + 0x1568, 0xff, clock),
        (CHIP + 0x10fc, 0xf, 1),
        (CHIP + 0x1100, 1, 1),
        (PHONE + 0x6_2000, 0x3ff, if phones { clock } else { 0xed }),
        (PHONE + 0x3_0000, 0xf, 0),
        (PHONE + 0x3_0004, 1, 1),
        (PHONE + 0x2_8008, 1, 1),
        (COUNTER, EMPTY | (EMPTY - 1), 0),
    ];
    let way = &way[if phones { 3 } else { 0 }..];
    let mut before = [0; 8];
    before.iter_mut().zip(way).for_each(|(v, step)| *v = get(step.0));
    let steps = &way[..way.len() - 1];
    steps.iter().for_each(|&(at, mask, v)| change(at, mask, v));
    let mut all = || {
        if steps.iter().any(|&(at, mask, v)| (get(at) ^ v) & mask != 0) {
            return Err(Fault::Invalid);
        }
        counted[0] = count(0x1000)?;
        counted[1] = count(0x2_0000)?;
        match counted {
            [short, long] if short == long => Err(Fault::Stopped),
            [short, long] if short == 0 || long < short => Err(Fault::Invalid),
            // The vendor's correction.
            [_, long] => Ok((long as u64 * 10 + 15) * 4_800_000 / (0x2_0000 * 10 + 35) * if phones { 1 } else { 2 }),
        }
    };
    let mut result = all();
    change(COUNTER, COUNTS, 0);
    way.iter().zip(before).rev().for_each(|(&(at, mask, _), v)| change(at, mask, v));
    if way.iter().zip(before).any(|(&(at, mask, _), v)| (get(at) ^ v) & mask != 0) {
        result = Err(Fault::NotRestored);
    }
    (result, counted)
}

/// Where the bus to the supplies' chip (PM6125) says who may use which part of it.
const BUS: usize = 0x01c4_0000;
/// Read one of its registers, through the part of the bus that only looks.
fn supply(part: usize, register: u32, bytes: u32) -> Option<u32> {
    let at = 0x03e0_0000 + 0x80 * part;
    put(at, 1 << 27 | register << 4 | (bytes - 1));
    let mut state = 0;
    until(1000, || {
        state = get(at + 8) & 15;
        state & 1 != 0
    });
    (state == 1).then(|| get(at + 0x18) & ((1 << (8 * bytes)) - 1))
}
/// The voltage the chip and the memory's controller share, as it is set; else what is not as
/// expected. This tells nothing of what may be asked of it.
fn voltage() -> Result<[u32; 3], u64> {
    const NAME: usize = 8;
    const THIRD: usize = 57;
    let parts = if (0x5000_0000..0x7000_0000).contains(&get(BUS)) { (get(BUS + 4) & 0x7ff) as usize } else { 0 };
    let only = |who: u32, part: usize| {
        let mut theirs = (0..parts).filter(|i| matches!(get(BUS + 0x900 + 4 * i), v if v != 0 && v >> 8 & 0xfff == who));
        theirs.next() == Some(part) && theirs.next().is_none()
    };
    if !(1..=512).contains(&parts) || !only(1, NAME) || !only(0x11a, THIRD) {
        return Err(1);
    }
    for (part, revision, what, kind) in [(NAME, 3, "meter: pm_type ", 0x2d51), (THIRD, 1, "meter: s3_type ", 0x0b1c)] {
        let (is, _) = supply(part, 4, 2).zip(supply(part, revision, 1)).ok_or(3u64)?;
        line(what, is as u64);
        if is != kind {
            return Err(2);
        }
    }
    let read = || Some([supply(THIRD, 0x40, 2)?, supply(THIRD, 0x45, 1)?, supply(THIRD, 0x46, 1)?]);
    let (first, second) = read().zip(read()).ok_or(3u64)?;
    if first != second {
        return Err(4);
    }
    let [set, mode, on] = first;
    line("meter: s3_vset_raw ", set as u64);
    // In thousandths of a volt, by 4.
    if !(300..=1372).contains(&set) || set % 4 != 0 {
        return Err(5);
    }
    Ok([set * 1000, mode, on >> 7])
}

/// How long the memory's clock takes, in 10^-12 s, once two readings in a row are the same.
fn memory() -> (u32, u32) {
    let mut period = 0;
    for _ in 0..4 {
        let read = || get(0x0447_d220);
        let first = read();
        period = read();
        if first == period {
            let state = if period == 0 { 1 } else if period < 250 { 3 } else { 4 };
            return (state, period);
        }
    }
    (2, period)
}

/// Only on the kind of chip this was found out for, and once it runs.
pub fn log(kind: u32) {
    if kind != 235 {
        return;
    }
    let say = |what: &str, at: usize, shift: u32, mask: u32| line(what, (get(at) >> shift & mask) as u64);
    say("meter: gpll_vote ", PHONE + 0x7_9000, 0, 1);
    say("meter: gpll_mode ", PHONE, 0, !0);
    say("meter: vote ", PHONE + 0x7_9004, 15, 3);
    say("meter: gmu ", CHIP + 0x1124, 0, !0);
    say("meter: gpll_l ", PHONE + 4, 0, !0);
    say("meter: gpll_a ", PHONE + 0x40, 0, !0);
    line("meter: freq ", frequency());
    let (state, period) = memory();
    line("meter: ddr_status ", state as u64);
    line("meter: ddr_ps ", period as u64);
    let version = get(BUS);
    line("meter: arb_ver ", version as u64);
    if (0x5000_0000..0x7000_0000).contains(&version) {
        let parts = get(BUS + 4) & 0x7ff;
        line("meter: arb_n ", parts as u64);
        for part in 0..parts.min(512) {
            let who = get(BUS + 0x900 + 4 * part as usize) >> 8 & 0xfff;
            if [1, 0x1a, 0x11a, 0x101].contains(&who) {
                line("meter: map ", (who << 16 | part) as u64);
            }
        }
    }
    let supply = voltage();
    line("meter: pm_status ", supply.err().unwrap_or(0));
    if let Ok(values) = supply {
        ["meter: s3_vset_uv ", "meter: s3_mode ", "meter: s3_enabled "].into_iter().zip(values).for_each(|(what, v)| line(what, v as u64));
    }
    let mut good = true;
    for clock in [0xf1, 0xb, 0x1a] {
        let (result, [short, long]) = if good { measure(clock) } else { (Err(Fault::Refused), [0; 2]) };
        good &= result != Err(Fault::NotRestored);
        line("meter: target ", clock as u64);
        line("meter: status ", result.map_or_else(|fault| fault as u64, |_| 1));
        line("meter: short ", short as u64);
        line("meter: full ", long as u64);
        line("meter: hz ", result.unwrap_or(0));
        line("meter: restored ", good as u64);
    }
    line("meter: end_ddr_ps ", memory().1 as u64);
    say("meter: end_gpll_vote ", PHONE + 0x7_9000, 0, 1);
    say("meter: end_gpll_mode ", PHONE, 0, !0);
    say("meter: post_gfx ", CHIP + 0x1020, 0, !0);
    say("meter: post_gmu ", CHIP + 0x1124, 0, !0);
}
