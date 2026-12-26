//! Window.tla against services/storage/turn.rs as it ships, except that test_tla.py puts the
//! `AtomicU32` below in the place of the real one (`VIOLET_TURN_RS`). So each side stops before every
//! access to the memory, and the other one, or a fault, can come in between. What the two sides do
//! around turn.rs (data.rs, storage.rs) is said again here, in a few lines each.
use crate::value::{s, t, Value};
use crate::Row;
use core::sync::atomic::Ordering;
use std::cell::RefCell;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

mod turn {
    use super::AtomicU32;
    include!(env!("VIOLET_TURN_RS"));
}

/// The bridge makes this many requests (`Most`).
const MOST: u32 = 3;

/// The page (the turn, and the three words) and the two halves of the window.
#[derive(Clone, Copy, Default)]
struct Memory {
    page: [u32; 4],
    window: [u32; 2],
}
/// One access to it: what the model calls it, `cell` 1 to 5 or the turn.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Access {
    Get(usize),
    Put(usize),
    Load(Ordering),
    Store(u32, Ordering),
    Swap(u32, u32, Ordering),
}
use Access::*;

/// A side that runs: what its accesses gave so far, how many new ones it may make, and the one it stops before.
#[derive(Clone, Default)]
struct Run {
    memory: Memory,
    got: Vec<u32>,
    at: usize,
    left: usize,
    next: Option<Access>,
    /// The bridge's request.
    n: u32,
}
thread_local!(static RUN: RefCell<Run> = RefCell::default());
struct Stopped;

fn access(what: Access, does: impl FnOnce(&mut Memory) -> u32) -> u32 {
    let got = RUN.with_borrow_mut(|r| {
        r.at += 1;
        if r.at > r.got.len() {
            if r.left == 0 {
                r.next = Some(what);
                return None;
            }
            r.left -= 1;
            r.got.push(does(&mut r.memory));
        }
        Some(r.got[r.at - 1])
    });
    got.unwrap_or_else(|| resume_unwind(Box::new(Stopped)))
}

/// Where turn.rs believes the page is. What is in it lies in `RUN`.
static PAGE: [u32; 4] = [0; 4];
#[repr(transparent)]
#[derive(Default)]
struct AtomicU32(u32);
impl AtomicU32 {
    fn place(&self) -> usize {
        (&raw const *self as usize - &raw const PAGE as usize) / 4
    }
    fn load(&self, how: Ordering) -> u32 {
        let at = self.place();
        access(if at == 0 { Load(how) } else { Get(at + 2) }, |m| m.page[at])
    }
    fn store(&self, value: u32, how: Ordering) {
        let at = self.place();
        access(if at == 0 { Store(value, how) } else { Put(at + 2) }, |m| std::mem::replace(&mut m.page[at], value));
    }
    fn compare_exchange(&self, old: u32, new: u32, how: Ordering, _: Ordering) -> Result<u32, u32> {
        assert_eq!(self.place(), 0);
        let was = access(Swap(old, new, how), |m| {
            let was = m.page[0];
            if was == old {
                m.page[0] = new;
            }
            was
        });
        if was == old { Ok(was) } else { Err(was) }
    }
}
fn page() -> &'static turn::Turn {
    // SAFETY: the page begins with it (data.rs, storage.rs), and nothing in it is read or written there.
    unsafe { &*(&raw const PAGE).cast() }
}
fn get(half: usize) -> u32 {
    access(Get(half), |m| m.window[half - 1])
}
fn put(half: usize, value: u32) {
    access(Put(half), |m| std::mem::replace(&mut m.window[half - 1], value));
}

/// What stands in a cell: a part of request, or answer, `n`.
const REQUEST: u32 = 100;
const ANSWER: u32 = 200;
fn part(kind: u32, n: u32, cell: usize) -> u32 {
    kind + 10 * n + cell as u32
}

/// The bridge, from request `n` on (data.rs `ask`, `answer`). `again`: it starts with `after_fault`.
fn bridge(n: u32, again: bool) {
    if again {
        page().finish(|| ());
    }
    for n in n + again as u32..=MOST {
        RUN.with_borrow_mut(|r| r.n = n);
        (1..=2).for_each(|half| put(half, part(REQUEST, n, half)));
        if page().ask([3, 4, 5].map(|cell| part(REQUEST, n, cell))) {
            if let Some(words) = page().finish(|| ()) {
                assert_eq!((words, [1, 2].map(get)), ([3, 4, 5].map(|cell| part(ANSWER, n, cell)), [1, 2].map(|half| part(ANSWER, n, half))));
            }
        }
    }
}
/// Storage, called again and again (storage.rs).
fn storage() {
    loop {
        page().serve(|words| {
            let n = (words[0] - REQUEST) / 10;
            assert_eq!((words, [1, 2].map(get)), ([3, 4, 5].map(|cell| part(REQUEST, n, cell)), [1, 2].map(|half| part(REQUEST, n, half))));
            (1..=2).for_each(|half| put(half, part(ANSWER, n, half)));
            [3, 4, 5].map(|cell| part(ANSWER, n, cell))
        });
    }
}

