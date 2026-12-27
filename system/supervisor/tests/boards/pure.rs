//! The Moto G Pure's own rules: suspend to RAM (sleep.rs), and the memory its connectivity chip
//! may reach (radio_window.rs).
#[path = "../../../../targets/moto-g-pure/monitor.rs"]
mod monitor;
#[path = "../../../../targets/moto-g-pure/radio_window.rs"]
mod radio_window;
#[path = "../../../../targets/moto-g-pure/sleep.rs"]
mod sleep;

mod suspend {
    use super::monitor::*;
    use super::sleep::*;
    use crate::devices;
    use std::cell::{Cell, RefCell};

    const PER_MS: u32 = 13_000; // the phone's 13 MHz
    const SECOND: u64 = 1000 * PER_MS as u64;
    // Power's requests (services/power/suspend.rs).
    const GET: u32 = 2;
    const DO: u32 = 3;
    const BY_DEADLINES: u32 = 0x100;
    const NO_ANSWER: u32 = u32::MAX;
    // The watchdog's mode: its key, and what LK leaves: on, a reset after the interrupt.
    const KEY: u32 = 0x2200_0000;
    const LK: u32 = 0x5d;
    /// On, and a reset at once.
    const RESETS: u32 = KEY | 0x55;
    const LENGTH: u32 = (15 * 64) << 5;
    const LENGTH_31_S: u32 = (31 * 64) << 5 | 8;
    const KICK: u32 = 0x1971;
    /// The power key's line, 144: register 4 of each, bit 16.
    const KEY_LINE: u32 = 1 << 16;
    const MCDI_THERE: usize = 7 * 4;
    const MCDI_ISOLATED: usize = 12 * 4;

    /// What the supervisor had set up when it called the kernel.
    struct Call {
        operation: u32,
        arguments: Vec<u32>,
        told: usize,
        watchdog: (u32, u32),
        key_wakes: bool,
    }
    /// The kernel, the clock and the SSPM.
    struct World {
        io: Io,
        now: Cell<u64>,
        due: Option<(u64, usize)>,
        sspm_answers: bool,
        /// The words of each command the SSPM was raised for.
        told: RefCell<Vec<[u32; 8]>>,
        calls: Vec<Call>,
        // How a park goes: refused, the cores busy in the kernel, those that did not answer, and
        // of these the ones that never will; and those an unpark loses.
        refuses: bool,
        busy: u32,
        stuck: u32,
        silent: u32,
        lost: u32,
    }
    impl Clock for World {
        fn now(&self) -> u64 {
            let (control, mailbox) = (self.io.mailbox_control, self.io.mailbox);
            if control.get(0) & 2 != 0 {
                control.put(0, 0);
                self.told.borrow_mut().push(std::array::from_fn(|i| mailbox.get(8 + 4 * i)));
                mailbox.put(8, 0);
                control.put(4, if self.sspm_answers { 2 } else { 0 });
            }
            self.now.set(self.now.get() + 1);
            self.now.get()
        }
        fn per_ms(&self) -> u32 {
            PER_MS
        }
        fn deadline(&self) -> Option<(u64, usize)> {
            self.due
        }
    }
    impl Monitor for World {
        fn operate(&mut self, operation: u32, arguments: &[u32]) -> Answer {
            if self.refuses && matches!(operation, PARK | UNPARK) {
                return Answer { count: -1, words: [0; 4] };
            }
            self.calls.push(Call {
                operation,
                arguments: arguments.to_vec(),
                told: self.told.borrow().len(),
                watchdog: (self.io.watchdog.get(0), self.io.watchdog.get(4)),
                key_wakes: self.io.eint.get(0x100 + 16) == KEY_LINE,
            });
            let words = match operation {
                PARK if self.busy | self.stuck != 0 => [0, self.busy | 1 << 31, self.stuck, self.silent],
                PARK => [0xfe, 0, 0, self.silent],
                UNPARK => [0, 0, 0, self.lost],
                SLEEP => {
                    self.now.set(self.now.get() + arguments[0] as u64 * SECOND);
                    [0x220, 0, 0x3ff, 1 << 9]
                }
                // The firmware's run sets the word Linux's is_spm_enabled reads.
                SPM_START => {
                    self.io.spm.put(0x13c, if arguments[0] != 0 { 0x1d } else { 0 });
                    [0, 0, 0x3ff, 0]
                }
                FIRMWARE => [0, 0, 0x3ff, 0],
                _ => [0x220, 0, 0x3ff, 0],
            };
            Answer { count: 4, words }
        }
    }
    struct Phone {
        s: Sleep,
        w: World,
        words: Words,
    }
    fn phone(cores: u32) -> Phone {
        let [watchdog, eint, mailbox, mailbox_control, spm, dram, dram_phy, dram_words, mcdi, mcdi_memory] = [(); 10].map(|_| devices::new());
        let io = Io { watchdog, eint, mailbox, mailbox_control, spm, dram, dram_phy, dram_words, mcdi, mcdi_memory };
        io.watchdog.put(0, LK);
        io.watchdog.put(4, LENGTH);
        let world = World {
            io, now: Cell::new(1000), due: None, sspm_answers: true, told: RefCell::default(), calls: Vec::new(),
            refuses: false, busy: 0, stuck: 0, silent: 0, lost: 0,
        };
        let mut s = Sleep::NEW;
        s.cores = cores;
        Phone { s, w: world, words: [0; 10] }
    }
    impl Phone {
        fn ask(&mut self, op: u32, value: u32, argument: u32) -> u32 {
            let io = Io { ..self.w.io };
            let result;
            (result, self.words) = self.s.request(&mut self.w, &io, op, value, argument);
            result
        }
        fn watchdog(&self) -> (u32, u32) {
            (self.w.io.watchdog.get(0), self.w.io.watchdog.get(4))
        }
        fn told(&self) -> Vec<[u32; 8]> {
            self.w.told.borrow().clone()
        }
        fn made(&self) -> Vec<(u32, u32)> {
            self.w.calls.iter().map(|c| (c.operation, c.arguments[0])).collect()
        }
        fn untouched(&self) -> bool {
            self.w.calls.is_empty() && self.told().is_empty() && self.watchdog() == (LK, LENGTH)
        }
    }

