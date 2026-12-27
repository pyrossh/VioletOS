//! Process and memory manager for open apps, used by the Open Runtime.
//!
//! Each app has a page directory, regions (VMAs) that say which addresses are
//! valid and how they may be used, and pages mapped on first touch from the
//! pool. Pages are sys::PAGE (4 KiB, the unit regions are made of, so every
//! page has exactly its region's rights: a guard page or a PROTECT of one
//! page is enforced by the hardware, and a mapping costs the pages it
//! touches, not 64 KiB each). The hardware mapping of a page follows its
//! regions: read-only, read-write or read-execute, never writable and
//! executable, and Execute-Never unless it holds code (the rules are in
//! ../../runtime/open/vma.rs; they keep code and anything else at least a
//! 64 KiB WINDOW apart, which is stricter than the hardware now needs).
//! A page that holds code holds nothing else, and only the loader fills it.
//! One app holds at most `Space::cap` pages of the pool.
//! The runtime's copies to and from app memory check the same regions.
//! The clock page (../../runtime/arch/clock.rs) belongs to the runtime: the
//! app reads it and cannot unmap, replace or change it.
//! The loader places a program that is whole in its one file (the header
//! checks are in ../../runtime/open/elf.rs) by a random layout and builds the
//! stack it starts with (../../runtime/arch/native_ops.rs START_).
#[path = "../../runtime/open/elf.rs"]
pub mod elf;
// Which address space holds each pool page: asked before every mapping.
#[path = "frames.rs"]
pub mod frames;
use super::pool::{page_va, Kernel, Pool};
use super::sys::{self, Object, PAGE, PAGE_BITS};
use super::syscall::{EACCES, EEXIST, ENOMEM};
use super::native_ops::{START_CLOCK, START_END, START_HEADERS, START_HEADER_COUNT};
use super::vma::{self, HW_NONE, HW_R, HW_RW, HW_RX};
#[allow(unused_imports)]
pub use super::vma::{Access, Layout, Va, Vma, MMAP_BASE, MMAP_TOP, PROT_EXEC, PROT_READ, PROT_WRITE, STACK_SIZE, USER_TOP};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

struct Page {
    pool: u32,
    cap: u32,
    /// Pages a device owns (the screen) go back to it, not to the pool.
    owned: bool,
    /// An object's page (frames.rs SHARED): not counted
    /// as the space's own, and given back only when its object and last mapping are gone.
    shared: bool,
    /// A sealed file object's page (frames.rs SEALED, the read-only page
    /// cache): shared like the others, but never mapped writable; a write
    /// the region allows gets the space a private copy first (`unshare`).
    sealed: bool,
    /// How the app's mapping is set up now (vma::HW_*).
    hw: u8,
}

/// Addresses are whole (vma::Va, 64 bits for either ABI); pages are keyed by
/// page number (address >> PAGE_BITS), page tables by level and index.
pub struct Space {
    pub pd: u32,
    pub untyped: u32,
    tables: BTreeMap<u64, u32>,
    /// Page tables unmapped when the last page under them went (`unmap_page`),
    /// to map at the next address that needs one: a table's memory cannot
    /// go back to the slice while the process lives.
    spare_tables: Vec<u32>,
    pages: BTreeMap<u64, Page>,
    pub vmas: Vec<Vma>,
    /// Where this program's parts are (random per start; set by `load`),
    /// and the bounds of its ABI's address space.
    pub layout: Layout,
    /// The last fault that changed nothing, and how often it repeated.
    spin: (u64, u32),
    /// Capability slots holding this app's kernel objects (freed by revoking `untyped`).
    pub object_slots: Vec<u32>,
    /// Pool pages it owns now, and the most it may (server.rs sets it from
    /// the pool's size): at the cap it gets no new page.
    owned: u32,
    pub cap: u32,
}

/// The 64 KiB unit of app address-space layout: where MAP places things, the
/// clock page's region, and the windows the W^X policy keeps code alone in
/// (vma.rs). It was also the hardware page; pages are sys::PAGE now.
pub const WINDOW: Va = 0x1_0000;

pub struct Loaded {
    pub entry: Va,
    pub sp: Va,
}

/// Pages a fault brings in when first touches come in a row (4 KiB pages
/// only: one 64 KiB page was already sixteen of them), and the free pool
/// (8 MiB) below which a fault brings in just its own page.
const AHEAD: u64 = if PAGE_BITS == 12 { 4 } else { 1 };
const AHEAD_FLOOR: usize = (8 << 20) / PAGE;

