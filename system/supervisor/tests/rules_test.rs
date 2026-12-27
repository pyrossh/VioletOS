//! The supervisor's decisions, asked one by one: whose deadline has come, how often a component
//! may start again, on which core one runs, how memory is cut into frames; and the boards' own
//! (tests/boards/). What the supervisor as a whole does with them: test_supervisor.py.
//!
//! The kernel here is a model of the calls memory.rs makes, time is a number and the devices'
//! registers are plain memory.
#![allow(dead_code)]

#[path = "../cores.rs"]
mod cores;
#[path = "../deadlines.rs"]
mod deadlines;
#[path = "../memory.rs"]
mod memory;
#[path = "../registers.rs"]
mod registers;
#[path = "../restart.rs"]
mod restart;
#[path = "boards/devices.rs"]
mod devices;
#[path = "boards/fogona.rs"]
mod fogona;
#[path = "boards/pure.rs"]
mod pure;

mod board {
    pub struct Board;
}
mod hooks {
    pub trait Hooks {
        fn on_stop() {}
        fn physical(pa: u64) -> u64 {
            pa
        }
    }
    impl Hooks for crate::board::Board {}
}

// ---- Cores ----

#[test]
fn storage_and_radio_leave_core_0_only_with_four_cores_or_more() {
    use cores::*;
    for board in [PLAIN, BIG_FIRST] {
        for cores in 0..4 {
            assert_eq!([board.storage, board.radio].map(|c| board.core(c, cores)), [0, 0]);
        }
        // Never core 1 (the app in front, or the Open Runtime), never one for both, and one past
        // those the kernel runs is core 0.
        assert!(board.storage > 1 && board.radio > 1 && board.storage != board.radio);
        assert_eq!((board.core(5, 4), board.core(0, 8)), (0, 0));
    }
    // QEMU's four and the Moto G Pure's eight. Every other service stays with the Open Runtime.
    for cores in 4..=8 {
        assert_eq!([PLAIN.storage, PLAIN.radio, PLAIN.runtime, PLAIN.display, PLAIN.touch].map(|c| PLAIN.core(c, cores)), [2, 3, 0, 0, 0]);
    }
}
#[test]
fn the_moto_g_plays_fast_cores_come_first() {
    let b = cores::BIG_FIRST;
    // The Cortex-A53s 5 and 6 for the two, the A73 1 for the Open Runtime and what waits on it,
    // the A73s 2 and 3 for Display and Touch.
    assert_eq!([b.storage, b.radio, b.runtime, b.display, b.touch].map(|c| b.core(c, 8)), [5, 6, 1, 2, 3]);
    // With fewer than all eight: core 0, as everywhere.
    for cores in 1..8 {
        assert_eq!([b.runtime, b.display, b.touch].map(|c| b.core(c, cores)), [0, 0, 0]);
    }
    assert_eq!(b.core(b.storage, 4), 0);
}

// ---- Starting a component again ----

#[test]
fn a_fault_loop_ends_after_three_and_no_pace_earns_more_than_eight() {
    use restart::*;
    let quiet = QUIET_MS * 1000;
    let faults = |gaps: &mut dyn Iterator<Item = u64>| {
        let (mut warm, mut now) = (Warm::NEW, 5_000_000);
        gaps.map(|gap| {
            now += gap;
            warm.allowed(now, quiet)
        })
        .collect::<Vec<_>>()
    };
    let allowed = |gaps: &mut dyn Iterator<Item = u64>| faults(gaps).iter().filter(|a| **a).count() as u32;
    // Three restarts, then no more however long it goes on.
    let does = faults(&mut std::iter::repeat_n(1000, 1000));
    assert!(does[..LIMIT as usize].iter().all(|a| *a) && !does[LIMIT as usize..].contains(&true));
    // Just inside the quiet period: every fault, allowed or not, restarts the wait.
    assert_eq!(allowed(&mut std::iter::repeat_n(quiet, 50)), LIMIT);
    // After a quiet period the count starts over, but only up to the cap.
    let does = faults(&mut std::iter::repeat_n(quiet + 1, 1000));
    assert!(does[..TOTAL as usize].iter().all(|a| *a) && !does[TOTAL as usize..].contains(&true));
    // Three every quiet period, the most that pacing gets, ends there too.
    assert_eq!(allowed(&mut (0..300).map(|i| if i % 3 == 0 { quiet + 1 } else { 1 })), TOTAL);
    // A burst, a quiet period, another burst.
    assert_eq!(faults(&mut [0, 1, 1, 1, quiet + 1, 1, 1, 1].into_iter()), [true, true, true, false, true, true, true, false]);
    // In the first moments after power-on, with the clock near zero.
    let mut warm = Warm::NEW;
    assert_eq!([0, 1, 2, 3].map(|now| warm.allowed(now, quiet)), [true, true, true, false]);
}

