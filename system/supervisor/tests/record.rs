//! What the supervisor wires and does, found by running it: supervisor.rs itself on this machine,
//! for one board, over a kernel that makes no more than a record of the objects, the capabilities
//! and the mappings it is asked for.
//!
//! Without events (system/supervisor/build.py `record`): when the system would start, the record
//! is printed as JSON. With a file of them (`drive`): the supervisor's loop gets one after the
//! other, and what it does is printed, a line each. An event is one of
//!
//!     fault ID LABEL WORD...     the component's thread faulted
//!     ask ID WORD...             it asks something of the supervisor
//!     quiet MS                   nobody asks anything for so long; the services stay well
//!     hang MS                    the same, but for the Open Runtime's and Runtime's signs of life
//!     word ADDRESS VALUE         somebody writes a word that the supervisor has at this address
//!     look ADDRESS               print one
//!     sum                        print a number that is the same for two systems wired alike
//!     faults                     print the supervisor's two records of faults
//!     answer NAME VALUE          what a function of the other programs in the root task answers from now on
//!     refuse ID                  the component answers no call any more
//!
//! The kernel here refuses what seL4 refuses as far as the wiring depends on it: memory that is
//! used up, a slot or an address that is taken, a missing page table. It is also stricter once:
//! seL4 replaces a frame that is mapped at an address already, and here that is refused, so two
//! rows of a table that meet stop the wiring.
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt::Write;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Mutex;
include!(env!("VIOLET_SEL4_RS"));
extern crate supervisor as _;

// ---- The boards: what the kernel leaves to the supervisor ----

struct Board {
    hz: u64,
    cores: u64,
    /// RAM as untyped memory: address, and its size as a power of two. The rest of the address
    /// space is device memory, up to `top`,
    ram: &'static [(u64, u32)],
    top: u64,
    /// but for what the kernel keeps.
    holes: &'static [(u64, u32)],
    /// Words the loader left, by physical address.
    words: &'static [(u64, u32)],
    /// Components no image for it has.
    absent: &'static [u32],
}
fn board(name: &str) -> Board {
    match name {
        "qemu64" => Board {
            hz: 62_500_000,
            cores: 4,
            ram: &[(0x4100_0000, 20), (0x4120_0000, 20), (0x4200_0000, 25), (0x4400_0000, 26), (0x7000_0000, 26), (0x7400_0000, 25), (0x7600_0000, 23)],
            top: 1 << 32,
            holes: &[],
            words: &[],
            absent: &[21, 30, 31],
        },
        "pixel" => Board {
            hz: 24_576_000,
            cores: 8,
            ram: &[(0xa070_0000, 20), (0xa080_0000, 23), (0xa100_0000, 24), (0xa200_0000, 25), (0xa400_0000, 26), (0xa800_0000, 27)],
            top: 1 << 36,
            holes: &[],
            words: &[],
            absent: &[21, 30, 31],
        },
        "xt2163dl" => Board {
            hz: 13_000_000,
            cores: 4,
            ram: &[
                (0x41c0_0000, 20), (0x41e0_0000, 20), (0x41f0_0000, 20), (0x4270_0000, 20), (0x4280_0000, 23), (0x4300_0000, 23),
                (0x4380_0000, 22), (0x8000_0000, 27), (0x8800_0000, 26), (0x8c00_0000, 25), (0x8e00_0000, 24),
            ],
            top: 1 << 32,
            holes: &[(0x0c00_0000, 16), (0x0c10_0000, 20), (0x1020_7000, 12)],
            words: &[],
            absent: &[30, 31],
        },
        "fogona" => Board {
            hz: 19_200_000,
            cores: 8,
            ram: &[
                (0xc080_0000, 23), (0xc100_0000, 24), (0xc200_0000, 25), (0xf400_0000, 26), (0xf800_0000, 26), (0xfc00_0000, 25),
                (0xfe00_0000, 24), (0xff00_0000, 23),
            ],
            top: 5 << 30,
            holes: &[(0x0f20_0000, 16), (0x0f30_0000, 20), (0xc000_0000, 23), (0xff80_0000, 23)],
            // The modem's page and the GPU's: the loader started both.
            words: &[(0xc680_2000, 0x5052_4550), (0xf103_f000, 0x4750_5531)],
            absent: &[21],
        },
        _ => panic!("no board {name}"),
    }
}
/// The address space without `taken`, as pieces of a power of two bytes at a multiple of it.
fn rest(taken: &[(u64, u32)], top: u64) -> Vec<(u64, u32)> {
    let mut taken = taken.to_vec();
    taken.sort();
    let (mut pieces, mut at) = (Vec::new(), 0);
    for (from, end) in taken.iter().map(|&(pa, bits)| (pa, pa + (1 << bits))).chain([(top, top)]) {
        while at < from {
            let bits = at.trailing_zeros().min((from - at).ilog2()).min(MAX_UNTYPED_BITS);
            pieces.push((at, bits));
            at += 1 << bits;
        }
        at = end;
    }
    pieces
}