/// A fault that leaves the mapping as it was may be a stale TLB entry or a
/// second thread arriving at a page the first just got. This many in a row
/// at one place is an access the hardware keeps refusing: the app is stopped.
const SPIN_LIMIT: u32 = 1024;

/// The frame ledger (frames.rs). The runtime's is empty until boot says
/// which pages are the apps' (`ledger().limit`): until then nothing maps.
#[cfg(not(test))]
pub fn ledger() -> &'static mut frames::Frames {
    static mut LEDGER: frames::Frames = frames::Frames::new(0, 0);
    // One process, one thread, and no caller keeps the reference.
    unsafe { &mut *core::ptr::addr_of_mut!(LEDGER) }
}
/// Host tests run in parallel threads, each with its own stand-in pool: a
/// ledger for each, open to every page unless the test limits it.
#[cfg(test)]
pub fn ledger() -> &'static mut frames::Frames {
    std::thread_local!(static LEDGER: core::cell::Cell<*mut frames::Frames> = const { core::cell::Cell::new(core::ptr::null_mut()) });
    LEDGER.with(|l| {
        if l.get().is_null() {
            l.set(alloc::boxed::Box::leak(alloc::boxed::Box::new(frames::Frames::new(0, u32::MAX))));
        }
        unsafe { &mut *l.get() }
    })
}

/// A page from the pool that no address space holds (frames.rs). One the
/// pool hands out while a space still holds it is passed over, before
/// anything here writes to it: it stays out of the pool until its holder
/// lets go and gives it back. (The pool itself zeroes a page as it hands it
/// out, so such a page is zeroed under its holder; `give` is what keeps a
/// held page off the free list in the first place.)
fn fresh(pool: &mut Pool) -> Option<u32> {
    loop {
        let index = pool.take()?;
        if ledger().owner(index) == 0 {
            return Some(index);
        }
    }
}
/// Give a page back to the pool, unless an address space (this one, through
/// another mapping, or any other) still holds it: then it stays out.
fn give(pool: &mut Pool, index: u32) {
    if ledger().owner(index) == 0 {
        pool.give_back(index);
    }
}

/// A mapping of shared page `index` is gone: the page goes back to the pool
/// if that was the last mapping of a page whose object is gone (frames.rs
/// ORPHAN, SEALED_ORPHAN), which no space holds.
fn give_shared(pool: &mut Pool, index: u32) {
    if ledger().unmap_shared(index) {
        pool.give_back(index);
    }
}

fn page_of(va: Va) -> u64 {
    va >> PAGE_BITS
}

/// The hardware mapping the regions in page `p` call for.
fn want(vmas: &[Vma], p: u64) -> u8 {
    let start = p << PAGE_BITS;
    vma::hardware(vma::union(vmas, start, start.saturating_add(PAGE as Va)))
}
/// `want`, for the page held there: a sealed file page is never writable
/// (read-only where the regions would make it read-write).
fn want_for(vmas: &[Vma], p: u64, page: &Page) -> u8 {
    match want(vmas, p) {
        HW_RW if page.sealed => HW_R,
        hw => hw,
    }
}

/// Give the app's mapping of page `p` the rights `hw`: unmapped, read-only,
/// read-write or read-execute, and Execute-Never unless it is the last.
/// Mapping a page that is mapped changes its rights in place. If that fails
/// the page ends up unmapped (`page.hw` says so), never with the old rights.
fn set(pd: u32, p: u64, page: &mut Page, hw: u8) {
    if hw != HW_NONE {
        let va = p << PAGE_BITS;
        let (w, x) = (hw == HW_RW, hw == HW_RX);
        if sys::page_map(page.cap, pd, va, w, x).is_ok() {
            page.hw = hw;
            // Instruction fetches see the page's bytes: once for a sealed
            // page (frames.rs `code_ready`), on every mapping otherwise.
            if x && !(page.sealed && ledger().code_ready(page.pool)) {
                sys::page_unify(page.cap);
                if page.sealed {
                    ledger().mark_code_ready(page.pool);
                }
            }
            return;
        }
    }
    if page.hw != HW_NONE || hw != HW_NONE {
        sys::page_unmap(page.cap);
    }
    page.hw = HW_NONE;
}

