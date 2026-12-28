//! One process of a component: its address space, its small capability space, its thread and its
//! image. The supervisor alone holds them; a process gets what it needs by name (`grant`).

use crate::layout::*;
use crate::memory::{check, own, place, Memory, LARGE_PAGE, PAGE, SECTION, SECTION_PAGES, SHARED};
use crate::package::Package;
use crate::sel4::{self, first, Cap, Slot, ALL_RIGHTS, CACHED, GRANT_REPLY, READ, WORD_BITS, WRITE};
use crate::{board::Board, hooks::Hooks, timekeeper, Supervisor};

/// Where the supervisor maps a page it fills.
const SCRATCH: u64 = 0x0300_0000;

/// The frames of an image the supervisor writes again when an app closes: from BASE.
const FRAMES: usize = 64;

#[derive(Clone, Copy)]
pub struct Process {
    /// Its address space; 0: there is no such process.
    pub space: Cap,
    pub caps: Cap,
    pub cap_bits: u32,
    pub thread: Cap,
    buffer: Cap,
    pub package: Option<Package>,
    /// The endpoint it serves, if it serves one.
    pub endpoint: Cap,
    frames: [Cap; FRAMES],
    pub running: bool,
}
impl Process {
    pub const NONE: Process =
        Process { space: 0, caps: 0, cap_bits: 0, thread: 0, buffer: 0, package: None, endpoint: 0, frames: [0; FRAMES], running: false };
    pub fn exists(&self) -> bool {
        self.space != 0
    }
    /// A slot of its capability space.
    pub fn slot(&self, index: u64) -> Slot {
        Slot { root: self.caps, index, depth: if self.cap_bits != 0 { self.cap_bits } else { CAP_BITS } }
    }
    /// Put a capability of the supervisor's there.
    pub fn give(&self, slot: u64, cap: Cap, rights: u32) {
        check(unsafe { sel4::cnode_copy(self.slot(slot), own(cap), rights) });
    }
    pub fn give_badged(&self, slot: u64, cap: Cap, rights: u32, badge: u64) {
        check(unsafe { sel4::cnode_mint(self.slot(slot), own(cap), rights, badge) });
    }
    /// It serves this endpoint or waits on this notification.
    pub fn serve(&self, slot: u64, endpoint: Cap) {
        self.give_badged(slot, endpoint, READ, 0);
    }
    /// It may call this endpoint, and is known there as `badge`.
    pub fn grant(&self, slot: u64, endpoint: Cap, badge: u64) {
        self.give_badged(slot, endpoint, WRITE | GRANT_REPLY, badge);
    }
    /// Its own thread, whose priority it may change up to `most`.
    pub fn own_thread(&self, slot: u64, most: u32) {
        self.may_rise(most);
        self.give(slot, self.thread, ALL_RIGHTS);
    }
    pub fn may_rise(&self, most: u32) {
        check(unsafe { sel4::tcb_set_max_priority(self.thread, first::TCB, most) });
    }
    pub fn priority(&self, priority: u32) {
        check(unsafe { sel4::tcb_set_priority(self.thread, first::TCB, priority) });
    }
    pub fn suspend(&self) {
        check(unsafe { sel4::tcb_suspend(self.thread) });
    }
    /// Start the thread at the package's entry, on a fresh stack, with these three arguments.
    fn enter(&self, id: usize, arguments: [u64; 3]) -> sel4::Error {
        let mut registers = [0; sel4::REGISTERS];
        registers[0] = BASE;
        registers[1] = stack_top(id);
        // After pc, sp and spsr.
        registers[3..6].copy_from_slice(&arguments);
        unsafe { sel4::tcb_write_registers(self.thread, true, &registers) }
    }
    /// After a fault: again from the entry, with the memory as the fault left it. The process
    /// sees that it has run before.
    pub fn restart(&self, id: usize) -> bool {
        self.enter(id, [id as u64, 0, 0]) == 0
    }
    /// The isolation test: run this code in place of the image's first page, with one argument.
    #[cfg(test_isolation)]
    pub fn probe(&self, id: usize, memory: &mut Memory, scratch: Cap, code: &[u8], argument: u64) {
        memory.fill(scratch, self.frames[0], code);
        check(self.enter(id, [argument, 0, 0]));
    }
}

