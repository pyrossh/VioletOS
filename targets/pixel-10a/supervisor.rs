//! The Pixel 10a's part of the supervisor: its registers, the memory that is not a shared page,
//! the display's interrupt, and what the system says of itself in the RAM console, which Android
//! shows after the next restart (README.md, "If it does not start").

use crate::hooks::Hooks;
use crate::layout::*;
use crate::memory::{barrier, check, check_failed, own, stop_caller, Window, Words, PAGE};
use crate::pages::{self, pages, Row, Table, OPEN_LOG, ROOT_KEY};
use crate::sel4::{self, first, Cap, ALL_RIGHTS, CACHEABLE};
use crate::Supervisor;
#[allow(dead_code)]
#[path = "memory.rs"]
mod map;
use map::{Span, DISK, FROM_QEMU, PANEL, PICTURE, POOL};

/// What only this board remembers.
pub struct State {
    pub pages: Table,
    frame_interrupt: Cap,
}
impl State {
    pub const NEW: State = State { pages: Table::NEW, frame_interrupt: 0 };
}
pub struct Board;

const KEYS: u64 = 0x154d_0000;
/// From the loader to the Open Runtime: what the phone's own clock said.
const TIME: u64 = 0x4910_0000;

/// Where Display has them (panel.rs), Storage (ramdisk.rs) and Audio (audio.rs).
const DISPLAY_PICTURE: u64 = 0x0800_0000;
const DISPLAY_PANEL: u64 = 0x1000_0000;
const STORAGE_DISK: u64 = 0x4000_0000;
const AUDIO_KEYS: u64 = 0x0900_1000;
/// The start of each frame the panel takes (dpu.rs START_IRQ).
const FRAME_IRQ: u32 = 275;
/// Power's calls of the firmware (poweroff.c).
const SLOT_OFF: u64 = 14;
const SLOT_RESTART: u64 = 16;
const PSCI_OFF: u64 = 0x8400_0008;
const PSCI_RESTART: u64 = 0x8400_0009;
/// The Open Runtime's log, here.
const LOG_VA: u64 = 0x0c0d_0000;

/// The registers: each page with the one service that drives it. README.md says where the
/// addresses come from. Then what is shared.
const DEVICES: [Row; 10] = [
    // Power: the bus to the battery's gauge and charger (I2C).
    pages(POWER, 0x108d_0000, 0x0900_2000, 1),
    // Touch: its controller's own bus (SPI), and the block of pins its interrupt line is in.
    pages(TOUCH, 0x111d_0000, 0x0900_0000, 1),
    pages(TOUCH, 0x1506_0000, 0x0900_1000, 1),
    // The pins of the three keys, for Power; Audio reads the volume keys there (wired).
    pages(POWER, KEYS, 0x0900_1000, 1).read_only(),
    // Display: the link to the panel (for its brightness), the display controller, and its one layer.
    pages(DISPLAY, 0x1944_0000, 0x0c00_2000, 1),
    pages(DISPLAY, 0x1947_0000, 0x0c00_0000, 1),
    pages(DISPLAY, 0x1990_0000, 0x0c00_1000, 1),
    // From here on memory.
    pages(TOUCH, 0x4900_0000, 0x0900_5000, 1),
    pages(STORAGE, ROOT_KEY, 0x0b00_4000, 1).read_only(),
    pages(OPEN_RT, TIME, 0x0950_0000, 1).read_only(),
];

// ---- The console ----
// These are statics, not state: the supervisor also says where it stopped.

fn put(byte: u8) {
    // SAFETY: the kernel writes one character.
    unsafe { sel4::debug_put(byte) }
}
fn say(text: &str) {
    text.bytes().for_each(put);
}
fn number(value: u64) {
    put(b' ');
    for at in (0..64).step_by(4).rev() {
        if value >> at != 0 || at == 0 {
            put(b"0123456789abcdef"[(value >> at & 15) as usize]);
        }
    }
}
static mut LOG: Option<Words> = None;
static mut LOG_READ: u32 = 0;
/// What the Open Runtime and its apps wrote since the last time (runtime/open/mod.rs `Log`).
fn log() {
    const SIZE: u32 = PAGE as u32 - 8;
    // SAFETY: only the root thread reads the ring, while it is mapped.
    unsafe {
        let Some(ring) = LOG else { return };
        if ring.get(0) != 0x474f_4c4f {
            return;
        }
        let head = ring.get(1);
        barrier();
        if head < LOG_READ {
            LOG_READ = 0; // It started again.
        }
        if head - LOG_READ > SIZE {
            LOG_READ = head - SIZE;
        }
        while LOG_READ != head {
            put(ring.0.cast::<u8>().add(8 + (LOG_READ % SIZE) as usize).read_volatile());
            LOG_READ += 1;
        }
    }
}