// ---- The kernel ----

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Untyped,
    Tcb,
    Endpoint,
    Notification,
    Cnode,
    Vspace,
    Table,
    Frame,
    IrqControl,
    Irq,
    AsidPool,
    Smc,
}
struct Object {
    kind: Kind,
    /// An interrupt's number.
    pa: u64,
    bits: u32,
    device: bool,
    /// How far an untyped has been used.
    used: u64,
    /// The untyped it was made from.
    from: usize,
}
#[derive(Clone, Copy)]
struct Cap {
    object: usize,
    rights: u64,
    badge: u64,
    mapped: Option<(usize, u64)>,
}
struct Mapping {
    object: usize,
    rights: u64,
    attributes: u64,
}
#[derive(Default, Clone)]
struct Thread {
    fault: u64,
    cnode: Option<usize>,
    vspace: usize,
    buffer: u64,
    priority: u64,
    most: u64,
    core: u64,
    flags: u64,
    bound: Option<usize>,
    started: bool,
}
struct Kernel {
    board: Board,
    objects: Vec<Object>,
    /// Each CNode's slots.
    slots: BTreeMap<(usize, u64), Cap>,
    maps: BTreeMap<(usize, u64), Mapping>,
    tables: HashMap<(usize, u32, u64), usize>,
    threads: BTreeMap<usize, Thread>,
    /// How the frames began that the supervisor had in its own space for a moment.
    written: BTreeMap<usize, [u32; 8]>,
    now: u64,
    /// Yields since anything else was asked.
    idle: u32,
    /// What happens to the running system; none: the record is all that is asked for.
    events: Option<VecDeque<Vec<String>>>,
    answers: HashMap<String, u64>,
    silent: HashSet<u64>,
}
const ROOT: usize = 0;
const ROOT_SPACE: usize = 1;
const FIRST_UNTYPED: u64 = 200;
/// Why the kernel refuses (seL4_Error).
const INVALID_CAPABILITY: u64 = 2;
const FAILED_LOOKUP: u64 = 6;
const DELETE_FIRST: u64 = 8;
const NOT_ENOUGH_MEMORY: u64 = 10;
const REVOKE_FIRST: u64 = 9;