    #[test]
    fn every_sleep_is_covered_by_the_watchdog() {
        let mut p = phone(1);
        assert_eq!((p.ask(DO, 20, 0), p.made()), (DONE, vec![(SLEEP, 20)]));
        assert_eq!((p.w.calls[0].arguments.len(), p.w.calls[0].watchdog), (1, (RESETS, LENGTH_31_S)));
        // Put back as it was, and kicked.
        assert_eq!((p.watchdog(), p.w.io.watchdog.get(8)), ((KEY | LK, LENGTH | 8), KICK));
        assert_eq!(p.words, [0x220, 0, 0x3ff, 1 << 9, 20_000, 0, 0, 4, 20, 1]);
        // One that was off is on while asleep too.
        let mut p = phone(1);
        p.w.io.watchdog.put(0, 0);
        assert_eq!((p.ask(DO, 1, 0), p.w.calls[0].watchdog.0, p.watchdog().0), (DONE, KEY | 1, KEY));
    }
    #[test]
    fn a_sleep_longer_than_the_watchdog_or_an_unknown_one_is_refused() {
        let mut p = phone(1);
        for (seconds, way) in [(MOST_SECONDS + 1, 0), (0xff, 0), (0, 0), (5, 5), (5, 8), (5, 0x200), (5, 0x1000_0001)] {
            assert_eq!(p.ask(DO, seconds, way), REFUSED, "{seconds} {way}");
        }
        assert_eq!(p.ask(1, 5, 0), REFUSED);
        assert!(p.untouched());
        // The bring-up sleeps pass their way on.
        assert_eq!((p.ask(DO, MOST_SECONDS, 3), p.w.calls[0].arguments.clone()), (DONE, vec![25, 3]));
    }
    #[test]
    fn an_automatic_sleep_ends_by_the_next_deadline() {
        let mut p = phone(1);
        let after = |p: &Phone, ms: u64| Some((p.w.now.get() + ms * PER_MS as u64, 22));
        p.w.due = after(&p, 7500);
        assert_eq!((p.ask(DO, 20, BY_DEADLINES), p.made(), p.words[8]), (DONE, vec![(SLEEP, 7)], 7));
        // One due within a second: no sleep, nothing touched; when and whose.
        let mut p = phone(1);
        p.w.due = after(&p, 500);
        assert_eq!((p.ask(DO, 20, BY_DEADLINES), p.words[4], p.words[8]), (DEFERRED, 499, 22));
        p.w.due = Some((p.w.now.get() - 1, 22));
        assert_eq!((p.ask(DO, 20, BY_DEADLINES), p.words[4]), (DEFERRED, 0));
        p.w.due = after(&p, 500);
        assert_eq!(p.ask(DO, 5, BY_DEADLINES | 3), DEFERRED);
        assert!(p.untouched());
        // The cable's sleeps are made as asked, deadlines served late; and later ones change nothing.
        assert_eq!((p.ask(DO, 5, 0), p.made()), (DONE, vec![(SLEEP, 5)]));
        p.w.due = after(&p, 60_000);
        assert_eq!((p.ask(DO, 20, BY_DEADLINES), p.made()[1]), (DONE, (SLEEP, 20)));
    }
    #[test]
    fn the_sspm_is_told_around_the_sleep() {
        let mut p = phone(1);
        assert_eq!((p.ask(DO, 5, 0), p.w.calls[0].told, p.words[5], p.words[6]), (DONE, 1, 0, 0));
        let told = p.told();
        assert_eq!((told.len(), told[0][0], told[1][0]), (2, 0, 1));
        // With the time as the factory kernel sends it: ns since the start and the counter, low
        // words first.
        let count = |words: &[u32; 8]| words[3] as u64 | (words[4] as u64) << 32;
        for words in &told {
            assert!(count(words) > 1000 && words[1] as u64 | (words[2] as u64) << 32 == count(words) * 1_000_000 / 13_000);
            assert_eq!(words[5..], [0; 3]);
        }
        assert!(count(&told[1]) > count(&told[0]) + 5 * SECOND);
        // Not for the core alone (way 2).
        let mut p = phone(1);
        assert_eq!((p.ask(DO, 5, 2), p.told().len(), p.words[5], p.words[6]), (DONE, 0, NO_ANSWER, NO_ANSWER));
        // One that does not answer is waited for 20 ms, and the sleep is made.
        let mut p = phone(1);
        p.w.sspm_answers = false;
        let start = p.w.now.get();
        assert_eq!((p.ask(DO, 1, 0), p.made().len(), p.words[5]), (DONE, 1, NO_ANSWER));
        assert!(p.w.now.get() - start >= SECOND + 40 * PER_MS as u64);
        // The two commands alone (bring-up).
        let mut p = phone(1);
        assert_eq!((p.ask(DO, 0x200, 0), p.made().len(), p.told().len(), p.words[0]), (DONE, 0, 2, 0));
    }
    #[test]
    fn the_power_keys_line_is_unmasked_only_while_asleep() {
        let mut p = phone(1);
        assert_eq!((p.ask(DO, 5, 0), p.w.calls[0].key_wakes), (DONE, true));
        // Masked and acknowledged after it; a level-high line of this domain.
        for register in [0x040, 0x0c0, 0x180, 0x340, 0x400] {
            assert_eq!(p.w.io.eint.get(register + 16), KEY_LINE, "{register:#x}");
        }
    }
    #[test]
    fn the_stall_checks_do_not_count_a_sleep() {
        let mut p = phone(1);
        // Near the 32-bit wrap, so the stamps wrap during the sleep.
        let start = (5 << 32) - 3 * SECOND;
        p.w.now.set(start);
        let busy = start as u32;
        let since = |p: &Phone, stamp: u32, now: u64| p.s.awake_since(stamp, now, PER_MS);
        assert_eq!(since(&p, busy, start), busy);
        assert_eq!(p.ask(DO, 10, 0), DONE);
        // The sleep is what a stamp made in it is moved to the end of.
        let now = p.w.now.get() + 2 * SECOND;
        let end = since(&p, (start + 5 * SECOND) as u32, now);
        let length = since(&p, busy, now).wrapping_sub(busy);
        assert!((10 * SECOND..11 * SECOND).contains(&(length as u64)));
        assert!(end.wrapping_sub(busy) as u64 >= length as u64 && end.wrapping_sub(busy) as u64 - (length as u64) < SECOND);
        assert_eq!((since(&p, 0, now), since(&p, end.wrapping_add(7), now)), (0, end.wrapping_add(7)));
        // Long after it a fresh stamp is never taken for one before it, and an old one is as it is.
        let later = p.w.now.get() + 200 * SECOND;
        assert_eq!([busy, later as u32 - 5].map(|stamp| since(&p, stamp, later)), [busy, later as u32 - 5]);
        // Two sleeps since a stamp: both lengths.
        p.w.now.set(p.w.now.get() + 8 * SECOND);
        assert_eq!(p.ask(DO, 5, 0), DONE);
        let now = p.w.now.get() + SECOND;
        let second = since(&p, end.wrapping_add(SECOND as u32), now).wrapping_sub(end.wrapping_add(SECOND as u32));
        assert!((5 * SECOND..6 * SECOND).contains(&(second as u64)));
        assert_eq!(since(&p, busy, now), busy.wrapping_add(length).wrapping_add(second));
        // More than it keeps: the oldest are forgotten, the eight last count.
        for _ in 0..12 {
            assert_eq!(p.ask(DO, 1, 0), DONE);
        }
        let moved = since(&p, p.w.now.get() as u32 - 13 * SECOND as u32, p.w.now.get()) as u64;
        assert!(moved > 0 && p.s.count == 14);
    }
    #[test]
    fn the_other_requests() {
        let mut p = phone(1);
        assert_eq!((p.ask(GET, 0, 0), p.ask(GET, QUERIES - 1, 0), p.ask(GET, QUERIES, 0)), (DONE, DONE, REFUSED));
        assert_eq!((p.ask(DO, 0x102, 0), p.ask(DO, 0x100 + FIRMWARES, 0)), (DONE, REFUSED));
        assert_eq!(p.made(), [(QUERY, 0), (QUERY, QUERIES - 1), (FIRMWARE, 2)]);
        p.w.io.watchdog.put(0x0c, 0x55);
        assert_eq!((p.ask(GET, 0x300, 0), p.words[..3].to_vec()), (DONE, vec![LK, LENGTH, 0x55]));
        for (i, register) in [0x000, 0x080, 0x140, 0x300, 0x400].into_iter().enumerate() {
            p.w.io.eint.put(register + 4 * 7, 1 << i);
        }
        assert_eq!((p.ask(GET, 0x207, 0), p.words[..6].to_vec(), p.ask(GET, 0x208, 0)), (DONE, vec![1, 2, 4, 8, 16, 0], REFUSED));
    }
    #[test]
    fn the_other_cores_are_parked_around_a_sleep() {
        // Before the SSPM hears of the suspend, and unparked after it heard of the resume, all
        // under the watchdog.
        let mut p = phone(8);
        assert_eq!((p.ask(DO, 5, 0), p.made()), (DONE, vec![(PARK, 0), (SLEEP, 5), (UNPARK, 0)]));
        assert_eq!(p.w.calls.iter().map(|c| (c.told, c.watchdog.0)).collect::<Vec<_>>(), [(0, RESETS), (1, RESETS), (2, RESETS)]);
        assert_eq!((p.watchdog().0, p.words[3]), (KEY | LK, 1 << 9));
        assert_eq!((p.ask(GET, 0x500, 0), p.words[..7].to_vec()), (DONE, vec![0xfe, 0, 0, 0, 0, 8, 0]));
        // The SSPM's commands alone park nothing, so they stay refused.
        assert_eq!((p.ask(DO, 0x200, 0), p.told().len()), (REFUSED, 2));
        // One core: no park.
        let mut p = phone(1);
        assert_eq!((p.ask(DO, 5, 0), p.made()), (DONE, vec![(SLEEP, 5)]));
    }
    #[test]
    fn a_lost_core_is_no_sleep_that_came_back_and_the_last() {
        let mut p = phone(8);
        p.w.lost = 0x10;
        assert_eq!((p.ask(DO, 5, 0), p.words[3]), (LOST, 1 << 9));
        // The watchdog stays on: the kernel would wait for that core at its next remote call.
        assert_eq!((p.watchdog(), p.w.io.watchdog.get(8)), ((RESETS, LENGTH_31_S), KICK));
        assert_eq!((p.ask(GET, 0x500, 0), p.words[4], p.words[6]), (DONE, 0x10, 0x10));
        // Every later sleep and park is refused without a call.
        assert_eq!((p.ask(DO, 5, 0), p.ask(DO, 0x600, 0), p.made().len(), p.watchdog().0), (REFUSED, REFUSED, 3, RESETS));
        // One that never answered the park may still turn off: lost too.
        let mut p = phone(8);
        (p.w.stuck, p.w.silent) = (4, 4);
        assert_eq!((p.ask(DO, 5, 0), p.ask(DO, 5, 0), p.made().len(), p.told().len(), p.watchdog().0), (LOST, REFUSED, 1, 0, RESETS));
        // As the probe finds it.
        let mut p = phone(8);
        p.w.lost = 0x80;
        assert_eq!((p.ask(DO, 0x600, 0), p.words[7], p.ask(DO, 5, 0), p.made().len(), p.watchdog().0), (LOST, 0x80, REFUSED, 2, RESETS));
    }
    #[test]
    fn a_park_that_does_not_happen_is_no_sleep() {
        // A kernel that cannot, one core that was in the kernel just then (no failure), and one
        // that did not answer: neither the SSPM nor the power key's line touched, the watchdog
        // put back.
        for (refuses, busy, stuck, result) in [(true, 0, 0, REFUSED), (false, 8, 0, DEFERRED), (false, 0, 4, REFUSED)] {
            let mut p = phone(8);
            (p.w.refuses, p.w.busy, p.w.stuck) = (refuses, busy, stuck);
            assert_eq!((p.ask(DO, 5, 0), p.made().len(), p.told().len()), (result, !refuses as usize, 0));
            assert_eq!((p.words[2], p.w.io.eint.get(0x100 + 16), p.watchdog().0), (stuck, 0, KEY | LK));
        }
    }
    #[test]
    fn a_probe_parks_and_comes_straight_back() {
        let mut p = phone(8);
        p.w.io.spm.put(0x180, 0x1234);
        p.w.io.spm.put(0x2a4, 0x5678);
        assert_eq!((p.ask(DO, 0x600, 0), p.made(), p.w.calls[1].watchdog.0, p.watchdog().0), (DONE, vec![(PARK, 0), (UNPARK, 0)], RESETS, KEY | LK));
        // What the SPM says while they are off takes the place of the busy and the stuck.
        assert_eq!(p.words, [0xfe, 0x1234, 0x5678, 0, 0, 0, 0, 0, 4, 4]);
        // Way 2, in Linux's order: every core there before the park and after; way 3 after
        // MCDI's memory is cleared as Linux's driver does, its first words kept.
        let (mcdi, memory) = (p.w.io.mcdi, p.w.io.mcdi_memory);
        assert_eq!((p.ask(DO, 0x602, 0), mcdi.get(MCDI_THERE), mcdi.get(MCDI_ISOLATED), p.words[1]), (DONE, 0xff, 0, 0x1234));
        for (at, word) in [(0xfc, 5), (0x100, 0xabcd), (0x8fc, 7), (0x900, 9)] {
            memory.put(at, word);
        }
        assert_eq!((p.ask(DO, 0x603, 0), [0xfc, 0x100, 0x8fc, 0x900].map(|at| memory.get(at))), (DONE, [5, 0, 0, 9]));
        assert_eq!((p.ask(GET, 0x707, 0), p.words[0], p.ask(DO, 0x604, 0)), (DONE, 0xabcd, REFUSED));
    }
    #[test]
    fn mcdis_masks_are_written_as_linux_does() {
        let mut p = phone(8);
        let mcdi = p.w.io.mcdi;
        mcdi.put(MCDI_ISOLATED, 0xfe);
        mcdi.put(4 * 33, 0x1234);
        // Its start: nothing isolated, every core there; then the first alone.
        assert_eq!((p.ask(DO, 0x700, 0), mcdi.get(MCDI_ISOLATED), mcdi.get(MCDI_THERE)), (DONE, 0, 0xff));
        assert_eq!((p.ask(DO, 0x701, 0), mcdi.get(MCDI_THERE), p.words[0]), (DONE, 1, 1));
        assert_eq!((p.ask(DO, 0x702, 0), mcdi.get(MCDI_THERE), p.ask(DO, 0x703, 0)), (DONE, 0xff, REFUSED));
        // Its words, ten at a time, and none past the last.
        mcdi.put(4 * 64, 9);
        assert_eq!((p.ask(GET, 0x703, 0), p.words[3], p.ask(GET, 0x706, 0), p.words[4]), (DONE, 0x1234, DONE, 0));
        assert!(p.made().is_empty());
    }

