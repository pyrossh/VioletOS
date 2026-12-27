//! Suspend to RAM: the supervisor's half (Power's is suspend.rs; services/power/README.md,
//! "Suspend to RAM"). Power asks; the supervisor holds the kernel's capability (monitor.rs) and
//! makes every step of a sleep that reaches past Power's own hardware, each a fixed sequence:
//! Power chooses only a sleep's length and, for bring-up, its way.
//!
//!  - The length: at most MOST_SECONDS, which the watchdog covers. An automatic sleep
//!    (BY_DEADLINES) also ends no later than the earliest deadline another process has asked the
//!    timekeeper for (Power passes its own as the length), and one due within a second defers it.
//!    The cable's run of sleeps (bring-up) is made as asked, deadlines served late.
//!  - The watchdog (LK leaves it on; Touch kicks it while this supervisor's heartbeat moves,
//!    services/touch/watchdog.rs): for every sleep it is on, in reset mode, at 31 s, so a sleep
//!    that does not come back resets the phone. Afterwards it is put back as it was and kicked,
//!    unless a core is lost: then it stays in reset mode.
//!  - The SSPM, the power co-processor: told of the sleep and of the resume, as the factory
//!    kernel does (spm_suspend_pre_process and post_process: mailbox 1's pin 1 with eight words
//!    at word 2; the answer is flagged in the control's second word, which the sender clears).
//!    Not for the core-only test (way 2), which is no system suspend.
//!  - The power key: the PMIC's line is EINT 144 (the factory tree's main_pmic, level high).
//!    While asleep it is unmasked, so the SPM sees the event and wakes the phone (Power enables
//!    the PMIC's own power key interrupt); afterwards it is acknowledged and masked again.
//!  - The stall checks: a lane or Runtime busy since before a sleep is not counted as stalled for
//!    the time the phone slept (`awake_since`).
//!
//! A sleep powers the cluster down with every shared interrupt off, so the kernel parks the
//! other cores first, as Linux takes its other CPUs offline before it tells the SSPM: telling it
//! with eight cores running hung the phone until the watchdog reset it. Between the park and the
//! unpark the supervisor makes nothing but the sleep's own steps.

use super::monitor::{self, Answer, Monitor};
use crate::registers::{arrived, Registers};

/// The clock, and what other processes wait for.
pub trait Clock {
    fn now(&self) -> u64;
    fn per_ms(&self) -> u32;
    /// The earliest deadline any process but the supervisor and Power has asked the timekeeper
    /// for, and whose it is.
    fn deadline(&self) -> Option<(u64, usize)>;
}

/// The registers it needs: the watchdog, the EINT controller, the SSPM's mailbox 1 and its
/// control, the SPM, channel A's DRAM controller and PHY (only read), the loader's words about
/// the DRAM, the SSPM's mailbox 3 (the CPUs' power controller, MCDI) and MCDI's memory.
pub struct Io {
    pub watchdog: Registers,
    pub eint: Registers,
    pub mailbox: Registers,
    pub mailbox_control: Registers,
    pub spm: Registers,
    pub dram: Registers,
    pub dram_phy: Registers,
    pub dram_words: Registers,
    pub mcdi: Registers,
    pub mcdi_memory: Registers,
}

/// What came of a request. LOST: a core that was parked did not come back; it is a failure, and
/// every later sleep is refused.
pub const DONE: u32 = 0;
pub const REFUSED: u32 = 1;
pub const DEFERRED: u32 = 2;
pub const LOST: u32 = 3;

const GET: u32 = 2;
const EXECUTE: u32 = 3;
// EXECUTE: how many seconds to sleep; or one of these.
/// Plus an index: which firmware the SPM gets.
const CHOOSE_FIRMWARE: u32 = 0x100;
/// The SSPM's two commands alone.
const SSPM_ALONE: u32 = 0x200;
const START_SPM: u32 = 0x300;
/// Park and unpark the other cores without a sleep, in four ways.
const PROBE: u32 = 0x600;
// GET: below monitor::QUERIES a question to the monitor; or one of these.
/// Plus a word's index: the EINT controller's registers for its lines.
const EINT_WORD: u32 = 0x200;
const WATCHDOG: u32 = 0x300;
const DRAM: u32 = 0x400;
/// How the last park went.
const PARKED: u32 = 0x500;
/// Both: MCDI's words, ten at a time; and its masks. Plus 7: its memory as the last probe found it.
const MCDI: u32 = 0x700;

