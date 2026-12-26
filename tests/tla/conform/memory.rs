//! Memory.tla against the process manager as it ships: its requests (server.rs), the pages of an
//! app (procmgr.rs), who holds which (frames.rs) and the pool (pool.rs), on a stand-in for the
//! kernel (`sys`). The state is what the hardware would let each app do, read back from there.
use crate::protocol::Message;
use crate::value::{s, t, Value};
use crate::Row;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

#[path = "../../../runtime/open/lifecycle.rs"]
pub mod life;
#[path = "../../../runtime/open/pool.rs"]
pub mod pool;
#[path = "../../../system/procmgr/procmgr.rs"]
pub mod procmgr;
#[path = "../../../system/procmgr/proto.rs"]
pub mod proto;
#[path = "../../../system/procmgr/server.rs"]
pub mod server;
#[path = "../../../runtime/open/signal.rs"]
pub mod signal;
#[path = "../../../runtime/arch/signal64.rs"]
pub mod signal64;
#[path = "../../../runtime/arch/vdso64.rs"]
pub mod vdso64;
#[path = "../../../runtime/open/vma.rs"]
pub mod vma;
use vma::{Layout, Vma};

pub const HEAP_PAGES: usize = 0;
pub mod heap {
    pub struct Heap;
    impl Heap {
        pub unsafe fn add(&self, _: usize, _: usize) {}
    }
    pub static HEAP: Heap = Heap;
}
pub mod syscall {
    pub const EACCES: i32 = -13;
    pub const EEXIST: i32 = -17;
    pub const ENOMEM: i32 = -12;
}
/// The pool's map of free pages (lifecycle.rs), watched: a page may only come back once nobody can
/// reach it any more, whatever the order of the steps around it.
pub mod lifecycle {
    pub struct PageMap(super::life::PageMap);
    impl PageMap {
        pub fn new(managed: core::ops::Range<usize>) -> PageMap {
            PageMap(super::life::PageMap::new(managed))
        }
        pub fn take(&mut self, i: u32) -> bool {
            self.0.take(i)
        }
        pub fn give(&mut self, i: u32) -> bool {
            super::sys::HW.with_borrow(|hw| {
                assert!(hw.mapped.keys().all(|cap| hw.frames[cap] != i), "page {i} goes back while an app has it mapped");
                assert!(!hw.seen.contains(&i), "page {i} goes back while the Open Runtime sees it");
            });
            self.0.give(i)
        }
        pub fn retire_top(&mut self, count: usize) {
            self.0.retire_top(count)
        }
    }
}

