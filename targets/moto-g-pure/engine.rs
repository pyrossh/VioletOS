//! The display engine's way to memory. Display may write the engine's layer registers
//! (DISP_OVL0), so that it can show the Open Runtime's surfaces without copying them, only while
//! the M4U, the IOMMU before the engine, confines what it reads: to the bootloader's framebuffer
//! and those two surfaces. The table is system/supervisor/m4u.rs; here is its place in memory,
//! and when it is in force.
//!
//! It is made again whenever the system is wired: its memory is the build's. Before that is
//! revoked `release` puts the engine back as the bootloader left it.

use crate::layout::*;
use crate::memory::{check, device_barrier, own, place, stop, Memory, Words, PAGE};
use crate::registers::Registers;
use crate::sel4::{self, first, Cap, ALL_RIGHTS};
use crate::Supervisor;

const M4U: Registers = unsafe { Registers::at(M4U_VA) };
const PORT: Registers = unsafe { Registers::at(PORT_VA) };
const INTERRUPT_POLARITY: Registers = unsafe { Registers::at(0x0970_c000) };
const LAYERS: Registers = unsafe { Registers::at(LAYERS_VA) };
/// Where the supervisor has the M4U, SMI larb0 (the engine's port to memory) and DISP_OVL0.
pub const M4U_VA: u64 = 0x0970_9000;
pub const PORT_VA: u64 = 0x0970_b000;
pub const LAYERS_VA: u64 = 0x0971_2000;
/// Display's status page and the supervisor's record of the M4U, here.
pub const STATUS_VA: u64 = 0x0971_0000;
pub const RECORD_VA: u64 = 0x0971_1000;

/// The bootloader's framebuffer: scanout and its second buffer.
pub const FRAMEBUFFER: u64 = 0x7945_0000;
const FRAMEBUFFER_BYTES: u32 = 0x00fb_0000;
const RANGES: [u32; 6] = [
    FRAMEBUFFER as u32, FRAMEBUFFER_BYTES,
    0xc600_0000, FRAME_BYTES as u32,
    0xc680_0000, FRAME_BYTES as u32,
];
/// The table's 64 KiB, and the zeroed page that a read of any other address gets instead.
const TABLE_VA: u64 = 0x0972_0000;
const TABLE_PAGES: u64 = 16;
const PROTECT_VA: u64 = 0x0973_0000;
/// All four of the display's ports go through the M4U.
const CONFINED: u32 = 0xf;

extern "C" {
    fn m4u_build(table: *mut u32, pa: u32, ranges: *const u32, count: u32) -> u32;
    fn m4u_enable(m4u: *mut u32, port: *mut u32, table: u32, protect: u32) -> u32;
    fn m4u_disable(m4u: *mut u32, port: *mut u32) -> u32;
}

/// The engine's end-of-frame interrupt, of the GIC's shared ones.
const FRAME_SPI: usize = 217;

pub struct Engine {
    /// The record Display and USB Diagnostics read: 0-2 the table (0: none), the protect page
    /// and the display's ports that go through the M4U (CONFINED); 3-6 the faults it recorded
    /// since the boot (a read outside its table), the last one's status, address and ID. Kept
    /// here, not on a page Display can write: Display is the party the M4U confines.
    record: [u32; 7],
    layers_mapped: bool,
    frame_interrupt: Cap,
}
impl Engine {
    pub const NEW: Engine = Engine { record: [0; 7], layers_mapped: false, frame_interrupt: 0 };