/// The watchdog's 31 s less the time to resume and kick it.
pub const MOST_SECONDS: u32 = 25;
const WAYS: u32 = 4;
/// In the argument beside the way: an automatic sleep.
const BY_DEADLINES: u32 = 0x100;

const WATCHDOG_MODE: usize = 0;
const WATCHDOG_LENGTH: usize = 4;
const WATCHDOG_RESTART: usize = 8;
const MODE_KEY: u32 = 0x2200_0000;
const LENGTH_KEY: u32 = 8;
const RESTART_KEY: u32 = 0x1971;
const ENABLE: u32 = 1;
const ONLY_INTERRUPT: u32 = 1 << 3;
/// 31 s, in its units of 1/64 s.
const LENGTH_31_S: u32 = (31 * 64) << 5 | LENGTH_KEY;

const PMIC_LINE: usize = 144;
const EINT_ACK: usize = 0x040;
const EINT_MASK: usize = 0x080;
const EINT_MASK_SET: usize = 0x0c0;
const EINT_MASK_CLEAR: usize = 0x100;
const EINT_LEVEL: usize = 0x140;
const EINT_LEVEL_SET: usize = 0x180;
const EINT_HIGH: usize = 0x300;
const EINT_HIGH_SET: usize = 0x340;
const EINT_DOMAIN: usize = 0x400;

const SSPM_PIN: u32 = 1 << 1;
/// Its words in the mailbox.
const SSPM_WORDS: usize = 8;
const SSPM_SUSPEND: u32 = 0;
const SSPM_RESUME: u32 = 1;
const SSPM_WAIT_MS: u64 = 20;
const NO_ANSWER: u32 = u32::MAX;

/// MCDI's words in its mailbox: the cores that are there, and those that are isolated.
const MCDI_AVAILABLE: usize = 7 * 4;
const MCDI_ISOLATED: usize = 12 * 4;
/// Linux's driver clears this much of its memory at its start.
const MCDI_CLEARED: core::ops::Range<usize> = 0x100..0x900;

/// The register Linux's is_spm_enabled reads: not zero once the SPM's firmware runs.
const SPM_RUNNING: usize = 0x13c;
const SPM_POWER: usize = 0x180;
const SPM_CORE1: usize = 0x2a4;

/// The sleeps kept for the stall checks, and how long one counts, so that every comparison is
/// well inside the 32-bit stamps' range (165 s at 13 MHz): a lane busy since before an older
/// sleep has been busy longer than any limit (60 s at most) either way.
const KEPT: usize = 8;
const COUNTS_S: u64 = 90;

pub type Words = [u32; 10];

pub struct Sleep {
    /// The cores the kernel started.
    pub cores: u32,
    /// The sleeps so far, and when the last ones began and ended.
    pub count: u32,
    slept: [(u64, u64); KEPT],
    /// The last park's four words, and the cores its unpark lost.
    parked: [u32; 5],
    /// Cores lost so far (a park or an unpark said so, or the unpark gave no answer). The kernel
    /// still counts them as online, and its next call that waits for such a core (a page
    /// unmapped, say) waits for ever, with the kernel's lock. So the watchdog is not put back to
    /// LK's mode, which only interrupts: kicked as usual it resets the phone once the system
    /// hangs. From then on every park and every sleep is refused.
    pub lost: u32,
    memory_seen: Words,
}
impl Sleep {
    pub const NEW: Sleep = Sleep { cores: 1, count: 0, slept: [(0, 0); KEPT], parked: [0; 5], lost: 0, memory_seen: [0; 10] };

    /// A stamp (the counter's low word) as the stall checks at `now` should see it: moved on by
    /// every sleep since, and one made during a sleep to that sleep's end.
    pub fn awake_since(&self, since: u32, now: u64, per_ms: u32) -> u32 {
        if since == 0 {
            return 0;
        }
        let mut moved = 0u32;
        for i in 1..=self.count.min(KEPT as u32) {
            let (began, ended) = self.slept[(self.count - i) as usize % KEPT];
            if now < ended || now - ended > COUNTS_S * 1000 * per_ms as u64 {
                break;
            }
            let (before, after) = (began as u32, ended as u32);
            if since.wrapping_sub(after) as i32 >= 0 {
                break;
            }
            if since.wrapping_sub(before) as i32 >= 0 {
                moved = moved.wrapping_add(after.wrapping_sub(since));
                break;
            }
            moved = moved.wrapping_add(after.wrapping_sub(before));
        }
        since.wrapping_add(moved)
    }
    fn every_core(&self) -> u32 {
        if self.cores >= 32 { u32::MAX } else { (1 << self.cores) - 1 }
    }

