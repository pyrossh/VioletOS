//! What apps ask VioletOS for: the Open Runtime's side of the native
//! protocol (../arch/native_ops.rs, which says what each operation takes and
//! answers).
//!
//! A thread calls its own endpoint with an operation and up to four words
//! (`Call`). `syscall` holds the call back while its app is frozen, asks
//! Violet Shield and the capability policy, serves it (`dispatch`), and
//! answers the thread or leaves it waiting (`Outcome`, mod.rs `Wait`).
//! Errors are negative numbers, by the constants below.
use super::abi::*;
use super::arch::{self, native_ops as ops};
use super::device::{Kind, OpenFile, BUFFER_BYTES, HEIGHT, STRIDE, WIDTH};
use super::fs::{self, S_IFCHR, S_IFDIR, S_IFMT};
use super::policy::{AccessMode, Action};
use super::shield;
use super::sys;
use super::vma::Va;
use super::{FileRef, Log, Runtime, Wait};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

// Violet Shield reads OPEN's flags by its own names (shield.rs).
const _: () = assert!(shield::O_ACCMODE == ops::OPEN_WRITE | ops::OPEN_READ_WRITE && shield::O_CREAT == ops::OPEN_CREATE && shield::O_TRUNC == ops::OPEN_EMPTY);

pub const EPERM: i32 = -1;
pub const ENOENT: i32 = -2;
pub const EIO: i32 = -5;
pub const EBADF: i32 = -9;
pub const EAGAIN: i32 = -11;
pub const ENOMEM: i32 = -12;
pub const EACCES: i32 = -13;
pub const EFAULT: i32 = -14;
pub const EBUSY: i32 = -16;
pub const EEXIST: i32 = -17;
pub const ENODEV: i32 = -19;
pub const ENOTDIR: i32 = -20;
pub const EISDIR: i32 = -21;
pub const EINVAL: i32 = -22;
pub const EMFILE: i32 = -24;
pub const ENOTTY: i32 = -25;
pub const ESPIPE: i32 = -29;
pub const ENOSYS: i32 = -38;
pub const ENOTEMPTY: i32 = -39;
pub const ENETDOWN: i32 = -100;
pub const ETIMEDOUT: i32 = -110;

/// The most descriptors an app has at once.
const MAX_FDS: usize = 1024;
/// OPEN's flags that say how the descriptor is used (0: read only).
const ACCESS: u32 = ops::OPEN_WRITE | ops::OPEN_READ_WRITE;

/// A developer trace (USB "@sys trace NAME"): every failed call of the apps
/// started from /apps/NAME is logged with its errno and the last path it
/// named. Empty: off. The runtime's loop is single-threaded.
static mut TRACE: String = String::new();
static mut TRACE_PATH: String = String::new();
static mut TRACE_IO: bool = false;
/// Trace lines kept for "@sys tracedump" (the log ring holds 4 KiB): at most
/// TRACE_KEEP, the oldest dropped first.
static mut TRACE_BUF: alloc::collections::VecDeque<String> = alloc::collections::VecDeque::new();
const TRACE_KEEP: usize = 30_000;
fn trace_line(line: String) {
    // Milliseconds since boot first: where the time goes between calls.
    let line = alloc::format!("{} {}", sys::now_ns() / 1_000_000, line);
    let b = unsafe { &mut *core::ptr::addr_of_mut!(TRACE_BUF) };
    if b.len() >= TRACE_KEEP {
        b.pop_front();
    }
    b.push_back(line);
}
/// Log (and forget) the oldest kept trace lines, up to about 3 KiB; how many remain.
pub fn trace_dump() -> usize {
    let b = unsafe { &mut *core::ptr::addr_of_mut!(TRACE_BUF) };
    let mut bytes = 0;
    while let Some(l) = b.front() {
        if bytes + l.len() > 3000 {
            break;
        }
        bytes += l.len() + 8;
        crate::log!("T {}", l);
        b.pop_front();
    }
    b.len()
}
static mut TRACE_FAULTS: bool = false;
/// "NAME", "NAME io" (also every memory, descriptor and socket call) or
/// "NAME faults" (also every page fault: "PID F address access kind µs").
pub fn set_trace(spec: &str) {
    let mut words = spec.split_whitespace();
    let name = words.next().unwrap_or("");
    let mode = words.next();
    unsafe {
        TRACE_IO = mode == Some("io");
        TRACE_FAULTS = mode == Some("faults");
        (*core::ptr::addr_of_mut!(TRACE_BUF)).clear();
        *core::ptr::addr_of_mut!(TRACE) = String::from(name);
    }
}
/// Whether faults of the app started from `path` are traced.
pub(super) fn tracing_faults(path: &str) -> bool {
    (unsafe { TRACE_FAULTS }) && traced(path)
}
/// A traced page fault: what it was and how long the loop took to serve it.
pub(super) fn trace_fault(pid: u32, addr: u64, access: super::vma::Access, kind: &str, ns: u64) {
    trace_line(alloc::format!("{} F {:#x} {:?} {} {}", pid, addr, access, kind, ns / 1000));
}
fn traced(path: &str) -> bool {
    let t = unsafe { &*core::ptr::addr_of!(TRACE) };
    !t.is_empty() && path.strip_prefix("/apps/").and_then(|r| r.strip_prefix(t.as_str())).is_some_and(|r| r.is_empty() || r.starts_with('/'))
}
fn trace_path(p: &str) {
    let t = unsafe { &mut *core::ptr::addr_of_mut!(TRACE_PATH) };
    if !unsafe { &*core::ptr::addr_of!(TRACE) }.is_empty() {
        t.clear();
        t.push_str(p);
    }
}