impl Space {
    pub fn new(k: &mut Kernel, untyped: u32) -> Result<Space, i32> {
        let pd = k.object(untyped, Object::PageDirectory, 0)?;
        sys::asid_assign(pd)?;
        Ok(Space {
            pd,
            untyped,
            tables: BTreeMap::new(),
            spare_tables: Vec::new(),
            pages: BTreeMap::new(),
            vmas: Vec::new(),
            layout: Layout::fixed(),
            spin: (0, 0),
            object_slots: alloc::vec![pd],
            owned: 0,
            cap: u32::MAX,
        })
    }

    pub fn object(&mut self, k: &mut Kernel, o: Object, bits: u32) -> Result<u32, i32> {
        let slot = k.object(self.untyped, o, bits)?;
        self.object_slots.push(slot);
        Ok(slot)
    }

    /// The tables over `va` (4 KiB granule, 48-bit address space): below the
    /// root, one per 512 GiB, one per GiB and one per 2 MiB. Made top down,
    /// each lands at the level the kernel's walk stops at. Keys: the level in
    /// the top bits (3, 2, 1), then the index of the range the table covers.
    fn table(&mut self, k: &mut Kernel, va: Va) -> Result<(), i32> {
        for key in [3 << 60 | va >> 39, 2 << 60 | va >> 30, 1 << 60 | va >> 21] {
            if !self.tables.contains_key(&key) {
                let pt = self.new_table(k)?;
                if let Err(e) = sys::pt_map(pt, self.pd, va) {
                    self.spare_tables.push(pt);
                    return Err(e);
                }
                self.tables.insert(key, pt);
            }
        }
        Ok(())
    }
    /// A page table to map: one kept from an address that no longer has
    /// pages, or a new one from the slice.
    fn new_table(&mut self, k: &mut Kernel) -> Result<u32, i32> {
        match self.spare_tables.pop() {
            Some(pt) => Ok(pt),
            None => self.object(k, Object::PageTable, 0),
        }
    }
    /// The last-level table over `va`: its key in `tables`, and the pages
    /// (first, one past the last) it maps: 2 MiB.
    fn leaf(va: Va) -> (u64, u64, u64) {
        const BITS: u32 = 21;
        let first = (va >> BITS) << (BITS - PAGE_BITS);
        (1 << 60 | va >> BITS, first, first + (1 << (BITS - PAGE_BITS)))
    }
    /// The page at `va` went: if it was the last one under its last-level
    /// table, the table is unmapped and kept (`spare_tables`). A browser's
    /// render process maps and unmaps regions all over a sparse 47-bit
    /// layout; with every table it ever needed still held, 317 MiB of pages
    /// took 988 tables, the whole 4 MiB slice, and the next fault was "out
    /// of memory" with 1.2 GiB free.
    fn retire_table(&mut self, va: Va) {
        let (key, first, end) = Self::leaf(va);
        if self.pages.range(first..end).next().is_some() {
            return;
        }
        if let Some(pt) = self.tables.remove(&key) {
            match sys::pt_unmap(pt) {
                Ok(()) => self.spare_tables.push(pt),
                Err(_) => {
                    self.tables.insert(key, pt);
                }
            }
        }
    }

    /// Map pool page `index` at the page holding `va`, with the rights
    /// the regions there call for (none: the page is kept but not mapped).
    /// Checked here whatever the caller passed: `va` is an app address, and
    /// `index` is one of the apps' pages that no other address space holds
    /// (frames.rs), so no page is ever mapped in two apps.
    pub fn map(&mut self, k: &mut Kernel, pool: &Pool, va: Va, index: u32, owned: bool) -> Result<(), i32> {
        // One mapping per page per space: a page this space holds is not
        // mapped again (the screen's pages are the only ones anyone asks
        // twice for). With the ledger's one space per page, the slots all
        // mappings take are at most the apps' pages (pool.rs).
        // A page record more (and perhaps a page table): not at the heap's
        // margin (sys.rs `heap_low`), where an allocation could fail.
        if ledger().owner(index) == self.pd || sys::heap_low() {
            return Err(ENOMEM);
        }
        if va >= self.layout.user_top || ledger().claim(self.pd, index).is_err() {
            return Err(EACCES);
        }
        let mapped = self.map_claimed(k, pool, va, index, owned);
        if mapped.is_err() {
            ledger().release(self.pd, index);
        }
        mapped
    }
    fn map_claimed(&mut self, k: &mut Kernel, pool: &Pool, va: Va, index: u32, owned: bool) -> Result<(), i32> {
        let p = page_of(va);
        if self.pages.contains_key(&p) {
            return Err(EEXIST);
        }
        self.table(k, va)?;
        let cap = k.slot();
        if let Err(e) = sys::copy(cap, pool.cap(index)) {
            k.release(cap);
            return Err(e);
        }
        let mut page = Page { pool: index, cap, owned, shared: false, sealed: false, hw: HW_NONE };
        let hw = want(&self.vmas, p);
        set(self.pd, p, &mut page, hw);
        if page.hw != hw {
            sys::delete(cap);
            k.release(cap);
            return Err(ENOMEM);
        }
        self.pages.insert(p, page);
        self.owned += owned as u32;
        Ok(())
    }