impl Kernel {
    fn object(&mut self, kind: Kind, pa: u64, bits: u32, device: bool) -> usize {
        self.objects.push(Object { kind, pa, bits, device, used: 0, from: usize::MAX });
        self.objects.len() - 1
    }
    fn new(board: Board, events: Option<VecDeque<Vec<String>>>) -> (Kernel, Vec<(u64, u32, bool)>) {
        let mut k = Kernel {
            board, objects: Vec::new(), slots: BTreeMap::new(), maps: BTreeMap::new(), tables: HashMap::new(), threads: BTreeMap::new(), written: BTreeMap::new(),
            now: 1 << 30, idle: 0, events, answers: HashMap::new(), silent: HashSet::new(),
        };
        k.object(Kind::Cnode, 0, 20, false);
        k.object(Kind::Vspace, 0, 12, false);
        for (slot, kind) in [(1, Kind::Tcb), (4, Kind::IrqControl), (6, Kind::AsidPool), (15, Kind::Smc)] {
            let object = k.object(kind, 0, 0, false);
            k.put(ROOT, slot, object);
        }
        k.put(ROOT, 2, ROOT);
        k.put(ROOT, 3, ROOT_SPACE);
        k.threads.insert(2, Thread { cnode: Some(ROOT), vspace: ROOT_SPACE, priority: 255, most: 255, started: true, ..Thread::default() });
        let mut untypeds: Vec<_> = k.board.ram.iter().map(|&(pa, bits)| (pa, bits, false)).collect();
        let taken: Vec<_> = k.board.ram.iter().chain(k.board.holes).copied().collect();
        untypeds.extend(rest(&taken, k.board.top).into_iter().map(|(pa, bits)| (pa, bits, true)));
        for (i, &(pa, bits, device)) in untypeds.iter().enumerate() {
            let object = k.object(Kind::Untyped, pa, bits, device);
            k.put(ROOT, FIRST_UNTYPED + i as u64, object);
        }
        (k, untypeds)
    }
    fn put(&mut self, cnode: usize, slot: u64, object: usize) {
        self.slots.insert((cnode, slot), Cap { object, rights: 15, badge: 0, mapped: None });
    }
    fn root(&self, slot: u64) -> Cap {
        *self.slots.get(&(ROOT, slot)).unwrap_or_else(|| panic!("the supervisor used slot {slot}, which is empty"))
    }
    /// The slot that a CNode, an index in it and a depth name.
    fn place(&self, cnode: u64, index: u64, depth: u64) -> (usize, u64) {
        let cnode = self.root(cnode).object;
        let bits = self.objects[cnode].bits as u64;
        assert!(self.objects[cnode].kind == Kind::Cnode && (depth == bits || cnode == ROOT && depth == 64), "a wrong depth: {depth} for {bits} bits");
        assert!(index >> bits == 0, "slot {index} of a CNode of 2^{bits}");
        (cnode, index)
    }
    fn retype(&mut self, untyped: Cap, w: &[u64], root: u64) -> u64 {
        let (kind, bits) = match w[0] as u32 {
            OBJECT_UNTYPED => (Kind::Untyped, w[1] as u32),
            OBJECT_TCB => (Kind::Tcb, 11),
            OBJECT_ENDPOINT => (Kind::Endpoint, 4),
            OBJECT_NOTIFICATION => (Kind::Notification, 5),
            OBJECT_CNODE => (Kind::Cnode, w[1] as u32 + 5),
            OBJECT_VSPACE => (Kind::Vspace, 12),
            OBJECT_PAGE_TABLE => (Kind::Table, 12),
            OBJECT_SMALL_PAGE => (Kind::Frame, 12),
            OBJECT_LARGE_PAGE => (Kind::Frame, 21),
            OBJECT_HUGE_PAGE => (Kind::Frame, 30),
            other => panic!("object type {other}"),
        };
        let from = &self.objects[untyped.object];
        assert!(from.kind == Kind::Untyped, "retype of a {:?}", from.kind);
        assert!(!from.device || matches!(kind, Kind::Untyped | Kind::Frame), "a {kind:?} in device memory");
        let (pa, end, device) = (from.pa, from.pa + (1 << from.bits), from.device);
        let start = (pa + from.used).next_multiple_of(1 << bits);
        if start + (w[5] << bits) > end {
            return NOT_ENOUGH_MEMORY;
        }
        let cnode = self.root(root).object;
        assert!((0..w[5]).all(|i| !self.slots.contains_key(&(cnode, w[4] + i))), "retype into a slot that is taken");
        self.objects[untyped.object].used = start + (w[5] << bits) - pa;
        for i in 0..w[5] {
            let bits = if kind == Kind::Cnode { bits - 5 } else { bits };
            let object = self.object(kind, start + (i << bits), bits, device);
            self.objects[object].from = untyped.object;
            self.put(cnode, w[4] + i, object);
            if kind == Kind::Tcb {
                self.threads.insert(object, Thread::default());
            }
        }
        0
    }
    fn map(&mut self, on: (usize, u64), frame: Cap, space: usize, w: &[u64]) -> u64 {
        let (va, bits) = (w[0], self.objects[frame.object].bits);
        assert!(self.objects[frame.object].kind == Kind::Frame && self.objects[space].kind == Kind::Vspace && va & ((1 << bits) - 1) == 0);
        if self.missing(space, va, bits).is_some() {
            return FAILED_LOOKUP;
        }
        match frame.mapped {
            Some(at) if at != (space, va) => return INVALID_CAPABILITY,
            None if self.maps.contains_key(&(space, va)) => {
                eprintln!("{va:#x} is mapped twice in {}: {:#x} and {:#x}", self.of(space), self.objects[self.maps[&(space, va)].object].pa, self.objects[frame.object].pa);
                return DELETE_FIRST;
            }
            // Smaller pages are there already.
            None if bits == 21 && self.tables.contains_key(&(space, 21, va >> 21)) => return DELETE_FIRST,
            _ => {}
        }
        self.slots.get_mut(&on).unwrap().mapped = Some((space, va));
        self.maps.insert((space, va), Mapping { object: frame.object, rights: frame.rights & w[1] & 3, attributes: w[2] });
        // The supervisor finds what the loader left there.
        if space == ROOT_SPACE {
            let pa = self.objects[frame.object].pa;
            for &(at, value) in self.board.words.iter().filter(|(at, _)| (pa..pa + (1 << bits)).contains(at)) {
                // SAFETY: the view of its space (`main`).
                unsafe { ((VIEW + va + at - pa) as *mut u32).write_volatile(value) };
            }
        }
        0
    }
    /// The first level at which a page table is missing for a frame of 2^bits there.
    fn missing(&self, space: usize, va: u64, bits: u32) -> Option<(usize, u32, u64)> {
        [39, 30, 21].into_iter().filter(|shift| *shift > bits).map(|shift| (space, shift, va >> shift)).find(|t| !self.tables.contains_key(t))
    }
    /// Everything made of an untyped goes, and everything of that.
    fn revoke(&mut self, untyped: usize) {
        if self.objects[untyped].used == 0 {
            return;
        }
        let gone: Vec<bool> = (0..self.objects.len()).map(|o| {
            let mut at = o;
            while at != usize::MAX && at != untyped {
                at = self.objects[at].from;
            }
            o != untyped && at == untyped
        }).collect();
        self.slots.retain(|(cnode, _), cap| !gone[*cnode] && !gone[cap.object]);
        self.maps.retain(|(space, _), map| !gone[*space] && !gone[map.object]);
        self.tables.retain(|(space, ..), table| !gone[*space] && !gone[*table]);
        self.threads.retain(|tcb, _| !gone[*tcb]);
        self.objects[untyped].used = 0;
    }
    fn of(&self, space: usize) -> String {
        if space == ROOT_SPACE { "the supervisor".into() } else { format!("object {space}") }
    }
    /// An operation on an object; its error, and the answer's first word.
    fn operate(&mut self, on: u64, label: u64, caps: [u64; 3], w: &[u64]) -> (u64, u64) {
        let cap = self.root(on);
        let error = match label {
            UNTYPED_RETYPE => self.retype(cap, w, caps[0]),
            CNODE_COPY | CNODE_MINT | CNODE_MOVE => {
                let (to, from) = (self.place(on, w[0], w[1]), self.place(caps[0], w[2], w[3]));
                let Some(&source) = self.slots.get(&from) else { return (FAILED_LOOKUP, 0) };
                if self.slots.contains_key(&to) {
                    return (DELETE_FIRST, 0);
                }
                let mut copy = Cap { mapped: None, ..source };
                match label {
                    CNODE_MOVE => {
                        copy = source;
                        self.slots.remove(&from);
                    }
                    CNODE_COPY => copy.rights &= w[4],
                    _ => {
                        copy.rights &= w[4];
                        assert!(source.badge == 0 || w[5] == 0, "a badge on a badge");
                        copy.badge = if w[5] != 0 { w[5] } else { source.badge };
                    }
                }
                if self.objects[copy.object].kind == Kind::Untyped && self.objects[copy.object].used != 0 {
                    return (REVOKE_FIRST, 0);
                }
                self.slots.insert(to, copy);
                0
            }
            CNODE_DELETE => {
                let at = self.place(on, w[0], w[1]);
                if let Some(Cap { mapped: Some(at), .. }) = self.slots.remove(&at) {
                    self.maps.remove(&at);
                }
                0
            }
            CNODE_REVOKE => {
                let at = self.place(on, w[0], w[1]);
                if let Some(&Cap { object, .. }) = self.slots.get(&at) {
                    assert!(self.objects[object].kind == Kind::Untyped);
                    self.revoke(object);
                }
                0
            }
            PAGE_MAP => {
                let space = self.root(caps[0]).object;
                self.map((ROOT, on), cap, space, w)
            }
            PAGE_UNMAP => {
                if let Some(at) = self.slots.get_mut(&(ROOT, on)).unwrap().mapped.take() {
                    self.filled(at, cap.object);
                    self.maps.remove(&at);
                }
                0
            }
            PAGE_ADDRESS => return (0, self.objects[cap.object].pa),
            PAGE_UNIFY | PAGE_INVALIDATE | PAGE_CLEAN_INVALIDATE | ASID_POOL_ASSIGN => 0,
            PAGE_TABLE_MAP => match self.missing(self.root(caps[0]).object, w[0], 12) {
                Some(level) => {
                    self.tables.insert(level, cap.object);
                    0
                }
                None => DELETE_FIRST,
            },
            IRQ_HANDLER | IRQ_HANDLER_TRIGGER | IRQ_HANDLER_TRIGGER_CORE => {
                let at = if label == IRQ_HANDLER { (w[1], w[2]) } else { (w[2], w[3]) };
                let to = self.place(caps[0], at.0, at.1);
                if self.slots.values().any(|c| self.objects[c.object].kind == Kind::Irq && self.objects[c.object].pa == w[0]) {
                    return (REVOKE_FIRST, 0);
                }
                let object = self.object(Kind::Irq, w[0], 0, false);
                self.slots.insert(to, Cap { object, rights: 15, badge: 0, mapped: None });
                0
            }
            IRQ_SET_NOTIFICATION | IRQ_ACK => 0,
            SMC_CALL => return (0, 0),
            _ => return self.thread(cap.object, label, caps, w),
        };
        (error, 0)
    }
    fn thread(&mut self, tcb: usize, label: u64, caps: [u64; 3], w: &[u64]) -> (u64, u64) {
        let of = caps.map(|c| if c != 0 { self.slots.get(&(ROOT, c)).map(|c| c.object) } else { None });
        // From the first process that starts on.
        if self.running() || self.events.is_some() && label == TCB_WRITE_REGISTERS && self.component(tcb) > 0 {
            let who = self.component(tcb);
            match label {
                TCB_WRITE_REGISTERS => println!("start {who} {:#x} {:#x} {} {:#x} {:#x}", w[2], w[3], w[5], w[6], w[7]),
                TCB_SUSPEND => println!("suspend {who}"),
                TCB_SET_PRIORITY if tcb != 2 => println!("priority {who} {}", w[0]),
                _ => {}
            }
        }
        let t = self.threads.get_mut(&tcb).unwrap_or_else(|| panic!("operation {label} of no thread"));
        match label {
            TCB_CONFIGURE => (t.fault, t.cnode, t.vspace, t.buffer) = (w[0], of[0], of[1].unwrap(), w[3]),
            TCB_SET_PRIORITY => t.priority = w[0],
            TCB_SET_MC_PRIORITY => t.most = w[0],
            TCB_SET_AFFINITY => t.core = w[0],
            TCB_BIND_NOTIFICATION => t.bound = of[0],
            TCB_UNBIND_NOTIFICATION => t.bound = None,
            TCB_WRITE_REGISTERS => t.started |= w[0] & 1 != 0,
            TCB_SUSPEND => t.started = false,
            TCB_RESUME => t.started = true,
            TCB_SET_FLAGS => {
                t.flags = t.flags & !w[0] | w[1];
                return (0, t.flags);
            }
            _ => panic!("operation {label}"),
        }
        (0, 0)
    }