/// The memory and the two sides. Each is where the same accesses, with the same results, bring it.
#[derive(Clone, Default)]
struct World {
    memory: Memory,
    /// The bridge started with this request, and is at that one.
    from: (u32, bool),
    bridge: Run,
    storage: Run,
}
impl World {
    /// The bridge, or Storage, makes its next accesses, and stops before the one after.
    fn runs(&mut self, bridge: bool, accesses: usize) {
        let (from, side) = (self.from, if bridge { &mut self.bridge } else { &mut self.storage });
        RUN.set(Run { memory: self.memory, got: std::mem::take(&mut side.got), left: accesses, n: from.0, ..Run::default() });
        if let Err(stop) = catch_unwind(AssertUnwindSafe(|| if bridge { self::bridge(from.0, from.1) } else { storage() })) {
            stop.downcast::<Stopped>().unwrap_or_else(|other| resume_unwind(other));
        }
        *side = RUN.take();
        self.memory = side.memory;
    }
    fn starts(&mut self, n: u32, again: bool) {
        (self.from, self.bridge) = ((n, again), Run::default());
        self.runs(true, 0);
    }
    fn step(&self, what: &str) -> World {
        let mut w = self.clone();
        match what {
            "bridge" => w.runs(true, 1),
            "storage" => w.runs(false, 1),
            "fault" => w.starts(w.bridge.n, true),
            _ => panic!("what is {what}?"),
        }
        w
    }
    fn shown(&self) -> Value {
        let Memory { page: [turn, words @ ..], window } = self.memory;
        let cell = |v: u32| match v / 100 {
            0 => t([s("nothing"), Value::Int(0)]),
            kind => t([s(["request", "answer"][kind as usize - 1]), Value::Int(v as i64 / 10 % 10)]),
        };
        // (Which part of it stands there the sides check, above.)
        t([s(TURNS[turn as usize]), t(window.into_iter().chain(words).map(cell))])
    }
}
const TURNS: [&str; 4] = ["free", "asked", "taken", "answered"];

/// The model's word for an access.
fn named(access: Access) -> Value {
    let turn = |turn: u32| TURNS[turn as usize];
    let how = |how: Ordering| s(&format!("{how:?}"));
    match access {
        Get(cell) => t([s("get"), Value::Int(cell as i64)]),
        Put(cell) => t([s("put"), Value::Int(cell as i64)]),
        Store(to, order) => t([s("turn"), s(turn(to)), how(order)]),
        Load(Ordering::Relaxed) => t([s("free?"), how(Ordering::Relaxed)]),
        Load(order) => t([s("look"), how(order)]),
        Swap(old, new, order) => match (turn(old), turn(new)) {
            ("asked", "taken") => t([s("take"), how(order)]),
            ("asked", "free") => t([s("take back"), how(order)]),
            other => panic!("{other:?}"),
        },
    }
}

pub fn play(rows: &[Row]) -> usize {
    let mut worlds: Vec<World> = Vec::with_capacity(rows.len());
    let mut accesses = 0;
    for row in rows {
        let world = match &row.from {
            None => {
                let mut w = World::default();
                w.starts(1, false);
                w.runs(false, 0);
                w
            }
            Some((before, step)) => worlds[*before].step(step.at(0).str()),
        };
        assert_eq!(world.shown(), row.state[0], "after {:?}", row.from);
        for (side, run) in [("bridge", &world.bridge), ("storage", &world.storage)] {
            let does = row.does.iter().find(|d| d.at(0).str() == side);
            assert_eq!(run.next.map(named).as_ref(), does.map(|d| d.at(1)), "{side} after {:?}", row.from);
            if let Some(does) = does {
                assert_eq!(&world.step(side).shown(), does.at(2), "{side}, {:?}, after {:?}", does.at(1), row.from);
                accesses += 1;
            }
        }
        worlds.push(world);
    }
    accesses
}
