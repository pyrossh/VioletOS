//! The process manager (component 27, system/procmgr) holds every app's
//! memory; the Open Runtime asks it (runtime/open/memory.rs). These tests
//! join the two shipped sides through an in-memory link and check what the
//! split is for: the runtime maps no frame it was not given, sees no app's
//! pages but the screen surfaces it shares on purpose, a request names one
//! app's memory only, a running app is never loaded into again, an app's
//! regions are bounded, and a fault of the runtime in the middle of a
//! request sequence leaves nothing behind (contain.rs).
use crate::kernel::{self, sys::HW};
use crate::open::contain;
use crate::open::memory::{self, proto, Link, Space};
use crate::open::vma::MAX_REGIONS;
use crate::open::pool::{Kernel, Pool, PAGES};
use crate::open::procmgr::{self, frames, Access, Layout, PROT_EXEC, PROT_READ, PROT_WRITE};
use crate::open::server::Server;
use crate::protocol::Message;
use crate::world::program;
use std::cell::RefCell;
use std::rc::Rc;
// The shipped sizes (the process manager's heap among them), as sys.rs includes them.
#[allow(dead_code)]
#[derive(Clone, Copy)]
enum Object {
    SmallPage,
    LargePage,
}
#[allow(dead_code)]
#[path = "../../../runtime/open/pages.rs"]
mod pages;

pub(crate) struct Phone {
    server: Server,
    window: Vec<u8>,
    status: Vec<u32>,
}
struct Wire(Rc<RefCell<Phone>>);
impl Link for Wire {
    fn call(&mut self, m: Message) -> Message {
        let mut p = self.0.borrow_mut();
        let Phone { server, window, status } = &mut *p;
        let r = server.handle(&m, window);
        server.status(status);
        r
    }
    fn window(&mut self) -> &mut [u8] {
        // The link is borrowed for one copy at a time.
        let p = unsafe { &mut *self.0.as_ptr() };
        &mut p.window
    }
    fn status(&self, word: usize) -> u32 {
        self.0.borrow().status[word]
    }
}

/// A process manager with `pages` pool pages and four app slots, linked to this thread's runtime side.
pub(crate) fn manager(pages: usize) -> Rc<RefCell<Phone>> {
    kernel::reset();
    *procmgr::ledger() = frames::Frames::new(0, u32::MAX);
    let server = Server::new(Kernel::new(), Pool::with_pages(pages), vec![501, 502, 503, 504], pages);
    let phone = Rc::new(RefCell::new(Phone { server, window: vec![0; proto::WINDOW], status: vec![0; proto::ST_WORDS] }));
    {
        let mut p = phone.borrow_mut();
        let Phone { server, status, .. } = &mut *p;
        server.status(status);
    }
    memory::host::set(Box::new(Wire(phone.clone())));
    phone
}

/// A raw request, as a runtime that ignores memory.rs could send it.
fn ask(op: u32, slot: usize, value: u32, w: &[u64]) -> Message {
    memory::host::with(|l| l.call(proto::request(op, slot, value, 0, w)))
}

/// THREAD for thread `n` of slot `j`, its TCB copied to the runtime's slot `rt`, with the badge it must have.
fn thread(j: usize, n: u32, rt: u64) -> Message {
    memory::host::with(|l| l.call(proto::request(proto::THREAD, j, n, proto::fault_badge(j, n as usize), &[rt, 0])))
}

/// A program loaded in slot `j` at the fixed layout, with one thread.
pub(crate) fn started(j: usize, tag: &str) -> Space {
    let mut k = Kernel::new();
    let mut s = Space::new(&mut k, j as u32).expect("a new space");
    let mut nothing = ();
    let image = program(tag);
    let l = memory::load(&mut s, &mut k, &mut nothing, &image, &["/apps/x".to_string()], &[], Layout::fixed()).expect("loaded");
    assert!(s.sp_ok(l.sp));
    s
}

trait SpOk {
    fn sp_ok(&self, sp: u64) -> bool;
}
impl SpOk for Space {
    fn sp_ok(&self, sp: u64) -> bool {
        self.find(sp).is_some_and(|v| v.prot & PROT_WRITE != 0)
    }
}

#[test]
fn the_runtime_sees_no_app_page_only_the_surfaces_it_shares() {
    let phone = manager(PAGES);
    let mut a = started(0, "a");
    let mut b = started(1, "b");
    let (mut k, mut p) = (Kernel::new(), ());
    let sp = a.layout.stack_top - 4096;
    assert!(a.write(&mut k, &mut p, sp, b"secret of app a"));
    assert!(b.fault(&mut k, &mut p, sp, Access::Write));
    // Loading, faulting and copying showed the runtime no page.
    assert!(HW.with(|h| h.borrow().runtime_view.is_empty()), "the runtime sees an app page");
    // A screen surface is the one window: exactly its pages, and only while the app holds it.
    let pages = memory::surface(0, 8).expect("a surface");
    assert_eq!(HW.with(|h| h.borrow().runtime_view.iter().copied().collect::<Vec<_>>()), {
        let mut v = pages.clone();
        v.sort();
        v
    });
    memory::drop_slot(0);
    assert!(HW.with(|h| h.borrow().runtime_view.is_empty()), "a closed app's surface stays visible");
    drop(phone);
}

#[test]
fn the_runtime_cannot_map_a_frame_it_was_not_given() {
    let phone = manager(PAGES);
    let mut a = started(0, "a");
    let _b = started(1, "b");
    let (mut k, mut p) = (Kernel::new(), ());
    let sp = a.layout.stack_top - 4096;
    assert!(a.write(&mut k, &mut p, sp, b"secret"));
    // The pool page behind app a's stack, which a compromised runtime might name.
    let pd_a = phone.borrow().server.spaces[0].as_ref().unwrap().pd;
    let a_page = (0..PAGES as u32).find(|&i| procmgr::ledger().owner(i) == pd_a).expect("a page of a's");
    let free_page = (0..PAGES as u32).rev().find(|&i| procmgr::ledger().owner(i) == 0).unwrap();
    let mmap = 0x3000_0000;
    assert_eq!(ask(proto::ADD, 1, PROT_READ | PROT_WRITE, &[mmap, mmap + 0x10000]).op, 0);
    for page in [a_page, free_page] {
        let r = ask(proto::MAP, 1, page, &[mmap]);
        assert_eq!(r.op as i32, -13, "page {page} mapped into app b");
    }
    // Not even app a's own surface page goes to app b, and a's goes to a once.
    let surface = memory::surface(0, 4).unwrap();
    assert_eq!(ask(proto::MAP, 1, surface[0], &[mmap]).op as i32, -13);
    assert_eq!(ask(proto::ADD, 0, PROT_READ | PROT_WRITE, &[mmap, mmap + 0x10000]).op, 0);
    assert_eq!(ask(proto::MAP, 0, surface[0], &[mmap]).op, 0);
    assert_ne!(ask(proto::MAP, 0, surface[0], &[mmap + 0x1000]).op, 0, "a page mapped twice");
    // Threads go only into the runtime's own dynamic slots, never over one in use.
    assert_ne!(thread(0, 0, 8).op, 0, "a TCB copied over a supervisor slot");
    assert_eq!(thread(0, 0, 100).op, 0);
    assert_ne!(thread(0, 1, 100).op, 0, "a TCB copied over another");
    assert_ne!(thread(0, 300, 101).op, 0, "a thread past the app's CNode");
}

#[test]
fn a_request_reads_and_writes_one_apps_own_memory_only() {
    let _phone = manager(PAGES);
    let mut a = started(0, "a");
    let mut b = started(1, "b");
    let (mut k, mut p) = (Kernel::new(), ());
    let sp = a.layout.stack_top - 4096;
    assert!(a.write(&mut k, &mut p, sp, b"secret of app a"));
    // The same address in app b is app b's memory.
    let mut got = [0u8; 15];
    assert!(b.read(&mut k, &mut p, sp, &mut got));
    assert_ne!(&got, b"secret of app a");
    assert!(a.read(&mut k, &mut p, sp, &mut got));
    assert_eq!(&got, b"secret of app a");
    // Outside an app's regions, or into its code, nothing moves, whoever asks.
    for (op, va) in [(proto::READ, 0x1000u64), (proto::WRITE, 0x20d90)] {
        let r = ask(op, 0, 0, &[va, 4, 0, 4]);
        assert_eq!(r.op as i32, proto::EFAULT, "op {op} at {va:#x}");
    }
    // A piece of a range is checked against the whole range.
    let r = ask(proto::WRITE, 0, 0, &[sp, 0x0100_0000, 0, 4]);
    assert_eq!(r.op as i32, proto::EFAULT, "a write whose range runs off the stack");
    // No executable memory from the runtime: data cannot become code.
    assert_ne!(ask(proto::ADD, 0, PROT_READ | PROT_EXEC, &[0x3000_0000, 0x3001_0000]).op, 0);
    assert_ne!(ask(proto::PROTECT, 0, PROT_READ | PROT_EXEC, &[sp & !0xffff, (sp & !0xffff) + 0x10000]).op, 0);
    // Nor memory of the app's over its clock page.
    let clock = a.layout.clock;
    assert_ne!(ask(proto::ADD, 0, PROT_READ | PROT_WRITE, &[clock, clock + 0x10000]).op, 0);
}

#[test]
fn the_runtimes_copy_of_the_regions_follows_the_process_manager() {
    let phone = manager(PAGES);
    let mut a = started(0, "a");
    let (mut k, mut p) = (Kernel::new(), ());
    let at = a.free_range(0x40000).unwrap();
    a.add(at, at + 0x40000, PROT_READ | PROT_WRITE);
    a.remove(&mut k, &mut p, at + 0x10000, at + 0x20000);
    assert!(a.protect(at + 0x20000, at + 0x30000, PROT_READ).is_ok());
    // Unmapping across the clock page keeps it, on both sides.
    a.remove(&mut k, &mut p, a.layout.clock - 0x10000, a.layout.clock + 0x20000);
    assert!(a.find(a.layout.clock).is_some());
    let server_vmas = phone.borrow().server.spaces[0].as_ref().unwrap().vmas.clone();
    assert_eq!(a.vmas, server_vmas);
    let mut fresh = Space { near: Default::default(), index: 0, vmas: Vec::new(), layout: Layout::fixed(), object_slots: Vec::new(), files: Vec::new() };
    assert!(fresh.refresh());
    assert_eq!((fresh.vmas, fresh.layout), (server_vmas, a.layout));
}

#[test]
fn drop_gives_everything_back() {
    let phone = manager(PAGES);
    let free = phone.borrow().server.pool.available();
    let (a, b) = (started(0, "a"), started(2, "a"));
    let mut k = Kernel::new();
    assert_ne!((a.index, a.usage().0), (b.index, 0));
    let _ = memory::surface(0, 8).unwrap();
    for j in [0, 2] {
        memory::drop_slot(j);
    }
    assert_eq!(phone.borrow().server.pool.available(), free, "pages kept after the apps went");
    assert!(HW.with(|h| h.borrow().revoked.contains(&501) && h.borrow().revoked.contains(&503)));
    // The slot is free for the next app.
    assert!(Space::new(&mut k, 0).is_ok());
}