    /// Something happens to a system of which a process has started.
    fn running(&self) -> bool {
        self.events.is_some() && self.threads.values().any(|t| t.started && t.cnode != Some(ROOT))
    }
    /// How a page begins that the supervisor has at this address of its own.
    fn begins(&self, va: u64) -> [u32; 8] {
        unsafe { ((VIEW + va) as *const [u32; 8]).read_volatile() }
    }
    /// The supervisor wrote this page of a process: its first word.
    fn filled(&mut self, at: (usize, u64), frame: usize) {
        if at.0 == ROOT_SPACE {
            self.written.insert(frame, self.begins(at.1));
        }
        let page = self.maps.iter().find(|((space, _), map)| *space != ROOT_SPACE && map.object == frame);
        if let (true, Some(((space, va), _))) = (at.0 == ROOT_SPACE && self.running(), page) {
            let who = self.threads.iter().find(|(_, t)| t.cnode.is_some() && t.vspace == *space).map_or(-1, |(tcb, _)| self.component(*tcb));
            println!("fill {who} {va:#x} {:#x}", self.begins(at.1)[0]);
        }
    }
    /// Which component a thread is: the one its faults are said to be of.
    fn component(&self, tcb: usize) -> i64 {
        let fault = |t: &Thread| t.cnode.and_then(|c| self.slots.get(&(c, t.fault))).map_or(0, |c| c.badge as i64);
        self.threads.get(&tcb).map_or(-1, |t| fault(t) - 16)
    }
    /// Which one answers at an endpoint: it may receive there.
    fn server(&self, endpoint: usize) -> i64 {
        let has = |t: &Thread| t.cnode.is_some_and(|c| c != ROOT && self.slots.range((c, 0)..(c, 64)).any(|(_, cap)| cap.object == endpoint && cap.rights & 2 != 0));
        self.threads.iter().find(|(_, t)| has(t)).map_or(-1, |(tcb, _)| self.component(*tcb))
    }
    /// All of the wiring in one number: two systems wired alike have the same.
    fn sum(&self) -> u64 {
        let owner = |space: usize| self.threads.iter().find(|(_, t)| t.cnode.is_some() && t.vspace == space).map_or(-99, |(tcb, _)| self.component(*tcb));
        let mut all = DefaultHasher::new();
        let mut maps: Vec<_> = self.maps.iter().map(|((space, va), m)| (owner(*space), *va, self.objects[m.object].pa, m.rights, m.attributes)).collect();
        maps.sort();
        maps.hash(&mut all);
        for ((cnode, slot), cap) in &self.slots {
            let whose = self.threads.iter().find(|(_, t)| t.cnode == Some(*cnode)).map_or(-99, |(tcb, _)| self.component(*tcb));
            (whose, slot, self.objects[cap.object].kind as u32, self.objects[cap.object].pa, cap.rights, cap.badge).hash(&mut all);
        }
        all.finish()
    }

