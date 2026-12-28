//! The supervisor's memory and capability slots: what is made from the untyped memory the kernel
//! handed over at the start, and how it is mapped. Nothing here is ever given back alone:
//! `dismantle` (wiring.rs) revokes every untyped and starts again.

use crate::board::Board;
use crate::hooks::Hooks;
use crate::sel4::{self, first, BootInfo, Cap, Error, Slot, ALL_RIGHTS, CACHED, EXECUTE_NEVER, WORD_BITS};
use core::panic::Location;

pub const PAGE: u64 = 4096;
pub const LARGE_PAGE: u64 = 0x20_0000;
/// A megabyte is no frame size on AArch64: a section is 256 pages in consecutive slots.
pub const SECTION: u64 = 0x10_0000;
pub const SECTION_PAGES: u64 = SECTION / PAGE;
/// Cached memory that is never code: every page services share.
pub const SHARED: u32 = CACHED | EXECUTE_NEVER;

// ---- Where the supervisor stopped ----

/// The address stop was called from, for a debugger, a test or USB reading this memory.
#[no_mangle]
#[allow(non_upper_case_globals)]
pub static mut stop_caller: u64 = 0;
/// The line of the first call the kernel refused, and its reason. (`stop_caller` says in which file.)
#[no_mangle]
#[allow(non_upper_case_globals)]
pub static mut check_failed: [u32; 2] = [0; 2];

/// Where the function that begins with this was called from.
macro_rules! return_address {
    () => {{
        let at: u64;
        // SAFETY: reads a register.
        unsafe { core::arch::asm!("mov {}, x30", out(reg) at, options(nomem, nostack, preserves_flags)) };
        at
    }};
}
/// The supervisor cannot go on. Every process stays as it is.
#[cold]
#[inline(never)]
pub fn stop() -> ! {
    stop_at(return_address!())
}
fn stop_at(caller: u64) -> ! {
    // SAFETY: one thread writes the record; the timekeeper reads it at most (USB).
    unsafe {
        if stop_caller == 0 {
            stop_caller = caller;
        }
        Board::on_stop();
        loop {
            sel4::yield_now();
        }
    }
}
#[cold]
#[inline(never)]
fn refused(error: Error, line: u32) -> ! {
    let caller = return_address!();
    // SAFETY: as in stop_at.
    unsafe {
        if check_failed[0] == 0 {
            check_failed = [line, error as u32];
        }
    }
    stop_at(caller)
}
/// Stop if the kernel refused.
#[inline(always)]
#[track_caller]
pub fn check(error: Error) {
    if error != 0 {
        refused(error, Location::caller().line())
    }
}

// ---- Words other processes, devices and the loader have ----

/// Where an address of the supervisor's own space is. On a host (tests/record.rs) there is a view of
/// that whole space, further up than a program there begins.
pub const fn place(va: u64) -> usize {
    va as usize + if cfg!(sel4_traced) { 0x200_0000_0000 } else { 0 }
}
/// Words mapped here that somebody else writes or reads.
#[derive(Clone, Copy)]
pub struct Words(pub *mut u32);
impl Words {
    pub const fn at(va: u64) -> Self {
        Words(place(va) as *mut u32)
    }
    /// SAFETY: the page is mapped here.
    #[inline(always)]
    pub unsafe fn get(self, word: usize) -> u32 {
        self.0.add(word).read_volatile()
    }
    #[inline(always)]
    pub unsafe fn set(self, word: usize, value: u32) {
        self.0.add(word).write_volatile(value)
    }
}
/// Everything written before is seen before anything after.
#[inline(always)]
pub fn barrier() {
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
}
/// The same for devices: the writes have reached them.
#[inline(always)]
pub fn device_barrier() {
    // SAFETY: a barrier.
    unsafe { core::arch::asm!("dsb sy", options(nostack, preserves_flags)) };
}

// ---- Capabilities ----

/// A slot of the supervisor's own capability space.
pub const fn own(slot: Cap) -> Slot {
    Slot { root: first::CNODE, index: slot, depth: WORD_BITS }
}