// ---- Deadlines ----

mod sleepers {
    use crate::deadlines::*;
    const POWER: usize = 8;
    const TOUCH: usize = 4;
    const AUDIO: usize = 22;
    const APP: usize = 11;
    const _: () = assert!(CLIENTS <= 27 && IRQ_BADGE >> 28 == 0 && BADGE >> 28 == 0, "badges are 28 bits");

    struct Bench {
        pages: Box<[Page; CLIENTS]>,
        k: Deadlines,
        kicks: u32,
        next: u64,
        commands: u32,
    }
    fn bench() -> Bench {
        const EMPTY: Page = Page { ticks: 0, wake: 0, command: 0, argument: 0, state: 0, reason: 0, freezes: 0, held: 0 };
        let mut b = Bench { pages: Box::new([EMPTY; CLIENTS]), k: Deadlines::NEW, kicks: 0, next: 0, commands: 0 };
        for i in 0..CLIENTS {
            b.k.clients[i].page = &raw mut b.pages[i];
        }
        (b.k.power, b.k.period) = (POWER, 500);
        b
    }
    impl Bench {
        /// What a process does: write its request, then kick.
        fn arm(&mut self, i: usize, ticks: u32) {
            unsafe { arm(&raw mut self.pages[i], ticks) };
            self.kicks |= ((ticks != 0) as u32) << i;
        }
        fn command(&mut self, i: usize, command: u32, argument: u32) {
            self.commands += 1;
            (self.pages[i].argument, self.pages[i].command) = (argument, self.commands << 8 | command);
        }
        fn scan(&mut self, now: u64) -> u32 {
            let fire;
            (fire, self.next) = unsafe { self.k.scan(now, std::mem::take(&mut self.kicks)) };
            fire
        }
        /// The same, and when it looks again.
        fn look(&mut self, now: u64) -> (u32, u64) {
            (self.scan(now), self.next)
        }
        fn frozen(&mut self) -> bool {
            self.pages[AUDIO].state == FROZEN
        }
    }
    const fn bit(i: usize) -> u32 {
        1 << i
    }