    // ---- What happens ----

    /// The next message: its badge, its tag and its words. None: that was all.
    fn next(&mut self, buffer: *mut u64) -> Option<(u64, u64)> {
        const LANES: u64 = 0x0740_0000;
        let number = |s: &String| s.strip_prefix("0x").map_or_else(|| s.parse::<i64>().unwrap() as u64, |h| u64::from_str_radix(h, 16).unwrap());
        // SAFETY: the view of the supervisor's space.
        let word = |va: u64| (VIEW + va) as *mut u32;
        loop {
            let event = self.events.as_mut().unwrap().pop_front()?;
            println!("> {}", event.join(" "));
            let w: Vec<u64> = event[1..].iter().filter(|s| s.starts_with(|c: char| c.is_ascii_digit() || c == '-')).map(number).collect();
            let message = |badge: u64, label: u64, words: &[u64]| {
                for (i, w) in words.iter().enumerate() {
                    unsafe { buffer.add(1 + i).write(*w) };
                }
                Some((badge, label << 12 | words.len() as u64))
            };
            match event[0].as_str() {
                "fault" => return message(16 + w[0], w[1], &w[2..]),
                "ask" => {
                    let mut words = w[1..].to_vec();
                    words.resize(14, 0);
                    return message(w[0], 0, &words);
                }
                kind @ ("quiet" | "hang") => {
                    self.now += w[0] * self.board.hz / 1000;
                    if kind == "quiet" {
                        // Runtime's sign of life (layout.rs RUNTIME_ALIVE).
                        unsafe { word(LANES + 4 * 1021).write(self.now as u32) };
                    }
                    return Some((1 << 27, 0));
                }
                "word" => unsafe { word(w[0]).write(w[1] as u32) },
                "look" => println!("word {:#x} {:#x}", w[0], unsafe { word(w[0]).read() }),
                "sum" => println!("sum {:#x}", self.sum()),
                "faults" => {
                    extern "C" {
                        static last_fault: [u32; 6];
                        static open_fault: [u32; 6];
                    }
                    for (name, record) in unsafe { [("last_fault", last_fault), ("open_fault", open_fault)] } {
                        println!("{name} {}", record.map(|w| format!("{w:#x}")).join(" "));
                    }
                }
                "answer" => _ = self.answers.insert(event[1].clone(), w[0]),
                "refuse" => _ = self.silent.insert(w[0]),
                other => panic!("event {other}"),
            }
        }
    }
    /// A service is called.
    fn called(&mut self, endpoint: usize, words: usize, regs: &[u64; 4], buffer: *mut u64) -> (u64, [u64; 4]) {
        let who = self.server(endpoint);
        let shown: Vec<String> = (0..words.min(4)).map(|i| format!("{:#x}", regs[i])).collect();
        println!("call {who} {words} {}", shown.join(" "));
        if self.silent.contains(&(who as u64)) {
            return (0, [0; 4]);
        }
        (4..words).for_each(|i| unsafe { buffer.add(1 + i).write(0) });
        (words as u64, [0; 4])
    }

