//! The emulator's part of the supervisor: QEMU's `virt` machine, its devices and the memory it
//! shares with the Mac.

use crate::hooks::Hooks;
use crate::layout::*;
use crate::memory::Window;
use crate::pages::{self, blocks, pages, Row, Table, ROOT_KEY};
use crate::sel4::{Cap, ALL_RIGHTS, READ};
use crate::Supervisor;

/// What only this board remembers.
pub struct State {
    pub pages: Table,
}
impl State {
    pub const NEW: State = State { pages: Table::NEW };
}
pub struct Board;

const DEVICES: [Row; 27] = [
    pages(TOUCH, 0x0900_0000, 0x0900_3000, 1),
    pages(RADIO, 0x0901_0000, 0x0900_4000, 1),
    // The Mac emulator's frame doorbell (docs/design/doorbell-frame-signaling.md): the machine's
    // second PL011, for Display alone. QEMU has it only when the host gives it a second -serial,
    // and says so in the parameter page below; Display never touches it otherwise
    // (services/display/process.rs BELL_UART).
    pages(DISPLAY, 0x0904_0000, 0x0984_0000, 1),
    pages(STORAGE, 0x0a00_0000, 0x0a00_0000, 1),
    pages(RADIO, 0x0a00_1000, 0x0900_1000, 1),
    pages(RADIO, 0x0a00_2000, 0x0900_3000, 1),
    pages(0, 0x0a00_3000, 0x0a00_3000, 1),
    // From here on memory.
    pages(TOUCH, 0x4900_0000, 0x0900_5000, 1),
    pages(RADIO, 0x4900_1000, 0x0900_0000, 1),
    pages(POWER, 0x4900_2000, 0x0900_0000, 1),
    pages(STORAGE, ROOT_KEY, 0x0b00_4000, 1).read_only(),
    // The frame doorbell's parameters: word 0 is "BEL1" when the host armed the doorbell this
    // boot, 0 otherwise. Nothing else is in the page and nothing else reads it.
    pages(DISPLAY, 0x4900_5000, 0x0984_1000, 1).read_only(),
    // Installs from the Mac (tools/emulator_push.py, run.py VIOLET_EMULATOR_BUNDLE): the handset's
    // USB install window, a control page and 64 KiB of data, at the same place in the Open Runtime
    // (runtime/open/mod.rs `usb_installs`).
    pages(OPEN_RT, 0x4910_0000, 0x0950_0000, 17),
    // The memory shared with the Mac (VSHM, 448 KiB from 0x49120000): Display's touch frames and
    // their acknowledgements first, then the Open Runtime's control, event, log and command pages
    // and its bulk ring. What only the host writes is read-only.
    pages(DISPLAY, 0x4912_0000, 0x0980_8000, 2).read_only(),
    pages(DISPLAY, 0x4912_2000, 0x0980_a000, 1),
    pages(OPEN_RT, 0x4912_4000, 0x0952_4000, 1).read_only(),
    pages(OPEN_RT, 0x4912_8000, 0x0952_8000, 5),
    blocks(OPEN_RT, 0x4913_0000, 0x0953_0000, 1),
    blocks(OPEN_RT, 0x4914_0000, 0x0954_0000, 5).read_only(),
    // Its sound ("VAUD"): the host's control page, the guest's header, and a 128 KiB ring of 48
    // kHz stereo.
    pages(AUDIO, 0x491a_0000, 0x0910_0000, 1).read_only(),
    pages(AUDIO, 0x491a_4000, 0x0910_4000, 1),
    blocks(AUDIO, 0x491b_0000, 0x0911_0000, 2),
    pages(STORAGE, 0x4920_0000, 0x0b00_0000, 1),
    pages(RADIO, 0x4920_1000, 0x0900_2000, 1),
    pages(RADIO, 0x4920_2000, 0x0900_5000, 1),
    pages(0, 0x4920_3000, 0x0b00_3000, 1),
    // The emulated sound card ("AUD1"): its control page, a ring of eight pages and the
    // microphone's of two.
    pages(AUDIO, 0x4920_4000, 0x0900_0000, 11),
];

/// 720 x 1600 pixels.
const SCANOUT: u64 = 0x7945_0000;
/// Live replacement of built-in apps from the Mac (runtime/open/hotswap.rs, VHSP): 16 MiB of
/// guest memory after the surfaces, a header page and the program, cached (the host writes it
/// through guest.ram, which QEMU shares with the Mac), never executable. The emulator only: the
/// handsets have no such window. A read-only copy of its first frame in the Open Runtime's slot
/// 32 says it is mapped (the runtime probes the slot before it touches the window).
const HOTSWAP: u64 = 0x5900_0000;
const OPEN_HOTSWAP: u64 = 0x1800_0000;
const OPEN_SLOT_HOTSWAP: u64 = 32;

impl Hooks for Board {
    const PROCMGR_BITS: u32 = 18;
    const NET_EXTENT: u64 = 0xd_0000;
    const CATALOG_LIMIT: u32 = 0x1f_0000;
    /// The first PL011's receive interrupt: the Mac's doorbell.
    const TOUCH_IRQ: u32 = 33;

    fn catalogs(s: &mut Supervisor) {
        pages::make(s, &DEVICES);
        pages::catalogs(s);
    }
    fn devices(s: &mut Supervisor) {
        pages::give(s, &DEVICES);
    }
    /// The Mac's other doorbells are the Open Runtime's: Touch passes them on without waking
    /// Display.
    fn touch_signals(s: &mut Supervisor, wake: Cap, _notification: Cap) {
        s.processes[TOUCH].grant(TOUCH_SLOT_SHM_WAKE, wake, OPEN_SHM_BADGE);
    }
    fn open_memory(s: &mut Supervisor) {
        pages::apps_image(s);
        // The open apps' memory: 128 MiB (the block ends at a hole at 0x5f000000) and 256 MiB,
        // below the framebuffer. The process manager cuts them into pages.
        let pool = s.memory.device_untyped(0x5000_0000, 27);
        s.give_pm(Self::PM_SLOT_POOL, pool);
        s.open_surface(0x5800_0000, 0);
        s.open_surface(0x5880_0000, 1);
        let window = pages::memory(s, OPEN_RT, HOTSWAP, OPEN_HOTSWAP, 24, ALL_RIGHTS);
        s.processes[OPEN_RT].give(OPEN_SLOT_HOTSWAP, window.first, READ);
        let pool = s.memory.device_untyped(0x6000_0000, 28);
        s.give_pm(Self::PM_SLOT_POOL + 1, pool);
    }
    fn camera_frame(s: &mut Supervisor, offset: u64, va: u64) -> Option<Window> {
        Some(pages::camera_frame(s, offset, va))
    }
    fn scanout(s: &mut Supervisor) {
        for off in (0..720 * 1600 * 4).step_by(0x1_0000) {
            pages::memory(s, DISPLAY, SCANOUT + off, 0x0800_0000 + off, 16, ALL_RIGHTS);
        }
    }
}