/// A call as the app made it: its message's words (native_ops.rs).
#[derive(Clone, Copy)]
pub struct Call {
    pub op: u32,
    pub n: u32,
    pub a: u64,
    pub b: u64,
    pub c: u64,
}
impl Call {
    pub fn of(words: &[u64; 16]) -> Call {
        Call { op: words[0] as u32, n: (words[0] >> 32) as u32, a: words[1], b: words[2], c: words[3] }
    }
    /// `n`, where it is a descriptor.
    pub fn fd(&self) -> i32 {
        self.n as i32
    }
}
/// A length the app gave. One call moves far less than 4 GiB (device.rs
/// RW_SLICE), so more than that asks for as much as there can be.
fn count(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

pub enum Outcome {
    Done(i32),
    /// Done, with a whole word: an address, a position in a file.
    Whole(u64),
    Block(Wait, Option<u64>),
    /// The thread or its whole app ended; nothing to answer.
    Gone,
}
use Outcome::*;

/// `v` rounded up to `a` (a power of two), or None past the address space.
fn round_up(v: Va, a: Va) -> Option<Va> {
    Some(v.checked_add(a - 1)? & !(a - 1))
}
/// An address or length as the Shield's 32-bit telemetry field records it
/// (system/sentinel common.rs): saturated, for the log only.
fn telemetry(v: Va) -> u32 {
    v.min(Va::from(u32::MAX)) as u32
}

impl Runtime {
    pub fn syscall(&mut self, i: usize, slot: usize, call: Call) {
        self.meter.current = call.op;
        // Apply any pending VM snapshot resume entropy + wall clock before any
        // call (RANDOM, /dev/urandom) is served.
        self.poll_resume_info();
        // When calls arrive is a little unpredictable: it goes into the random generator.
        self.entropy.stir(sys::counter() as u32);
        // An app the lifecycle froze: a thread that called before it was
        // suspended makes the call again when the app thaws (mod.rs `defer_call`).
        if self.apps[i].as_ref().is_some_and(|a| a.frozen.is_none() && a.life.state == super::lifecycle::State::Frozen) {
            return self.defer_call(i, slot);
        }
        // A frozen app's thread that reached here before it was suspended waits too.
        let outcome = if self.apps[i].as_ref().map_or(false, |a| a.frozen.is_some()) {
            Block(Wait::Frozen, None)
        } else if self.family_frozen(i) {
            // Violet Shield froze another program of its owner: the call is
            // made again once none is frozen (device.rs `ready`).
            Block(Wait::Family, None)
        } else if self.quarantine_blocks(i, &call) {
            // Violet Shield: a quarantined app cannot send, on old connections either.
            Done(EACCES)
        } else {
            trace_path("");
            // What this call may change, for the threads waiting on it (waitset.rs).
            let keys = self.fd_keys(i, call.fd());
            let o = self.dispatch(i, slot, call);
            for k in keys {
                self.waits.touch(k);
            }
            // An I/O error, a full disk or a file too large is never
            // silent: the call, who made it and the file its descriptor
            // names, a few times a second at most.
            if let Done(r) = o {
                if matches!(r, -5 | -27 | -28) {
                    self.note_io_error(i, &call, r);
                }
            }
            // (An exit ends the app: there is nothing left to trace.)
            if let Some(app) = self.apps[i].as_ref().filter(|a| traced(&a.path)) {
                let p = unsafe { &*core::ptr::addr_of!(TRACE_PATH) };
                // "io": memory, descriptors (opens with their paths) and
                // sockets, whatever they answer.
                let io = unsafe { TRACE_IO } && call.op >= ops::MAP;
                let what = alloc::format!("{} {} {} {:#x}", app.pid, call.op, call.n, call.a);
                match o {
                    Done(r) if io || (-4095..0).contains(&r) && !matches!(r, EAGAIN | ETIMEDOUT) => trace_line(alloc::format!("{} = {} {}", what, r, p)),
                    Whole(r) if io => trace_line(alloc::format!("{} = {:#x}", what, r)),
                    Block(..) if io => trace_line(alloc::format!("{} waits", what)),
                    _ => {}
                }
            }
            // Violet Shield: UDP bytes count toward the exfiltration limit too.
            if let Done(r) = o { self.shield_after(i, &call, r); }
            o
        };
        self.finish(i, slot, outcome);
    }

    fn note_io_error(&self, i: usize, call: &Call, r: i32) {
        static TOLD: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
        let now = super::sys::now_ns();
        if now.wrapping_sub(TOLD.load(core::sync::atomic::Ordering::Relaxed)) < 250_000_000 {
            return;
        }
        TOLD.store(now, core::sync::atomic::Ordering::Relaxed);
        let Some(a) = self.apps[i].as_ref() else { return };
        let path = match self.file(i, call.fd()).map(|f| f.borrow().kind.clone_path()) {
            Some(Some(p)) => p,
            _ => String::new(),
        };
        crate::log!("io: {} (pid {}) operation {} = errno {} {}", a.name, a.pid, call.op, -r, path);
    }

    /// Answer a call, or leave its thread waiting.
    fn finish(&mut self, i: usize, slot: usize, outcome: Outcome) {
        if self.apps[i].is_none() {
            return;
        }
        match outcome {
            Done(r) => sys::reply(sys::Answer::result(r)),
            Whole(v) => sys::reply(sys::Answer::Result(v)),
            Block(wait, deadline) => {
                let reply = self.k.slot();
                if sys::save_caller(reply).is_err() || (sys::mcs() && self.k.refill_reply().is_err()) {
                    self.k.release(reply);
                    return sys::reply(sys::Answer::result(EAGAIN));
                }
                let t = &mut self.apps[i].as_mut().unwrap().threads[slot];
                t.reply = Some(reply);
                t.wait = Some(wait);
                t.deadline = deadline;
                self.file_wait(i, slot);
            }
            Gone => {}
        }
    }

    // ---- app memory helpers ----
    pub(super) fn rd(&mut self, i: usize, va: Va, len: usize) -> Option<Vec<u8>> {
        let app = self.apps[i].as_mut()?;
        // `len` is the app's word: checked against its regions before any
        // of the runtime's heap is spent on it (vma.rs `buffer`).
        let mut v = super::vma::buffer(&app.space.vmas, va, len)?;
        app.space.read(&mut self.k, &mut self.pool, va, &mut v).then_some(v)
    }
    pub(super) fn wr(&mut self, i: usize, va: Va, data: &[u8]) -> bool {
        let app = self.apps[i].as_mut().unwrap();
        app.space.write(&mut self.k, &mut self.pool, va, data)
    }
    fn rd32(&mut self, i: usize, va: Va) -> Option<u32> {
        let app = self.apps[i].as_mut()?;
        app.space.read_u32(&mut self.k, &mut self.pool, va)
    }
    /// A 64-bit word of the app.
    fn rdword(&mut self, i: usize, va: Va) -> Option<Va> {
        let b = self.rd(i, va, 8)?;
        Some(u64::from_le_bytes(b[..8].try_into().unwrap()))
    }
    fn wr32(&mut self, i: usize, va: Va, v: u32) -> bool {
        self.wr(i, va, &v.to_le_bytes())
    }
    fn rstr(&mut self, i: usize, va: Va) -> Option<String> {
        let app = self.apps[i].as_mut()?;
        app.space.read_string(&mut self.k, &mut self.pool, va, 4096)
    }
    pub(super) fn file(&self, i: usize, fd: i32) -> Option<FileRef> {
        self.apps[i].as_ref()?.fds.get(fd as usize)?.clone()
    }
    /// A new descriptor of app `i` for `f`: the lowest number that is free.
    pub(super) fn install(&mut self, i: usize, f: OpenFile) -> i32 {
        self.install_ref(i, Rc::new(RefCell::new(f)))
    }
    fn install_ref(&mut self, i: usize, f: FileRef) -> i32 {
        let app = self.apps[i].as_mut().unwrap();
        let pos = app.fds.iter().position(|f| f.is_none()).unwrap_or(app.fds.len());
        if pos >= MAX_FDS {
            return EMFILE;
        }
        if pos == app.fds.len() {
            app.fds.push(None);
        }
        app.fds[pos] = Some(f);
        pos as i32
    }
    /// The path at `ptr`, from the root and with no `.` or `..` left in it.
    fn path(&mut self, i: usize, ptr: Va) -> Result<String, i32> {
        let path = fs::normalize("/", &self.rstr(i, ptr).ok_or(EFAULT)?);
        trace_path(&path);
        // The passcode record is the runtime's alone (trusted_ui.rs).
        if super::trusted_ui::private_path(&path) {
            return Err(ENOENT);
        }
        Ok(path)
    }
    /// The wall clock, seconds since 1970: the build time until a network
    /// sets the clock (timesync.rs).
    pub fn wall_secs(&self) -> u32 {
        (super::timesync::wall_ns(sys::now_ns()) / 1_000_000_000) as u32
    }

    fn dispatch(&mut self, i: usize, slot: usize, call: Call) -> Outcome {
        let Call { op, n, a, b, c } = call;
        let fd = call.fd();
        match op {
            // ---- the program and its threads ----
            ops::EXIT => {
                self.apps[i].as_mut().unwrap().exit_code = Some(n as i32 & 0xff);
                self.reap(i);
                Gone
            }
            ops::THREAD_EXIT => self.exit_thread(i, slot),
            ops::SPAWN => self.spawn_thread(i, a, b, c),
            ops::FUTEX_WAIT => {
                let Some(current) = self.rd32(i, a) else { return Done(EFAULT) };
                if current != n {
                    return Done(EAGAIN);
                }
                let deadline = (b != ops::FOREVER).then(|| sys::now_ns().saturating_add(b));
                Block(Wait::Futex { app: i, addr: a }, deadline)
            }
            ops::FUTEX_WAKE => Done(self.futex_wake(i, a, n as usize) as i32),
            // After the calls already waiting (mod.rs Wait::Yield).
            ops::YIELD => Block(Wait::Yield, None),
            ops::SLEEP => Block(Wait::Sleep, Some(sys::now_ns().saturating_add(a))),
            // The cores apps run on (sys.rs `cores`: eight on the handset).
            ops::CORES => Done(super::cores::abreast(sys::cores()) as i32),
            ops::PID => Done(self.apps[i].as_ref().unwrap().pid as i32),
            ops::RANDOM => self.random(i, a, b),
            // ---- memory ----
            ops::MAP => self.map(i, a, b as u32, (b >> 32) as u32, fd, c),
            ops::UNMAP => {
                if a & 0xfff != 0 || b == 0 {
                    return Done(EINVAL);
                }
                let space = &self.apps[i].as_ref().unwrap().space;
                let top = space.layout.user_top;
                let end = round_up(b, 4096).map_or(top, |l| a.saturating_add(l).min(top));
                // The clock page is the runtime's: it is never unmapped.
                if space.pinned(a, end) {
                    return Done(EINVAL);
                }
                // A split past the bound on an app's regions (vma.rs MAX_REGIONS).
                if !space.room(a, end, 0) {
                    return Done(ENOMEM);
                }
                self.sync_shared(i, a, end, true);
                self.unmap(i, a, end);
                Done(0)
            }
            ops::PROTECT => {
                if let Some(o) = self.gate_code(i, n, a, b) {
                    return o;
                }
                // The W^X policy (vma.rs) answers EACCES: no writable and
                // executable memory, and no data turned into code.
                let Some(end) = round_up(b, 4096).and_then(|l| a.checked_add(l)) else { return Done(ENOMEM) };
                let space = &mut self.apps[i].as_mut().unwrap().space;
                if !space.room(a, end, 0) {
                    return Done(ENOMEM);
                }
                Done(space.protect(a, end, n & 7).err().unwrap_or(0))
            }
            // ---- files and devices ----
            ops::OPEN => self.open(i, a, n),
            ops::CLOSE => {
                let Some(file) = self.apps[i].as_mut().unwrap().fds.get_mut(fd as usize).and_then(|f| f.take()) else { return Done(EBADF) };
                let mic = matches!(file.borrow().kind, Kind::Mic { .. });
                drop(file);
                if mic {
                    self.sync_mic_keep_asleep();
                }
                Done(0)
            }
            ops::READ => {
                let len = count(b);
                if let Some(o) = self.stored_io(i, fd, a, len, false) { return o; }
                self.read(i, fd, a, len)
            }
            ops::WRITE => {
                let len = count(b);
                if let Some(o) = self.stored_io(i, fd, a, len, true) { return o; }
                let r = self.write(i, fd, a, len);
                if r == EAGAIN {
                    // A blocking stream or connection waits for room.
                    let wait = self.file(i, fd).and_then(|f| f.borrow().room_wait(fd, a, len));
                    return wait.map_or(Done(r), |w| Block(w, None));
                }
                // A present the panel is still reading answers once it is copied.
                let screen = self.file(i, fd).map_or(false, |f| matches!(f.borrow().kind, Kind::Screen));
                if screen && r > 0 && self.present_pending(i) {
                    return Block(Wait::Present { result: r }, None);
                }
                Done(r)
            }
            ops::READV | ops::WRITEV => self.vectored(i, fd, a, count(b), op == ops::WRITEV),
            ops::SEEK => {
                let Some(f) = self.file(i, fd) else { return Done(EBADF) };
                let size = {
                    let f = f.borrow();
                    match &f.kind {
                        Kind::File { .. } if f.handle().is_some() => super::data::hstat(f.handle().unwrap_or(0)).map_or(0, |s| s.size) as i64,
                        Kind::File { path } => self.fs.stat_as(&self.who(i, path), path).map_or(0, |s| s.size) as i64,
                        Kind::Detached { shm, .. } => shm.size() as i64,
                        Kind::Dir { .. } => 0,
                        _ => return Done(ESPIPE),
                    }
                };
                let mut f = f.borrow_mut();
                let from = match b {
                    0 => 0,
                    1 => f.offset as i64,
                    2 => size,
                    _ => return Done(EINVAL),
                };
                match from.checked_add(a as i64) {
                    Some(new) if new >= 0 => {
                        f.offset = new as u64;
                        Whole(new as u64)
                    }
                    _ => Done(EINVAL),
                }
            }
            ops::STAT => {
                let p = match self.path(i, a) { Ok(p) => p, Err(e) => return Done(e) };
                Done(self.stat(i, &p, b))
            }
            ops::FSTAT => Done(self.fstat(i, fd, b)),
            ops::LIST => self.list(i, fd, a, count(b)),
            ops::MKDIR => {
                let p = match self.path(i, a) { Ok(p) => p, Err(e) => return Done(e) };
                // Violet Shield. A folder that exists changes nothing and keeps its EEXIST.
                if self.fs.stat(&p).is_none() { if let Some(o) = self.gate_change(i, &p) { return o; } }
                // A name the app can see is EEXIST before any write permission
                // (policy, manifest.rs): `create_dir_all` makes every parent
                // and expects EEXIST for /data itself, which the file bridge
                // would refuse as a write.
                if self.fs.stat(&p).is_some() && self.path_allowed(i, &p, false).is_ok() { return Done(EEXIST); }
                if let Err(e) = self.path_allowed(i, &p, true) { return Done(e); }
                let who = self.who(i, &p);
                Done(self.fs.mkdir_as(&who, &p).err().unwrap_or(0))
            }
            ops::RMDIR | ops::UNLINK => {
                let dir = op == ops::RMDIR;
                let p = match self.path(i, a) { Ok(p) => p, Err(e) => return Done(e) };
                if let Some(o) = self.gate_change(i, &p) { return o; } // Violet Shield
                if let Err(e) = self.path_allowed(i, &p, true) { return Done(e); } // policy (manifest.rs)
                let who = self.who(i, &p);
                let kept = match self.keep_open(i, &p, dir) {
                    Ok(k) => k,
                    Err(e) => return Done(e),
                };
                Done(match self.fs.unlink_as(&who, &p, dir) {
                    Ok(()) => {
                        if let Some(k) = kept { k.detach(); }
                        0
                    }
                    Err(e) => e,
                })
            }
            ops::RENAME => {
                let from = match self.path(i, a) { Ok(p) => p, Err(e) => return Done(e) };
                let to = match self.path(i, b) { Ok(p) => p, Err(e) => return Done(e) };
                // Violet Shield: a rename changes both names and takes the contents along.
                if let Some(o) = self.gate_rename(i, &from, &to) { return o; }
                if let Err(e) = self.path_allowed(i, &from, true).and(self.path_allowed(i, &to, true)) { return Done(e); } // policy
                let who = self.who(i, if from.starts_with(super::data::DIR) { &from } else { &to });
                let kept = match self.keep_open(i, &to, from == to) {
                    Ok(k) => k,
                    Err(e) => return Done(e),
                };
                Done(match self.fs.rename_as(&who, &from, &to) {
                    Ok(()) => {
                        if let Some(k) = kept { k.detach(); }
                        self.retarget(&from, &to);
                        0
                    }
                    Err(e) => e,
                })
            }
            ops::TRUNCATE => Done(self.truncate(i, fd, a).err().unwrap_or(0)),
            // /data is written back before this answers 0, and it says so when
            // it could not be (data::fsync), for the file (or folder) of the
            // descriptor only.
            ops::SYNC => {
                let Some(f) = self.file(i, fd) else { return Done(EBADF) };
                let path = match &f.borrow().kind { Kind::File { path } | Kind::Dir { path, .. } => path.clone(), _ => return Done(0) };
                // The write-back carries it on while other calls are served (Wait::Sync).
                let who = self.who(i, &path);
                match super::data::fsync(&mut self.fs, &who, Some(&path), i, sys::now_ns()) {
                    super::data::Sync::Now(r) => Done(r),
                    super::data::Sync::Later(id) => Block(Wait::Sync { id }, None),
                }
            }
            ops::DUP => match self.file(i, fd) {
                Some(f) => Done(self.install_ref(i, f)),
                None => Done(EBADF),
            },
            ops::IOCTL => self.ioctl(i, fd, a as u32, b),
            ops::FCNTL => {
                const SET: u32 = ops::OPEN_NONBLOCK | ops::OPEN_APPEND;
                let Some(f) = self.file(i, fd) else { return Done(EBADF) };
                let mut f = f.borrow_mut();
                match a {
                    3 => Done(f.flags as i32),
                    4 => {
                        f.flags = (f.flags & !SET) | (b as u32 & SET);
                        Done(0)
                    }
                    _ => Done(EINVAL),
                }
            }
            ops::POLL => {
                let timeout = (n as i32 >= 0).then(|| u64::from(n) * 1_000_000);
                self.poll(i, a, count(b), timeout)
            }
            // ---- sockets: TCP through Radio, DNS answered here (sockets.rs) ----
            // The net capability (policy.rs) is checked where a socket is made.
            // While the user is asked (trusted_ui.rs), SOCKET waits for the answer and runs again.
            ops::SOCKET if !self.may(i, super::policy::Cap::Net) => match self.consent_wait(i, super::policy::Cap::Net) {
                Some(w) => Block(w, None),
                None => Done(EACCES),
            },
            ops::SOCKET => Done(self.socket(i, n, a as u32)),
            ops::BIND => self.bind(i, fd, a),
            ops::CONNECT => self.connect(i, fd, a),
            ops::LISTEN => self.listen(i, fd, a as i32),
            ops::ACCEPT => self.accept(i, fd, a),
            ops::LOCAL | ops::PEER => self.socket_name(i, fd, a, op == ops::PEER),
            ops::SEND => self.send_call(i, fd, a, count(b), c),
            ops::RECEIVE => self.recv_call(i, fd, a, count(b), c),
            ops::SHUTDOWN => self.shutdown(i, fd, a),
            ops::PATIENCE => self.patience(i, fd, a),
            ops::FAILURE => self.failure(i, fd, a),
            _ => {
                let app = self.apps[i].as_ref().unwrap();
                crate::log!("{}: unknown operation {}", app.name, op);
                Done(ENOSYS)
            }
        }
    }

    // ---- threads ----

    fn exit_thread(&mut self, i: usize, slot: usize) -> Outcome {
        let (clear, tcb) = {
            let t = &self.apps[i].as_ref().unwrap().threads[slot];
            (t.clear, t.tcb)
        };
        if clear != 0 {
            self.wr32(i, clear, 0);
            self.futex_wake(i, clear, 1);
        }
        sys::tcb_suspend(tcb);
        let app = self.apps[i].as_mut().unwrap();
        app.threads[slot].alive = false;
        if !app.threads.iter().any(|t| t.alive) {
            app.exit_code.get_or_insert(0);
            self.reap(i);
        }
        Gone
    }

    /// A thread at `entry` on stack `sp`, which it also gets as its argument,
    /// with the capability it calls on beside it (its own, by its slot:
    /// system/procmgr/server.rs `thread`). `clear` is cleared and woken when
    /// it ends.
    fn spawn_thread(&mut self, i: usize, entry: Va, sp: Va, clear: Va) -> Outcome {
        let slot = Runtime::next_thread(self.apps[i].as_ref().unwrap());
        let c = arch::start_context(entry, sp, [sp, slot as u64 + ops::MAIN_ENDPOINT]);
        let tid = self.next_pid_bump();
        let Ok(child) = self.spawn(i, tid, c) else { return Done(EAGAIN) };
        self.apps[i].as_mut().unwrap().threads[child].clear = clear;
        Done(tid as i32)
    }

    pub fn futex_wake(&mut self, i: usize, addr: Va, count: usize) -> usize {
        let waiting: Vec<usize> = self.apps[i]
            .as_ref()
            .map(|app| {
                app.threads
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| matches!(t.wait, Some(Wait::Futex { addr: w, .. }) if w == addr))
                    .map(|(s, _)| s)
                    .take(count)
                    .collect()
            })
            .unwrap_or_default();
        for &s in &waiting {
            self.wake(i, s, 0);
        }
        waiting.len()
    }

    /// RANDOM: at most 256 KiB a call (the count comes back short), and EIO
    /// rather than predictable bytes if the generator was never seeded.
    fn random(&mut self, i: usize, buf: Va, len: u64) -> Outcome {
        let len = len.min(256 << 10) as usize;
        // All of it must be writable before any of it is written.
        if !self.apps[i].as_ref().unwrap().space.writable(buf, len) {
            return Done(EFAULT);
        }
        let mut chunk = [0u8; 256];
        let mut done = 0;
        while done < len {
            let n = (len - done).min(chunk.len());
            if !self.entropy.fill(&mut chunk[..n]) {
                return Done(EIO);
            }
            if !self.wr(i, buf + done as Va, &chunk[..n]) {
                return Done(EFAULT);
            }
            done += n;
        }
        Done(len as i32)
    }

    // ---- files ----

    fn open(&mut self, i: usize, ptr: Va, flags: u32) -> Outcome {
        let path = match self.path(i, ptr) {
            Ok(p) => p,
            Err(e) => return Done(e),
        };
        let mode: AccessMode = super::shield::open_mode(flags, self.fs.stat(&path).is_some());
        // Violet Shield sees the same private copy of the path that is opened below,
        // and judges the open by what it does (emptying and creating write; read and write also reads).
        match self.gate_open(i, &path, flags) {
            super::Gate::Allow => {}
            super::Gate::Deny => return Done(EACCES),
            super::Gate::Frozen => return Block(Wait::Frozen, None),
            super::Gate::Killed => return Gone,
        }
        if path == "/dev/violet/usb-serial" && !super::usb_serial::present() {
            return Done(ENODEV);
        }
        // The capability policy (manifest.rs): after the Shield, so its
        // telemetry still sees the attempt; files by namespace, devices by capability.
        if let Err(e) = self.open_allowed(i, &path, mode == AccessMode::Write) {
            // The user is being asked (trusted_ui.rs): wait for the answer, then open again.
            let asking = super::policy::device_cap(&path).ok().flatten().and_then(|c| self.consent_wait(i, c));
            return match asking {
                Some(_) if flags & ops::OPEN_NONBLOCK != 0 => Done(EAGAIN),
                Some(w) if e == EACCES => Block(w, None),
                _ => Done(e),
            };
        }
        if let Some(name) = path.strip_prefix("/dev/") {
            match self.open_device(i, name, flags) {
                Ok(Some(kind)) => return Done(self.install(i, OpenFile::new(kind, flags))),
                Ok(None) => {}
                Err(e) => return Done(e),
            }
        }
        let now = self.wall_secs();
        let kind = match self.fs.stat_as(&self.who(i, &path), &path) {
            Some(_) if flags & ops::OPEN_CREATE != 0 && flags & ops::OPEN_NEW != 0 => return Done(EEXIST),
            Some(s) if s.mode & S_IFMT == S_IFDIR => {
                if flags & ACCESS != 0 {
                    return Done(EISDIR);
                }
                let who = self.who(i, &path);
                Kind::Dir { entries: self.visible(i, &path, self.fs.list_as(&who, &path)), path, pos: 0 }
            }
            Some(_) if flags & ops::OPEN_DIRECTORY != 0 => return Done(ENOTDIR),
            Some(s) if s.mode & S_IFMT == S_IFCHR => Kind::Null,
            existing => {
                let wants_write = flags & (ACCESS | ops::OPEN_EMPTY) != 0;
                if existing.is_none() && flags & ops::OPEN_CREATE == 0 {
                    return Done(ENOENT);
                }
                // A file under /data that is an app's: Storage opens
                // it, and the description holds its handle from here
                // on (an unlink or a rename over it leaves it whole).
                if super::vfs::bridged(&path) {
                    use super::data::proto::{OPEN_EMPTY, OPEN_MAKE, OPEN_NEW, OPEN_READ, OPEN_WRITE};
                    let bit = |on: bool, b: u32| if on { b } else { 0 };
                    let bits = bit(flags & ops::OPEN_CREATE != 0, OPEN_MAKE) | bit(flags & ops::OPEN_EMPTY != 0, OPEN_EMPTY)
                        | bit(flags & ops::OPEN_CREATE != 0 && flags & ops::OPEN_NEW != 0, OPEN_NEW)
                        | bit(super::shield::fd_reads(flags), OPEN_READ) | bit(super::shield::fd_writes(flags), OPEN_WRITE);
                    match super::data::open(&self.who(i, &path), &path, bits, now) {
                        Ok(super::data::Opened::Here) => {}
                        Ok(super::data::Opened::Stored(h, stat)) => {
                            if flags & ops::OPEN_EMPTY != 0 {
                                self.fs.note_mutation(&path);
                                self.file_cut(stat.inode, 0);
                            }
                            let mut file = OpenFile::new(Kind::File { path }, flags);
                            file.stored = Some(super::device::Stored(h));
                            return Done(self.install(i, file));
                        }
                        Err(e) => return Done(e),
                    }
                }
                if wants_write || existing.is_none() {
                    let who = self.who(i, &path);
                    if !self.fs.create_as(&who, &path, flags & ops::OPEN_CREATE != 0, flags & ops::OPEN_EMPTY != 0, now) {
                        return Done(ENOENT);
                    }
                }
                Kind::File { path }
            }
        };
        Done(self.install(i, OpenFile::new(kind, flags)))
    }

    /// The device `/dev/NAME`, which the policy lets app `i` open. None: no
    /// device has that name (a folder of them may).
    fn open_device(&mut self, i: usize, name: &str, flags: u32) -> Result<Option<Kind>, i32> {
        let pid = self.apps[i].as_ref().unwrap().pid;
        Ok(Some(match name {
            "violet/screen" => {
                self.surface(i)?;
                Kind::Screen
            }
            "violet/events" => Kind::Events,
            "violet/sys" => Kind::Sys { pending: Vec::new() },
            "violet/usb-serial" => {
                if flags & ACCESS != ops::OPEN_READ_WRITE || !self.serial_in_front(i, pid) || self.quarantined(i) {
                    return Err(EACCES);
                }
                Kind::UsbSerial(super::usb_serial::Port::open(pid)?)
            }
            "violet/vpn" => {
                if flags & ACCESS != ops::OPEN_READ_WRITE || !self.vpn_service(i) || self.quarantined(i) {
                    return Err(EACCES);
                }
                Kind::Vpn { owner: pid, claim: super::net::vpn_open(pid)? }
            }
            // The paired Agent's model (capability `llm`): a socket to the Agent.
            "violet/agent" => self.agent_channel(i)?,
            "violet/bio" => {
                if !super::device::fp::present(self.fp) {
                    return Err(ENODEV);
                }
                Kind::Bio { pending: Vec::new() }
            }
            "violet/audio" => {
                let name = self.apps[i].as_ref().map_or("?", |a| a.name.as_str());
                if !super::device::audio_present(self.audio) {
                    crate::log!("audio: no audio service for {} (pid {})", name, pid);
                    return Err(ENODEV);
                }
                crate::log!("audio: {} (pid {}) opened the output", name, pid);
                Kind::Audio { channels: 2, pending: Vec::new(), at: None }
            }
            "violet/camera" => {
                if !super::device::camera::present(self.camera) {
                    return Err(ENODEV);
                }
                // Never under system UI (trusted_ui.rs): the first read after it goes starts it.
                if self.focused && self.foreground == Some(i) && !super::trusted_ui::covers() {
                    super::device::camera::want(true);
                }
                // Only frames that complete after the open.
                Kind::Camera { seen: super::device::camera::frames() }
            }
            "violet/mic" => {
                if !super::device::audio_present(self.audio) {
                    return Err(ENODEV);
                }
                let keep_asleep = super::mic_policy::allow_background_mic(
                    self.holds(i, super::policy::Cap::System),
                    self.holds(i, super::policy::Cap::Mic),
                ) || self.background_listener().is_some();
                Kind::Mic { seen: super::device::mic::open(keep_asleep), revoked: false }
            }
            "violet/hci" => {
                // Shared (hcimux.rs): core apps from the boot image may send any command.
                let subject = self.subject(i);
                let system = subject.role & super::shield::ROLE_CORE != 0;
                // Places are counted per app, not per program (hcimux.rs `open`).
                let app = &subject.name[..(subject.name_len as usize).min(subject.name.len())];
                Kind::Hci { client: super::hci::open(pid, app, system).ok_or(EBUSY)? }
            }
            "violet/bluetooth" => {
                // The system's commands (pair, forget, bonds) for apps with the system capability.
                // Places are counted per app, as the multiplexer's are.
                let subject = self.subject(i);
                let app = &subject.name[..(subject.name_len as usize).min(subject.name.len())];
                Kind::Bluetooth { client: super::btlink::open(pid, self.holds(i, super::policy::Cap::System), app).ok_or(EBUSY)? }
            }
            "violet/gpu" => {
                if !super::gpu::present() {
                    return Err(ENOENT);
                }
                Kind::Gpu(Rc::new(RefCell::new(super::gpu::GpuClient::new(i, &self.apps[i].as_ref().unwrap().owner)?)))
            }
            "null" => Kind::Null,
            "urandom" | "random" => Kind::Random,
            "tty" | "stdout" | "stderr" | "console" => Kind::Log,
            _ => return Ok(None),
        }))
    }

    /// A read or write of a /data file Storage holds open: the
    /// thread waits (Wait::File) while Storage reads or writes, and the loop
    /// serves every other call meanwhile. None: not such a file, or nothing
    /// to wait for (the call goes its usual way).
    fn stored_io(&mut self, i: usize, fd: i32, buf: Va, len: u32, write: bool) -> Option<Outcome> {
        let f = self.file(i, fd)?;
        let (h, flags, offset, path) = {
            let f = f.borrow();
            (f.handle()?, f.flags, f.offset, f.kind.clone_path()?)
        };
        if len == 0 {
            return None;
        }
        let len = len.min(super::device::RW_SLICE);
        let pid = self.apps[i].as_ref()?.pid;
        let job = if write {
            if let Some(e) = self.fd_write_error(i, &path, flags) { return Some(Done(e)); }
            let Some(data) = self.rd(i, buf, len as usize) else {
                let readable = self.apps[i].as_ref().map_or(false, |a| super::vma::permits(&a.space.vmas, buf, len as usize, 7));
                return Some(Done(if readable { ENOMEM } else { EFAULT }));
            };
            let now = self.wall_secs();
            super::data::Job::Write { h, at: offset, append: flags & ops::OPEN_APPEND != 0, data, done: 0, end: offset, now }
        } else {
            // Violet Shield judged a write-only open as a write only: it cannot read.
            if !super::shield::fd_reads(flags) { return Some(Done(EBADF)); }
            super::data::Job::Read { h, at: offset, len: len as usize, out: Vec::new() }
        };
        Some(Block(Wait::File { job: super::data::submit(pid, job), fd, buf }, None))
    }

    fn read(&mut self, i: usize, fd: i32, buf: Va, len: u32) -> Outcome {
        let r = self.read_now(i, fd, buf, len);
        if r != EAGAIN {
            return Done(r);
        }
        let nonblock = self.file(i, fd).map_or(true, |f| f.borrow().flags & ops::OPEN_NONBLOCK != 0);
        if nonblock {
            return Done(EAGAIN);
        }
        Block(Wait::Read { fd, buf, len }, self.recv_deadline(i, fd))
    }

    /// When a blocking read of fd gives up (PATIENCE), if ever.
    pub fn recv_deadline(&self, i: usize, fd: i32) -> Option<u64> {
        let t = self.file(i, fd)?.borrow().recv_timeout;
        (t > 0).then(|| sys::now_ns() + t)
    }

    pub(crate) fn write(&mut self, i: usize, fd: i32, buf: Va, len: u32) -> i32 {
        let Some(f) = self.file(i, fd) else { return EBADF };
        if matches!(f.borrow().kind, Kind::Audio { .. }) {
            let r = self.write_audio(i, fd, buf, len);
            return if r == 0 { EAGAIN } else { r };
        }
        if matches!(f.borrow().kind, Kind::Tcp { .. } | Kind::Udp { .. }) {
            // Violet Shield: every write to a socket comes through here (WRITE, WRITEV,
            // a send that was waiting), so this is where a quarantine cuts it.
            if self.quarantined(i) { return EACCES; }
            return self.socket_send(i, fd, buf, len, None);
        }
        if matches!(f.borrow().kind, Kind::Hci { .. } | Kind::Bluetooth { .. }) && self.quarantined(i) { return EACCES; }
        let len = match &f.borrow().kind {
            // Commands are lines: a batch longer than RW_SLICE is refused
            // whole, never cut inside a line and run as two commands.
            Kind::Sys { .. } | Kind::Bio { .. } if len > super::device::RW_SLICE => return EINVAL,
            Kind::UsbSerial(_) => len.min(64),
            Kind::Vpn { .. } if len > 1473 => return -90,
            // One call moves at most RW_SLICE: the count comes back short and
            // the app calls again, behind whatever other apps have asked for.
            _ => len.min(super::device::RW_SLICE),
        };
        let Some(data) = self.rd(i, buf, len as usize) else {
            // A readable buffer the heap (or the pool) could not take: ENOMEM, not EFAULT.
            let readable = self.apps[i].as_ref().map_or(false, |a| super::vma::permits(&a.space.vmas, buf, len as usize, 7));
            return if readable { ENOMEM } else { EFAULT };
        };
        let mut f = f.borrow_mut();
        let flags = f.flags;
        match &mut f.kind {
            Kind::Log => {
                Log::write(&data);
                len as i32
            }
            Kind::Null | Kind::Random => len as i32,
            Kind::UsbSerial(port) => {
                if !self.serial_in_front(i, port.pid) || self.quarantined(i) || !self.holds(i, super::policy::Cap::UsbSerial) {
                    return EACCES;
                }
                match port.write(&data) { Ok(n) => n as i32, Err(e) => e }
            }
            Kind::Vpn { owner, claim } => {
                if !self.vpn_service(i) || self.apps[i].as_ref().map(|a| a.pid) != Some(*owner) {
                    return EACCES;
                }
                // Hostname bootstrap uses the ordinary native DNS route only
                // on an explicit foreground connection. The bridge and Radio
                // additionally refuse it whenever VPN protection is active.
                if data.starts_with(b"VPNR") && (self.foreground != Some(i) || !self.focused ||
                    super::trusted_ui::locked() || super::trusted_ui::covers()) {
                    return EACCES;
                }
                if self.quarantined(i) {
                    super::net::vpn_close(*owner, *claim);
                    return EACCES;
                }
                match super::net::vpn_write(*owner, *claim, &data) {
                    Ok(n) => n as i32,
                    Err(e) => e,
                }
            }
            Kind::Bluetooth { client } => {
                super::btlink::write(*client, &data);
                len as i32
            }
            Kind::Hci { client } => {
                use super::hci::mux::Refusal;
                if !super::hci::up() {
                    ENETDOWN
                } else {
                    match super::hci::send(*client, &data) {
                        Ok(()) => len as i32,
                        Err(Refusal::Invalid) => EINVAL,
                        Err(Refusal::Denied) => EPERM,
                        Err(Refusal::Full) => EAGAIN,
                    }
                }
            }
            Kind::File { path } => {
                let path = path.clone();
                // Violet Shield: only a descriptor opened for writing writes, and the
                // built-in rules are asked again (they saw only what open() asked for).
                if let Some(e) = self.fd_write_error(i, &path, flags) { return e; }
                let now = self.wall_secs();
                let who = self.who(i, &path);
                let stored = f.handle().map(|h| {
                    // (Its size is Storage's to bound: the volume and the owner's quota.)
                    let w = super::data::hwrite(h, f.offset, flags & ops::OPEN_APPEND != 0, &data, now);
                    if w.as_ref().is_ok_and(|w| w.count > 0) {
                        self.fs.note_mutation(&path);
                    }
                    w
                });
                // The offset is the app's: bounded and fallible (vma.rs
                // `resize_file`), never a wrap or an abort.
                let written = match stored.unwrap_or_else(|| self.fs.write_as(&who, &path, f.offset, flags & ops::OPEN_APPEND != 0, &data, now)) {
                    Ok(w) => w,
                    Err(e) => return e,
                };
                if written.count > 0 {
                    f.offset = written.end;
                }
                if let Some(h) = f.handle().filter(|_| written.count > 0) {
                    drop(f);
                    self.file_written(h, written.end - written.count as u64, &data[..written.count]);
                }
                written.count as i32
            }
            Kind::Screen => {
                if data.len() < 24 {
                    return EINVAL;
                }
                let word = |k: usize| u32::from_le_bytes(data[k * 4..k * 4 + 4].try_into().unwrap());
                let rect = PresentRect { x: word(0), y: word(1), width: word(2), height: word(3), buffer_index: word(4), flags: word(5) };
                drop(f);
                self.present(i, rect);
                len as i32
            }
            Kind::Sys { .. } => {
                let text = String::from_utf8_lossy(&data).into_owned();
                drop(f);
                let mut answer = Vec::new();
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    answer.extend_from_slice(&self.system_bytes(i, line));
                }
                if let Some(f) = self.file(i, fd) {
                    if let Kind::Sys { pending } = &mut f.borrow_mut().kind {
                        pending.extend_from_slice(&answer);
                    }
                }
                len as i32
            }
            Kind::Bio { .. } => {
                let text = String::from_utf8_lossy(&data).into_owned();
                drop(f);
                let mut answer = String::new();
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    answer.push_str(&super::device::fp::command(line));
                }
                if let Some(f) = self.file(i, fd) {
                    if let Kind::Bio { pending } = &mut f.borrow_mut().kind {
                        pending.extend_from_slice(answer.as_bytes());
                    }
                }
                len as i32
            }
            Kind::Detached { shm, .. } => {
                if !super::shield::fd_writes(flags) {
                    return EBADF;
                }
                if data.is_empty() {
                    return 0;
                }
                let shm = shm.clone();
                let start = if flags & ops::OPEN_APPEND != 0 { shm.size() } else { f.offset };
                if let Err(e) = shm.write(start, &data) {
                    return e;
                }
                f.offset = start.saturating_add(data.len() as u64);
                len as i32
            }
            _ => EBADF,
        }
    }

    /// READV and WRITEV: the walk over the buffers, with its limits, is iov.rs's.
    fn vectored(&mut self, i: usize, fd: i32, vec: Va, buffers: u32, write: bool) -> Outcome {
        struct Io<'a> {
            rt: &'a mut Runtime,
            i: usize,
            fd: i32,
            write: bool,
            vec: Va,
        }
        impl super::iov::Vectored for Io<'_> {
            fn entry(&mut self, k: u32) -> Option<(Va, u32)> {
                // An address and a length. A length of 4 GiB or more is
                // EFAULT, as before any copy.
                let at = self.vec.checked_add(16 * Va::from(k))?;
                Some((self.rt.rdword(self.i, at)?, u32::try_from(self.rt.rdword(self.i, at.checked_add(8)?)?).ok()?))
            }
            fn io(&mut self, base: Va, len: u32) -> i32 {
                if self.write {
                    self.rt.write(self.i, self.fd, base, len)
                } else {
                    self.rt.read_now(self.i, self.fd, base, len)
                }
            }
        }
        let (buf, len) = match super::iov::run(&mut Io { rt: self, i, fd, write, vec }, buffers, super::device::RW_SLICE) {
            super::iov::Outcome::Done(r) => return Done(r),
            super::iov::Outcome::Wait { base, len } => (base, len),
        };
        // Nothing moved on a blocking connection or audio stream: wait, as
        // WRITE and READ do, with this buffer (a short count is fine).
        // rustls writes TLS records this way, and a full send ring used to
        // come back as EAGAIN on a blocking socket.
        let Some(f) = self.file(i, fd) else { return Done(EBADF) };
        let f = f.borrow();
        match f.room_wait(fd, buf, len) {
            Some(w) if write => Block(w, None),
            Some(_) => Block(Wait::Read { fd, buf, len }, self.recv_deadline(i, fd)),
            None => Done(EAGAIN),
        }
    }

    /// TRUNCATE, by a descriptor opened for writing (Violet Shield's rules
    /// are asked again).
    fn truncate(&mut self, i: usize, fd: i32, len: u64) -> Result<(), i32> {
        let f = self.file(i, fd).ok_or(EBADF)?;
        let (path, flags, handle) = {
            let f = f.borrow();
            match &f.kind {
                Kind::File { path } => (path.clone(), f.flags, f.handle()),
                Kind::Detached { .. } if !super::shield::fd_writes(f.flags) => return Err(EBADF),
                Kind::Detached { shm, .. } => return shm.resize(len),
                _ => return Err(EINVAL),
            }
        };
        if let Some(e) = self.fd_write_error(i, &path, flags) {
            return Err(e);
        }
        let now = self.wall_secs();
        // An open /data file is resized as the file it is (Storage's
        // handle), not as whatever its path names now.
        if let Some(h) = handle {
            // (Its size is Storage's to bound: the volume and the owner's quota.)
            super::data::hresize(h, len, now)?;
            self.fs.note_mutation(&path);
            if let Some(s) = super::data::hstat(h) {
                self.file_cut(s.inode, len);
            }
            return Ok(());
        }
        let who = self.who(i, &path);
        self.fs.resize_as(&who, &path, len, now)?;
        if let Some(s) = self.fs.stat_as(&who, &path) {
            self.file_cut(s.inode, len);
        }
        Ok(())
    }

    /// A device's own request `cmd`, with `ptr` in the app's memory.
    fn ioctl(&mut self, i: usize, fd: i32, cmd: u32, ptr: Va) -> Outcome {
        let Some(f) = self.file(i, fd) else { return Done(EBADF) };
        let gpu_client = match &f.borrow().kind {
            Kind::Gpu(client) => Some(client.clone()),
            _ => None,
        };
        if let Some(client) = gpu_client {
            // (The client's borrow ends here, before the thread waits.)
            let answer = client.borrow_mut().ioctl(self, i, cmd, ptr);
            return match answer {
                super::gpu::Answer::Done(r) => Done(r),
                #[cfg(fogona_vulkan)]
                super::gpu::Answer::Draw(token) => Block(Wait::GpuDraw { token, ptr }, None),
                #[cfg(fogona_vulkan)]
                super::gpu::Answer::Turn(order) => Block(Wait::GpuTurn { order, client, cmd, ptr }, None),
                super::gpu::Answer::Vsync { after, deadline } => {
                    Block(Wait::Vsync { after, ptr: 0, hold_motion: true }, Some(deadline))
                }
            };
        }
        #[cfg(target_os = "none")]
        if matches!(cmd, 0x56b0..=0x56b3) {
            if !matches!(f.borrow().kind, Kind::Sys { .. }) { return Done(ENOTTY); }
            return Done(self.credential_ioctl(i, cmd, ptr));
        }
        let is_screen = matches!(f.borrow().kind, Kind::Screen);
        match cmd {
            0x5601 if is_screen => {
                let info = [WIDTH as u32, HEIGHT as u32, STRIDE as u32, PIXEL_FORMAT_BGRA8888, 2, BUFFER_BYTES as u32];
                let mut b = [0u8; 24];
                for (k, w) in info.iter().enumerate() {
                    b[k * 4..k * 4 + 4].copy_from_slice(&w.to_le_bytes());
                }
                Done(if self.wr(i, ptr, &b) { 0 } else { EFAULT })
            }
            // SCREEN_IOC_WAIT_VSYNC: until the next frame starts; VsyncInfo (16 bytes) to arg if not 0.
            0x5604 if is_screen => {
                let deadline = sys::now_ns() + 100_000_000;
                Block(Wait::Vsync { after: self.beam.frame, ptr, hold_motion: false }, Some(deadline))
            }
            // SCREEN_IOC_VSYNC_INFO: non-blocking latest hardware VsyncInfo (16 bytes).
            0x5605 if is_screen => {
                let info = self.vsync_info();
                Done(if self.wr(i, ptr, &info) { 0 } else { EFAULT })
            }
            // AUDIO_IOC_CONFIG: 48 kHz s16, one or two channels.
            0x5610 => {
                let Some(b) = self.rd(i, ptr, 16) else { return Done(EFAULT) };
                let word = |k: usize| u32::from_le_bytes(b[k * 4..k * 4 + 4].try_into().unwrap());
                let (rate, channels, format) = (word(0), word(1), word(2));
                if rate != 48000 || !(1..=2).contains(&channels) || format != AUDIO_FMT_S16LE {
                    return Done(EINVAL);
                }
                match &mut f.borrow_mut().kind {
                    Kind::Audio { channels: c, pending, .. } => {
                        *c = channels;
                        pending.clear();
                        Done(0)
                    }
                    _ => Done(ENOTTY),
                }
            }
            // Whether calls on it wait (std's `set_nonblocking`).
            0x5421 => {
                let on = self.rd32(i, ptr).unwrap_or(0) != 0;
                let mut f = f.borrow_mut();
                if on { f.flags |= ops::OPEN_NONBLOCK } else { f.flags &= !ops::OPEN_NONBLOCK }
                Done(0)
            }
            _ => Done(ENOTTY),
        }
    }

    // ---- memory ----

    /// Violet Shield's say on memory that would be written and run.
    fn gate_code(&mut self, i: usize, prot: u32, addr: Va, len: Va) -> Option<Outcome> {
        const BOTH: u32 = super::vma::PROT_WRITE | super::vma::PROT_EXEC;
        if prot & BOTH != BOTH {
            return None;
        }
        match self.gate(i, &Action::MapWriteExec { addr: telemetry(addr), len: telemetry(len) }) {
            super::Gate::Allow => None,
            super::Gate::Deny => Some(Done(EACCES)),
            super::Gate::Frozen => Some(Block(Wait::Frozen, None)),
            super::Gate::Killed => Some(Gone),
        }
    }
    fn unmap(&mut self, i: usize, start: Va, end: Va) {
        if let Some(app) = self.apps[i].as_mut() {
            app.space.remove(&mut self.k, &mut self.pool, start, end);
        }
    }

    /// MAP: `len` bytes with protection `prot`, of the MAP_ kind `kind`,
    /// where the runtime finds room.
    fn map(&mut self, i: usize, len: Va, prot: u32, kind: u32, fd: i32, offset: u64) -> Outcome {
        use super::vma::{PROT_EXEC, PROT_JIT, PROT_WRITE};
        let memory = kind == ops::MAP_MEMORY;
        if len == 0 || len > self.apps[i].as_ref().unwrap().space.layout.user_top || kind > ops::MAP_COPY || (!memory && offset & 0xfff != 0) {
            return Done(EINVAL);
        }
        if let Some(o) = self.gate_code(i, prot, 0, len) {
            return o;
        }
        let Some(len) = round_up(len, 4096) else { return Done(EINVAL) };
        // An app holding all the pool pages one app may gets no more memory.
        if self.apps[i].as_ref().unwrap().space.capped() {
            return Done(ENOMEM);
        }
        // Read+execute memory for an app holding `jit` (a JavaScript JIT's
        // code chunks): a JIT region (vma.rs PROT_JIT), whose pages it may
        // switch between read+execute and read+write, never both. `jit` is a
        // consent capability for an installed app: the first such map asks
        // the user and waits for the answer.
        let wants_jit = memory && prot & (PROT_EXEC | PROT_WRITE) == PROT_EXEC;
        // Only an app whose manifest lists jit is asked (or logged) about it.
        let listed = wants_jit && {
            let owner = self.apps[i].as_ref().map(|a| a.owner.clone()).unwrap_or_default();
            super::policy::ask(&self.profile(i), &self.book.grants, &owner, super::policy::Cap::Jit) != super::policy::Decision::Deny
        };
        let jit = listed && self.may(i, super::policy::Cap::Jit);
        if listed && !jit {
            if let Some(w) = self.consent_wait(i, super::policy::Cap::Jit) {
                return Block(w, None);
            }
        }
        let prot = if jit { (prot & 7) | PROT_JIT } else { prot & 7 };
        let app = self.apps[i].as_mut().unwrap();
        if jit {
            crate::log!("jit: {} (pid {}) maps {} KiB of code memory", app.name, app.pid, len >> 10);
        }
        let Some(start) = app.space.free_range(len) else { return Done(ENOMEM) };
        // The W^X policy (vma.rs): never writable and executable memory, and
        // no executable memory but a JIT region.
        if app.space.refuses(start, start + len, prot) {
            return Done(EACCES);
        }
        // No more regions than an app may have (vma.rs MAX_REGIONS).
        if !app.space.room(start, start + len, 1) {
            return Done(ENOMEM);
        }
        app.space.add(start, start + len, prot);
        if !memory {
            if let Err(e) = self.map_file(i, start, len, fd, offset, kind == ops::MAP_SHARED) {
                // No region left behind: it would be memory nobody asked for.
                self.unmap(i, start, start + len);
                return Done(e);
            }
        }
        Whole(start)
    }

    /// What descriptor `fd` holds from byte `offset` on, in the new region
    /// [start, start + len).
    fn map_file(&mut self, i: usize, start: Va, len: Va, fd: i32, offset: u64, shared: bool) -> Result<(), i32> {
        let f = self.file(i, fd).ok_or(EBADF)?;
        let (reads, writes, handle) = {
            let f = f.borrow();
            (super::shield::fd_reads(f.flags), super::shield::fd_writes(f.flags), f.handle())
        };
        let path = match &f.borrow().kind {
            Kind::Screen => None,
            // Its bytes are read: not through a write-only descriptor.
            Kind::File { .. } | Kind::Detached { .. } if !reads => return Err(EACCES),
            Kind::File { path } => Some(path.clone()),
            Kind::Detached { shm, .. } => {
                let data = shm.read(offset, usize::try_from(len).unwrap_or(usize::MAX));
                return self.fill(i, start, &data);
            }
            _ => return Err(ENODEV),
        };
        let Some(path) = path else {
            if start & 0xffff != 0 || offset % sys::PAGE as u64 != 0 {
                return Err(EINVAL);
            }
            return self.map_surface(i, start, len, offset);
        };
        // An immutable file (the system image's, a sealed bundle's): no byte
        // read now. Its pages come in as the app first touches them, from the
        // one page cache every app mapping the file shares (memory.rs FileObj).
        if offset % sys::PAGE as u64 == 0 {
            if let Some(object) = self.file_object(&path) {
                let page = offset / object.page;
                self.apps[i].as_mut().unwrap().space.back(start, start + len, object, page);
                return Ok(());
            }
        }
        // A /data file Storage holds open: read in a megabyte at a time
        // (it may be larger than the runtime's heap). A writable shared
        // mapping of it is written back (`sync_shared`).
        if let Some(h) = handle {
            let total = usize::try_from(len).unwrap_or(usize::MAX);
            let mut done = 0;
            while done < total {
                let want = (total - done).min(1 << 20);
                let Ok(piece) = super::data::hread(h, offset + done as u64, want) else { break };
                // (Past the file's end: zero pages.)
                self.fill(i, start + done as Va, &piece)?;
                done += piece.len();
                if piece.len() < want {
                    break;
                }
            }
            if let Some(s) = super::data::hstat(h).filter(|_| shared) {
                let map = super::mapsync::Map { start, end: start + len, ino: s.inode, handle: h, offset, writes };
                self.apps[i].as_mut().unwrap().shared_files.push(super::SharedFile { map, file: f.clone() });
            }
            return Ok(());
        }
        // Any other file: its bytes as they are now. (A shared mapping of one is not written back.)
        let who = self.who(i, &path);
        match self.fs.read_at_as(&who, &path, offset, usize::try_from(len).unwrap_or(usize::MAX)) {
            Some(data) => self.fill(i, start, &data),
            None => Ok(()),
        }
    }

    /// `data` written into app `i`'s memory at `at`, even where the app may
    /// only read. Out of pages: a background app is closed and it is tried again.
    fn fill(&mut self, i: usize, at: Va, data: &[u8]) -> Result<(), i32> {
        loop {
            if data.is_empty() || self.apps[i].as_mut().unwrap().space.poke(&mut self.k, &mut self.pool, at, data) {
                return Ok(());
            }
            if self.foreground != Some(i) || self.pool.available() != 0 || !self.reclaim(None) {
                return Err(ENOMEM);
            }
        }
    }

    /// The page cache of immutable file `path` (the system image's, or a
    /// sealed bundle's): the object kept for it (an
    /// app maps it, or one did: memory.rs pagein.rs `object`), else a new
    /// one. None for any other file (its mapping is read in when it is made).
    pub(super) fn file_object(&self, path: &str) -> Option<Rc<super::memory::FileObj>> {
        use super::memory::{pagein, Source};
        let local = self.fs.local();
        if !local.is_immutable_code(path) {
            return None;
        }
        let (key, len, source) = match local.bundle_file(path) {
            Some(b) => (alloc::format!("{}\0bundle {} {} {}", path, b.first_sector, b.offset, b.len), u64::from(b.len), Source::Bundle(*b)),
            None => {
                let bytes = local.image_bytes(path)?;
                (alloc::format!("{}\0image {}", path, bytes.len()), bytes.len() as u64, Source::Bytes(bytes))
            }
        };
        pagein::object(key, len, source)
    }

    /// UNMAP and the end of a program: what the app wrote
    /// into its shared mappings of /data files in [from, to) goes to the
    /// files and to their other mappings (mapsync.rs `sync`). `gone`: the
    /// mappings in the range end with it. 0, or EIO if Storage refused a
    /// write (the owner's quota, a full volume).
    pub(super) fn sync_shared(&mut self, i: usize, from: Va, to: Va, gone: bool) -> i32 {
        if !self.apps[i].as_ref().is_some_and(|a| a.shared_files.iter().any(|m| m.map.start < to && from < m.map.end)) {
            return 0;
        }
        let maps = self.shared_maps();
        let now = self.wall_secs();
        let mut store = StoredFiles { now, wrote: false };
        let ok = super::mapsync::sync(&maps, i, from, to, super::data::proto::DATA_MAX, &mut AppMemory(self), &mut store);
        if store.wrote {
            let paths: Vec<String> = self.apps[i].as_ref().map_or(Vec::new(), |a| a.shared_files.iter().filter_map(|m| m.file.borrow().kind.clone_path()).collect());
            for path in paths {
                self.fs.note_mutation(&path);
            }
        }
        if gone {
            if let Some(a) = self.apps[i].as_mut() {
                // (Each piece left of a mapping keeps its file open.)
                let mut left: Vec<super::mapsync::Map> = a.shared_files.iter().map(|m| m.map).collect();
                super::mapsync::unmap(&mut left, from, to);
                let old = core::mem::take(&mut a.shared_files);
                a.shared_files = left.into_iter().filter_map(|map| old.iter().find(|o| o.map.handle == map.handle).map(|o| super::SharedFile { map, file: o.file.clone() })).collect();
            }
        }
        if ok { 0 } else { EIO }
    }
    /// Every app's shared mappings of /data files, by app slot.
    fn shared_maps(&self) -> Vec<(usize, super::mapsync::Map)> {
        self.apps.iter().enumerate().filter_map(|(i, a)| a.as_ref().map(|a| (i, a))).flat_map(|(i, a)| a.shared_files.iter().map(move |m| (i, m.map))).collect()
    }
    /// `data` was written at `at` of the file open as `h`: its shared
    /// mappings have it too (mapsync.rs rule 1).
    pub(super) fn file_written(&mut self, h: u64, at: u64, data: &[u8]) {
        let maps = self.shared_maps();
        if maps.is_empty() || data.is_empty() {
            return;
        }
        if let Some(s) = super::data::hstat(h) {
            super::mapsync::written(&maps, None, s.inode, at, data, &mut AppMemory(self));
        }
    }
    /// File `ino` was cut to `size`: its shared mappings end there too.
    pub(super) fn file_cut(&mut self, ino: u64, size: u64) {
        let maps = self.shared_maps();
        if !maps.is_empty() {
            super::mapsync::cut(&maps, ino, size, &mut AppMemory(self));
        }
    }

    // ---- what files are, folders, waiting ----

    /// STAT's structure for `st`, to `buf` (native_ops.rs STAT_BYTES).
    fn put_stat(&mut self, i: usize, st: fs::Stat, buf: Va) -> i32 {
        let mut b = [0u8; ops::STAT_BYTES];
        b[ops::STAT_INODE..][..8].copy_from_slice(&st.inode.to_le_bytes());
        b[ops::STAT_MODE..][..4].copy_from_slice(&st.mode.to_le_bytes());
        b[ops::STAT_SIZE..][..8].copy_from_slice(&st.size.to_le_bytes());
        b[ops::STAT_MTIME..][..8].copy_from_slice(&u64::from(st.mtime).to_le_bytes());
        if self.wr(i, buf, &b) { 0 } else { EFAULT }
    }
    fn stat(&mut self, i: usize, path: &str, buf: Va) -> i32 {
        if let Err(e) = self.path_allowed(i, path, false) {
            return e; // policy (manifest.rs): another app's files do not exist
        }
        let st = if path == "/dev/violet/gpu" {
            super::gpu::present().then_some(fs::Stat { mode: S_IFCHR | 0o666, size: 0, mtime: 0, inode: 0x6472_6980 })
        } else {
            self.fs.stat_as(&self.who(i, path), path)
        };
        st.map_or(ENOENT, |st| self.put_stat(i, st, buf))
    }
    fn fstat(&mut self, i: usize, fd: i32, buf: Va) -> i32 {
        let Some(f) = self.file(i, fd) else { return EBADF };
        let st = match &f.borrow().kind {
            Kind::File { .. } if f.borrow().handle().is_some() => super::data::hstat(f.borrow().handle().unwrap_or(0)),
            Kind::File { path } | Kind::Dir { path, .. } => self.fs.stat_as(&self.who(i, path), path),
            Kind::Detached { shm, stat } => Some(fs::Stat { size: shm.size(), ..*stat }),
            Kind::Tcp { .. } | Kind::Udp { .. } => Some(fs::Stat { mode: 0o140000 | 0o777, size: 0, mtime: 0, inode: fd as u64 + 1 }),
            _ => Some(fs::Stat { mode: S_IFCHR | 0o666, size: 0, mtime: 0, inode: fd as u64 + 1 }),
        };
        st.map_or(ENOENT, |st| self.put_stat(i, st, buf))
    }

    /// LIST: as many entries as fit, from where the last call ended.
    fn list(&mut self, i: usize, fd: i32, buf: Va, len: u32) -> Outcome {
        let Some(f) = self.file(i, fd) else { return Done(EBADF) };
        let mut out = Vec::new();
        {
            let mut f = f.borrow_mut();
            let Kind::Dir { entries, pos, .. } = &mut f.kind else { return Done(ENOTDIR) };
            // "." and ".." first, then the entries.
            while *pos < entries.len() + 2 {
                let (name, dir) = match *pos {
                    0 => (".", true),
                    1 => ("..", true),
                    k => (entries[k - 2].0.as_str(), entries[k - 2].1),
                };
                let bytes = (ops::ENTRY_NAME + name.len() + 1 + 7) & !7;
                if out.len() + bytes > len as usize {
                    break;
                }
                let start = out.len();
                out.resize(start + bytes, 0);
                let entry = &mut out[start..];
                let number = (*pos as u64 + 1).to_le_bytes();
                entry[..8].copy_from_slice(&number);
                entry[8..16].copy_from_slice(&number);
                entry[ops::ENTRY_BYTES..][..2].copy_from_slice(&(bytes as u16).to_le_bytes());
                entry[ops::ENTRY_KIND] = if dir { ops::ENTRY_FOLDER } else { ops::ENTRY_FILE };
                entry[ops::ENTRY_NAME..][..name.len()].copy_from_slice(name.as_bytes());
                *pos += 1;
            }
            if out.is_empty() && *pos < entries.len() + 2 {
                return Done(EINVAL);
            }
        }
        let n = out.len() as i32;
        Done(if self.wr(i, buf, &out) { n } else { EFAULT })
    }

    fn poll(&mut self, i: usize, ptr: Va, nfds: u32, timeout: Option<u64>) -> Outcome {
        let mut fds = Vec::new();
        for k in 0..nfds.min(MAX_FDS as u32) {
            let Some(at) = ptr.checked_add(8 * Va::from(k)) else { return Done(EFAULT) };
            let Some(b) = self.rd(i, at, 8) else { return Done(EFAULT) };
            let fd = i32::from_le_bytes(b[..4].try_into().unwrap());
            let events = i16::from_le_bytes(b[4..6].try_into().unwrap());
            fds.push((fd, events));
        }
        let count = fds.len();
        let wait = Wait::Poll { fds, ptr };
        if let Some(n) = self.ready(i, &wait) {
            return Done(n);
        }
        // Clear the returned events for a timeout of zero or a later wake.
        for k in 0..count {
            self.wr(i, ptr + 8 * k as Va + 6, &[0, 0]);
        }
        match timeout {
            Some(0) => Done(0),
            Some(t) => Block(wait, Some(sys::now_ns() + t)),
            None => Block(wait, None),
        }
    }

    // ---- open files whose name goes ----

    /// Before unlink or replacement, prepare one object for all open
    /// descriptions. A failed read or allocation must leave the name intact.
    fn keep_open(&self, i: usize, path: &str, skip: bool) -> Result<Option<Kept>, i32> {
        if skip {
            return Ok(None);
        }
        let mut files = Vec::new();
        for f in self.apps.iter().flatten().flat_map(|a| a.fds.iter().flatten()) {
            // (A file Storage holds open stays whole there: nothing to keep.)
            if f.borrow().stored.is_none() && matches!(&f.borrow().kind, Kind::File { path: p } if p == path) && !files.iter().any(|o| Rc::ptr_eq(o, f)) {
                files.push(f.clone());
            }
        }
        if files.is_empty() {
            return Ok(None);
        }
        let who = self.who(i, path);
        let stat = self.fs.stat_as(&who, path).ok_or(EIO)?;
        let shm = super::memory::Shm::preserve(stat.size, |at, len| self.fs.read_at_as(&who, path, at, len))?;
        Ok(Some(Kept { files, shm: Rc::new(shm), stat }))
    }

    /// The source's open files follow their name after a successful rename.
    fn retarget(&self, from: &str, to: &str) {
        for f in self.apps.iter().flatten().flat_map(|a| a.fds.iter().flatten()) {
            let mut f = f.borrow_mut();
            if let Kind::File { path } | Kind::Dir { path, .. } = &mut f.kind {
                if let Some(p) = fs::Fs::renamed_path(path, from, to) {
                    *path = p;
                }
            }
        }
    }

    // ---- the other programs of an app's owner (Violet Shield) ----

    /// Whether Violet Shield holds another program of app `i`'s owner.
    pub(super) fn family_frozen(&self, i: usize) -> bool {
        let Some(me) = self.apps[i].as_ref() else { return false };
        self.apps.iter().enumerate().any(|(k, a)| k != i && a.as_ref().is_some_and(|a| a.frozen.is_some() && a.owner == me.owner))
    }
    /// End every other process of app `i`'s owner (a Violet Shield KillApp
    /// verdict on one of them; guard.rs calls this): none of them
    /// outlives the verdict.
    pub fn end_family(&mut self, i: usize, code: i32) {
        let Some(owner) = self.apps[i].as_ref().map(|a| a.owner.clone()).filter(|o| !o.is_empty()) else { return };
        for k in 0..super::MAX_APPS {
            if let Some(a) = self.apps[k].as_mut().filter(|a| k != i && a.owner == owner) {
                a.exit_code = Some(code);
                self.reap(k);
            }
        }
    }
}

