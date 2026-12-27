//! The watch words: what each thread was last doing, kept across a reset of the phone. For people
//! alone: nothing decides by them.
//!
//! One uncached page of DRAM, in the window the loader stages Radio's firmware into and past that
//! firmware's end. The loader keeps it, copies the previous boot's words to its second half
//! (0x200 on) and clears the live ones (boot/loader/loader.rs), so after a watchdog's reset `power
//! watch` (runtime/open/powerctl.rs) shows where every thread stood when the phone stopped. The
//! DRAM loses a few bits across the reset (measured: about three in 512 bytes, single bits), so
//! every slot is written twice, at its place and 0x400 on, and the reader shows where the two
//! disagree.
//!
//! 32 slots of four words: how many notes were made; what (kind << 24) and its argument (the slot
//! called or received on, the badge served, the priority asked for); when, in milliseconds since
//! the counter started; and the message (operation << 24 | key's low 16 bits << 8 | value's low
//! 8). So a thread stuck in a call shows that call and an old time, one that spins between notes
//! a count that stands still, and a core that stopped shows all its slots' times near the same.
//!
//! | Slot | Whose |
//! | --- | --- |
//! | 0 | The supervisor |
//! | a component's number | Its own notes around every message (runtime/transport.rs; the Open Runtime's in runtime/open/sel4.rs, Touch's also in services/touch/events.rs) |
//! | 2 | No component's: MAGIC, the generation, when it was wired, the timekeeper's passes |
//! | 10 | Power's accesses to the PMIC: phase << 16 and the register, then the wrapper's status |
//! | 11 | Audio's loop: its phase |
//! | 14 | The timekeeper: its passes, the badge it woke with |
//! | 30 | Touch's kicks of the watchdog: whether the gate is closed (bit 23), the heartbeat |
//! | 31 | Radio's steps (radio.rs, bt.rs): an HCI opcode or a WMT stage, and its argument |
//!
//! Kinds: 1 waits, 2 serves, 3 calls, 4 is back, 5 polls, 6 changes a priority, 7 holds the CPU,
//! 8 a step, 9 a kick, 10 replies, 12 the timekeeper's pass.
//!
//! The supervisor maps the page into every process it can (`give`); those start with MAGIC in
//! their third argument, and the others note nothing.

use crate::layout::{TOTAL, WATCH};
use crate::memory::{own, Words};
use crate::sel4::{self, first, Cap, ALL_RIGHTS, EXECUTE_NEVER};
use crate::Supervisor;

const PA: u64 = 0x43ff_e000;
/// In every process: in the 2 MiB of its IPC buffer, so no new page table, and above every
/// package and stack.
const VA: u64 = 0x003f_f000;
const HERE: u64 = 0x0bff_e000;
/// "WTCH".
pub const MAGIC: u32 = 0x4843_5457;
const MIRROR: usize = 0x400 / 4;
/// Slot 2 (no catalog has the stopwatch on this phone).
const HEADER: usize = 4 * 2;
const TIMEKEEPER: usize = 14;
/// The timekeeper's thread woke; the argument is the badge.
const TICK: u32 = 12;

/// Whether the page is mapped here. A static, not state: the timekeeper's thread notes too, and
/// Storage is called while the supervisor is borrowed.
static mut MAPPED: bool = false;
fn page() -> Option<Words> {
    // SAFETY: one word.
    unsafe { MAPPED }.then_some(Words::at(HERE))
}
fn milliseconds() -> u32 {
    let per_ms = sel4::counter_frequency() as u32 / 1000;
    if per_ms == 0 { 0 } else { (sel4::counter() / per_ms as u64) as u32 }
}
/// SAFETY: `page` is mapped; only one thread writes a slot.
unsafe fn store(page: Words, at: usize, words: [u32; 4]) {
    for copy in [at, at + MIRROR] {
        for (i, word) in words.into_iter().enumerate() {
            page.set(copy + i, word);
        }
    }
}
unsafe fn store_note(page: Words, slot: usize, kind: u32, argument: u32, detail: u32) {
    let at = 4 * slot;
    store(page, at, [page.get(at).wrapping_add(1), kind << 24 | argument & 0xff_ffff, milliseconds(), detail]);
}
/// The supervisor's note.
pub fn note(kind: u32, argument: u32, detail: u32) {
    if let Some(page) = page() {
        unsafe { store_note(page, 0, kind, argument, detail) };
    }
}
/// The timekeeper's: its passes, in the header and in its own slot.
pub fn passed(badge: u64) {
    let Some(page) = page() else { return };
    unsafe {
        let passes = page.get(HEADER + 3).wrapping_add(1);
        page.set(HEADER + 3, passes);
        page.set(HEADER + MIRROR + 3, passes);
        store_note(page, TIMEKEEPER, TICK, badge as u32, passes);
    }
}
pub fn forget() {
    unsafe { MAPPED = false };
}

/// Map the page (`frame`) here and into every process, once all are made: those that have it, a
/// bit each. A process it cannot be mapped into just notes nothing; nothing here stops the boot.
pub fn give(s: &mut Supervisor, frame: Cap) -> u32 {
    forget();
    let mut have = 0;
    if frame == 0 || unsafe { sel4::page_address(frame) } != Ok(PA) {
        return have;
    }
    for id in 0..TOTAL {
        if s.memory.slots_left() < 64 {
            return have;
        }
        let (space, va) = if id == 0 { (first::VSPACE, HERE) } else { (s.processes[id].space, VA) };
        if id == WATCH || id != 0 && (!s.has(id) || !s.processes[id].exists()) {
            continue;
        }
        let copy = s.memory.slot();
        unsafe {
            if sel4::cnode_copy(own(copy), own(frame), ALL_RIGHTS) != 0 {
                continue;
            }
            // Uncached: every store is in DRAM when the watchdog resets the phone.
            if s.memory.try_map(copy, space, va, ALL_RIGHTS, EXECUTE_NEVER) != 0 {
                sel4::cnode_delete(own(copy));
                continue;
            }
            if id == 0 {
                MAPPED = true;
            } else {
                have |= 1 << id;
            }
        }
    }
    if let Some(page) = page() {
        unsafe { store(page, HEADER, [MAGIC, s.generation, milliseconds(), 0]) };
    }
    have
}