    #[test]
    fn a_deadline_fires_once_and_never_early() {
        let mut b = bench();
        // Counted from the look that takes it up, the kick's.
        b.arm(AUDIO, 90);
        assert_eq!([10, 99, 100].map(|now| b.look(now)), [(0, 100), (0, 100), (bit(AUDIO), 0)]);
        // Signalled once, and nothing is left to wait for.
        assert_eq!([101, 5000].map(|now| b.look(now)), [(0, 0), (0, 0)]);
        // Asked again (a sleeper woken early asks for what is left).
        b.arm(AUDIO, 1);
        assert_eq!([5001, 5002].map(|now| b.look(now)), [(0, 5002), (bit(AUDIO), 0)]);
        // The page cannot move a deadline once it is taken up, except by kicking again.
        b.arm(AUDIO, 50);
        b.scan(6000);
        b.pages[AUDIO].ticks = 1;
        assert_eq!(b.look(6010), (0, 6050));
        // Writing zero cancels it without a kick (the Open Runtime's timer stop), and a kick with
        // nothing asked for is nothing.
        b.pages[AUDIO].ticks = 0;
        assert_eq!(b.look(6060), (0, 0));
        b.kicks = bit(AUDIO);
        assert_eq!(b.look(6070), (0, 0));
    }
    #[test]
    fn the_earliest_deadline_is_next() {
        let mut b = bench();
        for (who, ticks) in [(AUDIO, 300), (TOUCH, 200), (APP, 250)] {
            b.arm(who, ticks);
        }
        assert_eq!(b.look(0), (0, 200));
        // What a sleep to RAM may last until, without the clients it is told to skip.
        assert_eq!(b.k.earliest(0), Some((200, TOUCH)));
        assert_eq!(b.k.earliest(bit(TOUCH)), Some((250, APP)));
        assert_eq!(b.k.earliest(bit(TOUCH) | bit(APP) | bit(AUDIO)), None);
        assert_eq!(b.look(260), (bit(TOUCH) | bit(APP), 300));
        assert_eq!(b.k.earliest(0), Some((300, AUDIO)));
        b.arm(AUDIO, 0);
        assert_eq!(b.look(400), (0, 0));
    }
    #[test]
    fn a_client_without_a_page_is_ignored() {
        let mut b = bench();
        b.k.clients[APP].page = std::ptr::null_mut();
        b.pages[APP].ticks = 1;
        b.kicks = bit(APP);
        assert_eq!(b.look(50), (0, 0));
        // Nor is a kick bit beyond the table anything.
        b.kicks = u32::MAX;
        assert_eq!([55, 60].map(|now| b.scan(now)), [0, 0]);
    }
    #[test]
    fn only_power_can_freeze() {
        let mut b = bench();
        b.command(AUDIO, SUSPEND, u32::MAX);
        b.scan(10);
        assert!(!b.frozen());
        b.command(POWER, SUSPEND, bit(TOUCH));
        b.scan(20);
        assert!(b.frozen() && b.pages[POWER].freezes == 1);
        // The same command is carried out once: after a wake it does not freeze again.
        b.pages[TOUCH].wake = 1;
        b.scan(30);
        b.scan(40);
        assert!(!b.frozen() && b.pages[POWER].freezes == 1);
    }
    #[test]
    fn frozen_holds_deadlines_and_releases_them_together() {
        let mut b = bench();
        b.command(POWER, SUSPEND, 0);
        b.scan(1000);
        for (who, ticks) in [(AUDIO, 1), (APP, 20), (POWER, 50)] {
            b.arm(who, ticks);
        }
        // Nothing fires for the others, and the next look is Power's own deadline: never held.
        assert_eq!([1000, 1030].map(|now| b.look(now)), [(0, 1050), (0, 1050)]);
        assert_eq!([1050, 1499].map(|now| b.look(now)), [(bit(POWER), 1500), (0, 1500)]);
        assert_eq!(b.pages[AUDIO].held, 2);
        // Everything due goes at once, and the next release is a period on.
        assert_eq!(b.scan(1500), bit(AUDIO) | bit(APP));
        b.arm(AUDIO, 1);
        assert_eq!([1501, 1999, 2000].map(|now| b.look(now)), [(0, 2000), (0, 2000), (bit(AUDIO), 0)]);
        // A deadline later than the release is not brought forward.
        b.arm(APP, 7000);
        assert_eq!(b.look(2000), (0, 9000));
        // Counted once per held deadline, however often it is looked at.
        assert_eq!(b.pages[AUDIO].held, 3);
    }
    #[test]
    fn power_resumes_and_everything_due_fires() {
        let mut b = bench();
        b.command(POWER, SUSPEND, 0);
        b.scan(0);
        b.arm(AUDIO, 5);
        b.arm(APP, 400);
        assert_eq!([0, 10].map(|now| b.scan(now)), [0, 0]);
        b.command(POWER, RESUME, 4);
        assert_eq!(b.look(20), (bit(AUDIO), 400));
        assert_eq!((b.pages[APP].state, b.pages[POWER].reason), (0, 4));
        // While awake it changes nothing.
        b.command(POWER, RESUME, 9);
        b.scan(30);
        assert_eq!(b.pages[POWER].reason, 4);
    }
    #[test]
    fn a_wake_source_ends_the_freeze_and_others_cannot() {
        let mut b = bench();
        b.command(POWER, SUSPEND, bit(TOUCH));
        b.scan(0);
        b.arm(AUDIO, 5);
        // Not in the mask: ignored, and used up.
        b.pages[APP].wake = 7;
        assert_eq!((b.scan(10), b.frozen(), b.pages[APP].wake), (0, true, 0));
        b.pages[TOUCH].wake = 2;
        assert_eq!((b.scan(20), b.frozen(), b.pages[TOUCH].wake, b.pages[POWER].reason), (bit(AUDIO), false, 0, 2));
        // One written while awake does not end the next freeze.
        b.pages[TOUCH].wake = 2;
        b.scan(30);
        b.command(POWER, SUSPEND, bit(TOUCH));
        b.scan(40);
        assert!(b.frozen());
        // One in the same look as the suspend counts: the user is already there.
        let mut b = bench();
        b.command(POWER, SUSPEND, bit(TOUCH));
        b.pages[TOUCH].wake = 2;
        b.scan(0);
        assert_eq!((b.frozen(), b.pages[POWER].reason, b.pages[POWER].freezes), (false, 2, 1));
    }
    #[test]
    fn a_hostile_page_cannot_hold_the_others() {
        let mut b = bench();
        // Asking over and over for the shortest sleep wakes its owner only.
        b.arm(AUDIO, 1000);
        b.scan(50);
        for now in (52..150).step_by(2) {
            b.arm(APP, 1);
            assert_eq!([now, now + 1].map(|now| b.look(now)), [(0, now + 1), (bit(APP), 1050)]);
        }
        assert_eq!(b.scan(1050), bit(AUDIO));
        // The longest does not hide a nearer one.
        let mut b = bench();
        b.arm(APP, u32::MAX);
        b.arm(AUDIO, 40);
        assert_eq!([60, 100].map(|now| b.look(now)), [(0, 100), (bit(AUDIO), 60 + 0xffff_ffff)]);
        // A period of zero (never set) still makes progress while frozen.
        b.k.period = 0;
        b.command(POWER, SUSPEND, 0);
        b.scan(200);
        b.arm(AUDIO, 1);
        assert_eq!([200, 201].map(|now| b.scan(now)), [0, bit(AUDIO)]);
    }
    #[test]
    fn short_waits_and_devices_are_not_held() {
        const GPU: usize = 26;
        let mut b = bench();
        b.k.hold_min = 3;
        b.command(POWER, SUSPEND, 0);
        b.scan(1000);
        // A device wait in the middle of work is served on time; an idle loop's longer sleep
        // waits for the release.
        b.arm(AUDIO, 2);
        b.arm(APP, 3);
        assert_eq!([1000, 1002].map(|now| b.look(now)), [(0, 1002), (bit(AUDIO), 1500)]);
        assert_eq!(b.k.earliest(0), Some((1003, APP)));
        // The same process asking for longer next time is held like the rest.
        b.arm(AUDIO, 20);
        assert_eq!([1010, 1500].map(|now| b.scan(now)), [0, bit(AUDIO) | bit(APP)]);
        b.arm(APP, 1);
        assert_eq!([1500, 1501].map(|now| b.scan(now)), [0, bit(APP)]);
        // The GPU's timer, which the supervisor exempts, however long it asks for.
        b.k.urgent_mask = bit(GPU);
        for (who, ticks) in [(GPU, 16), (TOUCH, 2), (APP, 50)] {
            b.arm(who, ticks);
        }
        assert_eq!([1502, 1504, 1518].map(|now| b.look(now)), [(0, 1504), (bit(TOUCH), 1518), (bit(GPU), 2000)]);
        // Cancelled and armed again at once, it moves nobody else's.
        b.arm(GPU, 1);
        b.scan(1518);
        b.arm(GPU, 0);
        assert_eq!(b.look(1519), (0, 2000));
        b.arm(GPU, 1);
        assert_eq!([1519, 1520, 2000].map(|now| b.scan(now)), [0, bit(GPU), bit(APP)]);
    }
    #[test]
    fn the_timers_value_is_within_what_it_takes() {
        assert_eq!([0, 10, 5, 510].map(|next| timer_value(10, next)), [0, 1, 1, 500]);
        assert_eq!(timer_value(0, u64::MAX), 0x7fff_ffff);
    }
    /// Many sleepers with random periods and some freezes: every request is signalled, never
    /// before its time, and while awake by the first look at or after it.
    #[test]
    fn random_sleepers() {
        let mut b = bench();
        let (mut due, mut now, mut seed, mut woken) = ([0u64; CLIENTS], 1, 12345u32, 0);
        for step in 0..20_000 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let i = (seed >> 16) as usize % CLIENTS;
            if due[i] == 0 && i != POWER {
                let ticks = 1 + (seed >> 8) % 40;
                due[i] = now + ticks as u64;
                b.arm(i, ticks);
            }
            match step % 5000 {
                2500 => b.command(POWER, SUSPEND, 0),
                4000 => b.command(POWER, RESUME, 1),
                _ => {}
            }
            let (fire, next) = b.look(now);
            for (c, due) in due.iter_mut().enumerate() {
                if fire >> c & 1 != 0 {
                    assert!(*due != 0 && *due <= now);
                    *due = 0;
                    woken += 1;
                } else if *due != 0 && *due <= now {
                    // Late only while frozen, and then no later than the next release.
                    assert!(b.pages[c].state == FROZEN && next > now && next <= now + b.k.period);
                }
            }
            assert!(next == 0 || next > now);
            now += if next != 0 && next - now < 7 { next - now } else { 1 + (seed >> 4) as u64 % 7 };
        }
        assert!(woken > 2000);
    }
}

