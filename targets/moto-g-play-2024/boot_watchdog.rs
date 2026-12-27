//! When the watchdog that the loader armed is served, left alone or switched off (README "Going
//! back by itself"). Pure: the supervisor's health check asks every 100 ms, the host tests ask too.

const LIMIT_S: u64 = 15 * 60;
/// "TRIA", Storage's word that the running image is in a slot not yet marked successful
/// (services/storage/storage.rs READY_PAGE, word 7).
pub const TRIAL_WORD: usize = 7;
pub const TRIAL: u32 = 0x4149_5254;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Do {
    Serve,
    /// The start proved healthy: never again a reset by it.
    Off,
    /// Leave it alone: it resets the phone.
    Bite,
}

/// What came of asking Storage to mark the slot (storage.rs "OTAK": 0 marked before, 1 marked
/// now, 2 held, as this start is only a try and the next restart goes back), as the USB status
/// says it (mark_result): 0 not asked yet, 1 or 2 marked, 3 refused or failed, 4 held.
pub const FAILED: u32 = 3;
pub const HELD: u32 = 4;
pub fn mark_result(ok: bool, answer: u32) -> u32 {
    match answer {
        0 | 1 if ok => 1 + answer,
        2 if ok => HELD,
        _ => FAILED,
    }
}

/// Outlives a rebuild of the components, so a system that keeps failing cannot restart its time.
pub struct Watchdog {
    first: u64,
    /// The slot is known to be on trial.
    pub trial: bool,
    pub late: bool,
}
impl Watchdog {
    pub const NEW: Watchdog = Watchdog { first: 0, trial: false, late: false };
    /// `mark`: the last such result. It is first asked after 20 s of health. A try that got that
    /// far has proved as much as a marked slot: it runs for as long as its owner likes. Only a
    /// slot known to be on trial has a time limit. A proven slot or an image started by `fastboot
    /// boot` has none, and there a refused mark must not reset a phone that works. On a trial it
    /// is a failure: the request is repeated, and the limit ends a start that cannot be marked.
    pub fn step(&mut self, now: u64, ticks_per_second: u64, on_trial: bool, mark: u32) -> Do {
        self.trial |= on_trial;
        if matches!(mark, 1 | 2 | HELD) || mark != 0 && !self.trial {
            return Do::Off;
        }
        if self.first == 0 {
            self.first = now;
        }
        if self.trial && now.wrapping_sub(self.first) > LIMIT_S * ticks_per_second {
            self.late = true;
        }
        if self.late { Do::Bite } else { Do::Serve }
    }
}