    /// Power's request: what came of it, and ten words.
    pub fn request<K: Monitor + Clock>(&mut self, k: &mut K, io: &Io, op: u32, value: u32, argument: u32) -> (u32, Words) {
        let mut words = [0; 10];
        let result = match op {
            GET => self.get(k, io, value, &mut words),
            EXECUTE => self.execute(k, io, value, argument, &mut words),
            _ => REFUSED,
        };
        (result, words)
    }
    fn get<K: Monitor + Clock>(&self, k: &mut K, io: &Io, value: u32, words: &mut Words) -> u32 {
        match value {
            0..monitor::QUERIES => return answered(k.operate(monitor::QUERY, &[value]), words),
            // What the EINT controller has for 32 lines (bring-up of the power key's wake).
            0x200..0x208 => {
                let at = 4 * (value - EINT_WORD) as usize;
                for (word, register) in words.iter_mut().zip([0, EINT_MASK, EINT_LEVEL, EINT_HIGH, EINT_DOMAIN]) {
                    *word = io.eint.get(register + at);
                }
            }
            // Mode, length, status (why the last reset), interval, and the two that keep their
            // value across a reset.
            WATCHDOG => {
                for (word, register) in words.iter_mut().zip([0x00, 0x04, 0x0c, 0x10, 0x20, 0x24]) {
                    *word = io.watchdog.get(register);
                }
            }
            DRAM => {
                spm_firmware(io, words);
            }
            PARKED => {
                words[..5].copy_from_slice(&self.parked);
                (words[5], words[6]) = (self.cores, self.lost);
            }
            0x700..0x707 => {
                let from = 10 * (value - MCDI) as usize;
                for i in (0..10).filter(|i| from + i < 64) {
                    words[i] = io.mcdi.get(4 * (from + i));
                }
            }
            0x707 => *words = self.memory_seen,
            _ => return REFUSED,
        }
        DONE
    }
    fn execute<K: Monitor + Clock>(&mut self, k: &mut K, io: &Io, value: u32, argument: u32, words: &mut Words) -> u32 {
        const { assert!(monitor::FIRMWARES == 5 && EINT_WORD == 0x200 && MCDI == 0x700) };
        match value {
            START_SPM => start_spm(k, io, words),
            0x100..0x105 => answered(k.operate(monitor::FIRMWARE, &[value - CHOOSE_FIRMWARE]), words),
            // Isolation off, and which cores are there: all of them, this one alone, all of them.
            0x700..=0x702 => {
                if value == MCDI {
                    io.mcdi.put(MCDI_ISOLATED, 0);
                }
                io.mcdi.write(MCDI_AVAILABLE, if value == MCDI + 1 { 1 } else { self.every_core() });
                (words[0], words[1]) = (io.mcdi.get(MCDI_AVAILABLE), io.mcdi.get(MCDI_ISOLATED));
                DONE
            }
            0x600..=0x603 => self.probe(k, io, value - PROBE, words),
            // No sleep, so nothing would park the cores.
            SSPM_ALONE if self.cores > 1 => REFUSED,
            SSPM_ALONE => {
                words[0] = tell_sspm(k, io, SSPM_SUSPEND);
                words[1] = tell_sspm(k, io, SSPM_RESUME);
                DONE
            }
            1..=MOST_SECONDS if argument & !(BY_DEADLINES | 0xff) == 0 && argument & 0xff <= WAYS => {
                self.sleep(k, io, value, argument & 0xff, argument & BY_DEADLINES != 0, words)
            }
            _ => REFUSED,
        }
    }