// ---- Memory ----

/// The model: untyped memory with the kernel's watermark rule, and address spaces of four levels
/// whose mappings fail while a table is missing, as seL4's do.
mod sel4 {
    use std::cell::RefCell;
    pub type Cap = u64;
    pub type Error = u64;
    #[derive(Clone, Copy)]
    pub struct Slot {
        pub root: Cap,
        pub index: u64,
        pub depth: u32,
    }
    pub struct Region {
        pub start: u64,
        pub end: u64,
    }
    #[derive(Clone, Copy)]
    pub struct Untyped {
        pub address: u64,
        pub bits: u8,
        pub device: u8,
    }
    pub struct BootInfo {
        pub cores: u64,
        pub empty: Region,
        pub untyped: Region,
        pub untypeds: [Untyped; BOOT_UNTYPEDS],
    }
    pub mod first {
        pub const CNODE: u64 = 2;
    }
    pub const BOOT_UNTYPEDS: usize = 8;
    pub const WORD_BITS: u32 = 64;
    pub const ALL_RIGHTS: u32 = 15;
    pub const CACHED: u32 = 3;
    pub const EXECUTE_NEVER: u32 = 4;
    pub const MIN_UNTYPED_BITS: u32 = 4;
    pub const MAX_UNTYPED_BITS: u32 = 47;
    pub const RETYPE_MOST: usize = 256;
    pub const OBJECT_UNTYPED: u32 = 0;
    pub const OBJECT_HUGE_PAGE: u32 = 5;
    pub const OBJECT_SMALL_PAGE: u32 = 7;
    pub const OBJECT_LARGE_PAGE: u32 = 8;
    pub const OBJECT_PAGE_TABLE: u32 = 9;
    pub const FAILED_LOOKUP: Error = 6;

