//! The viewer's touch reports as the fixture reads them from UART0: six bytes each, a press {9, x,
//! y, low bits, 1, 1} or a release of six zeros (tools/emulator/viewer.c send_report). Nothing
//! marks where one starts, so a lost byte would put every later report out of step; this finds its
//! place again.

pub const BYTES: usize = 6;
pub const STALE_MS: u32 = 200;

pub struct Report {
    pub current: [u8; BYTES],
    pending: [u8; BYTES],
    pub count: usize,
    /// When the last byte came, in ticks.
    last: u32,
}
impl Report {
    pub const NEW: Report = Report { current: [0; BYTES], pending: [0; BYTES], count: 0, last: 0 };

    /// One byte; true when it completes a report, now in `current`. Six bytes that are not a
    /// report are out of step: the first is dropped and the search goes on, so a lost byte costs
    /// its own report and the next one is read whole.
    pub fn byte(&mut self, byte: u8, now: u32) -> bool {
        self.pending[self.count] = byte;
        self.count += 1;
        self.last = now;
        if self.count < BYTES {
            return false;
        }
        if !matches!(self.pending, [9, _, _, _, 1, 1] | [0, 0, 0, 0, 0, 0]) {
            self.pending.copy_within(1.., 0);
            self.count -= 1;
            return false;
        }
        self.current = self.pending;
        self.count = 0;
        true
    }

    /// When a poll finds nothing to read. The host writes a report whole, so one still unfinished
    /// after `stale` ticks lost a byte and no later report has come to show it. It is dropped and
    /// the finger lifted: it may have been the release.
    pub fn idle(&mut self, now: u32, stale: u32) {
        if self.count != 0 && now.wrapping_sub(self.last) >= stale {
            self.count = 0;
            self.current = [0; BYTES];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const STALE: u32 = 200;
    const DOWN: [u8; 6] = [9, 22, 50, 0x85, 1, 1];
    const MOVED: [u8; 6] = [9, 23, 51, 0x12, 1, 1];
    const UP: [u8; 6] = [0; 6];

    /// A report without its byte `lost` (6: whole); the last answer.
    fn send(r: &mut Report, report: [u8; 6], lost: usize, now: u32) -> bool {
        (0..6).filter(|&i| i != lost).fold(false, |_, i| r.byte(report[i], now))
    }

    #[test]
    fn whole_reports_arrive_as_sent_and_a_held_finger_stays_down() {
        let mut r = Report::NEW;
        for i in 0..5 {
            assert!(!r.byte(DOWN[i], 0));
        }
        assert_eq!(r.current, UP);
        assert!(r.byte(DOWN[5], 0));
        r.idle(100_000, STALE);
        assert_eq!(r.current, DOWN);
        // One that is split across polls is kept until it is stale.
        for i in 0..6 {
            let now = 1000 + i as u32 * (STALE - 1);
            r.idle(now, STALE);
            r.byte(MOVED[i], now);
        }
        assert_eq!(r.current, MOVED);
    }

    #[test]
    fn whichever_byte_of_a_press_is_lost_nothing_is_misread() {
        for y in 0..1600u32 {
            let x = y * 7 % 720;
            let press = [9, (x >> 4) as u8, (y >> 4) as u8, ((x & 15) << 4 | y & 15) as u8, 1, 1];
            for lost in 0..6 {
                // The finger stays as it was until the next report, which is read whole.
                let mut r = Report::NEW;
                assert!(!send(&mut r, press, lost, 0));
                for i in 0..6 {
                    assert_eq!(r.current, UP);
                    assert_eq!(r.byte(MOVED[i], 0), i == 5);
                }
                assert_eq!(r.current, MOVED);
                send(&mut r, UP, 6, 0);
                assert_eq!((r.current, r.count), (UP, 0));
                // The same when a release follows.
                send(&mut r, press, lost, 0);
                send(&mut r, UP, 6, 0);
                assert_eq!(r.current, UP);
            }
        }
    }

    #[test]
    fn a_release_that_lost_a_byte_lifts_the_finger_at_the_first_pause() {
        for lost in 0..6 {
            let mut r = Report::NEW;
            let now = u32::MAX - 50; // The clock wraps.
            send(&mut r, DOWN, 6, now);
            send(&mut r, UP, lost, now);
            r.idle(now.wrapping_add(STALE - 1), STALE);
            assert_eq!((r.count, r.current), (5, DOWN));
            r.idle(now.wrapping_add(STALE), STALE);
            assert_eq!((r.count, r.current), (0, UP));
            assert!(send(&mut r, MOVED, 6, now.wrapping_add(STALE)));
            assert_eq!(r.current, MOVED);
        }
    }
}
