//! Calls.tla against the Open Runtime as it ships: how it takes a message, answers it or saves the call,
//! starts threads and ends programs (functions of mod.rs and syscall.rs, which cannot be built on a
//! host: test_tla.py cuts them out, `VIOLET_CALLS_RS`), what it asks the process manager for (memory.rs,
//! pagein.rs, and server.rs at the other end), and how it goes on after a failure (contain.rs). The
//! kernel is a stand-in (sys.rs), and the Open Runtime can be made to fail just before and just after
//! every call to it. The state is what kernel, process manager and Open Runtime have, read from there.
pub use crate::memory::procmgr::elf;
use crate::memory::sys::{Is, Object, HW};
use crate::memory::{life as lifecycle, manager, server, signal, vma, SLICES};
use crate::protocol::Message;
use crate::value::{s, t, Value};
use crate::Row;
use alloc::rc::Rc;
use memory::pagein;
use pool::Kernel;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

#[path = "../../../runtime/open/contain.rs"]
mod contain;
#[path = "../../../runtime/open/memory.rs"]
mod memory;
#[allow(dead_code)]
#[path = "../../../runtime/arch/native_ops.rs"]
pub mod native_ops;
#[path = "../../../runtime/open/sender.rs"]
mod sender;
use memory::Space;

thread_local! {
    /// Calls to the kernel until the Open Runtime fails (0: it does not).
    static LEFT: Cell<usize> = const { Cell::new(0) };
    /// What the process manager is asked while the failed work is cleared away. (On the phone
    /// nothing is: that stack is never gone back to.)
    static LOST: Cell<bool> = const { Cell::new(false) };
    /// The process manager, the window to it and its status page.
    static MANAGER: RefCell<(server::Server, Vec<u8>, Vec<u32>)> =
        RefCell::new((manager(PAGES), vec![0; memory::proto::WINDOW], vec![0; memory::proto::ST_WORDS]));
    /// The message being served: the words of its fault.
    static WIDE: Cell<[u64; 2]> = const { Cell::new([0; 2]) };
    /// Storage has the next page.
    static READY: Cell<bool> = const { Cell::new(false) };
}
struct Failed;
struct Halted;

/// Just before or just after a call to the kernel or the process manager.
fn point() {
    match LEFT.get() {
        0 => {}
        1 => fail(),
        n => LEFT.set(n - 1),
    }
}
/// The Open Runtime fails here, and starts again on another stack (mod.rs `run`).
#[inline(never)]
fn fail() -> ! {
    LEFT.set(0);
    let contain::Entry::Warm { runtime, served } = contain::STATE.enter() else { panic!("it never started") };
    // SAFETY: as in `run`: nothing that still uses it goes on.
    unsafe { &mut *std::hint::black_box(runtime as *mut Runtime) }.recover(served);
    LOST.set(true);
    resume_unwind(Box::new(Failed))
}
fn halt() -> ! {
    LOST.set(true);
    resume_unwind(Box::new(Halted))
}

/// The kernel, as the Open Runtime calls it.
mod sys {
    use super::*;
    pub use crate::memory::sys::{mcs, PAGE_BITS, SLOT_KERNEL, SLOT_REPLY};
    pub const PAGE_KIB: usize = 4;
    pub const FAULT_UNKNOWN_SYSCALL: u32 = 2;
    pub const FAULT_USER_EXCEPTION: u32 = 3;
    pub const FAULT_VM: u32 = 5;
    pub const EVENT_PRIORITY: u32 = 150;
    pub struct Received {
        pub label: u32,
        pub badge: u32,
        pub mrs: [u32; 16],
    }
    #[derive(Clone, Copy)]
    pub struct Tier;