/// Memory of a process's own, in 2 MiB frames.
fn memory(s: &mut Supervisor, id: usize, at: Span, va: u64) {
    if s.processes[id].exists() {
        for off in (0..at.bytes()).step_by(1 << 21) {
            pages::memory(s, id, at.start + off, va + off, 21, ALL_RIGHTS);
        }
    }
}
/// The start of each frame the panel takes signals Display (panel.rs), which asks for it only
/// while it has a picture waiting.
fn frames(s: &mut Supervisor) {
    if s.display_note == 0 || !s.processes[DISPLAY].exists() {
        return;
    }
    let (badged, interrupt) = (s.memory.slot(), s.memory.slot());
    s.memory.mint_into(badged, s.display_note, DISPLAY_FRAME_BADGE);
    let core = Board::CORES.core(Board::CORES.display, s.memory.cores());
    check(unsafe { sel4::irq_handler_trigger(first::IRQ_CONTROL, FRAME_IRQ, false, own(interrupt), core) });
    s.board.frame_interrupt = interrupt;
    check(unsafe { sel4::irq_set_notification(interrupt, badged) });
    s.processes[DISPLAY].give(DISPLAY_SLOT_FRAME_IRQ, interrupt, ALL_RIGHTS);
}

impl Hooks for Board {
    const NET_EXTENT: u64 = 0xd_0000;
    const CATALOG_LIMIT: u32 = 0x1f_0000;
    const TOUCH_IRQ: u32 = 32;

    /// The loader puts what the emulator's Mac puts at 1 GiB into the phone's own memory.
    fn physical(pa: u64) -> u64 {
        if (0x4000_0000..0x6000_0000).contains(&pa) { pa + FROM_QEMU } else { pa }
    }
    fn catalogs(s: &mut Supervisor) {
        pages::make(s, &DEVICES);
        pages::catalogs(s);
    }
    fn devices(s: &mut Supervisor) {
        pages::give(s, &DEVICES);
    }
    fn open_memory(s: &mut Supervisor) {
        pages::apps_image(s);
        s.open_surface(0x5800_0000, 0);
        s.open_surface(0x5880_0000, 1);
        for i in 0..4 {
            let piece = s.memory.device_untyped(POOL.start + (i << 29), 29);
            s.give_pm(Self::PM_SLOT_POOL + i, piece);
        }
    }
    fn camera_frame(s: &mut Supervisor, offset: u64, va: u64) -> Option<Window> {
        Some(pages::camera_frame(s, offset, va))
    }
    fn scanout(s: &mut Supervisor) {
        memory(s, DISPLAY, PICTURE, DISPLAY_PICTURE);
        for panel in PANEL {
            memory(s, DISPLAY, panel, DISPLAY_PANEL + (panel.start - PANEL[0].start));
        }
        memory(s, STORAGE, DISK, STORAGE_DISK);
        frames(s);
        pages::read(s, &DEVICES, KEYS, AUDIO, AUDIO_KEYS, 0);
        pages::read(s, &DEVICES, OPEN_LOG, 0, LOG_VA, CACHEABLE);
        unsafe { LOG = Some(Words::at(LOG_VA)) };
        // Off and restart are the firmware's (PSCI): Power gets each of these two calls, and no other.
        if s.processes[POWER].exists() {
            s.processes[POWER].give_badged(SLOT_OFF, first::SMC, ALL_RIGHTS, PSCI_OFF);
            s.processes[POWER].give_badged(SLOT_RESTART, first::SMC, ALL_RIGHTS, PSCI_RESTART);
        }
        say("supervisor: wired, generation");
        number(s.generation as u64);
        say(", slots left");
        number(s.memory.slots_left());
        say("\n");
    }
    fn tick(_s: &mut Supervisor) -> bool {
        log();
        false
    }
    fn faulted(_s: &mut Supervisor, record: &[u32; 6]) {
        log();
        say("supervisor: fault in");
        record.iter().for_each(|word| number(*word as u64));
        say("\n");
    }
    fn released(s: &mut Supervisor) {
        unsafe { LOG = None };
        let interrupt = core::mem::take(&mut s.board.frame_interrupt);
        s.release(interrupt);
    }
    /// Say where, and restart the phone.
    fn on_stop() {
        log();
        unsafe {
            say("supervisor: stopped at");
            number(stop_caller);
            say(", line and error");
            number(check_failed[0] as u64);
            number(check_failed[1] as u64);
            say(", restarting\n");
            let from = sel4::counter();
            while sel4::counter() - from < 5 * sel4::counter_frequency() {
                sel4::yield_now();
            }
            sel4::smc(first::SMC, [PSCI_RESTART, 0, 0, 0, 0, 0, 0, 0]);
        }
    }
}
