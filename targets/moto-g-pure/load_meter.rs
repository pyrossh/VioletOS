//! The CPU load meters (services/power/README.md, "Load"). Power's frequency governor must know
//! how busy the CPU is, and seL4 keeps no idle time. So a thread on core 0 (the services and the
//! Open Runtime), one on core 1 (the app in front, runtime/open/cores.rs) and, with four or more
//! cores, one each on cores 2 and 3 (Storage and Radio, and background apps) measure it there;
//! Power follows the busiest.
//!
//! Each runs below every other thread, so it gets the CPU only when nothing else wants it. Ten
//! times a second the supervisor's health check kicks it; it spins for WINDOW_US reading the
//! counter, and any gap between two reads longer than GAP_US is time somebody else had the CPU.
//! It adds the window's length and its busy time to counters at the end of Power's own status
//! page (which USB Diagnostics also reads). While the system is saturated a meter does not run
//! at all and its counters stop: Power reads that as full load. It delays nobody; its cost is
//! the spin, which keeps an idle core awake for WINDOW_US in every KICK_MS.
//!
//! The threads share the supervisor's address space but have no message buffer, so they only
//! make calls that need none.

use crate::layout::{LANE_BASE, POWER};
use crate::memory::{barrier, place, Memory};
use crate::sel4::{self, first, Cap, ALL_RIGHTS, OBJECT_NOTIFICATION, OBJECT_TCB};
use crate::Supervisor;
use core::ptr::addr_of_mut;

const PRIORITY: u32 = 1;
const WINDOW_US: u64 = 2000;
const GAP_US: u64 = 3;
const KICK_MS: u64 = 100;
const METERS: usize = 4;
/// As many slots stay free for a boot that is short of them (as the timekeeper leaves).
const RESERVE: u64 = 192;

/// Power's status page here, and the counters of a core in it.
const PAGE_VA: u64 = LANE_BASE + 0xa_0000;
#[repr(C)]
struct Counters {
    /// Odd while the others change.
    sequence: u32,
    /// Windows measured.
    runs: u32,
    /// Counter ticks, summed up.
    window: u64,
    busy: u64,
}
const fn counters(core: usize) -> *mut Counters {
    place(PAGE_VA + 0xf00 + 0x20 * core as u64) as *mut Counters
}

#[repr(align(16))]
struct Stack(#[allow(dead_code)] [u8; 1024]);
static mut STACKS: [Stack; METERS] = [const { Stack([0; 1024]) }; METERS];
static mut KICKS: [Cap; METERS] = [0; METERS];

/// One core's meter.
extern "C" fn measure<const CORE: usize>() -> ! {
    let per_us = (sel4::counter_frequency() / 1_000_000).max(1);
    let (window, gap) = (WINDOW_US * per_us, GAP_US * per_us);
    // SAFETY: the page is mapped while this thread runs, and only it writes these counters.
    unsafe {
        let page = counters(CORE);
        macro_rules! add {
            ($field:ident, $n:expr) => {
                let at = addr_of_mut!((*page).$field);
                at.write_volatile(at.read_volatile().wrapping_add($n));
            };
        }
        loop {
            sel4::receive(KICKS[CORE]);
            let start = sel4::counter();
            let (mut last, mut busy) = (start, 0);
            let mut now = sel4::counter();
            while now - start < window {
                if now - last > gap {
                    busy += now - last;
                }
                last = now;
                now = sel4::counter();
            }
            add!(sequence, 1);
            barrier();
            add!(window, now - start);
            add!(busy, busy);
            add!(runs, 1);
            barrier();
            add!(sequence, 1);
        }
    }
}

pub struct Meters {
    threads: [Cap; METERS],
    /// Power's status page.
    pub page: Cap,
    kicked: u64,
}
impl Meters {
    pub const NEW: Meters = Meters { threads: [0; METERS], page: 0, kicked: 0 };

    /// One meter, or none: its counters stay zero, and Power has no figure from it (with no
    /// meter at all Power runs as fast as the temperature allows).
    fn start_one(&mut self, m: &mut Memory, core: usize, entry: extern "C" fn() -> !) -> Option<()> {
        let kick = m.try_create(OBJECT_NOTIFICATION, RESERVE);
        let thread = m.try_create(OBJECT_TCB, RESERVE)?;
        let kick = kick?;
        if m.slots_left() <= RESERVE + 2 {
            return None;
        }
        let mut registers = [0; sel4::REGISTERS];
        registers[0] = entry as usize as u64;
        // SAFETY: a stack of its own, and nothing runs on it yet.
        unsafe {
            registers[1] = addr_of_mut!(STACKS[core]).add(1) as u64;
            counters(core).write_bytes(0, 1);
            if sel4::tcb_configure(thread, 0, first::CNODE, 0, first::VSPACE, 0, 0) != 0
                || sel4::tcb_set_priority(thread, first::TCB, PRIORITY) != 0
                || sel4::tcb_set_affinity(thread, core as u32) != 0
            {
                return None;
            }
            KICKS[core] = kick;
            if sel4::tcb_write_registers(thread, true, &registers) != 0 {
                KICKS[core] = 0;
                return None;
            }
        }
        self.threads[core] = thread;
        Some(())
    }
    /// Once at most every KICK_MS: without the timekeeper the supervisor polls.
    pub fn kick(&mut self) {
        let now = sel4::counter();
        if now - self.kicked < KICK_MS * (sel4::counter_frequency() / 1000) {
            return;
        }
        self.kicked = now;
        for core in 0..METERS {
            if self.threads[core] != 0 {
                unsafe { sel4::signal(KICKS[core]) };
            }
        }
    }
    pub fn stop(&mut self) {
        for core in 0..METERS {
            let thread = core::mem::take(&mut self.threads[core]);
            if thread != 0 {
                unsafe { sel4::tcb_suspend(thread) };
            }
            unsafe { KICKS[core] = 0 };
        }
        self.page = 0;
    }
}
/// Once Power exists, with its status page: here too, then the meters.
pub fn start(s: &mut Supervisor) {
    let frame = s.board.meters.page;
    if !s.has(POWER) || frame == 0 {
        return;
    }
    s.map_frame(frame, &[(0, PAGE_VA, ALL_RIGHTS)]);
    let entries: [extern "C" fn() -> !; METERS] = [measure::<0>, measure::<1>, measure::<2>, measure::<3>];
    let meters = if s.memory.cores() >= METERS as u32 { METERS } else { 2 };
    for (core, entry) in entries.into_iter().enumerate().take(meters) {
        s.board.meters.start_one(&mut s.memory, core, entry);
    }
}
