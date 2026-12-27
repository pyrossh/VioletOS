//! The highest GPU step the supervisor allows, and why. It knows nothing of games: heat, the
//! battery, the supply votes and the chip's speed grade only. The supervisor writes the page, the
//! GPU service can only read it (gpu_ceiling.rs), and a page that stops changing counts as 320 MHz
//! there after 1.5 s (gpu_governor.rs).
//!
//!   step 2 -> 1   GPU 62 C or CPU 80 C for a second, battery 41 C
//!   any -> 0      GPU 65 C, CPU 85 C, battery 43 C, or a reading that is missing, late or
//!                 impossible (a battery at 0 C or below too: nobody has tried a cold one): at
//!                 once
//!   0 -> 1        10 s of good, cool readings; after a second trip within ten minutes 20 s, then
//!                 40, 80 and 160 s
//!   1 -> 2        15 s at GPU 58 C, CPU 75 C, battery 40 C or below; after a second warm step
//!                 down within ten minutes 30 s, then 60, 120 and 240 s
//!
//! The die cools within seconds and the phone takes a quarter of an hour, so a temperature alone
//! would let a hot phone cycle: hence the growing waits. Pure: gpu_guard.rs brings the readings,
//! the host tests bring theirs.
#![cfg_attr(not(fogona_gpu_governor), allow(dead_code))]
use core::sync::atomic::{fence, AtomicU32, Ordering::*};

const MAGIC: u32 = 0x4743_4c31;
const AGE_MS: u32 = 1500;
const BATTERY_MS: u64 = 10_000;
const AGAIN_MS: u64 = 600_000;

// Why the ceiling is where it is.
pub const INVALID: u32 = 1;
pub const STALE: u32 = 2;
pub const CPU_MISSING: u32 = 4;
pub const HOT_GPU: u32 = 8;
pub const HOT_CPU: u32 = 16;
pub const HOT_BATTERY: u32 = 32;
pub const BATTERY_MISSING: u32 = 64;
pub const CLOCK: u32 = 128;
pub const WARM: u32 = 256;
pub const NO_SUPPLY: u32 = 512;
pub const GRADE: u32 = 1024;
pub const COOLING: u32 = 2048;

/// The page's words.
pub type Page = [AtomicU32; 16];
// Those the supervisor reads back: the sequence, the step, its time, the trips, the supply.
pub const SEQUENCE: usize = 0;
pub const LEVEL: usize = 2;
pub const WHY: usize = 3;
pub const TIME: usize = 7;
pub const TRIPS: usize = 14;
pub const SUPPLY: usize = 15;

/// What is read now; temperatures in thousandths of a degree.
#[derive(Clone, Copy, Default)]
pub struct Input {
    pub now: u64,
    pub hz: u32,
    pub healthy: bool,
    /// The GPU's sensor: whether it answered, its word, and what that says.
    pub valid: bool,
    pub raw: u32,
    pub gpu: i32,
    /// Whether every big core's sensor said something possible, and the hottest of them.
    pub cpu_valid: bool,
    pub cpu: i32,
    pub battery: i32,
    /// Counts the battery's readings.
    pub battery_sequence: u32,
    /// All votes are acknowledged.
    pub supply: bool,
    /// The top step this chip was sold for.
    pub top: u32,
    pub period_us: u32,
    /// Development: act as if the GPU were this much hotter.
    pub rehearse: i32,
}
/// The top step a speed grade was sold for. The three steps are the same on every grade that has
/// them; an unknown grade gets none.
pub fn grade(bin: u32) -> u32 {
    match bin {
        // 1,114.8 MHz.
        0xeb => 2,
        // Tops below it, 600 MHz listed.
        0xd8 | 0x9d | 0x7f => 1,
        _ => 0,
    }
}
/// Whether `yes` has held for `span`, without a break.
fn held(since: &mut u64, now: u64, span: u64, yes: bool) -> bool {
    if !yes {
        *since = 0;
        return false;
    }
    if *since == 0 {
        *since = now;
    }
    now.wrapping_sub(*since) >= span
}
/// Whether something happened, and less than `span` ago.
fn recent(at: u64, now: u64, span: u64) -> bool {
    at != 0 && now.wrapping_sub(at) < span
}