    /// Channel A's registers for a data rate: PLL multiplier `n`, its two dividers `p` and `d`, and
    /// the half-rate bit, at a shuffle level and a bank.
    fn dram(p: &Phone, kind: u32, (level, bank): (u32, u32), n: u32, dividers: (u32, u32), half: bool) {
        let (io, base) = (&p.w.io, 0x500 * level as usize);
        io.dram_words.put(0, 0x5350_4d01);
        io.dram_words.put(4, 0x100 | kind);
        io.dram.put(0xe4, level << 1 | 0x100);
        io.dram_phy.put(0x510, bank << 31 | 0x1234);
        let (pll, divider) = if bank != 0 { (0xd94, 0xda0) } else { (0xd9c, 0xda8) };
        io.dram_phy.put(pll + base, n << 24 | 0x5a5a);
        io.dram_phy.put(divider + base, dividers.0 << 18 | dividers.1 | 0x40);
        io.dram_phy.put(0xd18 + base, (half as u32) << 27);
    }
    #[test]
    fn the_drams_rate_picks_the_spms_firmware() {
        // The factory kernel's names: 52 MHz x n / 2^p >> d >> half. And its table; nothing for
        // what that does not name.
        const NONE: u32 = u32::MAX;
        for (kind, at, n, dividers, half, rate, firmware) in [
            (3, (0, 0), 123, (0, 1), false, 3200, 1), // 52 x 123 / 2 = 3198
            (2, (0, 0), 123, (0, 1), false, 3200, 0),
            (1, (0, 0), 123, (0, 1), false, 0, 2),
            (0, (0, 0), 123, (0, 1), false, 0, NONE),
            (3, (2, 1), 92, (0, 1), false, 2400, 4), // 2392, another level and bank
            (2, (2, 1), 92, (0, 1), false, 2400, 3),
            (3, (1, 0), 236, (1, 2), false, 1534, NONE), // 26 x 236 >> 2
            (1, (1, 0), 236, (1, 2), false, 1534, 2),
            (1, (0, 0), 143, (0, 2), false, 1866, 2), // 1859
            (1, (0, 0), 92, (0, 2), false, 1200, 2),  // 1196
            (3, (0, 0), 123, (0, 2), false, 1600, NONE), // 1599
            (3, (0, 0), 123, (0, 0), true, 3200, 1), // 6396 / 2
            (3, (0, 0), 124, (0, 1), false, 0, NONE), // 3224
        ] {
            let mut p = phone(1);
            dram(&p, kind, at, n, dividers, half);
            assert_eq!((p.ask(GET, 0x400, 0), p.words[..3].to_vec()), (DONE, vec![kind, rate, firmware]), "{kind} {n} {dividers:?}");
            assert_eq!((p.words[3], p.words[4], p.made().len()), (at.0 << 1 | 0x100, n << 24 | 0x5a5a, 0));
        }
        // The loader found no type.
        let mut p = phone(1);
        dram(&p, 3, (0, 0), 123, (0, 1), false);
        p.w.io.dram_words.put(0, 0x5350_4d00);
        assert_eq!((p.ask(GET, 0x400, 0), p.words[0], p.words[2]), (DONE, 0, NONE));
    }
    #[test]
    fn the_spms_firmware_is_started_as_the_factory_kernel_does() {
        // It is no sleep: with other cores online too.
        for cores in [1, 8] {
            let mut p = phone(cores);
            dram(&p, 3, (0, 0), 123, (0, 1), false);
            // The image for LPDDR4X at 3200, then mtk_spmfw_init's two calls.
            assert_eq!((p.ask(DO, 0x300, 0), p.made()), (DONE, vec![(FIRMWARE, 1), (SPM_START, 0), (SPM_START, 1)]));
            assert_eq!(p.words[7..], [0, 0, 0x1d]);
            // Running already: nothing made.
            assert_eq!((p.ask(DO, 0x300, 0), p.made().len(), p.words[8]), (DONE, 3, 1 << 8));
        }
        // A DRAM it cannot name.
        let mut p = phone(1);
        dram(&p, 3, (0, 0), 124, (0, 1), false);
        assert_eq!(p.ask(DO, 0x300, 0), REFUSED);
        assert!(p.untouched());
    }
}