/// The kernel, as far as these files use it: capabilities, what they are made from, and mappings.
pub mod sys {
    use super::*;
    pub const PAGE_BITS: u32 = 12;
    pub const PAGE: usize = 1 << PAGE_BITS;
    pub const POOL_PAGES: usize = 3;
    pub const POOL_BITS: &[u32] = &[];
    pub const POOL_CNODE_BITS: u32 = 1;
    pub const fn slots_needed(_: usize, _: usize) -> usize {
        0
    }
    pub const PAGE_OBJECT: Object = Object::SmallPage;
    pub const POOL_VA: usize = 0;
    pub const SLOTS: u32 = 1 << 20;
    pub const SLOT_DYNAMIC: u32 = 64;
    pub const SLOT_KERNEL: u32 = 6;
    pub const SLOT_PD: u32 = 4;
    pub const SLOT_POOL: u32 = 16;
    pub const SLOT_REPLY: u32 = 31;
    pub const FAILED_LOOKUP: i32 = 6;
    pub const SCHED_CONTEXT_BITS: u32 = 8;
    const IN_USE: i32 = 8;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Object {
        PageDirectory,
        PageTable,
        SmallPage,
        CNode,
        Tcb,
        Reply,
        SchedContext,
    }
    #[derive(Default)]
    pub struct Hardware {
        /// Objects by slot, and the untyped memory each was made from.
        pub made: BTreeMap<u32, (Object, u32)>,
        /// The copies of pages' capabilities: which page.
        pub frames: BTreeMap<u32, u32>,
        /// How they are mapped: address space, address, writable.
        pub mapped: BTreeMap<u32, (u32, u64, bool)>,
        /// Pages the Open Runtime sees.
        pub seen: BTreeSet<u32>,
    }
    thread_local! {
        pub static HW: RefCell<Hardware> = RefCell::default();
        static MEMORY: *mut u8 = Box::leak(vec![[0u64; 512]; POOL_PAGES].into_boxed_slice()).as_mut_ptr() as *mut u8;
    }
    fn hw<T>(f: impl FnOnce(&mut Hardware) -> T) -> T {
        HW.with_borrow_mut(f)
    }
    pub fn pool_base() -> usize {
        MEMORY.with(|m| *m as usize)
    }
    pub fn heap_low() -> bool {
        false
    }
    pub fn mcs() -> bool {
        false
    }
    pub fn retype(untyped: u32, o: Object, _bits: u32, slot: u32) -> Result<(), i32> {
        hw(|h| if h.made.insert(slot, (o, untyped)).is_some() { Err(IN_USE) } else { Ok(()) })
    }
    pub fn revoke(untyped: u32) {
        hw(|h| {
            h.made.retain(|_, (_, from)| *from != untyped);
            let made = &h.made;
            h.mapped.retain(|_, (pd, _, _)| made.contains_key(pd));
        });
    }
    pub fn asid_assign(_: u32) -> Result<(), i32> {
        Ok(())
    }
    pub fn pt_map(_: u32, _: u32, _: u64) -> Result<(), i32> {
        Ok(())
    }
    pub fn pt_unmap(_: u32) -> Result<(), i32> {
        Ok(())
    }
    pub fn copy(dest: u32, src: u32) -> Result<(), i32> {
        hw(|h| if h.frames.insert(dest, src).is_some() { Err(IN_USE) } else { Ok(()) })
    }
    pub fn move_cap(_: u32, _: u32) -> Result<(), i32> {
        unreachable!("only for replies")
    }
    pub fn delete(slot: u32) {
        hw(|h| {
            h.mapped.remove(&slot);
            h.frames.remove(&slot);
        });
    }
    pub fn page_map(frame: u32, pd: u32, va: u64, writable: bool, exec: bool) -> Result<(), i32> {
        assert!(!(writable && exec));
        hw(|h| {
            assert!(h.made.get(&pd).is_some_and(|o| o.0 == Object::PageDirectory), "an address space that is gone");
            assert!(h.frames.contains_key(&frame));
            h.mapped.insert(frame, (pd, va, writable));
            Ok(())
        })
    }
    pub fn page_unmap(frame: u32) {
        hw(|h| h.mapped.remove(&frame));
    }
    pub fn page_unify(_: u32) {}
    pub fn mint_fault_ep(_: u32, _: u32, _: u32, _: u32, _: u32) -> Result<(), i32> {
        unreachable!("no threads here")
    }
    pub fn tcb_configure(_: u32, _: u32, _: u32, _: u32, _: u32) -> Result<(), i32> {
        unreachable!()
    }
    pub fn give_runtime(_: u32, _: u32) -> Result<(), i32> {
        unreachable!()
    }
    pub fn runtime_show(_: &mut pool::Kernel, _: &pool::Pool, index: u32) -> bool {
        hw(|h| h.seen.insert(index))
    }
    pub fn runtime_hide(_: &pool::Pool, index: u32) {
        hw(|h| h.seen.remove(&index));
    }
}
use sys::{HW, PAGE, POOL_PAGES};

const SLICES: [u32; 2] = [40, 41];
const PLACES: [&str; 4] = ["own", "file", "mem", "screen"];
const READ: u32 = vma::PROT_READ;
const RW: u32 = vma::PROT_READ | vma::PROT_WRITE;
fn va(place: &str) -> u64 {
    0x1000_0000 + 0x10_0000 * PLACES.iter().position(|p| *p == place).unwrap() as u64
}
fn slot(name: &Value) -> usize {
    if name.str() == "left" { 0 } else { 1 }
}
/// A byte of a page for each program that ever ran, for the file's bytes, and for any others.
const FILE: usize = 0;
const OTHER: usize = PAGE - 1;