    /// Map page `index` of an object (frames.rs SHARED) at the
    /// page holding `va`, with the rights the regions there call for (a
    /// sealed file object's page never writable: `want_for`). Only a shared
    /// object's page: any other is refused by the ledger.
    pub fn map_shared(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va, index: u32) -> Result<(), i32> {
        let p = page_of(va);
        if va >= self.layout.user_top {
            return Err(EACCES);
        }
        if self.pages.contains_key(&p) {
            return Err(EEXIST);
        }
        // Every space mapping a shared page has a record of its own: the
        // page cache's are bounded by the CSpace's slots, not by the pool,
        // and the heap is sized for them (pages.rs `manager_heap_bytes`).
        if sys::heap_low() {
            return Err(ENOMEM);
        }
        if ledger().map_shared(index).is_err() {
            return Err(EACCES);
        }
        let undo = |pool: &mut Pool| give_shared(pool, index);
        if let Err(e) = self.table(k, va) {
            undo(pool);
            return Err(e);
        }
        let cap = k.slot();
        if let Err(e) = sys::copy(cap, pool.cap(index)) {
            k.release(cap);
            undo(pool);
            return Err(e);
        }
        let mut page = Page { pool: index, cap, owned: false, shared: true, sealed: ledger().is_sealed(index), hw: HW_NONE };
        let hw = want_for(&self.vmas, p, &page);
        set(self.pd, p, &mut page, hw);
        if page.hw != hw {
            sys::delete(cap);
            k.release(cap);
            undo(pool);
            return Err(ENOMEM);
        }
        self.pages.insert(p, page);
        Ok(())
    }

    /// Delete a page's mapping capability and return whether its frame holds a ledger claim.
    fn release_page_cap(k: &mut Kernel, pool: &mut Pool, page: &Page) -> bool {
        sys::delete(page.cap);
        k.release(page.cap);
        if page.shared {
            give_shared(pool, page.pool);
            return false;
        }
        true
    }

    /// Return an owned frame to the pool after releasing its ledger claim.
    fn return_owned_page(&mut self, pool: &mut Pool, page: &Page) {
        if page.owned {
            self.owned -= 1;
            give(pool, page.pool);
        }
    }

    fn unmap_page(&mut self, k: &mut Kernel, pool: &mut Pool, p: u64) {
        if let Some(page) = self.pages.remove(&p) {
            let claimed = Self::release_page_cap(k, pool, &page);
            self.retire_table(p << PAGE_BITS);
            if claimed {
                ledger().release(self.pd, page.pool);
                self.return_owned_page(pool, &page);
            }
        }
    }

    /// Bring the mappings of the pages in [start, end) in line with the regions.
    fn sync(&mut self, start: Va, end: Va) {
        if start >= end {
            return;
        }
        let (pd, vmas) = (self.pd, &self.vmas);
        for (&p, page) in self.pages.range_mut(page_of(start)..=page_of(end - 1)) {
            let hw = want_for(vmas, p, page);
            if page.hw != hw {
                set(pd, p, page, hw);
            }
        }
    }

    /// Pool pages owned by this space, and page tables made.
    pub fn usage(&self) -> (usize, usize) {
        (self.owned as usize, self.tables.len())
    }
    /// At its cap: it gets no new page (MAP answers ENOMEM, a touch of memory
    /// it has no page for ends it as out of memory).
    pub fn capped(&self) -> bool {
        self.owned >= self.cap
    }
    /// Whether a page is mapped at `va`.
    pub fn holds(&self, va: Va) -> bool {
        self.pages.contains_key(&page_of(va))
    }
    pub fn find(&self, va: Va) -> Option<&Vma> {
        vma::find(&self.vmas, va)
    }