    // ---- The record ----

    fn json(&self) -> String {
        let mut out = String::from("{\"objects\": {");
        let seen: HashSet<usize> = self.slots.values().map(|c| c.object).chain(self.maps.values().map(|m| m.object)).collect();
        let mut objects: Vec<_> = seen.into_iter().filter(|o| !matches!(self.objects[*o].kind, Kind::Table)).collect();
        objects.sort();
        for (i, o) in objects.iter().enumerate() {
            let object = &self.objects[*o];
            let _ = write!(out, "{}\n\"{o}\": {{\"kind\": \"{:?}\", \"pa\": {}, \"bits\": {}, \"device\": {}}}", if i == 0 { "" } else { "," }, object.kind, object.pa, object.bits, object.device);
        }
        out += "},\n\"threads\": [";
        for (i, (tcb, t)) in self.threads.iter().filter(|(_, t)| t.cnode.is_some()).enumerate() {
            let fault = t.cnode.and_then(|c| self.slots.get(&(c, t.fault))).map_or(0, |c| c.badge);
            let bound = t.bound.map_or("null".into(), |b| b.to_string());
            let _ = write!(
                out,
                "{}\n{{\"tcb\": {tcb}, \"cnode\": {}, \"vspace\": {}, \"buffer\": {}, \"fault_badge\": {fault}, \"priority\": {}, \"most\": {}, \"core\": {}, \"flags\": {}, \"bound\": {bound}, \"started\": {}}}",
                if i == 0 { "" } else { "," }, t.cnode.unwrap(), t.vspace, t.buffer, t.priority, t.most, t.core, t.flags, t.started
            );
        }
        out += "],\n\"caps\": [";
        for (i, ((cnode, slot), c)) in self.slots.iter().filter(|(_, c)| self.objects[c.object].kind != Kind::Table).enumerate() {
            let _ = write!(out, "{}\n[{cnode}, {slot}, {}, {}, {}]", if i == 0 { "" } else { "," }, c.object, c.rights, c.badge);
        }
        out += "],\n\"maps\": [";
        for (i, ((space, va), m)) in self.maps.iter().enumerate() {
            let _ = write!(out, "{}\n[{space}, {va}, {}, {}, {}]", if i == 0 { "" } else { "," }, m.object, m.rights, m.attributes);
        }
        // The frames the supervisor wrote to: how they begin.
        out += "],\n\"words\": {";
        let here = self.maps.iter().filter(|((space, _), _)| *space == ROOT_SPACE).map(|((_, va), m)| (m.object, self.begins(*va)));
        let written: BTreeMap<_, _> = self.written.clone().into_iter().chain(here).filter(|(_, words)| *words != [0; 8]).collect();
        for (i, (object, words)) in written.iter().enumerate() {
            let _ = write!(out, "{}\n\"{object}\": {words:?}", if i == 0 { "" } else { "," });
        }
        out += "}}\n";
        out
    }
}
static KERNEL: Mutex<Option<Kernel>> = Mutex::new(None);