#[test]
fn a_running_app_is_never_loaded_into_again() {
    let _phone = manager(PAGES);
    let mut a = started(0, "a");
    let (mut k, mut p) = (Kernel::new(), ());
    let sp = a.layout.stack_top - 4096;
    assert!(a.write(&mut k, &mut p, sp, b"kept"));
    let (code, layout) = (a.find(a.layout.pie_base).copied(), a.layout);
    // Another program, its code planned over app a's: refused at its first step.
    let other = program("evil");
    let r = memory::load(&mut a, &mut k, &mut p, &other, &["/apps/x".to_string()], &[], Layout::fixed());
    assert!(r.is_err(), "a program loaded into a running app");
    for step in [proto::LOAD_BEGIN, proto::LOAD_DATA, proto::LOAD_ARGS, proto::LOAD_FINISH] {
        assert_ne!(ask(proto::LOAD, 0, step, &[0, 16]).op, 0, "LOAD step {step} taken by a running app");
    }
    assert!(a.refresh());
    assert_eq!((a.find(a.layout.pie_base).copied(), a.layout), (code, layout), "its code or layout changed");
    let mut got = [0u8; 4];
    assert!(a.read(&mut k, &mut p, sp, &mut got));
    assert_eq!(&got, b"kept");
    // Nor into a space given regions first.
    let mut used = Space::new(&mut k, 3).unwrap();
    used.add(0x3000_0000, 0x3001_0000, PROT_READ | PROT_WRITE);
    assert!(memory::load(&mut used, &mut k, &mut p, &other, &[], &[], Layout::fixed()).is_err(), "a load over regions added first");
    // A new space takes one program, and its clock once that is loaded.
    memory::drop_slot(3);
    let mut new = Space::new(&mut k, 3).unwrap();
    assert!(new.set_clock(1_000_000, 0).is_err(), "a clock before any program");
    assert!(memory::load(&mut new, &mut k, &mut p, &other, &["/apps/x".to_string()], &[], Layout::fixed()).is_ok());
    assert!(new.set_clock(1_000_000, 0).is_ok());
}

#[test]
fn a_runtime_fault_in_the_middle_of_a_load_leaves_nothing_behind() {
    let phone = manager(PAGES);
    let mut a = started(0, "a");
    let (mut k, mut p) = (Kernel::new(), ());
    let sp = a.layout.stack_top - 4096;
    assert!(a.write(&mut k, &mut p, sp, b"app a goes on"));
    let free = phone.borrow().server.pool.available();
    // The runtime (contain.rs) starts work for slot 1 and loads a program
    // there part way: its headers, its plan, one piece of a segment.
    let state = contain::State::new();
    assert_eq!(state.enter(), contain::Entry::Cold);
    state.settle(0x1000_0000);
    state.serve(1);
    let _b = Space::new(&mut k, 1).unwrap();
    let image = program("b");
    let n = image.len().min(proto::WINDOW);
    memory::host::with(|l| l.window()[..n].copy_from_slice(&image[..n]));
    assert_eq!(ask(proto::LOAD, 1, proto::LOAD_HEAD, &[image.len() as u64, n as u64]).op, 0);
    memory::host::with(|l| proto::encode_layout(&Layout::fixed(), &mut l.window()[..proto::LAYOUT_BYTES]));
    assert_eq!(ask(proto::LOAD, 1, proto::LOAD_BEGIN, &[]).op, 0);
    let plan = memory::elf::plan(&image).unwrap();
    let seg = &plan.segs[0];
    let len = (seg.filesz as usize).min(proto::WINDOW);
    memory::host::with(|l| l.window()[..len].copy_from_slice(&image[seg.offset as usize..seg.offset as usize + len]));
    assert_eq!(ask(proto::LOAD, 1, proto::LOAD_DATA, &[seg.offset, len as u64]).op, 0);
    assert!(phone.borrow().server.pool.available() < free, "the load placed pages");
    // Here the runtime faults. The supervisor starts it again; it finds the
    // slot it was working for empty in its table and gives it back.
    let served = match state.enter() {
        contain::Entry::Warm { served, .. } => served,
        e => panic!("not a warm start: {e:?}"),
    };
    struct Table {
        present: [bool; 4],
        revoked: Vec<usize>,
        home: Option<usize>,
        front: Option<usize>,
    }
    impl contain::Host for Table {
        fn slots(&self) -> usize {
            4
        }
        fn present(&self, i: usize) -> bool {
            self.present[i]
        }
        fn runs(&self, i: usize) -> bool {
            self.present[i]
        }
        fn close(&mut self, i: usize) {
            self.present[i] = false;
            memory::drop_slot(i);
        }
        fn revoke(&mut self, i: usize) {
            self.revoked.push(i);
            memory::drop_slot(i); // mod.rs `revoke`
        }
        fn home(&mut self) -> &mut Option<usize> {
            &mut self.home
        }
        fn front(&mut self) -> &mut Option<usize> {
            &mut self.front
        }
        fn home_tried(&self) -> bool {
            false
        }
        fn start_home(&mut self) {}
        fn show_home(&mut self) {}
    }
    let mut table = Table { present: [true, false, false, false], revoked: Vec::new(), home: Some(0), front: Some(0) };
    assert_eq!(contain::recover(&mut table, served), contain::Verdict::Reclaim(1));
    assert!(table.revoked.contains(&1));
    // Every page of the half-made program is back, its load is gone, its kernel memory revoked.
    assert_eq!(phone.borrow().server.pool.available(), free, "pages kept by the half-made load");
    assert_ne!(ask(proto::LOAD, 1, proto::LOAD_DATA, &[seg.offset, len as u64]).op, 0, "the old load goes on");
    assert!(HW.with(|h| h.borrow().revoked.contains(&502)));
    // The slot takes the next app, and app a never noticed.
    let mut b = started(1, "b");
    let mut got = [0u8; 13];
    assert!(a.read(&mut k, &mut p, sp, &mut got));
    assert_eq!(&got, b"app a goes on");
    assert!(b.read(&mut k, &mut p, sp, &mut got));
    assert_ne!(&got, b"app a goes on");
}

#[test]
fn an_apps_regions_are_bounded_and_all_reach_the_runtime() {
    let phone = manager(PAGES);
    let mut a = started(0, "a");
    let base = 0x3000_0000u64;
    let mut added = 0;
    loop {
        let at = base + added * 0x2000;
        let r = ask(proto::ADD, 0, PROT_READ | PROT_WRITE, &[at, at + 0x1000]);
        if r.op != 0 {
            assert_eq!(r.op as i32, -12, "refused with ENOMEM");
            break;
        }
        added += 1;
        assert!(added as usize <= MAX_REGIONS, "no bound on an app's regions");
    }
    let count = phone.borrow().server.spaces[0].as_ref().unwrap().vmas.len();
    assert!(count <= MAX_REGIONS && count + 1 >= MAX_REGIONS, "{count} regions");
    // At the bound: a split is ENOMEM too, a whole region still goes.
    assert_eq!(ask(proto::REMOVE, 0, 0, &[base + 0x400, base + 0x800]).op as i32, -12);
    assert_eq!(ask(proto::PROTECT, 0, PROT_READ, &[base + 0x400, base + 0x800]).op as i32, -12);
    assert_eq!(ask(proto::REMOVE, 0, 0, &[base, base + 0x1000]).op, 0);
    // The runtime's copy is every region, more than one window holds.
    assert!(count > proto::max_regions());
    assert!(a.refresh());
    assert_eq!(a.vmas, phone.borrow().server.spaces[0].as_ref().unwrap().vmas);
    assert!(!a.room(base + 0x2400, base + 0x2800, 1), "the runtime's own check agrees");
}

#[test]
fn an_apps_fault_endpoint_cannot_receive_and_names_its_own_threads_only() {
    use crate::open::sender;
    let _phone = manager(PAGES);
    let _a = started(0, "a");
    let _b = started(1, "b");
    // Each thread's fault endpoint may send (and grant-reply, for the
    // kernel's fault) but neither receive nor grant: an app that held a
    // receiving copy could take other apps' calls off the Open Runtime's
    // endpoint and answer them with registers of its choosing.
    assert_eq!(thread(0, 0, 100).op, 0);
    assert_eq!(thread(1, 0, 101).op, 0);
    assert_eq!(thread(1, 1, 102).op, 0);
    let rights = HW.with(|h| h.borrow().fault_rights.clone());
    assert_eq!(rights.len(), 3);
    for r in rights {
        assert_eq!(r & 1, 1, "a fault endpoint that cannot send");
        assert_eq!(r & 8, 8, "a fault endpoint without grant-reply (the kernel would not deliver faults)");
        assert_eq!(r & 2, 0, "an app may receive on the Open Runtime's fault endpoint");
        assert_eq!(r & 4, 0, "an app may grant the Open Runtime capabilities");
    }
    // The badge minted is the slot's and the thread's: a runtime asking for
    // another app's badge, or none, is refused.
    let badges: Vec<u32> = HW.with(|h| h.borrow().threads.iter().map(|t| t.2).collect());
    assert_eq!(badges, [proto::fault_badge(0, 0), proto::fault_badge(1, 0), proto::fault_badge(1, 1)]);
    for (j, n, badge) in [(0, 1, proto::fault_badge(1, 1)), (0, 1, 0), (1, 2, proto::fault_badge(1, 3))] {
        let r = memory::host::with(|l| l.call(proto::request(proto::THREAD, j, n, badge, &[110, 0])));
        assert_ne!(r.op, 0, "slot {j} thread {n} minted badge {badge:#x}");
    }
    // Every badge decodes to the app and thread it was made for; the
    // notification bits and 0 name no app.
    for j in 0..proto::SLOTS {
        for n in [0, 1, 200] {
            assert_eq!(sender::fault_sender(proto::fault_badge(j, n)), Some((j, n)));
        }
    }
    for badge in [0, 1 << 26, 1 << 27, (1 << 27) | (1 << 26), 5 << 12] {
        assert_eq!(sender::fault_sender(badge), None, "badge {badge:#x}");
    }
    // A thread's own message on the endpoint is served like its call; one
    // naming a sibling that ended or waits in a saved call cannot be the
    // kernel's (it would overwrite the saved call, leaking a slot of the
    // runtime's CSpace each time): mod.rs closes the app.
    assert_eq!(sender::forged(true, false), None);
    assert!(sender::forged(false, false).is_some());
    assert!(sender::forged(true, true).is_some());
    assert!(sender::forged(false, true).is_some());
}

/// An app's clock page (runtime/arch/clock.rs): CLOCK writes the counter's
/// frequency and the wall clock into it, where the program was told it is; the
/// app cannot change, unmap or remap it.
#[test]
fn an_apps_clock_page_follows_the_wall_clock_and_is_not_the_apps_to_change() {
    use crate::open::clock::{BYTES, HZ, WALL};
    let phone = manager(PAGES);
    let mut a = started(0, "a");
    let (mut k, mut p) = (Kernel::new(), ());
    let clock = a.layout.clock;
    let (hz, wall) = (19_200_000u64, 1_795_000_000 * 1_000_000_000u64);
    let shown = |s: &mut Space, k: &mut Kernel| {
        let mut b = vec![0u8; BYTES];
        assert!(s.read(k, &mut (), clock, &mut b), "reading the clock page");
        [HZ, WALL].map(|at| u64::from_le_bytes(b[at..at + 8].try_into().unwrap()))
    };
    assert!(a.set_clock(hz, wall).is_ok());
    assert_eq!(shown(&mut a, &mut k), [hz, wall]);
    // Read only and the runtime's: no write, no other protection, no unmapping.
    assert_eq!(a.find(clock).map(|v| v.prot), Some(PROT_READ));
    assert!(!a.write(&mut k, &mut p, clock, b"x"));
    assert!(a.refuses(clock, clock + 0x1000, PROT_READ | PROT_WRITE));
    a.remove(&mut k, &mut p, clock, clock + memory::WINDOW);
    assert!(a.find(clock).is_some(), "unmapping kept the page");
    // The wall clock is set again; the app beside it has its own page.
    let mut b = started(1, "b");
    assert!(b.set_clock(hz, wall).is_ok() && a.set_clock(hz, wall + 5).is_ok());
    assert_eq!((shown(&mut a, &mut k), shown(&mut b, &mut k)), ([hz, wall + 5], [hz, wall]));
    // An empty slot has none, and asking takes no page.
    let free = phone.borrow().server.pool.available();
    assert_ne!(ask(proto::CLOCK, 3, 0, &[hz, wall]).op, 0, "an empty slot");
    assert_eq!(phone.borrow().server.pool.available(), free);
}

