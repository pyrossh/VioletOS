//! The page that tells the GPU service how fast the GPU may run (gpu_limits.rs decides), and the
//! request for its supply votes, which only Radio can hold (wlan/gpu_votes.h). The timekeeper
//! comes by at least every 5 ms; the page is renewed twice a second, or at once when the answer
//! about the supply changes.
use super::gpu_limits::{self as limits, Ceiling, Input, Page, Use};
use super::handoff::{Votes, VOTES, VOTES_VERSION};
use super::shared::{Number, View};
use super::{cpu_clock, number, wlan, GPU_HANDOFF, GPU_NOTE, GPU_PAGE, HEALTHY, POWER_PAGE};
use crate::layout::RADIO;
use crate::memory::Words;
use crate::sel4;
use core::sync::atomic::{fence, Ordering::*};

/// The GPU service's words (gpu_governor.rs WORDS): whether its clock is up or moving, what it
/// says it needs; and the speed grade the loader read (loader/gpu.rs).
pub const STATE: u64 = GPU_HANDOFF + 0x480;
pub const GRADE: u64 = GPU_HANDOFF + 0x4c0;
/// Power's count of its readings, in its page (telemetry.rs).
const POWER_SAMPLES: usize = 17;
/// Development: this many thousandths of a degree more than the GPU has (build.py).
const REHEARSE: i32 = number(option_env!("FOGONA_GPU_TRIP_REHEARSAL")) as i32;

/// The page as it is mapped here; the GPU service has it read-only.
pub static PAGE: View = View::NONE;
/// Only the timekeeper's. They outlive a rebuild, as the heat does.
static mut CEILING: Ceiling = Ceiling::NEW;
static mut VOTES_HELD: limits::Votes = limits::Votes::NEW;
static mut POKED: u64 = 0;
/// One more than the top step this chip was sold for; 0: not looked yet.
static TOP: Number = Number::ZERO;
// For the status.
pub static VOTES_STATUS: Number = Number::ZERO;
pub static VOTES_ASKED: Number = Number::ZERO;

/// All four votes are acknowledged, by a Radio that is running, and unbroken since. The page is
/// zeroed whenever Radio is wired, so an old answer is gone.
fn acknowledged(p: &Votes, now: u64, hz: u32) -> bool {
    let serial = p.serial.get();
    fence(Acquire);
    let mut ok = root!(processes[RADIO].running)
        && serial != 0
        && serial & 1 == 0
        && p.magic.get() == VOTES
        && p.version.get() == VOTES_VERSION
        && p.size.get() as usize == size_of::<Votes>()
        && p.frequency.get() == hz as u64;
    let status = p.status.get();
    VOTES_STATUS.set(status | p.tries.get() << 8);
    ok &= status & 7 == 3;
    for (n, vote) in p.sent.iter().enumerate() {
        let (begin, end) = (vote.begin.get(), vote.end.get());
        ok = ok
            && vote.status.get() == 1
            && vote.sequence.get() == p.sent[0].sequence.get().wrapping_add(n as u32)
            && begin != 0
            && end >= begin
            && end <= now
            && end - begin <= hz as u64;
    }
    fence(Acquire);
    ok && p.serial.get() == serial
}

pub fn tick() {
    // SAFETY: the page is there while it is a view, and only this thread is here.
    let Some(page) = (unsafe { PAGE.at::<Page>() }) else { return };
    if !GPU_PAGE.mapped() {
        return;
    }
    let (ceiling, votes, poked) = unsafe { (&mut *&raw mut CEILING, &mut *&raw mut VOTES_HELD, &mut *&raw mut POKED) };
    let (now, hz) = (sel4::counter(), sel4::counter_frequency() as u32);
    if TOP.get() == 0 {
        let grade = unsafe { Words::at(GRADE).get(0) };
        TOP.set(1 + if grade >> 16 == 0xfee1 { limits::grade(grade & 0xffff) } else { 0 });
    }
    let (state, said) = unsafe { (Words::at(STATE).get(0), Words::at(STATE).get(1)) };
    let mut supply = false;
    if let Some(wlan) = wlan() {
        supply = votes.step(&Use {
            now,
            hz,
            interest: said & 1 != 0 && TOP.get() > 1,
            state,
            release: cfg!(fogona_gpu_vote_release),
            acknowledged: acknowledged(&wlan.votes, now, hz),
        });
        wlan.votes_wanted.set(votes.request as u32);
        VOTES_ASKED.set(votes.request as u32);
    }
    let note = GPU_NOTE.load(Acquire);
    if note != 0 && now - *poked >= hz as u64 / 8 && limits::must_wake(state, said) {
        *poked = now;
        unsafe { sel4::try_signal(note) };
    }
    let word = |i: usize| page[i].load(Relaxed);
    let last = word(limits::TIME) as u64 | (word(limits::TIME + 1) as u64) << 32;
    if last != 0 && now >= last && now - last < hz as u64 / 2 && supply as u32 == word(limits::SUPPLY) {
        return;
    }
    let gpu = cpu_clock::gpu_heat();
    let (cpu_valid, cpu) = cpu_clock::every_big_heat();
    let power = |i: usize| POWER_PAGE.words().map_or(0, |page| unsafe { page.get(i) });
    let before = word(limits::LEVEL);
    ceiling.update(page, &Input {
        now,
        hz,
        healthy: HEALTHY.get() != 0,
        valid: gpu.heat.is_some(),
        raw: gpu.raw,
        gpu: gpu.heat.unwrap_or(0),
        cpu_valid,
        cpu,
        battery: power(2) as i32,
        battery_sequence: power(POWER_SAMPLES),
        supply,
        top: TOP.get() - 1,
        period_us: 16_667,
        rehearse: REHEARSE,
    });
    if note != 0 && word(limits::LEVEL) != before {
        unsafe { sel4::try_signal(note) };
    }
}
