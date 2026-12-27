//! The SoC's watchdog (TOPRGU of the MT6765, Motorola's drivers/watchdog/mtk_wdt.c), which Touch
//! kicks as it serves requests; and whether it may.
//!
//! Touch's requests come from the Open Runtime's loop through Display (runtime/open/mod.rs, every
//! 500 ms while the open apps are in front). That chain says nothing about the supervisor: with
//! the supervisor's loop stopped (blocked in a call, parked in stop(), or kept off core 0 by
//! threads above it), every request USB Diagnostics hands it waits for good and the phone answers
//! nothing, yet the watchdog stays fed and never resets it. So the supervisor's health tick (every
//! 100 ms; while frozen, every 500 ms) counts a heartbeat into a word Touch reads (supervisor.c
//! TOUCH_HEARTBEAT, in Touch's ring page), and Touch stops kicking once it has not moved for
//! GATE_MS: the watchdog then resets the phone instead of leaving it hung.
//!
//! tests/integration has the gate in its model of core 0 (scenarios/corewait.rs).

/// Longer than anything the supervisor's loop legitimately spends away from its tick (an update's
/// digest, a catalog commit, a flush before a reset), shorter than the hour a phone could
/// otherwise stay hung.
pub const GATE_MS: u32 = 30_000;

#[derive(Default)]
pub struct Gate {
    /// The heartbeat when it last moved, and the counter then.
    seen: u32,
    since: u32,
}
impl Gate {
    pub const fn new(now: u32) -> Self {
        Gate { seen: 0, since: now }
    }
    /// Whether to kick, with the heartbeat at `beat`; `now` and `limit` in ticks. A heartbeat of 0
    /// is a supervisor that has not started one (its boot, an older image): kicks go on.
    pub fn open(&mut self, beat: u32, now: u32, limit: u32) -> bool {
        if beat == 0 || beat != self.seen {
            *self = Gate { seen: beat, since: now };
            return true;
        }
        now.wrapping_sub(self.since) < limit
    }
}

/// In TOPRGU: its mode (bit 0: on), and the register that starts its time again when written KICK.
const MODE: usize = 0;
const RELOAD: usize = 2;
const KICK: u32 = 0x1971;
/// The watch words of the kicks (platform/sel4/include/watch.h WATCH_TOUCH, WATCH_KICK).
const NOTE: (u32, u32) = (30, 9);

pub struct Watchdog {
    /// TOPRGU, if it was on when Touch began.
    registers: Option<*mut u32>,
    kicked: u32,
    /// The supervisor's heartbeat, once Touch knows where it is.
    heartbeat: Option<*const u32>,
    gate: Gate,
    /// The gate refused the last time.
    closed: bool,
}
impl Watchdog {
    pub const fn new() -> Self {
        Watchdog { registers: None, kicked: 0, heartbeat: None, gate: Gate::new(0), closed: false }
    }
    /// # Safety
    /// `registers` are TOPRGU's, mapped for good.
    pub unsafe fn attach(&mut self, registers: *mut u32, now: u32) {
        if registers.add(MODE).read_volatile() & 1 != 0 {
            registers.add(RELOAD).write_volatile(KICK);
            (self.registers, self.kicked) = (Some(registers), now);
        }
    }
    /// # Safety
    /// `word` is mapped for good.
    pub unsafe fn gate_on(&mut self, word: *const u32, now: u32) {
        (self.heartbeat, self.gate) = (Some(word), Gate::new(now));
    }
    /// Kick it, at most every 100 ms, while the supervisor lives. What to note of it, if anything.
    pub fn progress(&mut self, now: u32, ticks_per_ms: u32) -> Option<(u32, u32)> {
        let registers = self.registers?;
        // SAFETY: `gate_on`'s word.
        let beat = self.heartbeat.map_or(0, |word| unsafe { word.read_volatile() });
        if self.heartbeat.is_some() && !self.gate.open(beat, now, ticks_per_ms.wrapping_mul(GATE_MS)) {
            // The first refusal after a kick.
            return (!core::mem::replace(&mut self.closed, true)).then_some((1 << 23 | beat & 0xffff, beat));
        }
        if now.wrapping_sub(self.kicked) < ticks_per_ms.wrapping_mul(100) {
            return None;
        }
        // SAFETY: `attach`'s registers.
        unsafe { registers.add(RELOAD).write_volatile(KICK) };
        (self.kicked, self.closed) = (now, false);
        Some((beat & 0xffff, beat))
    }
}

/// Touch's one: the driver kicks it too, while it starts the controller (spi.rs).
mod touch {
    use super::{Watchdog, NOTE};
    use crate::protocol::{ticks, ticks_per_ms, watch};
    static mut WATCHDOG: Watchdog = Watchdog::new();
    /// # Safety
    /// As `Watchdog::attach`.
    pub unsafe fn attach(registers: *mut u32) {
        // SAFETY: Touch is one thread, here and below.
        (*core::ptr::addr_of_mut!(WATCHDOG)).attach(registers, ticks());
    }
    /// # Safety
    /// As `Watchdog::gate_on`.
    #[cfg(moto_board)]
    pub unsafe fn gate_on(word: *const u32) {
        (*core::ptr::addr_of_mut!(WATCHDOG)).gate_on(word, ticks());
    }
    pub fn progress() {
        // SAFETY: as `attach`.
        unsafe {
            if let Some((argument, detail)) = (*core::ptr::addr_of_mut!(WATCHDOG)).progress(ticks(), ticks_per_ms) {
                watch(NOTE.0, NOTE.1, argument, detail);
            }
        }
    }
}
pub use touch::*;
