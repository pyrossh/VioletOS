//! How often a component may start again on its own after a fault (runtime/open/contain.rs, and
//! the bridges, Bluetooth and the GPU service): three times without a quiet period between, and
//! eight times in all. After that the fault is handled as any other component's.

pub const LIMIT: u32 = 3;
pub const QUIET_MS: u64 = 10_000;
pub const TOTAL: u32 = 8;

#[derive(Clone, Copy)]
pub struct Warm {
    /// When the last fault came, in counter ticks.
    last: u64,
    /// Restarts since the last quiet period, and since the supervisor started.
    count: u32,
    total: u32,
}
impl Warm {
    pub const NEW: Warm = Warm { last: 0, count: 0, total: 0 };
    /// A fault came at `now`; `quiet` is QUIET_MS in ticks. Whether to start the thread again.
    pub fn allowed(&mut self, now: u64, quiet: u64) -> bool {
        if now.wrapping_sub(self.last) > quiet {
            self.count = 0;
        }
        self.last = now;
        if self.count >= LIMIT || self.total >= TOTAL {
            return false;
        }
        self.count += 1;
        self.total += 1;
        true
    }
}