/// Frames in consecutive slots, mapped at consecutive addresses.
#[derive(Clone, Copy)]
pub struct Window {
    pub first: Cap,
    pub count: u64,
    /// Each has 2^bits bytes.
    pub bits: u32,
}
impl Window {
    pub const NONE: Window = Window { first: 0, count: 0, bits: 12 };
    pub fn last(&self) -> Cap {
        self.first + self.count - 1
    }
}

/// The frame sizes, largest first, and their object types.
const FRAMES: [(u32, u32); 3] = [(30, sel4::OBJECT_HUGE_PAGE), (21, sel4::OBJECT_LARGE_PAGE), (12, sel4::OBJECT_SMALL_PAGE)];
/// Page tables under a VSpace's top one: 48-bit addresses at EL1.
const TABLE_LEVELS: u32 = 3;

pub struct Memory {
    /// What the kernel handed over.
    pub boot: *const BootInfo,
    /// The largest untyped of normal RAM: what every component shares.
    pub ram: Cap,
    /// The first slot that is still free.
    pub next_slot: Cap,
    /// How far each untyped of device memory has been used: a physical address.
    cursor: [u64; sel4::BOOT_UNTYPEDS],
}
impl Memory {
    pub const EMPTY: Memory = Memory { boot: core::ptr::null(), ram: 0, next_slot: 0, cursor: [0; sel4::BOOT_UNTYPEDS] };