    fn call<T>(f: impl FnOnce(&mut crate::memory::sys::Hardware) -> T) -> T {
        point();
        let r = HW.with_borrow_mut(f);
        point();
        r
    }
    /// (memory.rs asks for the time before and after each request to the process manager)
    pub fn now_ns() -> u64 {
        point();
        0
    }
    pub fn wide() -> [u64; 2] {
        WIDE.get()
    }
    pub fn cores() -> u32 {
        2
    }
    pub fn timer_ready() -> bool {
        true
    }
    pub fn set_own_priority(_: u32) {}
    pub fn retype(_: u32, _: Object, _: u32, _: u32) -> Result<(), i32> {
        unreachable!("with MCS only")
    }
    pub fn tier_thread(tier: Tier, _: usize) -> Tier {
        tier
    }
    pub fn tcb_schedule(tcb: u32, _: u32, _: u32, _: Tier) -> Result<(), i32> {
        call(|h| h.given.contains_key(&tcb).then_some(()).ok_or(3))
    }
    pub fn tcb_write_context(tcb: u32, resume: bool, _: &arch::Context) -> Result<(), i32> {
        call(|h| {
            let t = *h.given.get(&tcb).ok_or(3)?;
            assert!(resume && h.threads[&t].is == Is::Stopped);
            h.threads.get_mut(&t).unwrap().is = Is::Runs;
            Ok(())
        })
    }
    pub fn tcb_suspend(tcb: u32) {
        call(|h| {
            if let Some(t) = h.given.get(&tcb).copied() {
                h.uncall(t);
                h.threads.get_mut(&t).unwrap().is = Is::Stopped;
            }
        })
    }
    pub fn reply(_: &[u32]) {
        call(|h| {
            let t = h.caller.take();
            h.answer(t)
        })
    }
    pub fn save_caller(slot: u32) -> Result<(), i32> {
        call(|h| {
            assert!(!h.saved.contains_key(&slot), "a call is saved over another");
            h.saved.insert(slot, h.caller.take().ok_or(6)?);
            Ok(())
        })
    }
    pub fn send(slot: u32, _: &[u32]) {
        call(|h| {
            let t = h.saved.remove(&slot);
            h.answer(t)
        })
    }
    pub fn delete(slot: u32) {
        call(|h| h.saved.remove(&slot));
    }
}

/// What the Open Runtime has besides, as far as the functions cut out of it use it.
mod arch {
    pub struct Context;
    pub mod enter64 {
        pub fn fault_address(word: u64) -> u64 {
            word
        }
    }
    pub mod native {
        pub use super::super::native_ops as ops;
    }
}
mod bundle {
    /// The one bundle here has no table of its parts.
    pub mod sealed {
        pub fn widen(_: u32, _: u64, _: u64) -> Option<(u64, u64)> {
            None
        }
        pub fn checked(_: u32) -> bool {
            false
        }
        pub fn check(_: u32, _: u64, _: &[u8]) -> bool {
            unreachable!()
        }
    }
}
mod fs {
    #[derive(Clone, Copy)]
    pub struct BundleBacking {
        pub first_sector: u32,
        pub offset: u32,
        pub len: u32,
        pub mode: u32,
    }
}
mod meter {
    pub struct Sum;
    impl Sum {
        pub fn add(&self, _: u64) {}
    }
    pub static PROCMGR: Sum = Sum;
}
mod policy {
    #[derive(Clone)]
    pub struct Cap;
}
/// Its places for capabilities, counted.
mod pool {
    pub struct Kernel {
        places: crate::memory::pool::Kernel,
        pub taken: usize,
        pub replies: u32,
    }
    impl Kernel {
        pub fn new() -> Kernel {
            Kernel { places: crate::memory::pool::Kernel::new(), taken: 0, replies: 0 }
        }
        pub fn slot(&mut self) -> u32 {
            self.taken += 1;
            self.places.slot()
        }
        pub fn release(&mut self, slot: u32) {
            self.taken -= 1;
            self.places.release(slot);
        }
        pub fn reply_done(&mut self, slot: u32) {
            self.taken -= 1;
            self.places.reply_done(slot);
        }
        pub fn refill_reply(&mut self) -> Result<(), i32> {
            self.places.refill_reply()
        }
    }
}
mod syscall {
    pub const EIO: i32 = -5;
    pub struct Vfork;
    pub fn tracing_faults(_: &str) -> bool {
        false
    }
    pub fn trace_fault(_: u32, _: u64, _: super::vma::Access, _: &str, _: u64) {}
}
mod trusted_ui {
    pub const RESTART: i32 = i32::MIN + 1;
    pub fn forget_usb() {}
}
const EAGAIN: i32 = -11;
const PAGE_RESUME: i32 = i32::MIN;
const APP_CNODE_BITS: u32 = server::APP_CNODE_BITS;
const MAX_APPS: usize = SLICES.len();