/// The secure monitor's memory regions, and what it does wrong.
mod radio {
    use super::monitor::*;
    use super::radio_window::*;

    /// The secure firmware's own reservation, as the phone has it.
    const TEE: [u32; 4] = [0x3fc0, 0x3fdf, 0xb6_9b69, 0xb6_9d6d];
    #[derive(Default)]
    struct Regions {
        radio: [u32; 4],
        secure: [u32; 4],
        /// Regions set by either reader's interface, and by the second.
        writes: u32,
        offset_writes: u32,
        denies: bool,
        /// Its answers do not follow what is set.
        stale: bool,
        first_silent: bool,
        second_answers: bool,
        refuses: bool,
    }
    impl Monitor for Regions {
        fn operate(&mut self, operation: u32, arguments: &[u32]) -> Answer {
            let [a, b] = arguments else { panic!() };
            let read = |s: &Self| match b {
                25 => s.radio[*a as usize],
                29 => s.secure[*a as usize],
                _ => panic!("region {b}"),
            };
            let word = match operation {
                REGION_READ if self.first_silent => u32::MAX,
                REGION_READ => read(self),
                REGION_READ_OFFSET if !self.second_answers => u32::MAX,
                REGION_READ_OFFSET if self.stale => 0,
                REGION_READ_OFFSET => read(self),
                REGION_SET => {
                    self.writes += 1;
                    self.offset_writes += b;
                    let locked = self.radio[2] >> 31 != 0;
                    if self.denies || locked {
                        u32::MAX
                    } else {
                        // What the kernel has for the two steps (platform/sel4/board/wifi/table.h).
                        (self.radio[0], self.radio[1]) = (0x200, 0x26f);
                        self.radio[3 - *a as usize] = [0xb6_db6d, 0x80b6_da28][*a as usize];
                        0
                    }
                }
                _ => panic!("operation {operation:#x}"),
            };
            Answer { count: if self.refuses { -1 } else { 1 }, words: [word, 0, 0, 0] }
        }
    }
    fn ask(m: &mut Regions, prepare: bool, reader: u32) -> u32 {
        let mut window = Window::NEW;
        window.request(m, prepare, reader)
    }