struct Phone {
    server: server::Server,
    window: Vec<u8>,
    /// The programs that ran, and which of them each slot's program may know the bytes of.
    programs: usize,
    kin: [Vec<usize>; 2],
    objects: [u32; 2],
}
impl Phone {
    /// With this many pages (of the POOL_PAGES the pool is cut into, the rest is not there).
    fn new(pages: u32) -> Phone {
        HW.with_borrow_mut(|h| *h = Default::default());
        *procmgr::ledger() = procmgr::frames::Frames::new(0, POOL_PAGES as u32);
        // Nothing is known of what was in the memory before.
        // SAFETY: the pages are this thread's own.
        unsafe { std::ptr::write_bytes(sys::pool_base() as *mut u8, 0xee, POOL_PAGES * PAGE) };
        let mut k = pool::Kernel::new();
        k.slot_run(POOL_PAGES as u32);
        // (shares as of 64 pages: more than there are, so no share is ever used up)
        let server = server::Server::new(k, pool::Pool::from_cut_without(0, 0, &[(pages, POOL_PAGES as u32)]), SLICES.to_vec(), 64);
        Phone { server, window: vec![0; proto::WINDOW], programs: 0, kin: [vec![], vec![]], objects: [0; 2] }
    }
    fn ask(&mut self, op: u32, slot: usize, value: u32, w: &[u64]) -> Message {
        self.server.handle(&proto::request(op, slot, value, 0, w), &mut self.window)
    }
    /// The byte the program in slot `j` writes.
    fn mark(&self, j: usize) -> usize {
        self.kin[j].last().copied().unwrap_or(OTHER)
    }

    /// One request, and its answer.
    fn step(&mut self, r: &Value) -> i64 {
        let (j, x) = (slot(r.at(1)), r.at(2).str());
        let says = |m: Message| i64::from(if m.op != 0 { m.op as i32 } else { m.value as i32 });
        let one = PAGE as u64;
        let object = self.objects[(x == "file") as usize];
        let m = match r.at(0).str() {
            "store" => {
                // By the app itself, where the hardware lets it.
                let (_, page, writable) = self.maps(j).into_iter().find(|m| m.0 == x).expect("mapped");
                assert!(writable);
                self.page(page)[self.mark(j)] = 1;
                return 0;
            }
            "new" => {
                let m = self.ask(proto::NEW, j, 0, &[]);
                if m.op == 0 {
                    self.programs += 1;
                    self.kin[j] = vec![self.programs];
                }
                return says(m);
            }
            "regions" => PLACES.iter().map(|p| self.ask(proto::ADD, j, if *p == "file" { READ } else { RW }, &[va(p), va(p) + one])).max_by_key(|m| m.op).unwrap(),
            "discard" => self.ask(proto::DISCARD, j, 0, &[va("own"), va("screen") + one]),
            "destroy" => self.ask(proto::DESTROY, j, 0, &[]),
            "drop" => self.ask(proto::DROP, j, 0, &[]),
            "fork" => {
                let child = 1 - j;
                let m = self.ask(proto::FORK, j, child as u32, &[]);
                if m.op as i32 != proto::EINVAL {
                    // The child was its parent until now.
                    self.kin[child] = [&self.kin[j][..], &self.kin[child]].concat();
                    // Its screen, if that was there before its regions, comes with the first touch.
                    if self.ask(proto::HOLDS, child, 0, &[va("screen")]).value == 1 {
                        self.ask(proto::FAULT, child, 0, &[va("screen")]);
                    }
                }
                return says(m);
            }
            "read" => self.ask(proto::FAULT, j, 0, &[va(x)]),
            "write" => self.ask(proto::FAULT, j, 1, &[va(x)]),
            what @ ("write to" | "poke") => {
                self.window[0] = 1;
                let at = va(x) + self.mark(j) as u64;
                self.ask(if what == "poke" { proto::POKE } else { proto::WRITE }, j, 0, &[at, 1, 0, 1])
            }
            "soft" => self.ask(proto::PROTECT, j, RW, &[va(x), va(x) + one]),
            "hard" => self.ask(proto::PROTECT, j, READ, &[va(x), va(x) + one]),
            "object" => {
                let (op, w): (_, &[u64]) = if x == "file" { (proto::FILE_NEW, &[1]) } else { (proto::SHM_NEW, &[]) };
                let mut m = self.ask(op, 0, 0, w);
                self.objects[(x == "file") as usize] = std::mem::take(&mut m.value);
                if x == "mem" {
                    assert_eq!(self.ask(proto::SHM_SIZE, 0, self.objects[0], &[1]).op, 0);
                }
                m
            }
            "fill" => {
                // The file's bytes, or others if it has them already.
                let filled = self.ask(proto::FILE_READ, 0, object, &[0, 1]).op == 0;
                self.window[..PAGE].fill(0);
                self.window[if filled { OTHER } else { FILE }] = 1;
                self.ask(proto::FILE_FILL, 0, object, &[0, 1])
            }
            "let go" => self.ask(proto::SHM_FREE, 0, object, &[]),
            "share" => self.ask(proto::SHM_MAP, j, object, &[va(x), 0, 1]),
            what @ ("map read" | "map write") => self.ask(proto::FILE_MAP, j, object, &[0, 1, va(x), va(x) | (what == "map write") as u64]),
            "screen" => self.ask(proto::SURFACE, j, 1, &[]),
            "map screen" => self.ask(proto::MAP, j, r.at(3).int() as u32 - 1, &[va("screen")]),
            other => panic!("what is {other}?"),
        };
        says(m)
    }