impl Memory {
    /// Write a page: `data`, then zeros.
    pub fn fill(&mut self, scratch: Cap, frame: Cap, data: &[u8]) {
        check(unsafe { sel4::cnode_copy(own(scratch), own(frame), ALL_RIGHTS) });
        self.map(scratch, first::VSPACE, SCRATCH, ALL_RIGHTS, CACHED);
        // SAFETY: the page is mapped there, and nobody else has it yet or runs.
        unsafe {
            let page = place(SCRATCH) as *mut u8;
            core::ptr::copy_nonoverlapping(data.as_ptr(), page, data.len());
            core::ptr::write_bytes(page.add(data.len()), 0, PAGE as usize - data.len());
            check(sel4::page_unify(scratch, 0, PAGE));
            check(sel4::page_unmap(scratch));
            check(sel4::cnode_delete(own(scratch)));
        }
    }
}

impl Supervisor {
    pub fn fill(&mut self, frame: Cap, data: &[u8]) {
        self.memory.fill(self.scratch, frame, data);
    }
    /// A page of a process alone: `data` (code if `code`, which it cannot write), then zeros.
    pub fn private_page(&mut self, id: usize, va: u64, data: &[u8], code: bool) {
        let frame = self.memory.page();
        if !data.is_empty() {
            self.fill(frame, data);
        }
        let space = self.processes[id].space;
        if code {
            self.memory.map(frame, space, va, READ, CACHED);
        } else {
            self.memory.map(frame, space, va, ALL_RIGHTS_PRIVATE, SHARED);
        }
        let p = &mut self.processes[id];
        if va == IPC_BUFFER {
            p.buffer = frame;
        } else if va >= BASE && va < STACK_TOP && (va - BASE) / PAGE < FRAMES as u64 {
            p.frames[((va - BASE) / PAGE) as usize] = frame;
        }
    }
    /// `bytes` of zeroed memory of a process's own, in pages of 2 MiB as far as it goes.
    pub fn private(&mut self, id: usize, va: u64, bytes: u64) {
        let large = bytes / LARGE_PAGE * LARGE_PAGE;
        for off in (0..large).step_by(LARGE_PAGE as usize) {
            let frame = self.memory.create(sel4::OBJECT_LARGE_PAGE);
            self.memory.map(frame, self.processes[id].space, va + off, ALL_RIGHTS_PRIVATE, SHARED);
        }
        for off in (large..bytes).step_by(PAGE as usize) {
            self.private_page(id, va + off, &[], false);
        }
    }
    fn stack(&mut self, id: usize, pages: u64) {
        for i in 1..=pages {
            self.private_page(id, stack_top(id) - i * PAGE, &[], false);
        }
    }