    /// The runtime's own view of the page holding `va`, taking a zeroed page
    /// from the pool if there is none yet. No protection check: callers check.
    /// For a write (`write`), a sealed file page there is replaced by this
    /// space's own copy first: nothing writes the page cache.
    fn page(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va, write: bool) -> Option<usize> {
        let p = page_of(va);
        if write && self.pages.get(&p).is_some_and(|page| page.sealed) && !self.unshare(k, pool, va) {
            return None;
        }
        if !self.pages.contains_key(&p) {
            if self.capped() {
                return None;
            }
            let index = fresh(pool)?;
            if self.map(k, pool, va, index, true).is_err() {
                give(pool, index);
                return None;
            }
            self.spin.1 = 0;
        }
        let page = self.pages.get(&p)?;
        Some(page_va(page.pool) + (va as usize & (PAGE - 1)))
    }

    /// Copy-on-write of a sealed file page: the page at `va` becomes a copy
    /// of it that this space owns (counted against its cap, as any page it
    /// writes), mapped with the regions' rights; the shared page is let go.
    /// False (nothing changed) without memory.
    fn unshare(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va) -> bool {
        let p = page_of(va);
        let Some(from) = self.pages.get(&p).filter(|page| page.sealed).map(|page| page.pool) else { return false };
        if self.capped() {
            return false;
        }
        let Some(index) = fresh(pool) else { return false };
        unsafe { core::ptr::copy_nonoverlapping(page_va(from) as *const u8, page_va(index) as *mut u8, PAGE) };
        self.unmap_page(k, pool, p);
        if self.map(k, pool, p << PAGE_BITS, index, true).is_err() {
            give(pool, index);
            return false;
        }
        true
    }

    /// A page of a sealed file object for the page holding `va` (inside a
    /// region): the shared page itself where the regions there are not
    /// writable, else (a program's data) a copy this space owns. A page the
    /// space holds already is left as it is.
    pub fn map_file(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va, index: u32) -> Result<(), i32> {
        if self.holds(va) {
            return Ok(());
        }
        if !ledger().is_sealed(index) {
            return Err(EACCES);
        }
        if want(&self.vmas, page_of(va)) != HW_RW {
            return self.map_shared(k, pool, va, index);
        }
        if self.capped() {
            return Err(ENOMEM);
        }
        let copy = fresh(pool).ok_or(ENOMEM)?;
        unsafe { core::ptr::copy_nonoverlapping(page_va(index) as *const u8, page_va(copy) as *mut u8, PAGE) };
        let mapped = self.map(k, pool, va, copy, true);
        if mapped.is_err() {
            give(pool, copy);
        }
        mapped
    }

    /// Whether [start, end) touches the clock page's region (one WINDOW),
    /// which only the runtime may map, unmap or change.
    pub fn pinned(&self, start: Va, end: Va) -> bool {
        let clock = self.layout.clock;
        start < end && start < clock.saturating_add(WINDOW) && end > clock
    }

    /// The runtime's view of an app address inside a region, for the
    /// runtime's own writes (the loader's bss). Not for app-given addresses.
    pub fn resolve(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va) -> Option<usize> {
        self.find(va)?;
        self.page(k, pool, va, true)
    }

    /// Resolve a page fault: true if the region at `va` allows `access` and
    /// the page is now mapped to serve it. False stops the app: an access the
    /// region does not allow (a write to read-only memory, running data), no
    /// region, or no memory left.
    pub fn fault(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va, access: Access) -> bool {
        self.fault_ahead(k, pool, va, access, true)
    }
    /// `fault`, bringing in no page but the one asked for unless `ahead`
    /// (the runtime asks so where file-backed pages follow, which only it
    /// fills: runtime/open/memory.rs FileObj).
    pub fn fault_ahead(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va, access: Access, ahead: bool) -> bool {
        let Some(end) = self.find(va).filter(|v| access.allowed(v.prot)).map(|v| v.end) else { return false };
        let p = page_of(va);
        if !self.pages.contains_key(&p) {
            if self.page(k, pool, va, false).is_none() {
                return false;
            }
            // First touches in a row (the page below is there already): the
            // next few pages of the region come with this fault, so filling
            // a buffer costs a fault every AHEAD pages, not one a page. A
            // touch on its own gets its one page; none of this when memory
            // is short.
            if ahead && AHEAD > 1 && self.pages.contains_key(&p.wrapping_sub(1)) {
                for q in p + 1..p + AHEAD {
                    let at = q << PAGE_BITS;
                    if at >= end || pool.available() < AHEAD_FLOOR || self.pages.contains_key(&q) || self.page(k, pool, at, false).is_none() {
                        break;
                    }
                }
            }
            return true;
        }
        // A write to a sealed file page the region allows: this space's own copy.
        if access == Access::Write && self.pages.get(&p).is_some_and(|page| page.sealed) {
            return self.unshare(k, pool, va);
        }
        let Some(page) = self.pages.get_mut(&p) else { return false };
        let hw = want_for(&self.vmas, p, page);
        let at = p << 2 | access as u64;
        if page.hw != hw {
            self.spin = (at, 0);
        } else if self.spin.0 != at {
            self.spin = (at, 1);
        } else {
            self.spin.1 += 1;
            if self.spin.1 > SPIN_LIMIT {
                return false;
            }
        }
        // Mapping again also drops a stale TLB entry.
        set(self.pd, p, page, hw);
        access.served(page.hw)
    }