struct App {
    pid: u32,
    name: String,
    path: String,
    space: Space,
    threads: Vec<Thread>,
    exit_code: Option<i32>,
    frozen: Option<()>,
    life: lifecycle::Life,
}
struct Runtime {
    k: Kernel,
    pool: memory::Pool,
    apps: [Option<App>; MAX_APPS],
    untypeds: Vec<u32>,
    foreground: Option<usize>,
    home: Option<usize>,
    home_tried: bool,
    next_pid: u32,
    /// What the message being served asks for.
    asks: String,
}
include!(env!("VIOLET_CALLS_RS"));
use Outcome::*;

impl Runtime {
    fn tier_of(&self, _: usize) -> sys::Tier {
        sys::Tier
    }
    fn enter64(&mut self, _: usize, r: &sys::Received) -> Option<[u32; 16]> {
        Some(r.mrs)
    }
    fn enter_native(&mut self, _: usize) -> Option<[u32; 16]> {
        unreachable!("the programs here make their calls as faults")
    }
    fn sync_twin_dirty(&mut self) {}
    fn file_wait(&mut self, _: usize, _: usize) {}
    fn update_pressure(&mut self, _: u64) {}
    fn fault_victim_for(&self, _: usize) -> Option<usize> {
        None
    }
    fn close_for_memory(&mut self, _: usize, why: &str) {
        panic!("closed: {why}")
    }
    fn hold_thread(&mut self, _: usize, _: usize) {
        unreachable!("nothing is frozen")
    }
    fn fault_signal(&mut self, _: usize, _: usize, _: u32, _: vma::Va, _: Option<vma::Access>, _: u32) -> bool {
        false
    }
    fn start_home(&mut self, _: bool) {}
    fn show_home(&mut self) {}
    // (no signals here)
    fn deliverable(&self, _: usize, _: usize) -> bool {
        false
    }
    fn interruptible(&self, _: usize, _: usize, _: &Wait) -> bool {
        unreachable!()
    }
    fn interrupted(&mut self, _: usize, _: usize, _: [u32; 9]) -> Option<[u32; 9]> {
        unreachable!()
    }
    fn resume(&mut self, _: usize, _: usize, _: [u32; 9], _: Option<u32>) {
        unreachable!()
    }
    fn wr32(&mut self, _: usize, _: vma::Va, _: u32) -> bool {
        unreachable!("no thread asked for that")
    }
    fn futex_wake(&mut self, _: usize, _: vma::Va, _: usize) -> usize {
        unreachable!()
    }