    #[test]
    fn the_radios_window_is_programmed_only_where_it_is_free() {
        let mut m = Regions { secure: [0x324, 0, 0, 0], ..Default::default() };
        let mut w = Window::NEW;
        assert_eq!((w.request(&mut m, true, AUTO), w.seen[1][0]), (0x11, 0x324));
        // Somebody else's; then nothing that answers; then free, but not to be programmed.
        m.radio[2] = u32::MAX;
        assert_eq!((w.request(&mut m, true, AUTO), w.seen[0][2], w.seen[1][0]), (0x10, u32::MAX, 0x324));
        let silent = Regions { radio: [u32::MAX; 4], secure: [u32::MAX; 4], ..Default::default() };
        m = silent;
        assert_eq!(ask(&mut m, true, AUTO), 0x42);
        assert_eq!((ask(&mut Regions::default(), false, AUTO), m.writes), (0x50, 0));
        // The secure firmware's, in the way or no region at all.
        for secure in [[0x245, 0x245, 0, 0], [0x1ff, 0x200, 0, 0], [0x26f, 0x300, 0, 0], [0x3000, 0xc000, 0, 0], [0x3fc0, 0x3fdf, u32::MAX, 0], [0x3fc0, 0x3fdf, 0, u32::MAX]] {
            let mut m = Regions { secure, ..Default::default() };
            assert_eq!((ask(&mut m, true, AUTO), m.writes), (0x11, 0), "{secure:x?}");
        }
        for secure in [[0x100, 0x1ff, 0, 0], [0x270, 0x271, 0, 0], TEE] {
            assert_eq!(ask(&mut Regions { secure, ..Default::default() }, true, AUTO), READY, "{secure:x?}");
        }
        // A kernel that refuses a call: never an answer of the monitor's.
        assert_eq!(ask(&mut Regions { refuses: true, ..Default::default() }, true, AUTO), REFUSED);
    }
    #[test]
    fn it_is_believed_only_when_it_reads_back() {
        let mut m = Regions { secure: TEE, denies: true, ..Default::default() };
        assert_eq!((ask(&mut m, true, AUTO), m.writes), (0x20, 1));
        (m.denies, m.writes) = (false, 0);
        assert_eq!((ask(&mut m, true, AUTO), m.writes), (READY, 2));
        // Read and write for all eight domains but 0 and 2.
        for domain in 0..16 {
            let permission = m.radio[2 + domain / 8] >> (domain % 8 * 3) & 7;
            assert_eq!(permission, if domain == 0 || domain == 2 { 0 } else { 5 });
        }
        // Again: it is there. By the reader that has no answer, or the other.
        (m.first_silent, m.second_answers) = (true, true);
        assert_eq!([PRIMARY, BY_OFFSET, AUTO].map(|reader| ask(&mut m, false, reader)), [0x40, READY, READY]);
        assert_eq!((m.writes, m.offset_writes), (2, 0));
        // Programmed by the second interface where only that one answers.
        m.radio = [0; 4];
        assert_eq!((ask(&mut m, true, AUTO), m.offset_writes, ask(&mut m, true, AUTO), m.offset_writes), (READY, 2, READY, 2));
        // Answers that do not follow: the second step, with the lock, is not made.
        (m.radio, m.stale) = ([0; 4], true);
        assert_eq!((ask(&mut m, true, AUTO), m.offset_writes, m.radio[2], m.secure), (0x20, 3, 0, TEE));
    }
    /// Every state of the two regions, every fault of the monitor's and every request.
    #[test]
    fn whatever_the_monitor_does() {
        let set = [0x200, 0x26f, 0x80b6_da28, 0xb6_db6d];
        let (mut asked, mut made, mut ready) = (0, 0, 0);
        for radio in [[0; 4], set, [0, 0, 0x123, 0], [u32::MAX; 4]] {
            for secure in [[0; 4], TEE, [0x245, 0x245, 1, 1], [0x400, 0x3ff, 1, 1]] {
                for faults in 0..16 {
                    for (prepare, reader) in [false, true].into_iter().flat_map(|p| [AUTO, PRIMARY, BY_OFFSET].map(|r| (p, r))) {
                        let [denies, stale, first_silent, second_answers] = [1, 2, 4, 8].map(|bit| faults & bit != 0);
                        let mut m = Regions { radio, secure, denies, stale, first_silent, second_answers, ..Default::default() };
                        let found = ask(&mut m, prepare, reader);
                        asked += 1;
                        made += (m.writes != 0) as u32;
                        ready += (found == READY) as u32;
                        // Only a free window is programmed, only when that was asked for, and none
                        // over the secure firmware's. (A reader that answers 0 for everything makes
                        // any look free.)
                        let free = radio == [0; 4] && (secure == [0; 4] || secure == TEE) || stale;
                        assert!(m.writes == 0 || prepare && free && m.writes <= 2);
                        assert_eq!(m.secure, secure);
                        // And it is said to be ready only when it is.
                        assert!(found != READY || m.radio == set, "{:x?} {found:#x}", m.radio);
                    }
                }
            }
        }
        assert!((asked, made > 0, ready > 0) == (1536, true, true));
    }
    #[test]
    fn a_failure_is_never_taken_for_random_numbers() {
        let random = |count, words| Answer { count, words }.random();
        for words in [[0x1111_1111, 0x2222_2222, 0x3333_3333, 0x4444_4444], [0, 2, 3, 4]] {
            assert_eq!(random(4, words), Some(words));
            assert_eq!((random(1, words), random(-1, words)), (None, None));
        }
        // An error with the arguments as they were; the emulator's; and words that repeat.
        for words in [[u32::MAX, 0x7472_6e67, 0, 0], [0; 4], [5, 7, 7, 7], [5, 7, 0, 9]] {
            assert_eq!(random(4, words), None);
        }
    }
}