    fn copy(&mut self, k: &mut Kernel, pool: &mut Pool, mut va: Va, buf: *mut u8, len: usize, to_app: bool) -> bool {
        let mut done = 0;
        while done < len {
            let Some(at) = self.page(k, pool, va, to_app) else { return false };
            let n = (PAGE - (va as usize & (PAGE - 1))).min(len - done);
            unsafe {
                if to_app {
                    core::ptr::copy_nonoverlapping(buf.add(done) as *const u8, at as *mut u8, n);
                } else {
                    core::ptr::copy_nonoverlapping(at as *const u8, buf.add(done), n);
                }
            }
            done += n;
            va = va.wrapping_add(n as Va);
        }
        true
    }
    /// Copy from app memory for a call. All of it must be readable by
    /// the app (in regions with some access), or nothing is copied.
    pub fn read(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va, out: &mut [u8]) -> bool {
        vma::permits(&self.vmas, va, out.len(), 7) && self.copy(k, pool, va, out.as_mut_ptr(), out.len(), false)
    }
    /// Copy to app memory for a call. All of it must be writable by
    /// the app, or nothing is written: a call cannot change memory the
    /// app itself may not (its code, read-only data, memory outside regions).
    pub fn write(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va, data: &[u8]) -> bool {
        vma::permits(&self.vmas, va, data.len(), PROT_WRITE)
            && self.copy(k, pool, va, data.as_ptr() as *mut u8, data.len(), true)
    }
    /// Whether a call may write `len` bytes at `va` (as `write` checks).
    pub fn writable(&self, va: Va, len: usize) -> bool {
        vma::permits(&self.vmas, va, len, PROT_WRITE)
    }
    /// The loader placing a program: written with the runtime's authority,
    /// whatever the regions' protection, code included.
    fn place(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va, data: &[u8]) -> bool {
        vma::permits(&self.vmas, va, data.len(), vma::ANY)
            && self.copy(k, pool, va, data.as_ptr() as *mut u8, data.len(), true)
    }
    /// A file's contents for MAP: written into the mapping even if it is
    /// read-only or has no access, but never into a 64 KiB page that holds
    /// code (the hardware would run them) and only inside regions.
    pub fn poke(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va, data: &[u8]) -> bool {
        let Some(end) = Va::try_from(data.len()).ok().and_then(|n| va.checked_add(n)) else { return false };
        !vma::near_code(&self.vmas, va, end) && self.place(k, pool, va, data)
    }
    /// A program's own code, from its sealed file, into its
    /// `PROT_READ | PROT_EXEC` region (never writable).
    pub fn poke_code(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va, data: &[u8]) -> bool {
        let Some(end) = Va::try_from(data.len()).ok().and_then(|n| va.checked_add(n)) else { return false };
        let prot = vma::union(&self.vmas, va, end);
        (prot & 7) == (PROT_READ | PROT_EXEC) && self.place(k, pool, va, data)
    }
    pub fn read_u32(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va) -> Option<u32> {
        let mut b = [0u8; 4];
        self.read(k, pool, va, &mut b).then(|| u32::from_le_bytes(b))
    }
    pub fn write_u32(&mut self, k: &mut Kernel, pool: &mut Pool, va: Va, v: u32) -> bool {
        self.write(k, pool, va, &v.to_le_bytes())
    }
    pub fn read_string(&mut self, k: &mut Kernel, pool: &mut Pool, mut va: Va, limit: usize) -> Option<String> {
        let mut bytes = Vec::new();
        loop {
            let mut b = [0u8];
            if !self.read(k, pool, va, &mut b) || bytes.len() > limit {
                return None;
            }
            if b[0] == 0 {
                return String::from_utf8(bytes).ok();
            }
            bytes.push(b[0]);
            va = va.wrapping_add(1);
        }
    }