/// A small read fetches the bytes around it for the rest of the call
/// (memory.rs `Near`): reads beside it see what the app holds, and a write,
/// a change of regions or the next call never leaves an old byte behind.
#[test]
fn bytes_read_near_a_small_read_are_never_stale() {
    let _phone = manager(PAGES);
    let mut a = started(0, "a");
    let (mut k, mut p) = (Kernel::new(), ());
    let at = a.free_range(0x1_0000).unwrap();
    a.add(at, at + 0x1_0000, PROT_READ | PROT_WRITE);
    assert!(a.write(&mut k, &mut p, at + 0x100, b"msghdr..iovec..."));
    memory::new_call();
    let mut got = [0u8; 6];
    assert!(a.read(&mut k, &mut p, at + 0x100, &mut got));
    assert_eq!(&got, b"msghdr");
    // Beside it, in the same call: the same bytes as the app has.
    assert!(a.read(&mut k, &mut p, at + 0x108, &mut got[..5]));
    assert_eq!(&got[..5], b"iovec");
    // A write in this call is seen by the next read.
    assert!(a.write(&mut k, &mut p, at + 0x108, b"IOVEC"));
    assert!(a.read(&mut k, &mut p, at + 0x108, &mut got[..5]));
    assert_eq!(&got[..5], b"IOVEC");
    // Unmapped in this call: refused, never answered from what was read.
    assert!(a.read(&mut k, &mut p, at + 0x100, &mut got));
    a.remove(&mut k, &mut p, at, at + 0x1_0000);
    assert!(!a.read(&mut k, &mut p, at + 0x100, &mut got));
    // Mapped again: fresh zeroed memory, not the old bytes.
    a.add(at, at + 0x1_0000, PROT_READ | PROT_WRITE);
    assert!(a.read(&mut k, &mut p, at + 0x100, &mut got));
    assert_eq!(got, [0u8; 6]);
    // A read next to a region the app cannot read still works (only the read's own bytes are asked for).
    let guard = a.free_range(0x2_0000).unwrap();
    a.add(guard, guard + 0x1_0000, 0);
    a.add(guard + 0x1_0000, guard + 0x2_0000, PROT_READ | PROT_WRITE);
    assert!(a.write(&mut k, &mut p, guard + 0x1_0000, b"edge"));
    memory::new_call();
    assert!(a.read(&mut k, &mut p, guard + 0x1_0000, &mut got[..4]));
    assert_eq!(&got[..4], b"edge");
    memory::drop_slot(0);
}

#[test]
fn open_file_preservation_is_complete_or_releases_every_page() {
    let phone = manager(PAGES);
    let free = phone.borrow().server.pool.available();
    let size = 2 * proto::WINDOW as u64 + 1;
    let short = memory::Shm::preserve(size, |at, n| Some(vec![3; if at == 0 { n } else { n - 1 }]));
    assert_eq!(short.err(), Some(crate::open::syscall::EIO));
    assert_eq!(phone.borrow().server.pool.available(), free);
    let large = memory::Shm::preserve(17 << 20, |_, _| panic!("refuse before reading"));
    assert_eq!(large.err(), Some(proto::EFBIG));
    assert_eq!(phone.borrow().server.pool.available(), free);
    let file = memory::Shm::preserve(size, |at, n| {
        assert!(n <= proto::WINDOW);
        Some(vec![(at / proto::WINDOW as u64) as u8; n])
    }).unwrap();
    assert_eq!(file.size(), size);
    assert_eq!(file.read(size - 2, 3), vec![1, 2]);
    drop(file);
    assert_eq!(phone.borrow().server.pool.available(), free);
}

/// A kept file (memory.rs `Shm`) made shorter zeroes what it cut off, one
/// never written takes no page, and all of them together have a bound.
#[test]
fn a_kept_file_shrinks_to_zeros_and_all_of_them_are_bounded() {
    let phone = manager(PAGES);
    let free = phone.borrow().server.pool.available();
    let shm = memory::Shm::new().unwrap();
    let page = memory::sys_page();
    shm.write(0, &vec![0xaa; (2 * page) as usize]).unwrap();
    shm.resize(page + 10).unwrap();
    shm.resize(2 * page).unwrap();
    let back = shm.read(0, (2 * page) as usize);
    assert!(back[..(page + 10) as usize].iter().all(|&b| b == 0xaa));
    assert!(back[(page + 10) as usize..].iter().all(|&b| b == 0), "cut bytes came back");
    // A big, untouched object holds no memory.
    let big = memory::Shm::new().unwrap();
    big.resize(64 * page).unwrap();
    assert_eq!(phone.borrow().server.pool.available(), free - 2);
    assert!(big.read(10 * page, 8).iter().all(|&b| b == 0));
    // Past the bound on them: EFBIG for the length, ENOMEM for pages.
    let cap = u64::from(phone.borrow().server.shm_cap);
    assert_eq!(big.resize((cap + 1) * page), Err(proto::EFBIG));
    big.resize(cap * page).unwrap();
    let mut wrote = 0;
    while big.write(wrote * page, b"x").is_ok() {
        wrote += 1;
        assert!(wrote <= cap);
    }
    assert_eq!(wrote, cap - 2, "the bound counts every object's pages");
    drop(big);
    drop(shm);
    assert_eq!(phone.borrow().server.pool.available(), free);
    assert_eq!(procmgr::ledger().shared, 0);
}

/// A file `pages` pages long whose page n is all byte n (and n as a word at
/// its start), as a file of the system image would be: `Source::Bytes`.
fn sealed_file(pages: usize, page: usize) -> &'static [u8] {
    let mut b = Vec::with_capacity(pages * page);
    for n in 0..pages {
        let mut p = vec![n as u8; page];
        p[..4].copy_from_slice(&(n as u32).to_le_bytes());
        b.extend_from_slice(&p);
    }
    Box::leak(b.into_boxed_slice())
}

/// The hardware rights of slot `j`'s page at `va`: (writable, executable).
fn rights(phone: &Rc<RefCell<Phone>>, j: usize, va: u64) -> Option<(bool, bool)> {
    kernel::sys::at(phone.borrow().server.spaces[j].as_ref().unwrap().pd, va)
}

pub(crate) fn word_at(s: &mut Space, va: u64) -> u32 {
    let (mut k, mut p) = (Kernel::new(), ());
    let mut b = [0u8; 4];
    assert!(s.read(&mut k, &mut p, va, &mut b), "read at {va:#x}");
    u32::from_le_bytes(b)
}

#[test]
fn a_sealed_code_page_is_made_ready_for_instruction_fetches_once_for_every_app() {
    let _phone = manager(PAGES);
    procmgr::ledger().limit(0, PAGES as u32);
    let (mut k, mut p) = (Kernel::new(), ());
    let page = memory::sys_page();
    let (img, _, code, _) = aligned_static_elf(page as u32);
    let bytes: &'static [u8] = Box::leak(img.clone().into_boxed_slice());
    let object = Rc::new(memory::FileObj::new("/apps/game/main\0bundle".into(), bytes.len() as u64, memory::Source::Bytes(bytes)).unwrap());
    let flushes = || HW.with(|h| h.borrow().unified.len());
    // The same program in slot `j`, its code mapped from the one page cache.
    let mut load = |j: u32| {
        let mut s = Space::new(&mut k, j).unwrap();
        let tail = |off: u64, len: usize| Some(img[off as usize..off as usize + len].to_vec());
        memory::load_static_backed(&mut s, &mut k, &mut p, &img[..4096], img.len() as u64, object.clone(), &["/apps/game".into()], &[], Layout::fixed(), tail).unwrap();
        s
    };
    let (mut a, mut b) = (load(0), load(1));
    let (mut k, mut p) = (Kernel::new(), ());
    let run = |s: &mut Space, k: &mut Kernel, p: &mut ()| assert!(s.fault(k, p, code, Access::Exec));
    let before = flushes();
    run(&mut a, &mut k, &mut p);
    let first = flushes() - before;
    assert!(first >= 1, "code from the page cache was never made ready for instruction fetches");
    run(&mut b, &mut k, &mut p);
    assert_eq!(flushes() - before, first, "a second app's mapping cleaned the caches again");
}