    fn publish(&self) {
        for (i, word) in self.record.iter().enumerate() {
            unsafe { Words::at(RECORD_VA).set(i, *word) };
        }
        device_barrier();
    }
    /// Make the table and switch the display's ports to it. Whether the engine is confined:
    /// DISP_OVL0 is Display's to write only then.
    pub fn confine(&mut self, m: &mut Memory) -> bool {
        self.switch(m);
        self.publish();
        self.confined()
    }
    fn confined(&self) -> bool {
        self.record[2] == CONFINED
    }
    fn switch(&mut self, m: &mut Memory) {
        self.record[..3].fill(0);
        let memory = m.allocate(m.ram, sel4::OBJECT_UNTYPED, 16);
        if m.slots_left() < TABLE_PAGES {
            stop();
        }
        let table = m.next();
        check(unsafe { sel4::retype_many(memory, sel4::OBJECT_SMALL_PAGE, 0, first::CNODE, table, TABLE_PAGES as usize) });
        for _ in 0..TABLE_PAGES {
            m.slot();
        }
        for i in 0..TABLE_PAGES {
            m.map_shared(table + i, first::VSPACE, TABLE_VA + i * PAGE, ALL_RIGHTS);
        }
        let protect = m.page();
        m.map_shared(protect, first::VSPACE, PROTECT_VA, ALL_RIGHTS);
        // SAFETY: those pages, and the registers, are mapped here.
        unsafe {
            let (table, protect) = (sel4::page_address(table), sel4::page_address(protect));
            let (Ok(table), Ok(protect)) = (table, protect) else { return };
            let base = m4u_build(place(TABLE_VA) as *mut u32, table as u32, RANGES.as_ptr(), 3);
            // The M4U walks memory, not the cache.
            clean(TABLE_VA, TABLE_PAGES * PAGE);
            clean(PROTECT_VA, PAGE);
            if base == 0 {
                return;
            }
            let (m4u, port) = (place(M4U_VA) as *mut u32, place(PORT_VA) as *mut u32);
            let mut ports = m4u_enable(m4u, port, base, protect as u32);
            if ports != CONFINED {
                // Some did not switch: none does, as the bootloader left them.
                ports = m4u_disable(m4u, port);
            }
            (self.record[0], self.record[1], self.record[2]) = (base, protect as u32, ports);
        }
    }
    /// On every health check: a fault the M4U recorded is counted, then cleared so the next one
    /// is seen. Display's probe at its start makes the first.
    pub fn watch(&mut self) {
        if !self.confined() {
            return;
        }
        let faults = M4U.get(0x134);
        if faults == 0 {
            return;
        }
        self.record[4] = faults;
        self.record[5] = M4U.get(0x13c);
        self.record[6] = M4U.get(0x150);
        self.record[3] += 1;
        let control = M4U.get(0x120);
        M4U.put(0x120, control | 1 << 12); // Clear.
        M4U.write(0x120, control);
        self.publish();
    }
    /// Before the system is taken apart, every process suspended: every layer that reads outside
    /// the bootloader's framebuffer off, the engine's interrupt off, and its ports back on
    /// physical addresses. So no layer an old Display set shows over the new lock screen, and
    /// the M4U walks nothing in the memory about to be freed. Until the next wiring the engine
    /// reads only the framebuffer, and only the supervisor can write its layers.
    pub fn release(&mut self) {
        if !core::mem::take(&mut self.layers_mapped) {
            return;
        }
        LAYERS.put(0x004, 0);
        let shown = LAYERS.get(0x02c);
        let mut off = 0;
        for layer in 1..4 {
            let address = 0xf40 + 0x20 * layer;
            if shown & 1 << layer != 0 && LAYERS.get(address).wrapping_sub(FRAMEBUFFER as u32) >= FRAMEBUFFER_BYTES {
                off |= 1 << layer;
            }
        }
        LAYERS.put(0x02c, shown & !off); // First the layers, then what reads for them.
        for layer in (1..4).filter(|layer| off & 1 << layer != 0) {
            LAYERS.put(0x0c0 + 0x20 * layer, 0);
        }
        device_barrier();
        if self.record[0] != 0 {
            unsafe { m4u_disable(place(M4U_VA) as *mut u32, place(PORT_VA) as *mut u32) };
        }
        self.record[..3].fill(0);
    }
    pub fn frame_interrupt(&mut self) -> Cap {
        core::mem::take(&mut self.frame_interrupt)
    }
}
/// Write `bytes` of cached memory from `from` back.
fn clean(from: u64, bytes: u64) {
    for line in (from..from + bytes).step_by(64) {
        // SAFETY: mapped, and cleaning changes nothing.
        unsafe { core::arch::asm!("dc civac, {}", in(reg) place(line), options(nostack, preserves_flags)) };
    }
    device_barrier();
}
/// Words 368-427 of Display's status page: what the bootloader left in the M4U, the interrupts'
/// polarity and the port's switches (`moto-package display-status`).
pub fn as_found() {
    let status = Words::at(STATUS_VA);
    for (at, from, offset, count) in [(368, M4U, 0, 32), (400, INTERRUPT_POLARITY, 0xa80, 20), (420, PORT, 0x380, 8)] {
        for i in 0..count {
            unsafe { status.set(at + i, from.get(offset + 4 * i)) };
        }
    }
}
/// DISP_OVL0 is mapped: the supervisor's to release from now on. And, if the engine is
/// confined, its end of frame signals Display (services/display/process.rs). The line is active
/// low in the device tree, so the interrupts' polarity is turned for the GIC, as Linux's
/// mtk-sysirq does.
pub fn mapped(s: &mut Supervisor, confined: bool) {
    s.board.engine.layers_mapped = true;
    if !confined || s.display_note == 0 {
        return;
    }
    INTERRUPT_POLARITY.set(0xa80 + 4 * (FRAME_SPI / 32), 1 << (FRAME_SPI % 32));
    let (badged, interrupt) = (s.memory.slot(), s.memory.slot());
    s.memory.mint_into(badged, s.display_note, DISPLAY_FRAME_BADGE);
    unsafe {
        if sel4::irq_handler_trigger(first::IRQ_CONTROL, FRAME_SPI as u32 + 32, false, own(interrupt), 0) != 0 {
            return;
        }
        s.board.engine.frame_interrupt = interrupt;
        if sel4::irq_set_notification(interrupt, badged) == 0 {
            s.processes[DISPLAY].give(DISPLAY_SLOT_FRAME_IRQ, interrupt, ALL_RIGHTS);
        }
    }
}