    /// Mark [start, end) valid with `prot`, replacing whatever was there;
    /// pages already there take the new rights. No policy check: `refuses`.
    pub fn add(&mut self, start: Va, end: Va, prot: u32) {
        vma::insert(&mut self.vmas, start, end, prot);
        self.sync(start, end);
    }
    /// The W^X policy: whether an app may not map [start, end) with `prot`
    /// (also anything over the clock page).
    pub fn refuses(&self, start: Va, end: Va, prot: u32) -> bool {
        self.pinned(start, end) || vma::refuses(&self.vmas, start, end, prot, true)
    }
    /// Remove a range and free pages no region covers any more. The
    /// clock page stays, whatever the range (callers refuse first).
    pub fn remove(&mut self, k: &mut Kernel, pool: &mut Pool, start: Va, end: Va) {
        if start >= end {
            return;
        }
        if self.pinned(start, end) {
            let clock = self.layout.clock;
            self.remove(k, pool, start, clock);
            return self.remove(k, pool, clock.saturating_add(WINDOW), end);
        }
        vma::carve(&mut self.vmas, start, end);
        // Page by page, with nothing allocated: letting memory go never
        // needs the heap (a list of the pages would, for a large range).
        let (mut from, last) = (page_of(start), page_of(end - 1));
        // (`from` passes `last` after the last page: a range from past its end would panic.)
        while from <= last {
            let Some(p) = self.pages.range(from..=last).next().map(|(&p, _)| p) else { break };
            let at = p << PAGE_BITS;
            if vma::union(&self.vmas, at, at.saturating_add(PAGE as Va)) == 0 {
                self.unmap_page(k, pool, p);
            }
            from = p + 1;
        }
        self.sync(start, end);
    }
    /// PROTECT: only addresses that are already valid change protection.
    pub fn protect(&mut self, start: Va, end: Va, prot: u32) -> Result<(), i32> {
        // A JIT region stays one, whatever its protection (vma.rs PROT_JIT).
        let prot = if vma::jit_only(&self.vmas, start, end) { prot | vma::PROT_JIT } else { prot };
        let mut pieces = Vec::new();
        for v in self.vmas.iter() {
            if v.end > start && v.start < end {
                pieces.push(Vma { start: v.start.max(start), end: v.end.min(end), prot });
            }
        }
        if pieces.is_empty() {
            return Err(ENOMEM);
        }
        if self.pinned(start, end) || vma::refuses(&self.vmas, start, end, prot, false) {
            return Err(EACCES);
        }
        for piece in pieces {
            self.add(piece.start, piece.end, piece.prot);
        }
        self.merge();
        Ok(())
    }
    /// A free range of `len` bytes for MAP, highest first, below the
    /// layout's top.
    pub fn free_range(&self, len: Va) -> Option<Va> {
        // Mappings start on a 64 KiB WINDOW (the W^X policy's unit, vma.rs).
        elf::free_in(&self.vmas, self.layout.mmap_base, self.layout.mmap_top, len)
    }
    fn merge(&mut self) {
        vma::merge(&mut self.vmas);
    }

    /// Release every page linearly without rebalancing `self.pages` per entry.
    /// Kernel objects go when the caller revokes `untyped`.
    /// Nothing is allocated: an app's end must not need the heap (a list of
    /// its pages, tens of thousands for a browser, did).
    pub fn destroy(&mut self, k: &mut Kernel, pool: &mut Pool) {
        for (_, page) in core::mem::take(&mut self.pages) {
            if Self::release_page_cap(k, pool, &page) {
                ledger().release(self.pd, page.pool);
                self.return_owned_page(pool, &page);
            }
        }
        self.vmas.clear();
    }

    /// Instructions were written through the runtime's mapping: make them
    /// visible to the app's fetches from the pages it has mapped.
    pub fn sync_code(&self, start: Va, end: Va) {
        if start >= end {
            return;
        }
        for (_, page) in self.pages.range(page_of(start)..=page_of(end - 1)) {
            if page.hw != HW_NONE {
                sys::page_unify(page.cap);
            }
        }
    }
}