    /// A call that asks for one of the things of the model.
    fn syscall(&mut self, i: usize, slot: usize, _: &[u32; 16]) {
        let outcome = match std::mem::take(&mut self.asks).as_str() {
            "answer" => Done(0),
            "wait" => Block(Wait::Sleep, None),
            "exit" => self.exit_thread(i, slot),
            "end" => {
                // exit_group
                self.apps[i].as_mut().unwrap().exit_code = Some(0);
                self.reap(i);
                Gone
            }
            "thread" => {
                let tid = self.pid();
                Done(self.spawn64(i, tid, arch::Context).map_or_else(|e| e, |_| tid as i32))
            }
            "start" => Done(self.start(1 - i).map_or_else(|e| e, |pid| pid as i32)),
            other => panic!("what is {other}?"),
        };
        self.finish(i, slot, [0; 9], outcome);
    }
    fn pid(&mut self) -> u32 {
        self.next_pid += 1;
        self.next_pid
    }
    /// A program in slot `j`, in the order mod.rs `launch_with_preset` and fork go about it. It has a
    /// file of a sealed bundle mapped, whose pages come from storage.
    fn start(&mut self, j: usize) -> Result<u32, i32> {
        if self.apps[j].is_some() {
            return Err(EAGAIN);
        }
        let mut space = Space::new(&mut self.k, self.untypeds[j])?;
        let end = FILE + FILE_PAGES * PAGE;
        space.add(FILE, end, memory::PROT_READ);
        let bundle = fs::BundleBacking { first_sector: 8, offset: 0, len: (FILE_PAGES * PAGE) as u32, mode: 0o644 };
        let object = pagein::object("/apps/one/file".into(), FILE_PAGES * PAGE, memory::Source::Bundle(bundle)).ok_or(memory::proto::ENOMEM)?;
        space.back(FILE, end, object, 0);
        let pid = self.pid();
        self.apps[j] =
            Some(App { pid, name: "one".into(), path: "/apps/one".into(), space, threads: vec![], exit_code: None, frozen: None, life: Default::default() });
        self.spawn64(j, pid, arch::Context)?;
        Ok(pid)
    }
}

const PAGE: u64 = crate::memory::sys::PAGE as u64;
const FILE: u64 = 0x3000_0000;
/// Enough for every page asked for on the way to any state; each comes once.
const FILE_PAGES: u64 = 24;
const PAGES: usize = FILE_PAGES as usize + 4;

struct Wire;
impl memory::Link for Wire {
    fn call(&mut self, m: Message) -> Message {
        if LOST.get() {
            return Message { op: memory::proto::EINVAL as u32, ..m };
        }
        MANAGER.with_borrow_mut(|(server, window, status)| {
            let r = server.handle(&m, window);
            server.status(status);
            r
        })
    }
    fn window(&mut self) -> &mut [u8] {
        // SAFETY: borrowed for one copy at a time.
        MANAGER.with(|m| unsafe { &mut (*m.as_ptr()).1 })
    }
    fn status(&self, word: usize) -> u32 {
        MANAGER.with_borrow(|m| m.2[word])
    }
}
struct Storage;
impl pagein::Sectors for Storage {
    fn read(&mut self, _: u32, count: u32, out: &mut Vec<u8>) -> bool {
        out.resize(count as usize * 512, 0);
        true
    }
    fn send(&mut self, _: u32, _: u32) -> bool {
        true
    }
    fn take(&mut self, out: &mut Vec<u8>) -> Option<bool> {
        if !READY.replace(false) {
            return None;
        }
        out.resize(crate::memory::sys::PAGE, 0);
        Some(true)
    }
}

const NAMES: [&str; 2] = ["left", "right"];
fn slot(name: &Value) -> usize {
    NAMES.iter().position(|n| *n == name.str()).unwrap()
}
#[derive(PartialEq, Eq)]
enum Went {
    Through,
    Fails,
    Halts,
}
struct Phone {
    rt: Box<Runtime>,
    /// The pages of the file asked for so far, and the places for saved calls that failures have lost.
    pages: u64,
    lost: usize,
}
impl Phone {
    fn new() -> Phone {
        LOST.set(false);
        // Nothing is left of the last one.
        while pagein::busy() {
            READY.set(true);
            pagein::poll();
        }
        READY.set(false);
        pagein::forget("");
        MANAGER.with_borrow_mut(|m| {
            m.0 = manager(PAGES);
            m.0.status(&mut m.2);
        });
        let mut rt = Box::new(Runtime {
            k: Kernel::new(),
            pool: memory::Pool { total: PAGES, app_pages: PAGES },
            apps: [None, None],
            untypeds: vec![0, 1],
            foreground: None,
            home: None,
            home_tried: false,
            next_pid: 100,
            asks: String::new(),
        });
        contain::STATE.settle(&mut *rt as *mut Runtime as usize);
        contain::STATE.done();
        rt.start(0).unwrap();
        Phone { rt, pages: 0, lost: 0 }
    }
    fn tcb(&self, j: usize, n: u32) -> u32 {
        HW.with_borrow(|h| h.thread(SLICES[j], n).expect("a thread"))
    }