/// platform/sel4/sel4.rs, with cfg sel4_traced.
#[no_mangle]
unsafe extern "C" fn sel4_traced(call: i64, x0: &mut u64, tag: &mut u64, regs: &mut [u64; 4], buffer: *mut u64) {
    let mut kernel = KERNEL.lock().unwrap();
    let k = kernel.as_mut().unwrap();
    k.idle = if call == SYS_YIELD { k.idle + 1 } else { 0 };
    match call {
        SYS_CALL if k.objects[k.root(*x0).object].kind == Kind::Endpoint => {
            let words = (*tag & 0x7f) as usize;
            (*tag, *regs) = k.called(k.root(*x0).object, words, regs, buffer);
        }
        SYS_CALL => {
            let (label, caps, words) = (*tag >> 12, (*tag >> 7 & 3) as usize, (*tag & 0x7f) as usize);
            let word = |i: usize| if i < 4 { regs[i] } else { *buffer.add(1 + i) };
            let words: Vec<u64> = (0..words).map(word).collect();
            let caps = std::array::from_fn(|i| if i < caps { *buffer.add(122 + i) } else { 0 });
            let (error, answer) = k.operate(*x0, label, caps, &words);
            *tag = error << 12 | 1;
            *regs = [answer, 0, 0, 0];
        }
        SYS_NBRECV if k.objects[k.root(*x0).object].kind == Kind::Notification => (*x0, *tag) = (1, 0),
        // It waits for a message: the system runs.
        SYS_RECV | SYS_NBRECV => {
            if k.events.is_none() {
                print!("{}", k.json());
                std::process::exit(0);
            }
            let Some((badge, new)) = k.next(buffer) else { std::process::exit(0) };
            (*x0, *tag) = (badge, new);
            *regs = std::array::from_fn(|i| *buffer.add(1 + i));
        }
        SYS_REPLY => {
            let words: Vec<String> = (0..(*tag & 0x7f) as usize).map(|i| if i < 4 { regs[i] } else { *buffer.add(1 + i) } as u32).map(|w| format!("{w:#x}")).collect();
            println!("reply {}", words.join(" "));
        }
        SYS_YIELD if k.idle > 100_000 => {
            extern "C" {
                static check_failed: [u32; 2];
            }
            if k.events.is_some() {
                println!("stopped {} {}", check_failed[0], check_failed[1]);
                std::process::exit(0);
            }
            eprintln!("The supervisor stopped: the kernel refused the call of line {} with {}", check_failed[0], check_failed[1]);
            std::process::exit(1);
        }
        SYS_YIELD | SYS_SEND | SYS_NBSEND | SYS_DEBUG_PUT => {}
        _ => panic!("kernel call {call}"),
    }
}
#[no_mangle]
extern "C" fn sel4_clock(frequency: bool) -> u64 {
    let mut kernel = KERNEL.lock().unwrap();
    let k = kernel.as_mut().unwrap();
    k.now += k.board.hz / 10_000;
    if frequency { k.board.hz } else { k.now }
}

// ---- The other programs in the root task ----

static WITHOUT: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// A package of a page of code, a page of data and one of zeros.
const PACKAGE: usize = 24 + 0x2000 + 80;
#[repr(align(8))]
struct Packages([[u8; PACKAGE]; 33]);
static mut PACKAGES: Packages = Packages([[0; PACKAGE]; 33]);