    #[derive(Clone, Copy, PartialEq, Debug)]
    pub struct Made {
        pub object: u32,
        pub address: u64,
        pub bits: u32,
        pub device: bool,
    }
    #[derive(Default)]
    pub struct Kernel {
        /// By slot; how far an untyped is used.
        pub made: Vec<Option<Made>>,
        used: Vec<u64>,
        /// (space, level's bits, address >> bits), and (space, address, bits, attributes).
        pub tables: Vec<(Cap, u32, u64)>,
        pub leaves: Vec<(Cap, u64, u32, u32)>,
        pub now: u64,
    }
    thread_local!(pub static KERNEL: RefCell<Kernel> = RefCell::default());
    pub fn with<T>(f: impl FnOnce(&mut Kernel) -> T) -> T {
        KERNEL.with_borrow_mut(f)
    }
    impl Kernel {
        pub fn hold(&mut self, slot: u64, made: Made) {
            self.made.resize(self.made.len().max(slot as usize + 1), None);
            self.used.resize(self.made.len(), 0);
            (self.made[slot as usize], self.used[slot as usize]) = (Some(made), made.address);
        }
        fn overlaps(&self, space: Cap, va: u64, bits: u32) -> bool {
            self.leaves.iter().any(|l| l.0 == space && l.1 < va + (1 << bits) && va < l.1 + (1 << l.2))
        }
        pub fn has_table(&self, space: Cap, bits: u32, va: u64) -> bool {
            self.tables.contains(&(space, bits, va >> bits))
        }
    }
    const LEVELS: [u32; 3] = [39, 30, 21];

