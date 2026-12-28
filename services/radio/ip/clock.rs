//! The network's milliseconds, from the phone's counter, which starts anew every few minutes. The network
//! asks much more often than that.
pub struct Clock {
    last: u32,
    rest: u32,
    ms: u32,
}
impl Clock {
    pub const NEW: Self = Self { last: 0, rest: 0, ms: 0 };
    /// The time when the counter is `ticks`.
    pub fn at(&mut self, ticks: u32, per_ms: u32) -> u32 {
        let passed = u64::from(self.rest) + u64::from(ticks.wrapping_sub(self.last));
        let per_ms = u64::from(per_ms.max(1));
        (self.last, self.rest) = (ticks, (passed % per_ms) as u32);
        self.ms = self.ms.wrapping_add((passed / per_ms) as u32);
        self.ms
    }
}