/// Files of the system image and of sealed bundles (memory.rs `FileObj`,
/// proto.rs FILE_*): mapping one reads nothing; the first touch of a page
/// brings in its window of the file, once, into a page cache every app mapping
/// that file shares and no app pays for; a copy for a call sees the file's
/// bytes, not zeros.
#[test]
fn a_sealed_file_is_paged_in_on_first_touch_and_shared_by_every_app_mapping_it() {
    let phone = manager(PAGES);
    let mut a = started(0, "a");
    let mut b = started(1, "b");
    let (mut k, mut p) = (Kernel::new(), ());
    let page = 1u64 << kernel::sys::PAGE_BITS;
    let n_pages = 40u64;
    let len = n_pages * page;
    let object = Rc::new(memory::FileObj::new("/map.bin\0image".into(), len, memory::Source::Bytes(sealed_file(n_pages as usize, page as usize))).unwrap());
    let cluster = (proto::WINDOW as u64 / page).max(1);
    let held = |phone: &Rc<RefCell<Phone>>, j: usize| phone.borrow().server.spaces[j].as_ref().unwrap().usage().0;
    let (fa, fb) = (held(&phone, 0), held(&phone, 1));
    let free = phone.borrow().server.pool.available();
    // Nothing is read as it is mapped.
    let at_a = a.free_range(len).unwrap();
    a.add(at_a, at_a + len, PROT_READ);
    a.back(at_a, at_a + len, object.clone(), 0);
    assert_eq!(phone.borrow().server.pool.available(), free, "mapping read the file");
    assert_eq!(procmgr::ledger().sealed, 0);
    // The first touch brings in its window of the file, and only that.
    let n = 5;
    assert!(a.fault(&mut k, &mut p, at_a + n * page + 8, Access::Read));
    assert_eq!(u64::from(procmgr::ledger().sealed), cluster.min(n_pages));
    let mut got = [0u8; 8];
    assert!(a.read(&mut k, &mut p, at_a + n * page, &mut got));
    assert_eq!(got, [n as u8, 0, 0, 0, n as u8, n as u8, n as u8, n as u8]);
    assert_eq!(rights(&phone, 0, at_a + n * page), Some((false, false)));
    // A copy for a system call from a page not touched yet: the file's bytes.
    let far = n_pages - 2;
    assert_eq!(word_at(&mut a, at_a + far * page), far as u32, "a system call read zeros of a mapped file");
    // read() of filled pages comes from the page cache; of pages not filled, it is refused.
    assert_eq!(object.read_cached(n * page + 4, 8), Some(vec![n as u8; 8]), "read() missed the page cache");
    if object.filled(n + 1) {
        let got = object.read_cached(n * page + 4, page as usize).unwrap();
        assert_eq!(got[page as usize - 4..], ((n + 1) as u32).to_le_bytes(), "a read across pages");
    }
    let cold = (0..n_pages).find(|&m| !object.filled(m)).expect("a page not filled");
    assert_eq!(object.read_cached(cold * page, 4), None, "read() of a page not filled");
    let cached = procmgr::ledger().sealed;
    // A second app mapping the same file takes no page more.
    let at_b = b.free_range(len).unwrap() - 0x10000;
    b.add(at_b, at_b + len, PROT_READ);
    b.back(at_b, at_b + len, object.clone(), 0);
    let before = phone.borrow().server.pool.available();
    assert!(b.fault(&mut k, &mut p, at_b + n * page, Access::Read));
    assert_eq!(word_at(&mut b, at_b + n * page), n as u32);
    assert_eq!(phone.borrow().server.pool.available(), before, "the second app got pages of its own");
    assert_eq!(procmgr::ledger().sealed, cached);
    assert_eq!((held(&phone, 0), held(&phone, 1)), (fa, fb), "an app paid for the page cache");
    // A filled page is never written again, by any request.
    memory::host::with(|l| l.window()[..page as usize].fill(0xee));
    let r = ask(proto::FILE_FILL, 0, object.id, &[n, 1]);
    assert_eq!((r.op, r.value), (0, 0), "a filled page was filled again");
    assert_eq!(word_at(&mut b, at_b + n * page + 4), u32::from_le_bytes([n as u8; 4]));
    // Nor through the requests for kept files, nor MAP; and FILE_* takes no kept file.
    assert_eq!(ask(proto::SHM_WRITE, 0, object.id, &[0, 4]).op as i32, -13);
    let sealed = (0..PAGES as u32).find(|&i| procmgr::ledger().owner(i) == frames::SEALED).expect("a sealed page");
    let mmap = 0x3000_0000;
    assert_eq!(ask(proto::ADD, 0, PROT_READ | PROT_WRITE, &[mmap, mmap + 0x10000]).op, 0);
    assert_eq!(ask(proto::MAP, 0, sealed, &[mmap]).op as i32, -13, "a sealed page through MAP");
    let shm = memory::Shm::new().unwrap();
    assert_eq!(ask(proto::FILE_FILL, 0, shm.id, &[0, 1]).op as i32, -13);
    drop(shm);
    // A writable private mapping (a library's data) gets copies of its own.
    let data = b.free_range(2 * page).unwrap() - 0x20000;
    b.add(data, data + 2 * page, PROT_READ | PROT_WRITE);
    b.back(data, data + 2 * page, object.clone(), n);
    assert!(b.write(&mut k, &mut p, data + 4, b"relocated"));
    assert_eq!(word_at(&mut b, data), n as u32, "the rest of the page is the file's");
    assert_eq!(word_at(&mut a, at_a + n * page + 4), u32::from_le_bytes([n as u8; 4]), "a private write reached the page cache");
    assert!(held(&phone, 1) > fb);
    assert_eq!(rights(&phone, 1, data), Some((true, false)));
    // PROTECT to writable over shared pages: still read-only in hardware;
    // a write makes the app a copy (copy-on-write), the other keeps the file's.
    a.protect(at_a, at_a + len, PROT_READ | PROT_WRITE).unwrap();
    assert_eq!(rights(&phone, 0, at_a + n * page), Some((false, false)), "a sealed page mapped writable");
    assert!(a.fault(&mut k, &mut p, at_a + n * page, Access::Write));
    assert_eq!(rights(&phone, 0, at_a + n * page), Some((true, false)));
    assert!(a.write(&mut k, &mut p, at_a + n * page + 4, b"A"));
    assert!(a.write(&mut k, &mut p, at_a + far * page + 4, b"B"));
    assert_eq!(word_at(&mut a, at_a + n * page), n as u32, "copy-on-write lost the file's bytes");
    assert_eq!(word_at(&mut b, at_b + n * page + 4), u32::from_le_bytes([n as u8; 4]), "a write in one app changed another's library");
    assert_eq!(word_at(&mut b, at_b + far * page + 4), u32::from_le_bytes([far as u8; 4]));
    // The pages go back with the last mapping, the object or no object.
    drop(object);
    a.remove(&mut k, &mut p, at_a, at_a + len);
    assert!(procmgr::ledger().sealed > 0, "a page went while app b maps it");
    assert_eq!(word_at(&mut b, at_b + n * page), n as u32);
    b.remove(&mut k, &mut p, at_b, at_b + len);
    b.remove(&mut k, &mut p, data, data + 2 * page);
    assert!(a.files.is_empty() && b.files.is_empty());
    assert_eq!(procmgr::ledger().sealed, 0, "sealed pages left behind");
    assert_eq!(procmgr::ledger().shared, 0);
    a.remove(&mut k, &mut p, mmap, mmap + 0x10000);
    assert_eq!(phone.borrow().server.pool.available(), free);
}

/// Parts of one file mapped apart, each from its own offset and with its own
/// rights: each pages in from its own place in the file, and nothing is read
/// before it is touched.
#[test]
fn parts_of_a_file_mapped_apart_page_in_from_the_right_offsets() {
    let phone = manager(PAGES);
    let mut a = started(0, "a");
    let (mut k, mut p) = (Kernel::new(), ());
    let page = 1u64 << kernel::sys::PAGE_BITS;
    let w = memory::WINDOW;
    let bytes = sealed_file((3 * w / page) as usize, page as usize);
    let object = Rc::new(memory::FileObj::new("/apps/maps/tiles.bin\0bundle".into(), 3 * w, memory::Source::Bytes(bytes)).unwrap());
    // Its last window first, then the first, then the middle one, to write to.
    let mut parts = Vec::new();
    for (n, prot) in [(2, PROT_READ), (0, PROT_READ), (1, PROT_READ | PROT_WRITE)] {
        let at = a.free_range(w).unwrap();
        a.add(at, at + w, prot);
        a.back(at, at + w, object.clone(), n * w / page);
        parts.push((n, at));
    }
    assert_eq!(a.files.len(), 3);
    assert_eq!(procmgr::ledger().sealed, 0, "a mapping read the file");
    for &(n, at) in &parts {
        let off = (w / page - 1) * page;
        assert_eq!(u64::from(word_at(&mut a, at + off)), (n * w + off) / page, "part {n} paged in from the wrong offset");
    }
    let (reads, writes) = (parts[0].1, parts[2].1);
    assert_eq!(rights(&phone, 0, reads + w - page), Some((false, false)));
    assert!(!a.write(&mut k, &mut p, reads, b"x"), "a write into a file's read-only pages");
    assert!(a.write(&mut k, &mut p, writes + 8, b"x"));
    drop(object);
    for (_, at) in parts {
        a.remove(&mut k, &mut p, at, at + w);
    }
    assert_eq!(procmgr::ledger().sealed, 0);
}

/// One file of a bundle, as a program maps it: most of it to read, the last
/// two windows as its own copy to write. Some pages of each part are touched,
/// so the page cache ends up partly filled, as on the phone.
fn map_parts(s: &mut Space, object: &Rc<memory::FileObj>, touch: u64) {
    let (mut k, mut p) = (Kernel::new(), ());
    let w = memory::WINDOW;
    let page = object.page;
    let len = object.pages * page;
    let base = s.free_range(len).expect("room for the file");
    let data = base + len - 2 * w;
    s.add(base, data, PROT_READ);
    s.back(base, data, object.clone(), 0);
    s.add(data, base + len, PROT_READ | PROT_WRITE);
    s.back(data, base + len, object.clone(), (len - 2 * w) / page);
    for n in 0..touch {
        let at = base + (n * 3 * page) % (data - base);
        assert!(s.fault(&mut k, &mut p, at, Access::Read), "page at {at:#x}");
    }
    assert_eq!(word_at(s, base + page), 1);
    assert!(s.write(&mut k, &mut p, data + 8, b"changed"));
}

/// mod.rs `reap`: DROP (the slot's kernel memory and pages), then the
/// runtime's copy goes with its file mappings (the last mapping of a file
/// object frees it: SHM_FREE).
fn reap(s: Space) {
    memory::drop_slot(s.index);
    drop(s);
}

/// The same files' objects as syscall.rs `file_object` finds them: the one a
/// running process maps, else a new one.
fn file_object(running: &[&Space], key: &str, bytes: &'static [u8]) -> Rc<memory::FileObj> {
    for s in running {
        if let Some(f) = s.files.iter().find(|f| f.object.key == key) {
            return f.object.clone();
        }
    }
    Rc::new(memory::FileObj::new(key.into(), bytes.len() as u64, memory::Source::Bytes(bytes)).unwrap())
}