    fn page(&self, index: u32) -> &'static mut [u8] {
        // SAFETY: one thread, and nothing else keeps a page.
        unsafe { std::slice::from_raw_parts_mut(pool::page_va(index) as *mut u8, PAGE) }
    }
    /// What slot `j`'s app has mapped: place, page, writable.
    fn maps(&self, j: usize) -> Vec<(&'static str, u32, bool)> {
        HW.with_borrow(|h| {
            let mine = |pd: &u32| h.made.get(pd).is_some_and(|o| o.1 == SLICES[j]);
            let place = |at: u64| PLACES.into_iter().find(|p| va(p) == at).unwrap();
            h.mapped.iter().filter(|(_, m)| mine(&m.0)).map(|(cap, m)| (place(m.1), h.frames[cap], m.2)).collect()
        })
    }
    /// The state as the model names it (Shown in MemoryTable.tla).
    fn is(&self, shown: &Value, why: &Value, before: &Option<(usize, Value)>) {
        let mut status = vec![0; proto::ST_WORDS];
        self.server.status(&mut status);
        assert_eq!(status[proto::ST_REFUSED], 0, "a page given back twice");
        let is = Value::Bool;
        let mut maps = vec![];
        for (j, name) in ["left", "right"].into_iter().enumerate() {
            for (place, page, writable) in self.maps(j) {
                let b = self.page(page);
                let has: Vec<usize> = (0..PAGE).filter(|i| b[*i] != 0).collect();
                let whose = if place == "mem" { t([is(!has.is_empty())]) } else {
                    let own = |i: &usize| self.kin[j].contains(i);
                    t([is(has.iter().any(own)), is(b[FILE] != 0), is(has.iter().any(|i| !own(i) && *i != FILE))])
                };
                maps.push(t([s(name), s(place), Value::Int(i64::from(page) + 1), is(writable), whose]));
            }
        }
        let seen: Vec<i64> = HW.with_borrow(|h| h.seen.iter().map(|p| i64::from(*p) + 1).collect());
        let say = || format!("{why:?} after {before:?}");
        let expected = shown.at(0).list();
        assert!(maps.len() == expected.len() && maps.iter().all(|m| expected.contains(m)), "{}\n mapped {maps:?}\n not {expected:?}", say());
        assert!(seen.len() == shown.at(1).list().len() && shown.at(1).list().iter().all(|p| seen.contains(&p.int())), "{}: seen {seen:?}", say());
        assert_eq!(i64::from(status[proto::ST_AVAILABLE]), shown.at(2).int(), "free pages: {}", say());
    }
}

pub fn play(rows: &[Row]) -> usize {
    let mut requests = 0;
    let pages = rows[0].state[0].at(2).int() as u32;
    for row in rows {
        // The way there. The process manager keeps no copy of itself, so it goes there again for
        // every request that changes something.
        let mut way = vec![];
        let mut at = &row.from;
        while let Some((before, step)) = at {
            way.push(step);
            at = &rows[*before].from;
        }
        let there = || {
            let mut p = Phone::new(pages);
            way.iter().rev().for_each(|r| {
                p.step(r);
            });
            p
        };
        let mut phone = there();
        phone.is(&row.state[0], &s("the state itself"), &row.from);
        for does in &row.does {
            let (r, says, after) = (does.at(0), does.at(1).int(), does.at(2));
            assert_eq!(phone.step(r), says, "the answer to {r:?} after {:?}", row.from);
            phone.is(after, r, &row.from);
            // (refused before anything was done)
            if ![proto::EINVAL, proto::EBUSY, proto::EFAULT, syscall::EACCES].contains(&(says as i32)) {
                phone = there();
            }
            requests += 1;
        }
    }
    requests
}