    /// One sleep of up to `seconds`. Words 0-3: the kernel's answer; 4 the milliseconds the
    /// counter went on; 5 and 6 the SSPM's answers (NO_ANSWER: none, or not told); 7 the number
    /// of words the kernel answered (-1: refused); 8 the seconds asked for in the end; 9 the
    /// sleeps so far. Deferred: 4 the milliseconds to the deadline, 8 whose.
    fn sleep<K: Monitor + Clock>(&mut self, k: &mut K, io: &Io, seconds: u32, way: u32, by_deadlines: bool, words: &mut Words) -> u32 {
        let (now, second, mut seconds) = (k.now(), 1000 * k.per_ms() as u64, seconds);
        if let Some((due, who)) = if by_deadlines { k.deadline() } else { None } {
            if due < now + second {
                words[4] = (due.saturating_sub(now) / k.per_ms() as u64) as u32;
                words[8] = who as u32;
                return DEFERRED;
            }
            seconds = seconds.min(((due - now) / second).min(u32::MAX as u64) as u32);
        }
        let park = self.cores > 1;
        if park && self.lost != 0 {
            return REFUSED;
        }
        let before = Watchdog::arm(io);
        // A core that was itself in the kernel just then defers the sleep (no failure: the next
        // one parks it); one that did not answer refuses it.
        if park {
            let parked = k.operate(monitor::PARK, &[0]);
            self.parked = [parked.words[0], parked.words[1], parked.words[2], parked.words[3], 0];
            if !parked.whole() || parked.words[monitor::PARK_BUSY] & 0x8000_0000 != 0 {
                let lost = if parked.whole() { parked.words[monitor::PARK_LOST] } else { 0 };
                self.lost |= lost;
                before.back(io, self.lost);
                words[..4].copy_from_slice(&parked.words);
                words[7] = parked.count as u32;
                return if lost != 0 {
                    LOST
                } else if parked.whole() && parked.words[monitor::PARK_STUCK] == 0 {
                    DEFERRED
                } else {
                    REFUSED
                };
            }
        }
        (words[5], words[6]) = (NO_ANSWER, NO_ANSWER);
        if way != 2 {
            words[5] = tell_sspm(k, io, SSPM_SUSPEND);
        }
        power_key(io, true);
        let began = k.now();
        let slept = k.operate(monitor::SLEEP, &[seconds, way][..if way != 0 { 2 } else { 1 }]);
        let ended = k.now();
        power_key(io, false);
        if way != 2 {
            words[6] = tell_sspm(k, io, SSPM_RESUME);
        }
        let mut lost = 0;
        if park {
            let back = k.operate(monitor::UNPARK, &[0]);
            lost = if back.whole() { back.words[monitor::PARK_LOST] } else { u32::MAX };
            self.parked[4] = lost;
            self.lost |= lost;
        }
        words[..4].copy_from_slice(&if slept.whole() { slept.words } else { [u32::MAX; 4] });
        before.back(io, self.lost);
        self.slept[self.count as usize % KEPT] = (began, ended);
        self.count = self.count.wrapping_add(1);
        words[4] = ((ended - began) / k.per_ms() as u64) as u32;
        (words[7], words[8], words[9]) = (slept.count as u32, seconds, self.count);
        // A sleep that came back without every core is no sleep that came back.
        if lost != 0 {
            LOST
        } else if slept.whole() {
            DONE
        } else {
            REFUSED
        }
    }