/// The bytes of one word of the initial stack.
const WORD: Va = 8;

/// A program being loaded in pieces: the process manager (system/procmgr)
/// plans it from its headers (`load_begin`), takes the file's bytes as the
/// Open Runtime sends them (`load_place`) and builds the stack
/// (`load_finish`). `load` does all three for a file in memory.
pub struct Loading {
    plan: elf::Plan,
    base: Va,
}

/// Plan a program into `space`, which holds nothing yet, at `layout`: every
/// region, no memory. Everything `load` refuses for the headers is refused
/// here, before any byte of the file is placed.
pub fn load_begin(space: &mut Space, plan: elf::Plan, layout: Layout) -> Result<Loading, &'static str> {
    let base = if plan.pie { layout.pie_base } else { 0 };
    // The rest of a segment (bss) gets its pages when it is touched: pool
    // pages come zeroed, the tail of the last file page included.
    space.vmas = elf::regions(&plan, base, layout.mmap_base)?;
    space.layout = layout;
    Ok(Loading { plan, base })
}

/// Bytes `data` of the program's file, from offset `at`: whatever of them a
/// segment holds goes where it was planned, written with the loader's
/// authority (code included). Bytes no segment holds are ignored.
pub fn load_place(space: &mut Space, k: &mut Kernel, pool: &mut Pool, l: &Loading, at: Va, data: &[u8]) -> Result<(), &'static str> {
    let end = at.checked_add(data.len() as Va).ok_or("bad segment")?;
    for s in &l.plan.segs {
        let (from, to) = (s.offset.max(at), s.offset.saturating_add(s.filesz).min(end));
        if from >= to {
            continue;
        }
        let va = l.base.checked_add(s.vaddr).and_then(|v| v.checked_add(from - s.offset)).ok_or("bad segment")?;
        let bytes = &data[(from - at) as usize..(to - at) as usize];
        if !space.place(k, pool, va, bytes) {
            return Err("out of memory loading the program");
        }
    }
    Ok(())
}

/// Load a program at `layout` and build its stack. One with a segment both
/// writable and executable, or with code sharing a 64 KiB page with any other
/// segment, is refused. The stack is never executable.
pub fn load(space: &mut Space, k: &mut Kernel, pool: &mut Pool, image: &[u8], argv: &[String], envp: &[String], layout: Layout) -> Result<Loaded, &'static str> {
    let l = load_begin(space, elf::plan(image)?, layout)?;
    load_place(space, k, pool, &l, 0, image)?;
    load_finish(space, k, pool, l, argv, envp)
}

/// The last step of a load: the code made visible to the app's fetches, and
/// the stack with the program's arguments, settings and what else it starts
/// with (native_ops.rs START_).
pub fn load_finish(space: &mut Space, k: &mut Kernel, pool: &mut Pool, l: Loading, argv: &[String], envp: &[String]) -> Result<Loaded, &'static str> {
    let layout = space.layout;
    let Loading { plan, base } = l;
    for v in space.vmas.iter().filter(|v| v.prot & PROT_EXEC != 0) {
        space.sync_code(v.start, v.end);
    }
    // The clock page: the app reads it, server.rs `clock` writes it.
    space.add(layout.clock, layout.clock + WINDOW, PROT_READ);
    // The strings at the top, then the words that point to them.
    space.add(layout.stack_top - STACK_SIZE, layout.stack_top, PROT_READ | PROT_WRITE);
    let mut sp = layout.stack_top - 16 - layout.stack_pad;
    let mut words: Vec<Va> = alloc::vec![argv.len() as Va];
    for strings in [argv, envp] {
        for s in strings {
            let mut bytes = s.clone().into_bytes();
            bytes.push(0);
            sp -= bytes.len() as Va;
            if !space.write(k, pool, sp, &bytes) {
                return Err(NO_STACK);
            }
            words.push(sp);
        }
        words.push(0);
    }
    for (key, value) in [
        (START_HEADERS, plan.phdr_at(base)),
        (START_HEADER_COUNT, plan.phnum.into()),
        (START_CLOCK, layout.clock),
        (START_END, 0),
    ] {
        words.extend([key, value]);
    }
    sp = (sp - words.len() as Va * WORD) & !15;
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    if !space.write(k, pool, sp, &bytes) {
        return Err(NO_STACK);
    }
    Ok(Loaded { entry: base.wrapping_add(plan.entry), sp })
}
const NO_STACK: &str = "out of memory building the stack";