    /// SAFETY (all of it): `boot` is the kernel's page, which nothing writes.
    pub fn info(&self) -> &'static BootInfo {
        unsafe { &*self.boot }
    }
    pub fn cores(&self) -> u32 {
        self.info().cores as u32
    }
    fn untypeds(&self) -> usize {
        (self.info().untyped.end - self.info().untyped.start) as usize
    }
    /// Everything back to how the kernel handed it over.
    pub fn reset(&mut self) {
        let boot = self.info();
        self.next_slot = boot.empty.start;
        let mut largest = 0;
        for i in 0..self.untypeds() {
            let u = boot.untypeds[i];
            self.cursor[i] = u.address;
            if u.device == 0 && u.bits > largest {
                largest = u.bits;
                self.ram = boot.untyped.start + i as u64;
            }
        }
    }
    /// The next free slot, taken.
    pub fn slot(&mut self) -> Cap {
        self.next_slot += 1;
        self.next_slot - 1
    }
    /// The next free slot, not taken.
    pub fn next(&self) -> Cap {
        self.next_slot
    }
    pub fn slots_left(&self) -> u64 {
        self.info().empty.end - self.next_slot
    }

    // ---- Objects ----

    pub fn allocate(&mut self, source: Cap, object: u32, bits: u32) -> Cap {
        if self.next_slot >= self.info().empty.end {
            stop();
        }
        check(unsafe { sel4::retype(source, object, bits, first::CNODE, self.next_slot) });
        self.slot()
    }
    /// An object of the one size its type has, from the shared RAM.
    pub fn create(&mut self, object: u32) -> Cap {
        self.allocate(self.ram, object, 0)
    }
    pub fn page(&mut self) -> Cap {
        self.create(sel4::OBJECT_SMALL_PAGE)
    }
    /// The same, or nothing if the kernel refuses or fewer than `reserve` slots would be left.
    pub fn try_create(&mut self, object: u32, reserve: u64) -> Option<Cap> {
        if self.slots_left() <= reserve || unsafe { sel4::retype(self.ram, object, 0, first::CNODE, self.next_slot) } != 0 {
            return None;
        }
        Some(self.slot())
    }
    /// Kernel memory from any untyped RAM but the one the other processes share, so what is
    /// made of it never crowds them out; with `shared`, that one last. The smallest that holds
    /// it is taken first, so a 32 MiB CSpace takes a 32 MiB untyped (0x8c000000 on the Moto G
    /// Pure, 0xc2000000 on the Moto G Play) and leaves the 64 MiB one whole for the apps'.
    pub fn spare(&mut self, object: u32, bits: u32, shared: bool) -> Option<Cap> {
        let boot = self.info();
        for size in bits..=sel4::MAX_UNTYPED_BITS {
            for i in 0..self.untypeds() {
                let u = boot.untyped.start + i as u64;
                if boot.untypeds[i].device != 0 || u == self.ram || boot.untypeds[i].bits as u32 != size {
                    continue;
                }
                if self.next_slot >= boot.empty.end {
                    stop();
                }
                if unsafe { sel4::retype(u, object, bits, first::CNODE, self.next_slot) } == 0 {
                    return Some(self.slot());
                }
            }
        }
        // Never at the cost of booting: none is an answer.
        if shared && unsafe { sel4::retype(self.ram, object, bits, first::CNODE, self.next_slot) } == 0 {
            return Some(self.slot());
        }
        None
    }
    /// 256 pages from an untyped of a megabyte.
    pub fn section(&mut self, untyped: Cap) -> Cap {
        if self.slots_left() < SECTION_PAGES {
            stop();
        }
        check(unsafe { sel4::retype_many(untyped, sel4::OBJECT_SMALL_PAGE, 0, first::CNODE, self.next_slot, SECTION_PAGES as usize) });
        self.take(SECTION_PAGES)
    }
    fn take(&mut self, count: u64) -> Cap {
        self.next_slot += count;
        self.next_slot - count
    }
    /// 256 pages from an untyped of exactly a megabyte (several are left around the reserved
    /// windows; a used one refuses, so each call takes the next).
    #[allow(dead_code)]
    pub fn spare_section_exact(&mut self) -> Option<Cap> {
        let boot = self.info();
        for i in 0..self.untypeds() {
            let u = boot.untyped.start + i as u64;
            if boot.untypeds[i].device != 0 || u == self.ram || boot.untypeds[i].bits != 20 {
                continue;
            }
            if self.slots_left() < SECTION_PAGES {
                stop();
            }
            if unsafe { sel4::retype_many(u, sel4::OBJECT_SMALL_PAGE, 0, first::CNODE, self.next_slot, SECTION_PAGES as usize) } == 0 {
                return Some(self.take(SECTION_PAGES));
            }
        }
        None
    }

    // ---- Copies ----

    pub fn copy(&mut self, cap: Cap, rights: u32) -> Cap {
        let to = self.slot();
        check(unsafe { sel4::cnode_copy(own(to), own(cap), rights) });
        to
    }
    /// A copy with a badge, in a slot already taken.
    pub fn mint_into(&self, to: Cap, cap: Cap, badge: u64) {
        check(unsafe { sel4::cnode_mint(own(to), own(cap), ALL_RIGHTS, badge) });
    }

    // ---- Mappings ----

    /// Map a frame, making the page tables the address still lacks: the kernel refuses while a
    /// level is missing, and a new table goes to the first missing level.
    pub fn try_map(&mut self, frame: Cap, space: Cap, va: u64, rights: u32, attributes: u32) -> Error {
        let mut made = 0;
        loop {
            let error = unsafe { sel4::page_map(frame, space, va, rights, attributes) };
            if error != sel4::FAILED_LOOKUP || made == TABLE_LEVELS {
                return error;
            }
            let table = self.create(sel4::OBJECT_PAGE_TABLE);
            let error = unsafe { sel4::page_table_map(table, space, va) };
            if error != 0 {
                return error;
            }
            made += 1;
        }
    }
    #[track_caller]
    #[inline(always)]
    pub fn map(&mut self, frame: Cap, space: Cap, va: u64, rights: u32, attributes: u32) {
        check(self.try_map(frame, space, va, rights, attributes));
    }
    /// A copy of the frame, mapped as shared memory. The frame itself stays unmapped.
    pub fn map_shared(&mut self, frame: Cap, space: Cap, va: u64, rights: u32) {
        self.map_copy(frame, space, va, rights, SHARED);
    }
    /// The same with chosen attributes; never executable.
    pub fn map_copy(&mut self, frame: Cap, space: Cap, va: u64, rights: u32, attributes: u32) {
        let copy = self.copy(frame, ALL_RIGHTS);
        self.map(copy, space, va, rights, attributes | EXECUTE_NEVER);
    }
    /// A section's pages at `va`: copies of them with `copy`.
    #[allow(dead_code)]
    pub fn map_section(&mut self, section: Cap, space: Cap, va: u64, rights: u32, attributes: u32, copy: bool) {
        for k in 0..SECTION_PAGES {
            let frame = if copy { self.copy(section + k, ALL_RIGHTS) } else { section + k };
            self.map(frame, space, va + k * PAGE, rights, attributes | EXECUTE_NEVER);
        }
    }

    // ---- Device memory ----
    // An untyped of it is used up in ascending order: what is skipped is lost.

    /// The untyped that has [pa, pa + 2^bits) and has not been used past pa.
    fn device_index(&self, pa: u64, bits: u32) -> usize {
        let boot = self.info();
        for i in 0..self.untypeds() {
            let u = boot.untypeds[i];
            if u.device != 0 && u.bits as u32 >= bits && pa >= self.cursor[i] && pa >= u.address && pa - u.address <= (1 << u.bits) - (1 << bits) {
                return i;
            }
        }
        stop()
    }
    /// Skip up to `pa`: plain untypeds of the largest size that fits, so a gap of any size costs
    /// a few capabilities, never a frame per page.
    fn skip_to(&mut self, i: usize, pa: u64) {
        while self.cursor[i] < pa {
            let gap = pa - self.cursor[i];
            let mut bits = 63 - gap.leading_zeros();
            if self.cursor[i] != 0 {
                bits = bits.min(self.cursor[i].trailing_zeros());
            }
            bits = bits.min(sel4::MAX_UNTYPED_BITS);
            if bits < sel4::MIN_UNTYPED_BITS {
                stop();
            }
            self.allocate(self.info().untyped.start + i as u64, sel4::OBJECT_UNTYPED, bits);
            self.cursor[i] += 1 << bits;
        }
    }
    pub fn device_untyped(&mut self, pa: u64, bits: u32) -> Cap {
        let pa = Board::physical(pa);
        if pa & ((1 << bits) - 1) != 0 {
            stop();
        }
        let i = self.device_index(pa, bits);
        self.skip_to(i, pa);
        let untyped = self.allocate(self.info().untyped.start + i as u64, sel4::OBJECT_UNTYPED, bits);
        self.cursor[i] += 1 << bits;
        untyped
    }
    /// A window of 2^bits: the largest frames its alignment allows (a megabyte is 256 pages, 16
    /// MiB eight frames of 2 MiB), all made in one go so they are in consecutive slots, then
    /// each mapped. `attributes`: 0 for a device's registers, CACHEABLE for RAM. Never code.
    pub fn map_device(&mut self, space: Cap, pa: u64, va: u64, bits: u32, rights: u32, attributes: u32) -> Window {
        let size = 1u64 << bits;
        let pa = Board::physical(pa);
        if (pa | va) & (size - 1) != 0 {
            stop();
        }
        let i = self.device_index(pa, bits);
        let Some(&(piece, object)) = FRAMES.iter().find(|(b, _)| *b <= bits && (pa | va) & ((1 << b) - 1) == 0) else { stop() };
        let count = 1u64 << (bits - piece);
        self.skip_to(i, pa);
        if count > self.slots_left() {
            stop();
        }
        let window = Window { first: self.next_slot, count, bits: piece };
        let mut made = 0;
        while made < count {
            let n = (count - made).min(sel4::RETYPE_MOST as u64);
            check(unsafe { sel4::retype_many(self.info().untyped.start + i as u64, object, 0, first::CNODE, self.next_slot, n as usize) });
            self.take(n);
            made += n;
        }
        self.cursor[i] += size;
        for j in 0..count {
            let offset = j << piece;
            if unsafe { sel4::page_address(window.first + j) } != Ok(pa + offset)
                || self.try_map(window.first + j, space, va + offset, rights, attributes | EXECUTE_NEVER) != 0
            {
                stop();
            }
        }
        window
    }
}