/// Open files whose name an unlink or rename is about to take, with what
/// they hold (`Runtime::keep_open`).
/// Open files whose name an unlink or rename is about to take, with what
/// they hold (`Runtime::keep_open`).
struct Kept {
    files: Vec<FileRef>,
    shm: Rc<super::memory::Shm>,
    stat: fs::Stat,
}
impl Kept {
    /// Nothing fallible remains after the namespace operation succeeds.
    fn detach(self) {
        for f in self.files {
            f.borrow_mut().kind = Kind::Detached { shm: self.shm.clone(), stat: self.stat };
        }
    }
}

/// mapsync.rs's edges in the runtime: the apps' memory by app slot, and the
/// files by Storage's handle.
struct AppMemory<'a>(&'a mut Runtime);
impl super::mapsync::Mem for AppMemory<'_> {
    fn read(&mut self, who: usize, va: Va, len: usize) -> Option<Vec<u8>> {
        self.0.rd(who, va, len)
    }
    fn write(&mut self, who: usize, va: Va, data: &[u8]) {
        let rt = &mut *self.0;
        // Only into what is still mapped there; the runtime writes it,
        // whatever the mapping's protection.
        if let Some(app) = rt.apps[who].as_mut().filter(|a| super::vma::permits(&a.space.vmas, va, data.len(), super::vma::ANY)) {
            app.space.poke(&mut rt.k, &mut rt.pool, va, data);
        }
    }
}
struct StoredFiles {
    now: u32,
    wrote: bool,
}
impl super::mapsync::Store for StoredFiles {
    fn size(&mut self, handle: u64) -> u64 {
        super::data::hstat(handle).map_or(0, |s| s.size)
    }
    fn read(&mut self, handle: u64, at: u64, len: usize) -> Option<Vec<u8>> {
        super::data::hread(handle, at, len).ok()
    }
    fn write(&mut self, handle: u64, at: u64, data: &[u8]) -> bool {
        self.wrote = true;
        super::data::hwrite(handle, at, false, data, self.now).is_ok_and(|w| w.count == data.len())
    }
}