    pub unsafe fn retype(untyped: Cap, object: u32, bits: u32, root: Cap, slot: u64) -> Error {
        retype_many(untyped, object, bits, root, slot, 1)
    }
    pub unsafe fn retype_many(untyped: Cap, object: u32, bits: u32, root: Cap, first: u64, count: usize) -> Error {
        with(|k| {
            let u = k.made[untyped as usize].unwrap();
            let bits = match object {
                OBJECT_UNTYPED => bits,
                OBJECT_HUGE_PAGE => 30,
                OBJECT_LARGE_PAGE => 21,
                _ => 12,
            };
            assert!(u.object == OBJECT_UNTYPED && root == self::first::CNODE && (1..=RETYPE_MOST).contains(&count));
            assert!(!u.device || object != OBJECT_PAGE_TABLE, "device memory makes frames and untypeds only");
            assert!((MIN_UNTYPED_BITS..=MAX_UNTYPED_BITS).contains(&bits));
            let at = k.used[untyped as usize].next_multiple_of(1 << bits);
            if at + ((count as u64) << bits) > u.address + (1 << u.bits) {
                return 10;
            }
            for i in 0..count as u64 {
                assert!(k.made.get((first + i) as usize).is_none_or(Option::is_none), "a slot that is taken");
                k.hold(first + i, Made { object, address: at + (i << bits), bits, device: u.device });
            }
            k.used[untyped as usize] = at + ((count as u64) << bits);
            0
        })
    }
    pub unsafe fn page_map(frame: Cap, space: Cap, va: u64, _rights: u32, attributes: u32) -> Error {
        with(|k| {
            let bits = k.made[frame as usize].unwrap().bits;
            if va & ((1 << bits) - 1) != 0 {
                return 5;
            }
            // A 1 GiB frame sits in an upper directory, 2 MiB in a directory, 4 KiB in a table.
            if LEVELS.iter().any(|level| *level > bits + 8 && !k.has_table(space, *level, va)) {
                return FAILED_LOOKUP;
            }
            if bits > 12 && k.has_table(space, bits, va) || k.overlaps(space, va, bits) {
                return 8;
            }
            k.leaves.push((space, va, bits, attributes));
            0
        })
    }
    pub unsafe fn page_table_map(table: Cap, space: Cap, va: u64) -> Error {
        with(|k| {
            assert_eq!(k.made[table as usize].unwrap().object, OBJECT_PAGE_TABLE);
            // It goes to the first missing level, from the top.
            let Some(level) = LEVELS.into_iter().find(|level| !k.has_table(space, *level, va)) else { return 8 };
            if k.overlaps(space, va >> level << level, level) {
                return 8;
            }
            k.tables.push((space, level, va >> level));
            0
        })
    }
    pub unsafe fn page_address(frame: Cap) -> Result<u64, Error> {
        with(|k| k.made[frame as usize].filter(|m| m.object != OBJECT_UNTYPED).map(|m| m.address).ok_or(2))
    }
    pub unsafe fn cnode_copy(_to: Slot, _from: Slot, _rights: u32) -> Error {
        unreachable!()
    }
    pub unsafe fn cnode_mint(_to: Slot, _from: Slot, _rights: u32, _badge: u64) -> Error {
        unreachable!()
    }
    /// Only the supervisor's stop yields.
    pub unsafe fn yield_now() {
        std::panic::resume_unwind(Box::new("stopped"))
    }
    pub fn counter() -> u64 {
        with(|k| k.now)
    }
    pub fn counter_frequency() -> u64 {
        19_200_000
    }
}
mod windows {
    use crate::memory::*;
    use crate::sel4::{self, with, BootInfo, Cap, Made, Region, Untyped, EXECUTE_NEVER, OBJECT_UNTYPED};
    const OWN: Cap = 3;
    const PROCESS: Cap = 4;
    const RAM: Cap = 16;
    const FREE: Cap = 64;