/// Times, 0 for never, and what follows from them.
pub struct Ceiling {
    last: u64,
    cool: u64,
    warm: u64,
    tripped: u64,
    battery_at: u64,
    warmed: u64,
    hz: u32,
    step: u32,
    wait_ms: u32,
    warm_ms: u32,
    trips: u32,
    hot: bool,
    bad_clock: bool,
    battery_sequence: u32,
}
impl Ceiling {
    pub const NEW: Ceiling = Ceiling {
        last: 0, cool: 0, warm: 0, tripped: 0, battery_at: 0, warmed: 0, hz: 0, step: 0, wait_ms: 0, warm_ms: 0, trips: 0,
        hot: false, bad_clock: false, battery_sequence: 0,
    };
    fn go(&mut self, step: u32) {
        (self.step, self.cool, self.warm) = (step, 0, 0);
    }
    pub fn update(&mut self, page: &Page, i: &Input) {
        let (now, ms) = (i.now, i.hz as u64 / 1000);
        let since = |at: u64| now.wrapping_sub(at);
        let gpu = i.gpu + i.rehearse;
        let cpu = i.cpu;
        let mut why = 0;
        let mut note = |yes: bool, what: u32| if yes { why |= what };
        self.bad_clock |= i.hz == 0 || self.hz != 0 && self.hz != i.hz || now < self.last;
        note(self.bad_clock, CLOCK);
        note(!i.valid || !i.healthy, INVALID);
        note(self.last != 0 && now > self.last && now - self.last > ms * AGE_MS as u64, STALE);
        note(!i.cpu_valid || cpu <= 0 || cpu > 125_000, CPU_MISSING);
        // Power counts its readings; the same count for ten seconds is no reading.
        if i.battery_sequence != self.battery_sequence {
            (self.battery_sequence, self.battery_at) = (i.battery_sequence, now);
        }
        note(self.battery_at == 0 || since(self.battery_at) > ms * BATTERY_MS || i.battery <= 0, BATTERY_MISSING);
        let bad = why != 0;
        let mut hot = 0;
        for (yes, what) in [(i.valid && gpu >= 65_000, HOT_GPU), (i.cpu_valid && cpu >= 85_000, HOT_CPU), (i.battery >= 43_000, HOT_BATTERY)] {
            if yes {
                hot |= what;
            }
        }
        why |= hot;
        // Ten minutes without heat: a missing reading waits the shortest time again.
        if self.wait_ms == 0 || !recent(self.tripped, now, ms * AGAIN_MS) {
            self.wait_ms = 10_000;
        }
        if self.warm_ms == 0 || !recent(self.warmed, now, ms * AGAIN_MS) {
            self.warm_ms = 15_000;
        }
        if hot != 0 && !self.hot {
            self.wait_ms = if recent(self.tripped, now, ms * AGAIN_MS) { (self.wait_ms * 2).min(160_000) } else { 10_000 };
            self.trips = self.trips.wrapping_add(1);
            self.hot = true;
        }
        if hot != 0 {
            self.tripped = now;
        }
        if bad || hot != 0 {
            self.go(0);
        } else if self.step == 0 {
            let cool = gpu <= 60_000 && cpu <= 80_000 && i.battery <= 42_000;
            if held(&mut self.cool, now, ms * self.wait_ms as u64, cool) {
                self.go(1);
                self.hot = false;
            } else {
                why |= COOLING;
            }
        } else if self.step == 1 {
            let cool = gpu <= 58_000 && cpu <= 75_000 && i.battery <= 40_000;
            if held(&mut self.cool, now, ms * self.warm_ms as u64, cool) {
                (self.step, self.cool) = (2, 0);
            } else {
                why |= WARM;
            }
        } else {
            let warm = gpu >= 62_000 || cpu >= 80_000 || i.battery >= 41_000;
            if held(&mut self.warm, now, ms * 1000, warm) {
                self.warm_ms = if recent(self.warmed, now, ms * AGAIN_MS) { (self.warm_ms * 2).min(240_000) } else { 15_000 };
                self.warmed = now;
                self.go(1);
                why |= WARM;
            }
        }
        (self.last, self.hz) = (now, i.hz);
        let mut level = self.step;
        if level > i.top {
            level = i.top;
            why |= GRADE;
        }
        if !i.supply {
            level = 0;
            why |= NO_SUPPLY;
        }
        // An odd sequence while the words change.
        let sequence = page[SEQUENCE].load(Relaxed);
        page[SEQUENCE].store(sequence | 1, Relaxed);
        fence(SeqCst);
        let words = [
            MAGIC, level, why, i.gpu as u32, i.raw, i.valid as u32, now as u32, (now >> 32) as u32, i.hz, i.period_us,
            cpu as u32, AGE_MS, i.battery as u32, self.trips, i.supply as u32,
        ];
        for (word, value) in page[1..].iter().zip(words) {
            word.store(value, Relaxed);
        }
        page[SEQUENCE].store(sequence.wrapping_add(2) & !1, Release);
    }
}

/// The GPU service's two words say whether it must look again without being called: the clock is
/// up or moving, a step is wished for, or it holds the supply for a game that may have stopped.
pub fn must_wake(state: u32, said: u32) -> bool {
    state != 0 || said & 0x31 != 0
}

/// When to hold the supply votes. They are asked for when the GPU service first has a use for
/// them, and given back 30 s after the last use if `release`. Giving back: close the ceiling,
/// wait half a second, and only if the GPU still says 320 MHz let the votes go. The service says
/// "moving" before it reads the ceiling, so it cannot start up in between.
pub struct Votes {
    quiet: u64,
    closing: u64,
    pub request: bool,
}
#[derive(Clone, Copy, Default)]
pub struct Use {
    pub now: u64,
    pub hz: u32,
    pub interest: bool,
    pub state: u32,
    pub release: bool,
    pub acknowledged: bool,
}
impl Votes {
    pub const NEW: Votes = Votes { quiet: 0, closing: 0, request: false };
    /// Whether the ceiling may count on the supply.
    pub fn step(&mut self, i: &Use) -> bool {
        let ms = i.hz as u64 / 1000;
        if i.interest {
            *self = Votes { request: true, ..Votes::NEW };
        } else if self.request && i.state != 0 {
            (self.quiet, self.closing) = (0, 0);
        } else if self.request && i.release && held(&mut self.quiet, i.now, ms * 30_000, true) {
            if self.closing == 0 {
                self.closing = i.now;
            } else if i.now.wrapping_sub(self.closing) >= ms * 500 {
                *self = Votes::NEW;
            }
        }
        self.request && self.closing == 0 && i.acknowledged
    }
}