    /// Make the process of a component that has a package. It does not run yet.
    pub fn prepare(&mut self, id: usize) {
        let Some(package) = self.processes[id].package else { return };
        let m = &mut self.memory;
        let space = m.create(sel4::OBJECT_VSPACE);
        check(unsafe { sel4::asid_assign(first::ASID_POOL, space) });
        let mut cap_bits = match id {
            OPEN_RT => OPEN_BITS,
            PROCMGR => Board::PROCMGR_BITS,
            _ => CAP_BITS,
        };
        let large = match id {
            PROCMGR => Board::procmgr_cspace(m).or_else(|| m.spare(sel4::OBJECT_CNODE, cap_bits, true)),
            OPEN_RT => m.spare(sel4::OBJECT_CNODE, cap_bits, true),
            _ => None,
        };
        let caps = large.unwrap_or_else(|| {
            // Without room for its table the Open Runtime starts with a minimal one and reports it.
            cap_bits = CAP_BITS;
            m.allocate(m.ram, sel4::OBJECT_CNODE, CAP_BITS)
        });
        let thread = m.create(sel4::OBJECT_TCB);
        let p = &mut self.processes[id];
        (p.space, p.caps, p.cap_bits, p.thread) = (space, caps, cap_bits, thread);
        let image = package.image_bytes();
        for off in (0..image).step_by(PAGE as usize) {
            let (code, data) = package.page(off);
            self.private_page(id, BASE + off as u64, data, code);
        }
        self.private(id, BASE + (image as u64).next_multiple_of(PAGE), package.blank_pages() as u64 * PAGE);
        Board::assets(self, id, package);
        match id {
            RUNTIME => {
                // The rest of its larger stack.
                check((package.size() > 0x3_8000) as i32);
                for i in 3..=8 {
                    self.private_page(id, STACK_TOP - i * PAGE, &[], false);
                }
            }
            // Audio keeps the microphone recording there.
            AUDIO => self.private(id, PRIVATE, 0x2_0000),
            DISPLAY => self.private(id, PRIVATE, SNAPSHOT_BYTES),
            SENTINEL => self.private(id, PRIVATE, SENTINEL_HEAP_BYTES),
            NET | BT => self.section_heap(id),
            _ => {}
        }
        if package.id() as usize == RADIO {
            self.private(id, PRIVATE, Board::radio_memory(package));
        }
        match id {
            STORAGE => {
                self.stack(id, STORAGE_STACK_PAGES);
                self.private(id, STORAGE_SCRATCH, STORAGE_SCRATCH_PAGES * PAGE);
            }
            RADIO => self.stack(id, RADIO_STACK_PAGES),
            OPEN_RT | PROCMGR => self.stack(id, OPEN_STACK_PAGES),
            // Its stack is the end of its heap's section.
            BT => {}
            // Display overlay painting and Files' directory merge/sort need more than two pages.
            // Files' main/file frames alone use about 5 KiB; keep room for bounded sorting
            // recursion and a guard page below the stack.
            FINGERPRINT | DISPLAY | FILES => self.stack(id, 4),
            _ => {
                self.private_page(id, stack_top(id) - 2 * PAGE, &[], false);
                self.private_page(id, stack_top(id) - PAGE, &[], false);
            }
        }
        self.private_page(id, IPC_BUFFER, &[], false);
        let p = self.processes[id];
        p.grant(FAULT_SLOT, self.life, FAULT + id as u64);
        // Storage and Radio on cores of their own when there are enough, and USB Diagnostics and
        // Camera beside Storage (cores.rs). The rest go with the Open Runtime (core 0, or the
        // Moto G Play's A73 1), but Power and Audio, which stay with this supervisor on core 0.
        let cores = &Board::CORES;
        let core = cores.core(
            match id {
                STORAGE | USB_DIAG | CAMERA => cores.storage,
                RADIO => cores.radio,
                DISPLAY => cores.display,
                TOUCH => cores.touch,
                POWER | AUDIO => 0,
                _ => cores.runtime,
            },
            self.memory.cores(),
        );
        unsafe {
            check(sel4::tcb_configure(p.thread, FAULT_SLOT, p.caps, (WORD_BITS - p.cap_bits) as u64, p.space, IPC_BUFFER, p.buffer));
            check(sel4::tcb_set_priority(p.thread, first::TCB, PRIORITY));
            // A core the kernel refuses leaves the thread on core 0.
            if core != 0 {
                sel4::tcb_set_affinity(p.thread, core);
            }
        }
    }
    /// The network bridge's heap (the resolver's table, a datagram at a time) and the Bluetooth
    /// service's (the host, the multiplexer, their queues), with its stack in the same
    /// section's last 64 KiB. Each on the handset from a spare megabyte, as the shared untyped
    /// there is 8 MiB for every component's private pages.
    fn section_heap(&mut self, id: usize) {
        let heap = if id == BT { BT_HEAP_BYTES } else { HEAP_BYTES };
        let place = |off: u64| if off < heap { PRIVATE + off } else { stack_top(id) - (HEAP_BYTES - off) };
        match Board::spare_heap(&mut self.memory) {
            Some(first) => {
                for k in 0..SECTION_PAGES {
                    let space = self.processes[id].space;
                    self.memory.map(first + k, space, place(k * PAGE), ALL_RIGHTS_PRIVATE, SHARED);
                }
            }
            None => {
                for off in (0..HEAP_BYTES).step_by(PAGE as usize) {
                    self.private_page(id, place(off), &[], false);
                }
            }
        }
    }

    pub fn start(&mut self, id: usize) {
        if self.processes[id].running {
            return;
        }
        // The second argument: LIVE if the process may sleep on the timekeeper (runtime/transport.rs).
        check(self.processes[id].enter(id, [id as u64, timekeeper::token(id) as u64, Board::third_argument(self, id)]));
        self.processes[id].running = true;
    }
    /// Close an app of the catalog: the next start finds its data and stack as the first did.
    pub fn quit(&mut self, id: usize) {
        let p = self.processes[id];
        let Some(package) = p.package.filter(|_| p.running) else { return };
        p.suspend();
        let image = package.image_bytes() as u64;
        let end = image.next_multiple_of(PAGE) + package.blank_pages() as u64 * PAGE;
        for off in (package.code_bytes() as u64..end).step_by(PAGE as usize) {
            self.fill(p.frames[(off / PAGE) as usize], if off < image { package.page(off as u32).1 } else { &[] });
        }
        self.fill(p.frames[62], &[]);
        self.fill(p.frames[63], &[]);
        self.fill(p.buffer, &[]);
        self.processes[id].running = false;
    }
}
/// Read and write, and nothing a frame has no use for.
const ALL_RIGHTS_PRIVATE: u32 = READ | WRITE;
const _: () = assert!(BT_HEAP_BYTES + 16 * PAGE == HEAP_BYTES && HEAP_BYTES == SECTION, "one section each");