    /// QEMU virt: device memory from 0x48000000 (the supervisor's windows) and, past the RAM
    /// QEMU gives the guest, everything up to 2^40.
    fn qemu(slots: u64) -> Memory {
        const NONE: Untyped = Untyped { address: 0, bits: 0, device: 0 };
        let mut untypeds = [NONE; sel4::BOOT_UNTYPEDS];
        let rows = [(0x4040_0000, 22, 0), (0x4800_0000, 27, 1), (0x5000_0000, 28, 1), (1 << 32, 32, 1), (1 << 39, 39, 1)];
        with(|k| *k = Default::default());
        for (i, (address, bits, device)) in rows.into_iter().enumerate() {
            untypeds[i] = Untyped { address, bits, device };
            with(|k| k.hold(RAM + i as u64, Made { object: OBJECT_UNTYPED, address, bits: bits as u32, device: device != 0 }));
        }
        let boot = BootInfo {
            cores: 4,
            empty: Region { start: FREE, end: FREE + slots },
            untyped: Region { start: RAM, end: RAM + rows.len() as u64 },
            untypeds,
        };
        let mut memory = Memory::EMPTY;
        memory.boot = Box::leak(Box::new(boot));
        memory.reset();
        assert_eq!((memory.ram, memory.next()), (RAM, FREE));
        memory
    }
    fn tables() -> usize {
        with(|k| k.tables.len())
    }
    /// The window maps `pa` at `va` whole: consecutive slots, ascending addresses, frames of
    /// 2^`bits`.
    fn is(window: Window, space: Cap, pa: u64, va: u64, size: u32, bits: u32) {
        assert_eq!((window.bits, window.count << bits), (bits, 1 << size));
        with(|k| {
            for i in 0..window.count {
                let frame = k.made[(window.first + i) as usize].unwrap();
                assert_eq!((frame.address, frame.bits, frame.device), (pa + (i << bits), bits, true));
                assert!(k.leaves.contains(&(space, va + (i << bits), bits, EXECUTE_NEVER)));
            }
        });
    }
    fn stops<T>(what: impl FnOnce() -> T) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(what)).is_err_and(|e| e.downcast_ref() == Some(&"stopped"))
    }

    #[test]
    fn windows_are_cut_into_the_largest_frames_that_fit() {
        let mut m = qemu(1 << 14);
        let mut map = |pa, va, bits| m.map_device(PROCESS, pa, va, bits, sel4::ALL_RIGHTS, 0);
        // A page in an empty space: upper directory, directory, page table.
        is(map(0x4900_3000, 0x0b00_4000, 12), PROCESS, 0x4900_3000, 0x0b00_4000, 12, 12);
        assert_eq!(tables(), 3);
        // 64 KiB: sixteen pages, no new table in the same 2 MiB.
        is(map(0x4923_0000, 0x0b03_0000, 16), PROCESS, 0x4923_0000, 0x0b03_0000, 16, 12);
        assert_eq!(tables(), 3);
        // A catalog's megabyte that is not at 2 MiB: 256 pages, one more table.
        is(map(0x4950_0000, 0x0950_0000, 20), PROCESS, 0x4950_0000, 0x0950_0000, 20, 12);
        assert_eq!(tables(), 4);
        // /apps, 16 MiB: eight frames of 2 MiB, and no page table under them.
        is(map(0x4a00_0000, 0x1000_0000, 24), PROCESS, 0x4a00_0000, 0x1000_0000, 24, 21);
        assert_eq!(tables(), 4);
    }
    #[test]
    fn a_page_makes_only_the_tables_that_are_missing() {
        let mut m = qemu(1 << 14);
        // The kernel made those for the supervisor's image, but for the last one here.
        with(|k| k.tables.extend([(OWN, 39, 0), (OWN, 30, 0)]));
        is(m.map_device(OWN, 0x4930_0000, 0x0910_0000, 12, sel4::ALL_RIGHTS, 0), OWN, 0x4930_0000, 0x0910_0000, 12, 12);
        assert_eq!(tables(), 3);
        let page = m.page();
        assert_eq!((m.try_map(page, OWN, 0x0300_0000, 3, 0), tables()), (0, 4));
        // In a new GiB: a directory and a page table.
        assert_eq!((m.try_map(page, OWN, 0x7f00_0000, 3, 0), tables()), (0, 6));
        // Refusals other than a missing table come back as they are, no table made.
        assert_eq!((m.try_map(page, OWN, 0x7f00_0800, 3, 0), m.try_map(page, OWN, 0x7f00_0000, 3, 0), tables()), (5, 8, 6));
    }
    #[test]
    fn a_gap_costs_a_few_capabilities_and_addresses_have_64_bits() {
        let mut m = qemu(1 << 14);
        // From 0x48000000 to 0x49230000: 16 MiB, 2 MiB, 128 KiB and 64 KiB, not 4,656 pages.
        let window = m.map_device(PROCESS, 0x4923_0000, 0x0b03_0000, 16, sel4::ALL_RIGHTS, 0);
        let fillers = with(|k| k.made[FREE as usize..window.first as usize].iter().map(|m| m.unwrap()).filter(|m| m.object == OBJECT_UNTYPED).map(|m| m.bits).collect::<Vec<_>>());
        assert_eq!(fillers, [24, 21, 17, 16]);
        // Untypeds of a window itself, below 4 GiB and above, after their own fillers.
        for (pa, bits) in [(0x5000_0000, 27), (1 << 32, 29)] {
            let pool = m.device_untyped(pa, bits);
            assert_eq!(with(|k| k.made[pool as usize]), Some(Made { object: OBJECT_UNTYPED, address: pa, bits, device: true }));
        }
        is(m.map_device(PROCESS, 0x1_8000_0000, 0x2000_0000, 21, 3, 0), PROCESS, 0x1_8000_0000, 0x2000_0000, 21, 21);
        // In one of 2^39 bytes, as the kernel reports past QEMU's RAM: a frame of 1 GiB.
        is(m.map_device(PROCESS, 0x80_4000_0000, 0x4000_0000, 30, 3, 0), PROCESS, 0x80_4000_0000, 0x4000_0000, 30, 30);
    }
    #[test]
    fn what_cannot_be_mapped_stops_the_supervisor() {
        let map = |m: &mut Memory, pa, va, bits| m.map_device(PROCESS, pa, va, bits, 3, 0);
        // An earlier address is gone: a device's memory is used up in ascending order.
        let mut m = qemu(1 << 14);
        map(&mut m, 0x4900_3000, 0x0b00_4000, 12);
        assert!(stops(|| map(&mut m, 0x4900_1000, 0x0b00_5000, 12)));
        // Not aligned at one of its ends; no device there; not a whole filler away.
        for (pa, va, bits) in [(0x4928_0000, 0x0b00_8000, 16), (0x4928_8000, 0x0b00_0000, 16), (0x3000_0000, 0x0b00_9000, 12), (0x4900_3008, 0x0b00_a000, 3)] {
            assert!(stops(|| map(&mut qemu(1 << 14), pa, va, bits)), "{pa:#x}");
        }
        // An address that is taken, by a page or by the table a large frame would replace.
        assert!(stops(|| map(&mut m, 0x4900_4000, 0x0b00_4000, 12)));
        assert!(stops(|| map(&mut m, 0x4920_0000, 0x0b00_0000, 21)));
        // Slots run out with a stop, not with an object past the end.
        assert!(stops(|| map(&mut qemu(100), 0x4950_0000, 0x0950_0000, 20)));
        assert!(stops(|| qemu(0).page()));
        assert!(stops(|| qemu(255).section(RAM)));
    }
    #[test]
    fn a_large_object_leaves_the_others_memory_alone() {
        let mut m = qemu(1 << 14);
        // Only the shared RAM is there: none unless it may be taken.
        assert_eq!(m.spare(OBJECT_UNTYPED, 16, false), None);
        assert_eq!(m.spare(OBJECT_UNTYPED, 16, true), Some(FREE));
        assert_eq!(m.try_create(sel4::OBJECT_SMALL_PAGE, (1 << 14) - 1), None);
        assert_eq!(m.try_create(sel4::OBJECT_SMALL_PAGE, (1 << 14) - 2), Some(FREE + 1));
    }
}