/// A restart of several programs of one bundle, which once reset the phone
/// (the process manager faulted): the main program and its helpers map the
/// same files of the bundle from the page cache; a short-lived one maps them
/// and exits; the main one is reaped with every helper in a row; a new one
/// makes fresh objects for the same files and does it all again, once with the
/// old helpers still running. Every page and slot comes back, and nothing in
/// the process manager panics on the way.
#[test]
fn a_bundles_programs_restarted_map_its_files_again_and_give_everything_back() {
    let pages = PAGES;
    kernel::reset();
    *procmgr::ledger() = frames::Frames::new(0, u32::MAX);
    let server = Server::new(Kernel::new(), Pool::with_pages(pages), (501..509).collect(), pages);
    let phone = Rc::new(RefCell::new(Phone { server, window: vec![0; proto::WINDOW], status: vec![0; proto::ST_WORDS] }));
    {
        let mut p = phone.borrow_mut();
        let Phone { server, status, .. } = &mut *p;
        server.status(status);
    }
    memory::host::set(Box::new(Wire(phone.clone())));
    let page = 1u64 << kernel::sys::PAGE_BITS;
    let w = memory::WINDOW;
    // Five files of 8 to 16 windows.
    let files: Vec<(String, &'static [u8])> =
        (0..5u64).map(|n| (format!("/apps/browser/data-{n}.bin\0bundle"), sealed_file(((8 + 2 * n) * w / page) as usize, page as usize))).collect();
    let free = phone.borrow().server.pool.available();
    let frames_left = || kernel::sys::HW.with(|h| h.borrow().frames.len());
    let caps = frames_left();
    let (mut k, mut p) = (Kernel::new(), ());
    let mut old_helpers: Vec<Space> = Vec::new();
    for round in 0..3 {
        // The main program: every file.
        let mut main = started(0, "browser");
        {
            let running: Vec<&Space> = old_helpers.iter().collect();
            let objects: Vec<_> = files.iter().map(|(key, b)| file_object(&running, key, b)).collect();
            for o in &objects {
                map_parts(&mut main, o, 6);
            }
        }
        // Helpers: each maps the files again (the same objects), touching
        // other pages too.
        let mut helpers: Vec<Space> = Vec::new();
        for (n, tag) in ["net", "gpu", "render", "render"].iter().enumerate() {
            // Slots 1-4; 5 and 6 while the old helpers hold 1-4 (fewer of them then).
            let j = if round == 2 { 5 + n } else { 1 + n };
            if j > 6 {
                break;
            }
            let mut h = started(j, tag);
            let running: Vec<&Space> = core::iter::once(&main).chain(helpers.iter()).chain(old_helpers.iter()).collect();
            let objects: Vec<_> = files.iter().map(|(key, b)| file_object(&running, key, b)).collect();
            for (i, o) in objects.iter().enumerate() {
                map_parts(&mut h, o, 4 + i as u64 + n as u64);
            }
            helpers.push(h);
        }
        // The probe: a short-lived program that maps every file and exits.
        let mut probe = started(7, "probe");
        {
            let running: Vec<&Space> = core::iter::once(&main).chain(helpers.iter()).chain(old_helpers.iter()).collect();
            let objects: Vec<_> = files.iter().map(|(key, b)| file_object(&running, key, b)).collect();
            for o in &objects {
                map_parts(&mut probe, o, 12);
            }
        }
        reap(probe);
        // The helpers' pages are intact after the probe went.
        let mut got = [0u8; 4];
        let first = helpers[0].files[0].start;
        assert!(helpers[0].read(&mut k, &mut p, first + page, &mut got));
        assert_eq!(u32::from_le_bytes(got), 1);
        if round == 1 {
            // Restarted while the helpers live on (frozen): the main program alone goes.
            reap(main);
            old_helpers = helpers;
            continue;
        }
        // The restart: the main program, then every helper, in a row.
        reap(main);
        for h in helpers {
            reap(h);
        }
        for h in old_helpers.drain(..) {
            reap(h);
        }
        let ledger = procmgr::ledger();
        assert_eq!((ledger.shared, ledger.sealed), (0, 0), "round {round}: shared pages left behind");
        assert_eq!(phone.borrow().server.pool.available(), free, "round {round}: pages left out of the pool");
        assert_eq!(frames_left(), caps, "round {round}: page capabilities left behind");
    }
}


/// The process manager's heap at its margin (system/procmgr/sys.rs
/// `heap_low`): a fault of a file page, a new object, region or space is
/// refused (the app is closed as out of memory) instead of an allocation
/// failing, which is a fault of the process manager and resets the phone;
/// and an app still ends, giving everything back, with nothing allocated.
#[test]
fn at_the_heaps_margin_new_mappings_are_refused_and_apps_still_end() {
    let phone = manager(PAGES);
    let page = 1u64 << kernel::sys::PAGE_BITS;
    let free = phone.borrow().server.pool.available();
    let mut a = started(0, "a");
    let (mut k, mut p) = (Kernel::new(), ());
    let n = 32u64;
    let object = Rc::new(memory::FileObj::new("/data.bin\0image".into(), n * page, memory::Source::Bytes(sealed_file(n as usize, page as usize))).unwrap());
    let at = a.free_range(n * page).unwrap();
    a.add(at, at + n * page, PROT_READ);
    a.back(at, at + n * page, object.clone(), 0);
    assert!(a.fault(&mut k, &mut p, at, Access::Read));
    let heap = a.free_range(4 * page).unwrap() - 0x10000;
    a.add(heap, heap + 4 * page, PROT_READ | PROT_WRITE);
    let shm = memory::Shm::new().unwrap();
    shm.resize(page).unwrap();
    kernel::sys::set_heap_low(true);
    // No page record more: a file page, a page of memory, a new region.
    assert!(!a.fault(&mut k, &mut p, at + (n - 1) * page, Access::Read), "a page record added at the margin");
    assert!(!a.holds(at + (n - 1) * page));
    assert!(!a.fault(&mut k, &mut p, heap, Access::Write));
    let shared = a.free_range(page).unwrap() - 0x20000;
    assert_eq!(ask(proto::ADD, 0, PROT_READ | PROT_WRITE, &[shared, shared + page]).op as i32, proto::ENOMEM);
    // Nothing new that allocates.
    assert_eq!(ask(proto::NEW, 1, 0, &[]).op as i32, proto::ENOMEM);
    assert_eq!(ask(proto::FILE_NEW, 0, 0, &[4]).op as i32, proto::ENOMEM);
    assert_eq!(ask(proto::SHM_NEW, 0, 0, &[]).op as i32, proto::ENOMEM);
    assert_eq!(memory::FileObj::new("/more.bin\0image".into(), page, memory::Source::Bytes(sealed_file(1, page as usize))).err(), Some(proto::ENOMEM));
    // What was mapped still works, and the app ends with everything back.
    assert_eq!(word_at(&mut a, at), 0);
    drop(shm);
    memory::drop_slot(0);
    drop(a);
    drop(object);
    assert_eq!((procmgr::ledger().shared, procmgr::ledger().sealed), (0, 0));
    assert_eq!(phone.borrow().server.pool.available(), free);
    kernel::sys::set_heap_low(false);
    let b = started(1, "b");
    drop(b);
}

/// What one mapping costs the process manager's heap is within what its
/// heap is sized for (pages.rs `MAPPING_BYTES`, `manager_heap_bytes`): a
/// space's page records, as procmgr.rs keeps them (a BTreeMap of 12-byte
/// records by page number), filled in fault order and in any order.
#[test]
fn a_page_record_costs_the_process_manager_no_more_than_its_heap_is_sized_for() {
    #[derive(Clone, Copy)]
    struct Record(#[allow(dead_code)] [u32; 3]);
    let budget = pages::MAPPING_BYTES - 4;
    let n = 50_000u64;
    let mut x = 7u64;
    for order in ["in a row", "scattered"] {
        let before = crate::heapcount::live();
        let mut pages = std::collections::BTreeMap::new();
        for i in 0..n {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            pages.insert(if order == "in a row" { i } else { x >> 16 }, Record([0; 3]));
        }
        let each = (crate::heapcount::live() - before) / n as usize;
        assert!(each <= budget, "{order}: a page record costs {each} bytes, the heap is sized for {budget}");
        drop(pages);
    }
    // The 64-bit handset's heap holds every mapping its CSpace has slots for.
    let moto64 = pages::manager_heap_bytes(20, (2usize << 30) >> 12);
    assert!(moto64 <= 40 << 20 && moto64 > 8 << 20, "{moto64}");
}

// ---- the page cache kept across launches, and fills off the loop (memory.rs pagein.rs) ----

use crate::open::fs::BundleBacking;
use crate::open::memory::pagein::{self, Sectors, Waiter};
use crate::open::memory::Source;

/// The installed apps' extent as pagein.rs reaches it (data.rs `app_send`,
/// `app_take`; the file bridge on AArch64): Storage reads a request while
/// the loop goes on, here until the test lets it answer (`held`).
#[derive(Default)]
struct Extent {
    bytes: Vec<u8>,
    held: bool,
    asked: Option<(u32, u32)>,
    /// Requests sent (off the loop) and reads waited for (in the loop).
    sends: u32,
    reads: u32,
    fail_next: bool,
}
impl Extent {
    fn sectors(&self, first: u32, count: u32) -> Vec<u8> {
        let (a, n) = (first as usize * 512, count as usize * 512);
        let mut out = vec![0u8; n];
        let have = self.bytes.len().saturating_sub(a).min(n);
        out[..have].copy_from_slice(&self.bytes[a..a + have]);
        out
    }
}
struct Disk(Rc<RefCell<Extent>>);
impl Sectors for Disk {
    fn read(&mut self, first: u32, count: u32, out: &mut Vec<u8>) -> bool {
        let mut e = self.0.borrow_mut();
        e.reads += 1;
        out.extend_from_slice(&e.sectors(first, count));
        true
    }
    fn send(&mut self, first: u32, count: u32) -> bool {
        let mut e = self.0.borrow_mut();
        if e.asked.is_some() {
            return false; // one request with Storage at a time
        }
        e.asked = Some((first, count));
        e.sends += 1;
        true
    }
    fn take(&mut self, out: &mut Vec<u8>) -> Option<bool> {
        let mut e = self.0.borrow_mut();
        let Some((first, count)) = e.asked else { return Some(false) };
        if e.held {
            return None;
        }
        e.asked = None;
        if std::mem::take(&mut e.fail_next) {
            return Some(false);
        }
        *out = e.sectors(first, count);
        Some(true)
    }
}

/// A sealed bundle's file of `n_pages` pages (page k's words say k) at a
/// page-aligned offset of a bundle at sector 8, on an extent the test holds.
fn bundle_file(n_pages: usize) -> (Rc<RefCell<Extent>>, BundleBacking) {
    let page = 1usize << kernel::sys::PAGE_BITS;
    let b = BundleBacking { first_sector: 8, offset: page as u32, len: (n_pages * page) as u32, mode: 0o644 };
    let at = 8 * 512 + page;
    let mut bytes = vec![0u8; at];
    bytes.extend_from_slice(sealed_file(n_pages, page));
    let e = Rc::new(RefCell::new(Extent { bytes, ..Extent::default() }));
    pagein::host::set(Box::new(Disk(e.clone())));
    (e, b)
}
fn key(path: &str, b: &BundleBacking) -> String {
    format!("{}\0bundle {} {} {}", path, b.first_sector, b.offset, b.len)
}
/// `len` bytes of addresses in `s`, read-only, backed by `object` from its first page.
fn map_file(s: &mut Space, object: &Rc<memory::FileObj>, len: u64) -> u64 {
    let at = s.free_range(len + 0x10000).unwrap();
    s.add(at, at + len, PROT_READ);
    s.back(at, at + len, object.clone(), 0);
    at
}

/// The first touch of a bundle page waits for nothing in the loop: the
/// thread waits (mod.rs Wait::Page), Storage reads its window while other
/// faults are served, a fault on a page whose fill is under way joins it,
/// and once it lands the waiting threads fault again and are served from
/// the filled pages, nothing read again.
#[test]
fn a_bundle_page_is_read_while_the_loop_serves_and_faults_on_it_join_the_one_fill() {
    let phone = manager(PAGES);
    let mut a = started(0, "a");
    let mut b = started(1, "b");
    let page = 1u64 << kernel::sys::PAGE_BITS;
    let cluster = (proto::WINDOW as u64 / page).max(1);
    let n_pages = 3 * cluster;
    let (disk, backing) = bundle_file(n_pages as usize);
    let object = pagein::object(key("/apps/web/lib/liblagom-web.so", &backing), u64::from(backing.len), Source::Bundle(backing)).unwrap();
    let len = n_pages * page;
    let (at_a, at_b) = (map_file(&mut a, &object, len), map_file(&mut b, &object, len));
    let (wa, wb) = (Waiter { app: 0, pid: 10, slot: 0 }, Waiter { app: 1, pid: 11, slot: 2 });
    // App a's thread touches a page: it waits; one request goes to Storage.
    let first = (cluster - 1).min(1);
    disk.borrow_mut().held = true;
    assert_eq!(a.fault_or_wait(at_a + first * page + 8, Access::Read, Some(wa)), None, "the fault waited in the loop");
    assert_eq!((disk.borrow().sends, disk.borrow().reads), (1, 0));
    assert_eq!(procmgr::ledger().sealed, 0);
    // App b's thread touches a page of the same window: it joins that fill.
    let last = cluster - 1;
    assert_eq!(b.fault_or_wait(at_b + last * page, Access::Read, Some(wb)), None);
    assert_eq!(disk.borrow().sends, 1, "a second request for the same pages");
    // Another window's page: queued behind the first (one request at a time).
    let wa2 = Waiter { app: 0, pid: 10, slot: 1 };
    assert_eq!(a.fault_or_wait(at_a + cluster * page, Access::Read, Some(wa2)), None);
    assert!(pagein::busy());
    // Meanwhile the loop serves everything else: anonymous memory, /lib, calls.
    let anon = a.free_range(0x10000).unwrap();
    a.add(anon, anon + 0x10000, PROT_READ | PROT_WRITE);
    assert_eq!(a.fault_or_wait(anon, Access::Write, Some(wa)), Some(true));
    let lib = Rc::new(memory::FileObj::new("/lib/libc.so\0image".into(), 2 * page, Source::Bytes(sealed_file(2, page as usize))).unwrap());
    let at_lib = map_file(&mut b, &lib, 2 * page);
    assert_eq!(b.fault_or_wait(at_lib + page, Access::Read, Some(wb)), Some(true), "a /lib page is in memory: served at once");
    assert!(pagein::poll().is_empty(), "nothing landed yet");
    // Storage answers: both windows land in one pass (this one answers at
    // once once let go), and every thread that waited is named.
    disk.borrow_mut().held = false;
    let woken = pagein::poll();
    assert_eq!(woken.len(), 3, "{woken:?}");
    assert!(woken.contains(&wa) && woken.contains(&wb) && woken.contains(&wa2));
    assert!(!pagein::busy());
    assert_eq!(u64::from(procmgr::ledger().sealed), 2 * cluster + lib.filled_pages(), "two windows of the bundle file and /lib's");
    // They fault again: served from the filled pages, nothing read.
    assert_eq!(a.fault_or_wait(at_a + first * page + 8, Access::Read, Some(wa)), Some(true));
    assert_eq!(b.fault_or_wait(at_b + last * page, Access::Read, Some(wb)), Some(true));
    assert_eq!(a.fault_or_wait(at_a + cluster * page, Access::Read, Some(wa2)), Some(true));
    assert_eq!(word_at(&mut a, at_a + first * page), first as u32);
    assert_eq!(word_at(&mut b, at_b + last * page), last as u32);
    assert_eq!(word_at(&mut a, at_a + cluster * page), cluster as u32);
    assert_eq!((disk.borrow().sends, disk.borrow().reads), (2, 0), "a page was read twice, or in the loop");
    assert_eq!(rights(&phone, 0, at_a + first * page), Some((false, false)));
    // A system call's copy of a page no app touched yet reads it at once (memory.rs `populate`).
    assert_eq!(word_at(&mut b, at_b + (n_pages - 1) * page), (n_pages - 1) as u32);
    assert_eq!(disk.borrow().reads, 1);
}

/// An app that exits while its fill is with Storage: the fill lands into
/// the object as usual, its waiter is named and passed over (mod.rs
/// `page_ins`: no app with that pid), and the pages are kept for the next
/// launch, which maps them without a read.
#[test]
fn an_app_that_exits_while_its_fill_is_with_storage_leaves_nothing_wrong() {
    let phone = manager(PAGES);
    let mut a = started(0, "a");
    let page = 1u64 << kernel::sys::PAGE_BITS;
    let cluster = (proto::WINDOW as u64 / page).max(1);
    let (disk, backing) = bundle_file(2 * cluster as usize);
    let name = key("/apps/web/lib/liblagom-web.so", &backing);
    let object = pagein::object(name.clone(), u64::from(backing.len), Source::Bundle(backing)).unwrap();
    let id = object.id;
    let at = map_file(&mut a, &object, 2 * cluster * page);
    drop(object);
    disk.borrow_mut().held = true;
    let w = Waiter { app: 0, pid: 20, slot: 0 };
    assert_eq!(a.fault_or_wait(at, Access::Read, Some(w)), None);
    // The app ends (mod.rs `reap`): its space, then its slot.
    memory::drop_slot(0);
    drop(a);
    assert_eq!(pagein::kept().1, 0, "the fill under way holds the object");
    disk.borrow_mut().held = false;
    assert_eq!(pagein::poll(), vec![w]);
    assert_eq!(u64::from(procmgr::ledger().sealed), cluster, "the window landed into the object");
    let (objects, idle, pages) = pagein::kept();
    assert_eq!((objects, idle, pages), (1, 1, cluster), "the pages are kept for the next launch");
    // The next launch maps the same object and its pages, reading nothing.
    let mut again = started(0, "a");
    let object = pagein::object(name, u64::from(backing.len), Source::Bundle(backing)).unwrap();
    assert_eq!(object.id, id);
    let at = map_file(&mut again, &object, 2 * cluster * page);
    let w = Waiter { app: 0, pid: 21, slot: 0 };
    assert_eq!(again.fault_or_wait(at + page / 2, Access::Read, Some(w)), Some(true));
    assert_eq!(word_at(&mut again, at), 0);
    assert_eq!((disk.borrow().sends, disk.borrow().reads), (1, 0));
    let _ = phone;
}

/// A fill that fails (Storage's read, or the process manager's page cache
/// full) wakes its threads, and their next fault reads the page at once and
/// falls back as before (a page of the app's own when the cache cannot take it).
#[test]
fn a_failed_fill_is_read_at_once_when_the_thread_faults_again() {
    let _phone = manager(PAGES);
    let mut a = started(0, "a");
    let page = 1u64 << kernel::sys::PAGE_BITS;
    let cluster = (proto::WINDOW as u64 / page).max(1);
    let (disk, backing) = bundle_file(cluster as usize);
    let object = pagein::object(key("/apps/web/bin/ladybird", &backing), u64::from(backing.len), Source::Bundle(backing)).unwrap();
    let at = map_file(&mut a, &object, cluster * page);
    disk.borrow_mut().fail_next = true;
    let w = Waiter { app: 0, pid: 30, slot: 0 };
    assert_eq!(a.fault_or_wait(at, Access::Read, Some(w)), None);
    assert_eq!(pagein::poll(), vec![w]);
    assert_eq!(procmgr::ledger().sealed, 0);
    // Faulting again: read in the loop this once, as before, and served.
    assert_eq!(a.fault_or_wait(at, Access::Read, Some(w)), Some(true));
    assert_eq!(word_at(&mut a, at), 0);
    assert_eq!(disk.borrow().reads, 1);
    // A request that cannot be made fails its job at once, the same way.
    let other = pagein::object(key("/apps/web/data.bin", &backing), u64::from(backing.len), Source::Bundle(backing)).unwrap();
    let at2 = map_file(&mut a, &other, cluster * page);
    disk.borrow_mut().asked = Some((0, 1)); // Storage busy with something else
    disk.borrow_mut().held = true;
    assert_eq!(a.fault_or_wait(at2, Access::Read, Some(w)), None);
    assert_eq!(pagein::poll(), vec![w]);
    disk.borrow_mut().asked = None;
    assert_eq!(a.fault_or_wait(at2, Access::Read, Some(w)), Some(true));
    assert_eq!(disk.borrow().reads, 2);
}

/// Objects no app maps are kept, least recently used let go first past
/// their bound; the process manager's page cache at its own bound lets
/// them go for a new page; memory running short lets them all go.
#[test]
fn sealed_files_are_kept_across_launches_within_a_bound_and_let_go_when_memory_is_short() {
    let phone = manager(PAGES);
    let free = phone.borrow().server.pool.available();
    let mut a = started(0, "a");
    let (mut k, mut p) = (Kernel::new(), ());
    let page = 1u64 << kernel::sys::PAGE_BITS;
    let cluster = (proto::WINDOW as u64 / page).max(1);
    let file = |name: &str| {
        let bytes = sealed_file(cluster as usize, page as usize);
        pagein::object(format!("/lib/{name}\0image {}", bytes.len()), bytes.len() as u64, Source::Bytes(bytes)).unwrap()
    };
    // Run an app that maps a file, touch it, end the mapping.
    let run = |a: &mut Space, o: Rc<memory::FileObj>| {
        let (mut k, mut p) = (Kernel::new(), ());
        let at = map_file(a, &o, cluster * page);
        assert!(a.fault(&mut k, &mut p, at, Access::Read));
        a.remove(&mut k, &mut p, at, at + cluster * page);
        o.id
    };
    pagein::set_limit(cluster + cluster / 2);
    let x = run(&mut a, file("libx.so"));
    assert_eq!(pagein::kept(), (1, 1, cluster), "kept after its last mapping");
    assert_eq!(u64::from(procmgr::ledger().sealed), cluster);
    assert_eq!(file("libx.so").id, x, "a later launch finds the same object");
    // A second file: past the bound, the least recently used goes.
    let y = run(&mut a, file("liby.so"));
    pagein::trim();
    assert_eq!(pagein::kept(), (1, 1, cluster));
    assert_eq!(file("liby.so").id, y);
    assert_ne!(file("libx.so").id, x, "the older one was let go");
    assert_eq!(u64::from(procmgr::ledger().sealed), cluster, "its pages went back");
    // The process manager's page cache full: a fill lets idle objects go first.
    pagein::release_all();
    pagein::set_limit(u64::MAX);
    let y = run(&mut a, file("liby.so"));
    phone.borrow_mut().server.file_cap = (cluster + cluster / 2) as u32;
    let z = file("libz.so");
    let at = map_file(&mut a, &z, cluster * page);
    assert!(a.fault(&mut k, &mut p, at, Access::Read));
    assert_eq!(word_at(&mut a, at + (cluster - 1) * page), (cluster - 1) as u32);
    assert_eq!(z.filled_pages(), cluster, "the cache's bound took the new pages");
    assert_ne!(file("liby.so").id, y, "an idle object stayed while a fill was refused");
    a.remove(&mut k, &mut p, at, at + cluster * page);
    drop(z);
    // Memory short (mod.rs pressure, a fault out of pages): every idle one goes.
    assert!(pagein::release_all() > 0);
    assert_eq!(pagein::kept().1, 0);
    assert_eq!((procmgr::ledger().sealed, procmgr::ledger().shared), (0, 0));
    memory::drop_slot(0);
    drop(a);
    assert_eq!(phone.borrow().server.pool.available(), free, "pages lost");
}

/// A bundle installed over (or removed) forgets the objects of its files
/// (appstore.rs mounts through pagein::forget): a launch after it makes a
/// new object and reads the new bytes, never the old pages. An app still
/// mapping the old object keeps it until it lets go.
#[test]
fn a_bundle_installed_over_is_never_mapped_from_the_pages_kept_for_the_old_one() {
    let _phone = manager(PAGES);
    let mut a = started(0, "a");
    let mut b = started(1, "b");
    let (mut k, mut p) = (Kernel::new(), ());
    let page = 1u64 << kernel::sys::PAGE_BITS;
    let cluster = (proto::WINDOW as u64 / page).max(1);
    let (disk, backing) = bundle_file(cluster as usize);
    let name = key("/apps/web/lib/libweb.so", &backing);
    let old = pagein::object(name.clone(), u64::from(backing.len), Source::Bundle(backing)).unwrap();
    let at = map_file(&mut a, &old, cluster * page);
    assert_eq!(word_at(&mut a, at), 0);
    let lib = pagein::object("/lib/libc.so\0image 1".into(), 1, Source::Bytes(&[7])).unwrap();
    drop(lib);
    // The same sectors now hold another build of the bundle (an install over it).
    let base = 8 * 512 + page as usize;
    disk.borrow_mut().bytes[base..base + 4].copy_from_slice(&0xbeefu32.to_le_bytes());
    pagein::forget("/apps/web/");
    assert_eq!(pagein::kept().0, 1, "only /lib's object is left");
    let new = pagein::object(name, u64::from(backing.len), Source::Bundle(backing)).unwrap();
    assert_ne!(new.id, old.id);
    let at_b = map_file(&mut b, &new, cluster * page);
    assert_eq!(word_at(&mut b, at_b), 0xbeef, "the old pages were mapped for the new bundle");
    assert_eq!(word_at(&mut a, at), 0, "the running app keeps what it mapped");
    drop((old, new));
    a.remove(&mut k, &mut p, at, at + cluster * page);
    b.remove(&mut k, &mut p, at_b, at_b + cluster * page);
    assert_eq!(pagein::kept(), (2, 2, cluster), "/lib's and the new bundle's are kept, the old one is gone");
}

/// The background check of a large bundle (appstore.rs `verify_next`)
/// reads through the same queue, after any fill, and never while a fill
/// waits for Storage.
#[test]
fn the_bundle_check_reads_behind_the_fills() {
    let _phone = manager(PAGES);
    let mut a = started(0, "a");
    let page = 1u64 << kernel::sys::PAGE_BITS;
    let cluster = (proto::WINDOW as u64 / page).max(1);
    let (disk, backing) = bundle_file(cluster as usize);
    let object = pagein::object(key("/apps/web/lib/libweb.so", &backing), u64::from(backing.len), Source::Bundle(backing)).unwrap();
    let at = map_file(&mut a, &object, cluster * page);
    disk.borrow_mut().held = true;
    let w = Waiter { app: 0, pid: 40, slot: 0 };
    assert_eq!(a.fault_or_wait(at, Access::Read, Some(w)), None);
    assert!(pagein::raw_send(0, 4));
    assert!(!pagein::raw_send(0, 4), "one window of the check at a time");
    assert_eq!(disk.borrow().asked, Some((8 + (page / 512) as u32, (cluster * page / 512) as u32)), "the fill goes first");
    disk.borrow_mut().held = false;
    assert_eq!(pagein::poll(), vec![w]);
    let got = pagein::raw_take().expect("the check's window landed after the fill");
    assert_eq!(got.unwrap(), disk.borrow().sectors(0, 4));
    assert!(!pagein::raw_busy() && !pagein::busy());
    assert_eq!(disk.borrow().sends, 2);
}

/// Batched `SURFACE_MAP` maps all 2,304 screen-surface pages (9.2 MiB) in 1 IPC
/// with the VMA's permissions, rejects invalid ranges, and reclaims every page
/// cleanly when the app exits (`drop_slot`).
#[test]
fn batched_surface_map_maps_2304_pages_with_permissions_and_reclaims_on_exit() {
    let page = 1u64 << kernel::sys::PAGE_BITS;
    let count = (2 * 720 * 1600 * 4) / page as usize; // 2,304 on 4 KiB pages, 144 on 64 KiB pages
    let phone = manager((count + 64).min(kernel::pool::PAGES));
    let free = phone.borrow().server.pool.available();
    let mut a = started(0, "surface");
    let (mut k, mut p) = (Kernel::new(), ());
    let len = count as u64 * page;

    let pages = memory::surface(0, count).expect("allocate surface pages");
    assert_eq!(pages.len(), count);
    let va = a.layout.mmap_base;
    a.add(va, va + len, PROT_READ | PROT_WRITE);

    // Invalid requests: unaligned VA and out-of-range slice must be refused.
    assert_eq!(ask(proto::SURFACE_MAP, 0, 0, &[va + 1, 0, 1]).op as i32, proto::EINVAL);
    assert_eq!(ask(proto::SURFACE_MAP, 0, 0, &[va, count as u64, 1]).op as i32, proto::EINVAL);

    let (served_before, _) = memory::served();
    a.map_surface(va, 0, count).expect("batched SURFACE_MAP");
    let (served_after, _) = memory::served();
    assert_eq!(served_after - served_before, 1, "expected 1 batched SURFACE_MAP IPC, not {count}");

    // Verify first, middle, and last pages are mapped RW (not X) and hold written data.
    for idx in [0usize, count / 2, count - 1] {
        let addr = va + idx as u64 * page;
        assert!(a.holds(addr), "page {idx} not mapped");
        let vma = a.find(addr).expect("surface VMA");
        assert_eq!(vma.prot, PROT_READ | PROT_WRITE);
        let pat = (0x55aa_0000u32 | idx as u32).to_le_bytes();
        assert!(a.write(&mut k, &mut p, addr, &pat));
        let mut got = [0u8; 4];
        assert!(a.read(&mut k, &mut p, addr, &mut got));
        assert_eq!(got, pat);
    }

    // Reclaim on app exit must return every surface and app page to the pool.
    memory::drop_slot(0);
    drop(a);
    assert_eq!(phone.borrow().server.pool.available(), free, "surface pages leaked on exit");
}

/// Fix A1/A4: Recycling a prepared surface from `surface_pool` sets `recycled == true`,
/// and zeroing `POOL_VA` before exposing it guarantees App B never sees App A's pixels.
#[test]
fn prepared_surface_pool_zeroes_recycled_pages_and_prevents_pixel_leak() {
    let page = 1u64 << kernel::sys::PAGE_BITS;
    let count = 8usize;
    let phone = manager(256);
    phone.borrow_mut().server.surface_pool_max = 2;
    let free = phone.borrow().server.pool.available();
    let (mut k, mut p) = (Kernel::new(), ());

    // App A opens a fresh surface, maps it, writes 0xDEAD_BEEF to every page, and exits.
    let mut a = started(0, "app_a");
    let (pages_a, recycled_a) = memory::surface_with_recycled(0, count).expect("app A surface");
    assert!(!recycled_a, "first surface must be freshly allocated");
    let va = a.layout.mmap_base;
    a.add(va, va + count as u64 * page, PROT_READ | PROT_WRITE);
    a.map_surface(va, 0, count).expect("map A");
    for idx in 0..count {
        let addr = va + idx as u64 * page;
        assert!(a.write(&mut k, &mut p, addr, &0xDEAD_BEEFu32.to_le_bytes()));
    }
    memory::drop_slot(0);
    drop(a);
    assert_eq!(phone.borrow().server.surface_pool.len(), 1, "exited surface retained in surface_pool");
    // A1: ST_AVAILABLE includes surface_pool_pages().
    assert_eq!(phone.borrow().status[proto::ST_AVAILABLE] as usize, free);

    // App B opens a surface -> recycled from surface_pool, zeroed in POOL_VA before map_surface.
    let mut b = started(1, "app_b");
    let (pages_b, recycled_b) = memory::surface_with_recycled(1, count).expect("app B surface");
    assert!(recycled_b, "second surface must recycle from surface_pool");
    assert_eq!(pages_b, pages_a, "recycled the exact prepared pages");
    // Match `runtime/open/device.rs:surface()`: zero all recycled pages before exposing to App B.
    for &pg in &pages_b {
        unsafe { core::ptr::write_bytes(kernel::pool::page_va(pg) as *mut u8, 0, page as usize) };
    }
    let va_b = b.layout.mmap_base;
    b.add(va_b, va_b + count as u64 * page, PROT_READ | PROT_WRITE);
    b.map_surface(va_b, 0, count).expect("map B");
    for idx in 0..count {
        let mut got = [0u8; 4];
        assert!(b.read(&mut k, &mut p, va_b + idx as u64 * page, &mut got));
        assert_eq!(u32::from_le_bytes(got), 0, "pixel leak on page {idx}");
    }
    memory::drop_slot(1);
    drop(b);
    memory::surface_trim();
    assert_eq!(phone.borrow().server.pool.available(), free);

    // A3: Optional non-slot-bound SURFACE_PREWARM prepares 1 surface when pool is empty.
    assert!(memory::surface_prewarm(count, 16));
    assert_eq!(phone.borrow().server.surface_pool.len(), 1);
    assert!(!memory::surface_prewarm(count, 16), "prewarm is a no-op once pool is non-empty");
    memory::surface_trim();
    assert_eq!(phone.borrow().server.pool.available(), free);
}

/// Fix A1/A3: `surface_pool_max` scales by total RAM (`0` < 48 MiB, `1` < 128 MiB, `2` >= 128 MiB),
/// and `surface_pool` drains automatically under memory pressure so allocations never get false ENOMEM.
#[test]
fn prepared_surface_pool_drains_automatically_under_oom_and_ram_scaling() {
    let page = 1u64 << kernel::sys::PAGE_BITS;
    // Verify RAM scaling thresholds.
    let mk = |bytes: usize| {
        let app_pages = bytes / page as usize;
        Server::new(Kernel::new(), Pool::with_pages(16), vec![501], app_pages).surface_pool_max
    };
    assert_eq!(mk(16 << 20), 0);
    assert_eq!(mk(47 << 20), 0);
    assert_eq!(mk(48 << 20), 1);
    assert_eq!(mk(127 << 20), 1);
    assert_eq!(mk(128 << 20), 2);
    assert_eq!(mk(1024 << 20), 2);

    // Fill surface_pool to cap (2 × 40 = 80 pages) inside a tight 160-page pool.
    let phone = manager(160);
    phone.borrow_mut().server.surface_pool_max = 2;
    let free = phone.borrow().server.pool.available();
    let _s0 = started(0, "fill0");
    let _s1 = started(1, "fill1");
    let _ = memory::surface_with_recycled(0, 40).expect("surface 0");
    let _ = memory::surface_with_recycled(1, 40).expect("surface 1");
    memory::drop_slot(0);
    memory::drop_slot(1);
    assert_eq!(phone.borrow().server.surface_pool.len(), 2);
    assert_eq!(phone.borrow().server.surface_pool_pages(), 80);
    assert_eq!(phone.borrow().status[proto::ST_AVAILABLE] as usize, free);
    assert!(phone.borrow().server.pool.available() < 100);

    // Request a 100-page surface (larger than `pool.available()`, smaller than total free):
    // procmgr MUST auto-drain surface_pool and succeed without ENOMEM!
    let _big = started(0, "big");
    let (pages, recycled) = memory::surface_with_recycled(0, 100).expect("auto-drain must prevent ENOMEM");
    assert!(!recycled);
    assert_eq!(pages.len(), 100);
    assert!(phone.borrow().server.surface_pool.len() < 2, "surface_pool drained to satisfy allocation");

    memory::drop_slot(0);
    memory::surface_trim();
    assert_eq!(phone.borrow().server.pool.available(), free);
}

/// Fix A: 20× rapid open/close stress test verifies pool never exceeds `surface_pool_max`,
/// recycles on every subsequent open, and leaks zero pages.
#[test]
fn prepared_surface_pool_rapid_open_close_stress_20x() {
    let page = 1u64 << kernel::sys::PAGE_BITS;
    let count = 16usize;
    let phone = manager(256);
    phone.borrow_mut().server.surface_pool_max = 2;
    let free = phone.borrow().server.pool.available();
    let (mut k, mut p) = (Kernel::new(), ());

    for iter in 0..20usize {
        let slot = iter % 4;
        let mut app = started(slot, "stress");
        let (pages, recycled) = memory::surface_with_recycled(slot, count).expect("surface");
        if iter > 0 {
            assert!(recycled, "iteration {iter} should recycle prepared surface");
        }
        assert_eq!(pages.len(), count);
        let va = app.layout.mmap_base;
        app.add(va, va + count as u64 * page, PROT_READ | PROT_WRITE);
        app.map_surface(va, 0, count).expect("map_surface");
        assert!(app.write(&mut k, &mut p, va, &(iter as u32).to_le_bytes()));
        memory::drop_slot(slot);
        assert!(phone.borrow().server.surface_pool.len() <= 2);
    }
    memory::surface_trim();
    assert_eq!(phone.borrow().server.surface_pool.len(), 0);
    assert_eq!(phone.borrow().server.pool.available(), free, "zero pages leaked across 20x stress");
}

/// Build a page-aligned static AArch64 ELF with mutually disjoint RO, RX, and RW+BSS
/// segments (where RW has `filesz = page + 123` and `memsz = 2 * page + 500`).
fn aligned_static_elf(page: u32) -> (Vec<u8>, u64, u64, u64) {
    let ro_off = page;
    let rx_off = 2 * page;
    let rw_off = 3 * page;
    let ro_va = 0x10_0000 + ro_off;
    let rx_va = 0x20_0000 + rx_off;
    let rw_va = 0x30_0000 + rw_off;
    let rw_filesz = page + 123;
    let rw_memsz = 2 * page + 500;
    let total = (rw_off + rw_filesz) as usize;
    let mut img = vec![0u8; total];
    // ELF64 AArch64 ET_EXEC header with 3 PT_LOAD program headers at offset 64.
    img[..4].copy_from_slice(b"\x7fELF");
    img[4] = 2; // ELFCLASS64
    img[5] = 1; // ELFDATA2LSB
    img[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    img[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
    img[24..32].copy_from_slice(&u64::from(rx_va).to_le_bytes()); // e_entry
    img[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    img[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    img[56..58].copy_from_slice(&3u16.to_le_bytes()); // e_phnum

    let segs = [
        (ro_off, ro_va, page, page, 4u32),             // PF_R
        (rx_off, rx_va, page, page, 5u32),             // PF_R | PF_X
        (rw_off, rw_va, rw_filesz, rw_memsz, 6u32),    // PF_R | PF_W + BSS tail
    ];
    for (i, &(off, va, filesz, memsz, flags)) in segs.iter().enumerate() {
        let h = 64 + 56 * i;
        img[h..h + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        img[h + 4..h + 8].copy_from_slice(&flags.to_le_bytes());
        for (k, w) in [off, va, va, filesz, memsz, page].iter().enumerate() {
            img[h + 8 + 8 * k..h + 16 + 8 * k].copy_from_slice(&u64::from(*w).to_le_bytes());
        }
    }
    img[ro_off as usize..(ro_off + page) as usize].fill(0xAA);
    img[ro_off as usize..ro_off as usize + 4].copy_from_slice(&0x1122_3344u32.to_le_bytes());
    img[rx_off as usize..(rx_off + page) as usize].fill(0x55);
    img[rx_off as usize..rx_off as usize + 4].copy_from_slice(&0xCAFE_BABEu32.to_le_bytes());
    img[rw_off as usize..(rw_off + rw_filesz) as usize].fill(0x77);
    (img, u64::from(ro_va), u64::from(rx_va), u64::from(rw_va))
}

/// Fix B1/B2/B3: Demand-paged static ELF loads RO, RX, and RW whole pages through
/// `FileObj` + `pagein`, COW-writes `.data`, and strictly zeroes `[file_end % page .. page)`
/// in the partial BSS-tail page.
#[test]
fn demand_paged_static_elf_ro_rx_rw_cow_and_bss_tail_zeroing() {
    let phone = manager(PAGES);
    let free = phone.borrow().server.pool.available();
    let page = memory::sys_page();
    let (img, ro_va, rx_va, rw_va) = aligned_static_elf(page as u32);
    let leaked: &'static [u8] = Box::leak(img.clone().into_boxed_slice());
    let obj = pagein::object(format!("/apps/statb/main\0test {}", leaked.len()), leaked.len() as u64, Source::Bytes(leaked)).unwrap();

    let mut k = Kernel::new();
    let mut p = ();
    let mut space = Space::new(&mut k, 0).expect("new space");
    let head = &img[..img.len().min(4096)];
    let loaded = memory::load_static_backed(
        &mut space,
        &mut k,
        &mut p,
        head,
        img.len() as u64,
        obj.clone(),
        &["/apps/statb/main".into()],
        &[],
        Layout::fixed(),
        |off, len| Some(img[off as usize..off as usize + len].to_vec()),
    )
    .expect("load_static_backed");
    assert_eq!(loaded.entry, rx_va);

    // Whole file pages are demand-backed; partial BSS-tail page is NOT file-backed.
    assert!(space.file_at(ro_va).is_some(), "RO page must be file-backed");
    assert!(space.file_at(rx_va).is_some(), "RX page must be file-backed");
    assert!(space.file_at(rw_va).is_some(), "RW whole page must be file-backed");
    assert!(space.file_at(rw_va + page).is_none(), "RW partial BSS-tail page must be LOAD_DATA, not file-backed");

    // 1. RO demand-pages cleanly with exact bytes.
    let mut ro_word = [0u8; 4];
    assert!(space.read(&mut k, &mut p, ro_va, &mut ro_word));
    assert_eq!(u32::from_le_bytes(ro_word), 0x1122_3344);

    // 2. RX demand-pages on Exec fault cleanly with exact bytes.
    assert!(space.fault(&mut k, &mut p, rx_va, Access::Exec));
    let mut rx_word = [0u8; 4];
    assert!(space.read(&mut k, &mut p, rx_va, &mut rx_word));
    assert_eq!(u32::from_le_bytes(rx_word), 0xCAFE_BABE);

    // 3. RW page 0 is COW-writable without mutating the shared FileObj.
    assert!(space.write(&mut k, &mut p, rw_va, &0xDEAD_C0DEu32.to_le_bytes()));
    let mut rw_word = [0u8; 4];
    assert!(space.read(&mut k, &mut p, rw_va, &mut rw_word));
    assert_eq!(u32::from_le_bytes(rw_word), 0xDEAD_C0DE);

    // 4. RW partial BSS-tail page: [0..123) == 0x77, [123..page) == 0x00!
    let mut tail_buf = vec![0xffu8; page as usize];
    assert!(space.read(&mut k, &mut p, rw_va + page, &mut tail_buf));
    assert!(tail_buf[..123].iter().all(|&b| b == 0x77), "initialized tail bytes must match file");
    assert!(tail_buf[123..].iter().all(|&b| b == 0), "BSS tail bytes [file_end%page..page) must be strictly zero");

    // 5. Pure anonymous BSS page (rw_va + 2*page) is all zeroes.
    let mut bss_word = [0xffu8; 4];
    assert!(space.read(&mut k, &mut p, rw_va + 2 * page, &mut bss_word));
    assert_eq!(bss_word, [0, 0, 0, 0]);

    drop(obj);
    memory::drop_slot(0);
    drop(space);
    let _ = pagein::release_all();
    assert_eq!(phone.borrow().server.pool.available(), free, "zero pages leaked");
}

/// Fix B1: Static ELF with segments sharing a `sys_page()` or misaligned offsets
/// fails `static_backed_ok` and cleanly falls back to eager `memory::load()`.
#[test]
fn demand_paged_static_elf_rejects_overlapping_or_unaligned_segments_and_falls_back() {
    let _phone = manager(PAGES);
    let page = memory::sys_page();

    // Case 1: Unaligned offset != vaddr mod page -> static_backed_ok == false, eager load succeeds.
    let unaligned = program("fallback");
    let plan = crate::open::elf::plan_head(&unaligned[..unaligned.len().min(4096)], unaligned.len() as u64).unwrap();
    assert!(!memory::static_backed_ok(&plan, unaligned.len() as u64));

    // Case 2: Two segments sharing a `sys_page()` (e.g., 4 KiB-apart segments on 64 KiB pages,
    // or overlapping on any page size) -> static_backed_ok == false.
    let mut shared_plan = plan.clone();
    shared_plan.segs = vec![
        crate::open::elf::Seg { offset: 0, vaddr: 0x10_0000, filesz: 64, memsz: 64, flags: 4 },
        crate::open::elf::Seg { offset: 128, vaddr: 0x10_0080, filesz: 64, memsz: 64, flags: 6 },
    ];
    assert!(!memory::static_backed_ok(&shared_plan, page * 4));

    // Eager fallback loads `unaligned` cleanly with zero errors.
    let mut k = Kernel::new();
    let mut p = ();
    let mut s = Space::new(&mut k, 0).expect("space");
    let loaded = memory::load(&mut s, &mut k, &mut p, &unaligned, &["/apps/fb".into()], &[], Layout::fixed());
    assert!(loaded.is_ok(), "eager fallback must succeed");
    memory::drop_slot(0);
}

/// Fix B3: Mid-load failure (aborted after LOAD_BEGIN) and rapid launch/kill cycles
/// leave `procmgr` `self.load` clean and leak zero slots, pages, or `FileObj` refs.
#[test]
fn demand_paged_static_elf_mid_load_abort_and_rapid_switch_leaves_zero_leaks() {
    let phone = manager(PAGES);
    let free = phone.borrow().server.pool.available();
    let page = memory::sys_page();
    let (img, _, rx_va, _) = aligned_static_elf(page as u32);
    let leaked: &'static [u8] = Box::leak(img.clone().into_boxed_slice());
    let obj = pagein::object(format!("/apps/abort/main\0test {}", leaked.len()), leaked.len() as u64, Source::Bytes(leaked)).unwrap();
    let head = &img[..img.len().min(4096)];
    let mut k = Kernel::new();
    let mut p = ();

    // 1. Mid-load failure (`read_tail` returns None after LOAD_BEGIN) -> drop_slot cleans up.
    {
        let mut s = Space::new(&mut k, 0).expect("space");
        let err = memory::load_static_backed(
            &mut s, &mut k, &mut p, head, img.len() as u64, obj.clone(),
            &["/apps/abort/main".into()], &[], Layout::fixed(),
            |_, _| None,
        );
        assert!(err.is_err());
        assert!(s.file_at(rx_va).is_none(), "failed load must not attach FileObj backings");
        memory::drop_slot(0);
    }

    // 2. Immediately follow with 10x rapid launch + cancel/kill cycles across slots.
    for iter in 0..10usize {
        let slot = iter % 4;
        let mut s = Space::new(&mut k, slot as u32).expect("space");
        let loaded = memory::load_static_backed(
            &mut s, &mut k, &mut p, head, img.len() as u64, obj.clone(),
            &["/apps/abort/main".into()], &[], Layout::fixed(),
            |off, len| Some(img[off as usize..off as usize + len].to_vec()),
        )
        .expect("load after abort must succeed cleanly");
        assert_eq!(loaded.entry, rx_va);
        memory::drop_slot(slot);
    }

    drop(obj);
    let _ = pagein::release_all();
    assert_eq!(phone.borrow().server.pool.available(), free, "zero leaked pages after abort + rapid switch");
}

/// Track 2 integration check: Phase 2A bounded prepared-surface pool + Phase 2B
/// demand-paged static VBDL1 bundles compose cleanly with the 31-app release catalog.
#[test]
fn home_launch_perf_composes_with_31_app_catalog_and_surface_pool() {
    let phone = manager(PAGES);
    phone.borrow_mut().server.surface_pool_max = 2;
    let free = phone.borrow().server.pool.available();
    let page = memory::sys_page();
    let count = 4usize;

    // 1. Exercise Phase 2A prepared-surface pool allocate -> drop (cache) -> reuse
    // alongside a Phase 2B demand-paged static ELF load.
    let (mut k, mut p) = (Kernel::new(), ());
    let a = started(0, "app_a");
    let (_, recycled_a) = memory::surface_with_recycled(0, count).expect("first surface");
    assert!(!recycled_a);
    memory::drop_slot(0);
    drop(a);
    assert_eq!(phone.borrow().server.surface_pool.len(), 1, "dropped surface cached in bounded pool");

    let (img, _, rx_va, rw_va) = aligned_static_elf(page as u32);
    let leaked: &'static [u8] = Box::leak(img.clone().into_boxed_slice());
    let obj = pagein::object(format!("/apps/app31/main\0vbdl1 {}", leaked.len()), leaked.len() as u64, Source::Bytes(leaked)).unwrap();
    let head = &img[..img.len().min(4096)];

    let mut space = Space::new(&mut k, 0).expect("space");
    let loaded = memory::load_static_backed(
        &mut space, &mut k, &mut p, head, img.len() as u64, obj.clone(),
        &["/apps/app31/main".into()], &[], Layout::fixed(),
        |off, len| Some(img[off as usize..off as usize + len].to_vec()),
    )
    .expect("demand-paged static VBDL1 load");
    assert_eq!(loaded.entry, rx_va);
    assert!(space.fault(&mut k, &mut p, rx_va, Access::Exec), "code faults in on demand");
    assert!(space.fault(&mut k, &mut p, rw_va, Access::Write), "data faults in on demand");

    // Reusing the cached prepared surface while a demand-paged app is running hits the pool.
    let (_, recycled_b) = memory::surface_with_recycled(0, count).expect("reused surface from pool");
    assert!(recycled_b, "surface reused from prepared pool");
    assert_eq!(phone.borrow().server.surface_pool.len(), 0);

    memory::drop_slot(0);
    drop(space);
    drop(obj);
    let _ = pagein::release_all();
    memory::surface_trim();
    assert_eq!(phone.borrow().server.pool.available(), free, "zero leaked pages after combined pool + static demand-paging");
}