    /// One step, with a failure at the `at`-th point (0: none).
    fn step(&mut self, what: &Value, at: usize) -> Went {
        LEFT.set(0);
        let place = || (slot(what.at(1)), what.at(2).int() as u32);
        match what.at(0).str() {
            // A thread makes a call, or sends a message itself by a name its program has: no code of ours.
            "call" => self.asks(place(), place().1, "call"),
            "own call" => self.asks(place(), what.at(3).int() as u32, "own call"),
            "own send" => self.asks(place(), what.at(3).int() as u32, "own send"),
            "wake" => {
                // (as mod.rs `check_waiters`)
                let (j, i) = (place().0, place().1 as usize - 1);
                assert!(self.rt.apps[j].as_ref().unwrap().threads[i].wait.is_some());
                return self.works(at, |rt| {
                    contain::STATE.serve(j);
                    rt.wake(j, i, 0);
                    contain::STATE.done();
                });
            }
            "page comes" => {
                READY.set(true);
                return self.works(at, |rt| rt.page_ins());
            }
            asks => {
                let (j, n) = place();
                let mut r = sys::Received { label: sys::FAULT_UNKNOWN_SYSCALL, badge: 0, mrs: [0; 16] };
                if asks == "page" {
                    r.label = sys::FAULT_VM;
                    assert!(self.pages < FILE_PAGES);
                    WIDE.set([0, FILE + self.pages * PAGE]);
                    self.pages += 1;
                }
                self.rt.asks = asks.into();
                // The kernel hands the message over.
                let tcb = self.tcb(j, n);
                r.badge = HW.with_borrow_mut(|h| {
                    let t = h.threads.get_mut(&tcb).unwrap();
                    let Is::Asks { badge, how } = t.is else { panic!("{asks} of a thread that is {:?}", t.is) };
                    let answer = how != "own send";
                    t.is = if answer { Is::Waits } else { Is::Runs };
                    h.caller = answer.then_some(tcb);
                    badge
                });
                // (as mod.rs `run`)
                return self.works(at, |rt| {
                    memory::new_call();
                    rt.handle_fault(r);
                    contain::STATE.done();
                });
            }
        }
        Went::Through
    }
    fn asks(&mut self, (j, n): (usize, u32), by: u32, how: &'static str) {
        let tcb = self.tcb(j, n);
        HW.with_borrow_mut(|h| {
            let badge = h.endpoints[&(h.threads[&tcb].cnode, by)];
            let t = h.threads.get_mut(&tcb).unwrap();
            assert_eq!(t.is, Is::Runs);
            t.is = Is::Asks { badge, how };
        });
    }
    /// The Open Runtime works, up to its `at`-th failure point.
    fn works(&mut self, at: usize, f: impl FnOnce(&mut Runtime)) -> Went {
        LEFT.set(at);
        let went = catch_unwind(AssertUnwindSafe(|| f(&mut self.rt)));
        LEFT.set(0);
        LOST.set(false);
        match went {
            Ok(()) => Went::Through,
            Err(e) if e.is::<Failed>() => {
                self.lost = 0;
                self.lost = self.saved() - self.waits();
                Went::Fails
            }
            Err(e) if e.is::<Halted>() => Went::Halts,
            Err(e) => resume_unwind(e),
        }
    }