#[repr(C)]
struct Rules {
    kind: u32,
    touch: *const u8,
}
#[no_mangle]
unsafe extern "C" fn catalog_parse(
    _archive: *const u8, _limit: u32, factory: bool, rules: &Rules, found: &mut [*const u8; 32], _floors: &mut *const u8, _bytes: &mut u32,
) -> bool {
    if !factory {
        return false;
    }
    let without = WITHOUT.lock().unwrap();
    for id in (1..32).filter(|id| !(15..21).contains(id) && !without.contains(id)) {
        found[id as usize] = package(id, rules.kind);
    }
    true
}
unsafe fn package(id: u32, kind: u32) -> *const u8 {
    // The packages that have something beside them: the Moto G Pure's touch firmware and radio, the Play's radio.
    let abi = match (kind & 3, id) {
        (1, 4) => 6,
        (1, 7) => 7,
        (2, 7) => 8,
        _ => 1,
    };
    let at = (&raw mut PACKAGES.0[id as usize]).cast::<u8>();
    // The apps' leave out the second half of their code's page, which is blank.
    let blank = if (10..15).contains(&id) { 0x800 } else { 0 };
    for (i, word) in [0x324b_5056, 0x6400_0000 | abi, id, blank << 20 | 0x1000 | 1, 0x2000 - blank, id].into_iter().enumerate() {
        at.cast::<u32>().add(i).write(word);
    }
    at.add(24).cast::<u32>().write(0xc0de);
    at.add(24 + 0x1000 - blank as usize).cast::<u32>().write(0xda7a);
    at
}
#[no_mangle]
static builtin_catalog: [u8; 16] = [0; 16];
#[no_mangle]
static builtin_catalog_end: [u8; 0] = [];
#[no_mangle]
static mut recovery_manager: [u32; PACKAGE / 4] = [0; PACKAGE / 4];
#[no_mangle]
static touch_assets: [u8; 9000] = [0; 9000];
#[no_mangle]
static touch_assets_end: [u8; 0] = [];

/// What it calls and nothing here depends on: an event may say what one answers.
macro_rules! quiet {
    ($($name:ident => $answer:expr;)*) => { $(#[no_mangle] extern "C" fn $name() -> u64 { asked(stringify!($name), $answer) })* };
}
fn asked(name: &str, usual: u64) -> u64 {
    let kernel = KERNEL.lock().unwrap();
    let k = kernel.as_ref().unwrap();
    let answer = k.answers.get(name).copied().unwrap_or(usual);
    if k.events.is_some() {
        println!("{name} = {answer:#x}");
    }
    answer
}
quiet! {
    catalog_begin => 0; catalog_package => 0; catalog_update => 0; catalog_installs => 0; catalog_title => 0; catalog_crc32 => 0;
    package_trial_healthy => 0; package_trial_fault_rejects => 0; package_detached_verify => 0; package_sha256 => 0;
    ota_request => 0; ota_back => 0; ota_system_version => 0; ota_mark_restart => 0; ota_mark_due => 0; ota_mark_result => 0; ota_mark_hold => 0;
    volume_load => 0; volume_commit => 0; volume_reject => 0;
    m4u_build => 1; m4u_enable => 0xf; m4u_disable => 0; record_boot_stage => 0;
}

/// The view of the supervisor's address space: memory.rs `place`.
const VIEW: u64 = 0x200_0000_0000;
fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let board = board(&arguments[1]);
    // "-", or the file with the events.
    let events = (arguments[2] != "-").then(|| {
        let text = std::fs::read_to_string(&arguments[2]).unwrap();
        text.lines().map(|line| line.split_whitespace().map(String::from).collect()).filter(|event: &Vec<String>| !event.is_empty()).collect()
    });
    WITHOUT.lock().unwrap().extend(arguments[3..].iter().map(|a| a.parse::<u32>().unwrap()).chain(board.absent.iter().copied()));
    extern "C" {
        fn mmap(at: *mut u8, bytes: usize, protection: i32, flags: i32, file: i32, offset: i64) -> *mut u8;
        fn root_main(boot: *const u64) -> !;
    }
    // Anonymous, private, at this address, and none of it kept free for us.
    let flags = 2 | 0x10 | if cfg!(target_os = "macos") { 0x1000 | 0x40 } else { 0x20 | 0x4000 };
    let mut words = [0u64; 137];
    let mut boot = vec![0u64; 21 + 2 * BOOT_UNTYPEDS];
    let cores = board.cores;
    let (kernel, untypeds) = Kernel::new(board, events);
    assert!(untypeds.len() <= BOOT_UNTYPEDS);
    // seL4_BootInfo.
    let last = FIRST_UNTYPED + untypeds.len() as u64;
    (boot[2], boot[4], boot[5], boot[6], boot[19], boot[20]) = (cores, words.as_mut_ptr() as u64, last, 1 << 17, FIRST_UNTYPED, last);
    for (i, (pa, bits, device)) in untypeds.into_iter().enumerate() {
        (boot[21 + 2 * i], boot[22 + 2 * i]) = (pa, bits as u64 | (device as u64) << 8);
    }
    *KERNEL.lock().unwrap() = Some(kernel);
    // SAFETY: nothing of ours is there; the rest is the supervisor's business.
    unsafe {
        assert!(mmap(VIEW as *mut u8, 1 << 32, 3, flags, -1, 0) as u64 == VIEW, "no room for the supervisor's address space");
        let manager = package(9, 0);
        std::ptr::copy_nonoverlapping(manager, (&raw mut recovery_manager).cast(), PACKAGE);
        root_main(boot.as_ptr())
    }
}
