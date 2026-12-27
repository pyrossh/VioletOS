//! The display engine (MDSS 5, over DSI): what of it Display has, its interrupt, and the glass
//! back as the bootloader left it when the system is taken apart. Its layers show memory by
//! physical address through the apps' SMMU, which the loader has confined it with.
use super::devices::{DSI, MDSS_CB3};
use super::*;
use crate::layout::{DISPLAY, DISPLAY_FRAME_BADGE, DISPLAY_SLOT_FRAME_IRQ, OPEN_RT};
use crate::memory::{check, own, PAGE};
use crate::registers::{arrived, Registers};
use crate::sel4::{self, first, ALL_RIGHTS, READ};
use crate::{board::Board, hooks::Hooks, Supervisor};

/// Its pages in Display.
const VA: u64 = 0x0983_0000;
/// The beam's position, for the Open Runtime (intf_beam.rs).
const OPEN_INTERFACE: u64 = 0x0980_4000;
/// SPI 186: a frame was shown.
const FRAME_IRQ: u32 = 218;

/// What the supervisor keeps of a page once Display has it.
enum Here {
    Nothing,
    /// As it is mapped.
    Writable,
    /// Another mapping, for the USB status.
    ReadOnly(u64),
}
const INTERFACE: usize = 6;
const DSI_HOST: usize = 7;
static PAGES: [(u64, Here); 8] = [
    (0x05e0_0000, Here::ReadOnly(MDSS_HW)),
    (0x05e0_1000, Here::Writable),
    (0x05e0_2000, Here::Writable),
    (0x05e0_5000, Here::Writable),
    (0x05e2_5000, Here::ReadOnly(MDSS_DMA0)),
    (0x05e4_5000, Here::Nothing),
    (0x05e6_b000, Here::ReadOnly(MDSS_INTF1)),
    (DSI, Here::Nothing),
];
const fn at(va: u64) -> Registers {
    // SAFETY: used only while MDSS is open.
    unsafe { Registers::at(va) }
}
const TOP: Registers = at(MDSS_TOP);
const CTL: Registers = at(MDSS_CTL0);
const VIG: Registers = at(MDSS_VIG0);
/// Before Display has them, where devices.rs has them wait.
const fn waiting(page: usize) -> Registers {
    at(0x0c0d_0000 + page as u64 * PAGE)
}

/// Every interrupt off, and what was pending gone.
fn silence() {
    for (offset, value) in [(0x10, 0), (0x18, !0), (0x08, 0), (0x2c, !0), (0x1c, 0), (0x24, !0)] {
        TOP.put(offset, value);
    }
}
/// Its pages are mapped here. INTF_1's counters of frames and lines go on before Display and the
/// Open Runtime start: Display's flips wait on the first, and the beam is read from the second.
pub fn begin(boot_layers: &mut u32) {
    const COUNTERS: usize = 0x8a8;
    if *boot_layers == 0 {
        *boot_layers = CTL.get(0);
    }
    MDSS.open(MDSS_TOP);
    if waiting(INTERFACE).get(COUNTERS) & 3 != 3 {
        waiting(INTERFACE).put(COUNTERS, 3);
    }
    arrived();
}
/// Give Display its pages.
pub fn give(s: &mut Supervisor) {
    silence();
    waiting(INTERFACE).put(0x9c0, 0);
    waiting(INTERFACE).put(0x9c8, !0);
    // The DSI host's: the enable bits stay as they are, no status bit is written.
    let dsi = waiting(DSI_HOST);
    dsi.put(0x10c, !0);
    dsi.put(0x110, dsi.get(0x110) & !0xa02a_aa02);
    arrived();
    let display = s.space(DISPLAY);
    for (k, (pa, here)) in PAGES.iter().enumerate() {
        let frame = s.board.pieces.frame(*pa);
        if !matches!(here, Here::Writable) {
            check(unsafe { sel4::page_unmap(frame) });
        }
        if let Here::ReadOnly(va) = here {
            look(s, frame, first::VSPACE, *va);
        }
        if let Some(display) = display {
            let rights = if k == 0 { READ } else { ALL_RIGHTS };
            let copy = s.memory.copy(frame, rights);
            s.memory.map(copy, display, VA + k as u64 * PAGE, rights, sel4::EXECUTE_NEVER);
        }
        if let (INTERFACE, Some(open)) = (k, s.space(OPEN_RT)) {
            look(s, frame, open, OPEN_INTERFACE);
        }
    }
    if let Some(display) = display {
        let frame = s.board.pieces.frame(MDSS_CB3);
        look(s, frame, display, VA + PAGES.len() as u64 * PAGE);
    }
    MDSS_VIEW.open(MDSS_HW);
}
fn look(s: &mut Supervisor, frame: sel4::Cap, space: sel4::Cap, va: u64) {
    let copy = s.memory.copy(frame, READ);
    s.memory.map(copy, space, va, READ, sel4::EXECUTE_NEVER);
}
/// The interrupt of each frame signals the notification Display waits on, for flips without
/// tearing.
pub fn interrupt(s: &mut Supervisor) {
    if s.display_note == 0 || !s.processes[DISPLAY].exists() {
        return;
    }
    if MDSS.mapped() {
        silence();
        arrived();
    }
    let (badged, handler) = (s.memory.slot(), s.memory.slot());
    s.memory.mint_into(badged, s.display_note, DISPLAY_FRAME_BADGE);
    let core = Board::CORES.core(Board::CORES.display, s.memory.cores());
    unsafe {
        if sel4::irq_handler_trigger(first::IRQ_CONTROL, FRAME_IRQ, false, own(handler), core) != 0 {
            return;
        }
        s.board.frame_interrupt = handler;
        if sel4::irq_set_notification(handler, badged) == 0 {
            s.processes[DISPLAY].give(DISPLAY_SLOT_FRAME_IRQ, handler, ALL_RIGHTS);
        }
    }
}
/// Display is stopped: the whole glass shows the framebuffer again, by one pipe, as the
/// bootloader left it, so the marks of the next start are seen.
pub fn release(boot_layers: u32) {
    const SIZE: u32 = 1600 << 16 | 720;
    for view in [&MDSS_VIEW, &MDSS_SMMU, &DISPLAY_PAGE] {
        view.close();
    }
    OPEN_SURFACES.set(0);
    if !MDSS.mapped() {
        return;
    }
    MDSS.close();
    silence();
    // Its source's size, its rectangle and place; the output's rectangle and place; the address.
    for (offset, value) in [(0, SIZE), (4, SIZE), (8, 0), (0xc, SIZE), (0x10, 0), (0x14, FRAMEBUFFER as u32)] {
        VIG.put(offset, value);
    }
    // No scaling, in each of its planes.
    for plane in [0x100, 0x110, 0x120] {
        VIG.put(plane, 0);
        VIG.put(plane + 4, 0);
        VIG.put(plane + 8, SIZE);
    }
    CTL.put(0, if boot_layers != 0 { boot_layers } else { 0x0100_0002 });
    for (offset, value) in [(0x40, 0), (0x70, 0), (0xa0, 0), (0xb8, 0), (0xfc, 0x1_0000)] {
        CTL.put(offset, value);
    }
    arrived();
    // Take all that from the next frame on: VIG0, LM0, DMA0 and the control path.
    CTL.write(0x18, 1 << 0 | 1 << 6 | 1 << 11 | 1 << 17);
}