    /// The other cores parked and straight back, under the watchdog: the words of the park, then
    /// those of the unpark, then how many each had. Way 1: MCDI is told which cores are there:
    /// this one while the others are off, and every one after. Way 2, in Linux's order: every
    /// core 10 ms before, this one before the others' power goes (a core leaves the mask before
    /// it dies), 50 ms off, every one before they come back; the SPM's power status and core 1's
    /// power control while they are off take the place of the park's busy and stuck words when
    /// those are 0. Way 3: as 2, after MCDI's memory is cleared as Linux's driver does.
    fn probe<K: Monitor + Clock>(&mut self, k: &mut K, io: &Io, way: u32, words: &mut Words) -> u32 {
        if self.lost != 0 {
            return REFUSED;
        }
        if way == 3 {
            for i in 0..10 {
                self.memory_seen[i] = io.mcdi_memory.get(MCDI_CLEARED.start + 4 * i);
            }
            for at in MCDI_CLEARED.step_by(4) {
                io.mcdi_memory.put(at, 0);
            }
            arrived();
        }
        let (tell, linux) = (way != 0, way >= 2);
        let before = Watchdog::arm(io);
        if tell {
            io.mcdi.write(MCDI_ISOLATED, 0);
        }
        if linux {
            io.mcdi.write(MCDI_AVAILABLE, self.every_core());
            wait_ms(k, 10);
            io.mcdi.write(MCDI_AVAILABLE, 1);
            wait_ms(k, 1);
        }
        let parked = k.operate(monitor::PARK, &[0]);
        words[..4].copy_from_slice(&parked.words);
        if parked.whole() && words[monitor::PARK_BUSY] == 0 && words[monitor::PARK_STUCK] == 0 {
            wait_ms(k, 50);
            (words[1], words[2]) = (io.spm.get(SPM_POWER), io.spm.get(SPM_CORE1));
        }
        if linux {
            io.mcdi.write(MCDI_AVAILABLE, self.every_core());
            wait_ms(k, 1);
        } else if tell {
            io.mcdi.write(MCDI_AVAILABLE, 1);
            io.mcdi.write(MCDI_AVAILABLE, self.every_core());
        }
        let back = k.operate(monitor::UNPARK, &[0]);
        words[4..8].copy_from_slice(&back.words);
        if parked.whole() {
            self.lost |= parked.words[monitor::PARK_LOST];
        }
        self.lost |= if back.whole() { back.words[monitor::PARK_LOST] } else { u32::MAX };
        before.back(io, self.lost);
        (words[8], words[9]) = (parked.count as u32, back.count as u32);
        if self.lost != 0 {
            LOST
        } else if parked.whole() && back.whole() {
            DONE
        } else {
            REFUSED
        }
    }
}
fn answered(answer: Answer, words: &mut Words) -> u32 {
    words[..4].copy_from_slice(&answer.words);
    if answer.whole() { DONE } else { REFUSED }
}
fn wait_ms(k: &impl Clock, ms: u64) {
    let (from, long) = (k.now(), ms * k.per_ms() as u64);
    while k.now() - from < long {}
}

/// The watchdog as it was before a sleep or a park.
struct Watchdog {
    mode: u32,
    length: u32,
}
impl Watchdog {
    /// On, with a reset and not only an interrupt, 31 s from now.
    fn arm(io: &Io) -> Watchdog {
        let w = io.watchdog;
        let was = Watchdog { mode: w.get(WATCHDOG_MODE), length: w.get(WATCHDOG_LENGTH) };
        w.put(WATCHDOG_LENGTH, LENGTH_31_S);
        w.put(WATCHDOG_MODE, MODE_KEY | (was.mode | ENABLE) & !ONLY_INTERRUPT & 0xff_ffff);
        w.write(WATCHDOG_RESTART, RESTART_KEY);
        was
    }
    /// As it was, unless cores are lost: then it stays as it is. Kicked either way.
    fn back(&self, io: &Io, lost: u32) {
        let w = io.watchdog;
        if lost == 0 {
            w.put(WATCHDOG_LENGTH, self.length & 0xffe0 | LENGTH_KEY);
            w.put(WATCHDOG_MODE, MODE_KEY | self.mode & 0xff_ffff);
        }
        w.write(WATCHDOG_RESTART, RESTART_KEY);
    }
}

/// The PMIC's line as a level-high wake, or masked again.
fn power_key(io: &Io, wakes: bool) {
    let (at, bit) = (4 * (PMIC_LINE / 32), 1 << (PMIC_LINE % 32));
    io.eint.put(EINT_ACK + at, bit);
    if wakes {
        io.eint.put(EINT_DOMAIN + at, io.eint.get(EINT_DOMAIN + at) | bit);
        io.eint.put(EINT_LEVEL_SET + at, bit);
        io.eint.put(EINT_HIGH_SET + at, bit);
        io.eint.put(EINT_MASK_CLEAR + at, bit);
    } else {
        io.eint.put(EINT_MASK_SET + at, bit);
    }
    arrived();
}

/// One command to the SSPM and its one-word answer. Its words, as the factory kernel fills them:
/// the command, the time since the start in ns and the counter, each low word first.
fn tell_sspm(k: &impl Clock, io: &Io, command: u32) -> u32 {
    // An answer nobody waited for.
    if io.mailbox_control.get(4) & SSPM_PIN != 0 {
        io.mailbox_control.put(4, SSPM_PIN);
    }
    let (count, per_ms) = (k.now(), k.per_ms() as u64);
    let ns = (count / per_ms * 1_000_000).wrapping_add(count % per_ms * 1_000_000 / per_ms);
    let words = [command, ns as u32, (ns >> 32) as u32, count as u32, (count >> 32) as u32, 0, 0, 0];
    for (i, word) in words.into_iter().enumerate() {
        io.mailbox.put(SSPM_WORDS + 4 * i, word);
    }
    arrived();
    io.mailbox_control.put(0, SSPM_PIN);
    let from = k.now();
    while k.now() - from < SSPM_WAIT_MS * per_ms {
        if io.mailbox_control.get(4) & SSPM_PIN != 0 {
            let answer = io.mailbox.get(SSPM_WORDS);
            io.mailbox_control.put(4, SSPM_PIN);
            return answer;
        }
    }
    NO_ANSWER
}