    /// Places for saved calls that are taken.
    fn saved(&self) -> usize {
        self.rt.k.taken - self.rt.apps.iter().flatten().map(|a| a.space.object_slots.len()).sum::<usize>() - self.lost
    }
    fn waits(&self) -> usize {
        self.rt.apps.iter().flatten().flat_map(|a| &a.threads).filter(|t| t.reply.is_some()).count()
    }
    /// The state as the model names it (Shown in CallsTable.tla), with `most` threads to a program.
    fn shown(&self, most: u32) -> Value {
        let one = |j: usize, n: u32| t([s(NAMES[j]), Value::Int(n.into())]);
        HW.with_borrow(|h| {
            let slot = |j: usize| {
                let threads = (1..=most).map(|n| match h.thread(SLICES[j], n).map(|tcb| h.threads[&tcb].is) {
                    Some(Is::Asks { badge, how }) => {
                        let (j, i) = sender::fault_sender(badge).unwrap();
                        t([s("asks"), one(j, i as u32 + 1), s(how)])
                    }
                    is => t([s(is.map_or("none", |is| if is == Is::Stopped { "stopped" } else if is == Is::Runs { "runs" } else { "waits" })), t([]), s("")]),
                });
                let noted = self.rt.apps[j].iter().flat_map(|a| &a.threads).map(|x| {
                    let whose = |tcb: &u32| one(SLICES.iter().position(|x| *x == h.made[tcb].1).unwrap(), h.threads[tcb].number);
                    let call = x.reply.map_or(t([]), |r| h.saved.get(&r).map_or(t([s("nobody"), Value::Int(0)]), whose));
                    let wait = match x.wait {
                        None => "",
                        Some(Wait::Page) => "page",
                        Some(_) => "call",
                    };
                    t([Value::Bool(x.alive), call, s(wait)])
                });
                let space = MANAGER.with_borrow(|m| m.0.spaces[j].is_some());
                t([Value::Bool(space), Value::Bool(self.rt.apps[j].is_some()), t(threads), t(noted)])
            };
            t([slot(0), slot(1), Value::Int(self.saved() as i64), Value::Bool(pagein::busy())])
        })
    }
}

pub fn play(rows: &[Row]) -> usize {
    memory::host::set(Box::new(Wire));
    pagein::host::set(Box::new(Storage));
    let most = rows[0].state[0].at(0).at(2).list().len() as u32;
    let fails = rows.iter().any(|r| r.does.iter().any(|d| !d.at(2).list().is_empty()));
    // Which failure point of the code leads from a state by a step to what.
    let mut points: HashMap<(usize, &Value, &Value), usize> = HashMap::new();
    let mut requests = 0;
    for (place, row) in rows.iter().enumerate() {
        // The way there.
        let mut way = vec![];
        let mut at = row;
        while let Some((before, step)) = &at.from {
            way.push(if step.at(0).str() == "failure" { (step.at(1), points[&(*before, step.at(1), &at.state[0])]) } else { (step, 0) });
            at = &rows[*before];
        }
        let there = || {
            let mut p = Phone::new();
            for (step, at) in way.iter().rev() {
                p.step(step, *at);
            }
            p
        };
        assert_eq!(there().shown(most), row.state[0], "after {:?}", row.from);
        for does in &row.does {
            let (what, after, failed) = (does.at(0), does.at(1), does.at(2).list());
            let mut p = there();
            assert!(p.step(what, 0) == Went::Through);
            assert_eq!(&p.shown(most), after, "{what:?} after {:?}", row.from);
            requests += 1;
            // And with a failure at each point in turn.
            let mut seen = 0;
            for at in 1.. {
                let mut p = there();
                match if fails { p.step(what, at) } else { Went::Through } {
                    Went::Through => break,
                    // (in work for nobody: it stops)
                    Went::Halts => {}
                    Went::Fails => {
                        let is = p.shown(most);
                        let Some(is) = failed.iter().find(|x| **x == is) else {
                            panic!("a failure at point {at} of {what:?} after {:?} leaves\n {is:?}\n and not one of\n {failed:?}", row.from)
                        };
                        seen += points.insert((place, what, is), at).is_none() as usize;
                    }
                }
                requests += 1;
            }
            assert_eq!(seen, failed.len(), "failures in {what:?} after {:?}", row.from);
        }
    }
    requests
}