/// The DRAM's data rate as the factory kernel's get_dram_data_rate computes it from channel A's
/// registers: the controller's shuffle level, and the PHY's PLL of that level. Rounded to the
/// rates it names for the type (1 LPDDR3, 2 LPDDR4, 3 LPDDR4X); 0 for one it does not. And the
/// four registers.
fn dram_rate(io: &Io, kind: u32) -> (u32, [u32; 4]) {
    let level = 0x500 * (io.dram.get(0xe4) >> 1 & 3) as usize;
    let (pll, divider) = if io.dram_phy.get(0x510) >> 31 != 0 { (0xd94, 0xda0) } else { (0xd9c, 0xda8) };
    let (a, d, e) = (io.dram_phy.get(pll + level), io.dram_phy.get(divider + level), io.dram_phy.get(0xd18 + level));
    let rate = ((52 >> (d >> 18 & 3)) * (a >> 24)) >> (d & 7) >> (e >> 27 & 1);
    let named = match (kind, rate) {
        (1, 1859) => 1866,
        (1, 1196) => 1200,
        (1, 1534) => 1534,
        (2 | 3, 2392) => 2400,
        (2 | 3, 3198) => 3200,
        (2 | 3, 3068 | 1534) => rate,
        (1..=3, 1599) => 1600,
        _ => 0,
    };
    (named, [io.dram.get(0xe4), a, d, e])
}
/// The SPM's firmware for this DRAM, as the factory kernel's spm_get_spmfw_idx chooses (the image
/// LK loaded for each); for another it would take the first, and we start none. The words: the
/// type, the rate, the choice (or -1), channel A's registers, SPM_RUNNING.
fn spm_firmware(io: &Io, words: &mut Words) -> Option<u32> {
    // "SPM\x01", from the loader.
    let kind = if io.dram_words.get(0) == 0x5350_4d01 { io.dram_words.get(4) & 0xf } else { 0 };
    let (rate, registers) = dram_rate(io, kind);
    let index = match (kind, rate) {
        (2, 3200) => Some(0),
        (3, 3200) => Some(1),
        (1, _) => Some(2),
        (2, 2400) => Some(3),
        (3, 2400) => Some(4),
        _ => None,
    };
    *words = [kind, rate, index.unwrap_or(u32::MAX), registers[0], registers[1], registers[2], registers[3], 0, 0, 0];
    words[7] = io.spm.get(SPM_RUNNING);
    index
}
/// Start the SPM's firmware as the factory kernel does at boot: its index for the DRAM
/// (mtk_spm_init), then the two calls of mtk_spmfw_init, unless it runs already. Without it a
/// suspend has nothing to power the phone down or wake it. The words as above, then in 8 a bit
/// for each call that did not answer 0, bit 8: it ran already, bit 9: the kernel refused one;
/// 9 SPM_RUNNING after.
fn start_spm(k: &mut impl Monitor, io: &Io, words: &mut Words) -> u32 {
    let index = spm_firmware(io, words);
    if words[7] != 0 {
        (words[8], words[9]) = (1 << 8, words[7]);
        return DONE;
    }
    let Some(index) = index else { return REFUSED };
    for (i, (operation, argument)) in [(monitor::FIRMWARE, index), (monitor::SPM_START, 0), (monitor::SPM_START, 1)].into_iter().enumerate() {
        let answer = k.operate(operation, &[argument]);
        if !answer.whole() {
            words[8] |= 1 << 9;
            break;
        }
        if answer.words[0] != 0 {
            words[8] |= 1 << i;
        }
    }
    arrived();
    words[9] = io.spm.get(SPM_RUNNING);
    if words[8] & 1 << 9 != 0 { REFUSED } else { DONE }
}
