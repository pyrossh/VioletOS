//! /data: files that survive a restart. They are kept by the Storage
//! service in a filesystem of its own (services/storage/vfs.rs on VioletFS):
//! folders, names of up to 255 bytes, files as large as memory holds. The runtime loads
//! them at startup and writes a file back after it changes: whole, so a
//! power cut leaves the old file or the new one. fsync, fdatasync and sync
//! write back and commit at once and say whether it worked (`fsync`). A
//! rename is the new name first, then the old one goes: a cut between them
//! leaves both names.
//!
//! What is sent when, what happens when a save fails and what a sync
//! reports is decided in services/storage/writeback.rs, which the host tests
//! run against the real Storage server; this file is its link to Storage,
//! through the window the two share, and Runtime's Storage lane, which wakes
//! Storage and learns no more than that (services/storage/turn.rs). It runs in
//! the file bridge (services/files), whose /data it is; the Open Runtime asks
//! the bridge (datalink.rs, with these names).
use crate::log;
use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;

use super::fs::Fs;

#[path = "../../services/storage/writeback.rs"]
pub mod writeback;
use writeback::{Limiter, Saver, View, Why};
/// Whose turn it is with the window, and what is asked (Storage has it too).
#[path = "../../services/storage/turn.rs"]
#[allow(dead_code)]
mod turn;

pub const DIR: &str = "/data";

/// What is kept here from one pass of the bridge's loop to the next. Its one
/// thread alone touches it.
struct Here {
    saver: Saver,
    limit: Limiter,
    next_want: u32,
    way: edge::Way,
}
impl Here {
    const fn new() -> Here {
        Here { saver: Saver::new(), limit: Limiter::new(), next_want: 0, way: edge::Way::new() }
    }
}
#[cfg(target_os = "none")]
fn here() -> *mut Here {
    static mut HERE: Here = Here::new();
    &raw mut HERE
}
// On a host, one per thread (each test is a phone).
#[cfg(not(target_os = "none"))]
fn here() -> *mut Here {
    std::thread_local!(static HERE: core::cell::UnsafeCell<Here> = const { core::cell::UnsafeCell::new(Here::new()) });
    HERE.with(|h| h.get())
}
fn saver() -> &'static mut Saver {
    unsafe { &mut (*here()).saver }
}
fn limit() -> &'static mut Limiter {
    unsafe { &mut (*here()).limit }
}
fn next_want() -> &'static mut u32 {
    unsafe { &mut (*here()).next_want }
}

pub use edge::*;
/// Storage itself, through the window and Runtime's Storage lane. A host test
/// brings the memory and what answers for Runtime (`sys`); all else is as on
/// the phone (tests/integration filebridge).
mod edge {
    use super::super::sys::{pause, storage_window as window_at, SLOT_RUNTIME};
    use super::turn::Turn;
    use super::writeback;
    use super::writeback::proto::{answer_raw, encode_raw, Req, REPLY, VFS};
    use super::writeback::{Port, Reply};
    use crate::protocol::*;
    use alloc::vec::Vec;

    /// The 64 KiB window shared with Storage (also appstore.rs's and update.rs's;
    /// one at a time).
    pub fn storage_window() -> &'static mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(window_at(), writeback::proto::WINDOW) }
    }
    /// The page beside it: whose turn it is with the window, and what is asked.
    fn turn() -> &'static Turn {
        unsafe { &*(window_at().add(writeback::proto::WINDOW) as *const Turn) }
    }

    /// The one request that is on its way to Storage, by its ticket at Runtime,
    /// and what came of an earlier one until whoever asked takes it: any other
    /// use of the window waits for the answer first (`settle`) and keeps it here.
    pub struct Way {
        /// The background write-back's request.
        saving: Option<u32>,
        saved: Option<Reply>,
        /// An app's read or write of an open file, not waited for (`job_send`:
        /// the file bridge's HSEND): its answer and data.
        job: Option<u32>,
        job_done: Option<(Reply, Vec<u8>)>,
        /// Sectors of the installed apps' extent, not waited for (`app_send`: a
        /// page-in or the bundle check, runtime/open/pagein.rs): the ticket and
        /// how many; then their bytes, None if the read failed.
        read: Option<(u32, u32)>,
        read_done: Option<Option<Vec<u8>>>,
    }
    impl Way {
        pub const fn new() -> Way {
            Way { saving: None, saved: None, job: None, job_done: None, read: None, read_done: None }
        }
    }
    fn way() -> &'static mut Way {
        unsafe { &mut (*super::here()).way }
    }

    /// Ask Storage for an operation of APPSTORE (storage.rs's loop) on what is
    /// in the window, which is Storage's until the answer is heard. Runtime's
    /// Storage lane makes the call while this process goes on serving, and
    /// learns no more than that there is something to do (turn.rs). The ticket
    /// to hear the answer by; Err: the answer is here already.
    fn ask(op: u32, value: u32, arg: u32) -> Result<u32, Message> {
        if !turn().ask([op, value, arg]) {
            return Err(Message::error(INVALID));
        }
        let p = Message::new(EXECUTE, APPSTORE, 0).call(SLOT_RUNTIME);
        if p.op == OK { Ok(p.value) } else { Err(answer()) }
    }
    /// Storage's answer, whatever Runtime says of it: what Storage has begun is
    /// waited for, and what it has not begun it will not do any more.
    fn answer() -> Message {
        match turn().finish(pause) {
            Some([op, value, arg]) => Message::new(op, 0, value).with_arg(arg),
            None => Message::error(INVALID),
        }
    }
    /// The answer under `ticket`: None while Runtime's lane is at it.
    fn heard(ticket: u32) -> Option<Message> {
        let p = Message::new(POLL, 0, ticket).call(SLOT_RUNTIME);
        (p.op != BUSY).then(answer)
    }
    fn waited(ticket: u32) -> Message {
        loop {
            if let Some(p) = heard(ticket) {
                return p;
            }
            pause();
        }
    }
    /// Wait for the request that is on its way, if there is one, and keep its
    /// answer for whoever asked: the window is free after. Everything that
    /// writes into the window calls this first (appstore.rs, update.rs, the
    /// requests here).
    pub fn settle() {
        if let Some((ticket, count)) = way().read.take() {
            way().read_done = Some(sectors_of(&waited(ticket), count));
        }
        if let Some(ticket) = way().job.take() {
            way().job_done = Some(data_of(&waited(ticket)));
        }
        if let Some(ticket) = way().saving.take() {
            way().saved = Some(reply_of(&waited(ticket), &mut 0));
        }
        // And one whose ticket went with a fault of this process.
        turn().finish(pause);
    }

    fn failed(status: i32) -> Reply {
        Reply { status, epoch: 0, value: 0, more: false }
    }
    /// The answer to a request through the window, from Storage's words `p`.
    fn reply_of(p: &Message, len: &mut usize) -> Reply {
        match p.op {
            OK => {}
            // Storage has no disk at all (a disk with no room for a data
            // volume, or whose volume is not where it was made, is ENODEV).
            OFFLINE => return failed(writeback::ENXIO),
            _ => return failed(super::super::syscall::EIO),
        }
        let win = storage_window();
        let a = unsafe { answer_raw(win.as_mut_ptr()) };
        if a.status != 0 && a.len > 0 {
            // Storage says what stopped /data's filesystem (vfs.rs `fault`).
            crate::log!("storage: /data error {}: {}", a.status, core::str::from_utf8(&win[REPLY..REPLY + a.len.min(160)]).unwrap_or("?"));
        } else {
            *len = a.len;
        }
        Reply { status: a.status, epoch: a.epoch, value: a.value, more: a.more }
    }
    fn data_of(p: &Message) -> (Reply, Vec<u8>) {
        let mut len = 0;
        let r = reply_of(p, &mut len);
        (r, storage_window()[REPLY..REPLY + len.min(writeback::proto::DATA_MAX)].to_vec())
    }
    fn sectors_of(p: &Message, count: u32) -> Option<Vec<u8>> {
        (p.op == OK).then(|| storage_window()[..count as usize * 512].to_vec())
    }

    /// The request handed to Storage, and this returns: `job_take` has its
    /// answer. False while an earlier one is not taken.
    pub fn job_send(r: &Req, path: &[u8], data: &[u8]) -> bool {
        if way().job.is_some() || way().job_done.is_some() {
            return false;
        }
        settle();
        let Some(n) = writeback::proto::encode(storage_window(), r, path, b"", b"", data) else {
            way().job_done = Some((failed(-22), Vec::new()));
            return true;
        };
        match ask(EXECUTE, VFS, n as u32) {
            Ok(ticket) => way().job = Some(ticket),
            Err(p) => way().job_done = Some(data_of(&p)),
        }
        true
    }
    /// The answer to `job_send` and its data: None while Storage works;
    /// EIO if none was asked (a bridge started again has none).
    pub fn job_take() -> Option<(Reply, Vec<u8>)> {
        if let Some(got) = way().job_done.take() {
            return Some(got);
        }
        let Some(ticket) = way().job else { return Some((failed(super::super::syscall::EIO), Vec::new())) };
        let p = heard(ticket)?;
        way().job = None;
        Some(data_of(&p))
    }
    /// Is Storage working on `job_send`'s request?
    pub fn job_busy() -> bool {
        way().job.is_some()
    }

    /// A request to Storage's filesystem server already in the window (`n`
    /// bytes, vfsproto.rs): its answer, waited for, and the length of its data
    /// (from REPLY in the window).
    pub fn call_encoded(n: usize, len: &mut usize) -> Reply {
        settle();
        *len = 0;
        let p = ask(EXECUTE, VFS, n as u32).map_or_else(|p| p, waited);
        reply_of(&p, len)
    }

    /// Storage's filesystem server, through the window.
    pub struct Storage(pub usize);
    impl Port for Storage {
        fn call(&mut self, r: &Req, path: &[u8], data: &[u8]) -> Reply {
            settle();
            let n = unsafe { encode_raw(window_at(), r, path, data) };
            call_encoded(n, &mut self.0)
        }
        fn call_full(&mut self, r: &Req, path: &[u8], path2: &[u8], who: &[u8], data: &[u8]) -> Reply {
            settle();
            match writeback::proto::encode(storage_window(), r, path, path2, who, data) {
                Some(n) => call_encoded(n, &mut self.0),
                None => failed(-36),
            }
        }
        /// The background pass: hand the request over and return; the
        /// answer is asked for once per pass (`answer`).
        fn send(&mut self, r: &Req, path: &[u8], data: &[u8]) -> bool {
            settle();
            if way().saved.is_some() {
                return false; // an answer the write-back has not taken: it asks synchronously
            }
            self.0 = 0;
            let n = unsafe { encode_raw(window_at(), r, path, data) };
            match ask(EXECUTE, VFS, n as u32) {
                Ok(ticket) => way().saving = Some(ticket),
                Err(p) => way().saved = Some(reply_of(&p, &mut 0)),
            }
            true
        }
        fn answer(&mut self) -> Option<Reply> {
            if let Some(r) = way().saved.take() {
                return Some(r);
            }
            let p = heard(way().saving?)?;
            way().saving = None;
            Some(reply_of(&p, &mut 0))
        }
        fn finish(&mut self) -> Reply {
            settle();
            way().saved.take().unwrap_or(failed(super::super::syscall::EIO))
        }
        fn data(&self) -> &[u8] {
            &storage_window()[REPLY..REPLY + self.0]
        }
    }

    /// One request to Storage about sectors (APPSTORE: the installed apps'
    /// extent, the inactive boot slot), waiting for its answer.
    pub fn app_call(op: u32, first: u32, count: u32) -> Message {
        settle();
        ask(op, first, count).map_or_else(|p| p, waited)
    }
    /// Sectors [first, first + count) of the installed apps' extent asked
    /// of Storage and not waited for: `app_take` has them.
    /// False while an earlier one is not taken.
    pub fn app_send(first: u32, count: u32) -> bool {
        if way().read.is_some() || way().read_done.is_some() {
            return false;
        }
        settle();
        match ask(GET, first, count) {
            Ok(ticket) => way().read = Some((ticket, count)),
            Err(p) => way().read_done = Some(sectors_of(&p, count)),
        }
        true
    }
    /// The answer to `app_send`: None while Storage reads; Some(true) with
    /// the sectors in `out`; Some(false) if the read failed or none was asked.
    pub fn app_take(out: &mut Vec<u8>) -> Option<bool> {
        let got = match way().read_done.take() {
            Some(got) => got,
            None => {
                let Some((ticket, count)) = way().read else { return Some(false) };
                let p = heard(ticket)?;
                way().read = None;
                sectors_of(&p, count)
            }
        };
        Some(got.map(|b| *out = b).is_some())
    }
}

impl View for Fs {
    fn changed(&self) -> &BTreeSet<String> {
        &self.changed
    }
    fn set_changed(&mut self, path: &str, on: bool) {
        if on {
            self.changed.insert(String::from(path));
        } else {
            self.changed.remove(path);
        }
    }
    fn contents(&self, path: &str) -> Option<&[u8]> {
        Fs::contents(self, path)
    }
    fn is_dir(&self, path: &str) -> bool {
        Fs::is_dir(self, path)
    }
    fn mtime(&self, path: &str) -> u32 {
        self.stat(path).map_or(0, |s| s.mtime)
    }
    fn stored(&self, path: &str) -> Option<&[u8]> {
        self.stored.get(path).map(|d| &d[..])
    }
    fn renamed(&self, path: &str) -> bool {
        self.moved.contains(path)
    }
    fn removed(&mut self, path: &str) {
        self.moved.remove(path);
    }
    fn set_stored(&mut self, path: &str, data: Option<Vec<u8>>) {
        match data {
            Some(d) => self.stored.insert(String::from(path), d),
            None => self.stored.remove(path),
        };
    }
    fn loaded(&mut self, path: &str, file: Option<Vec<u8>>, mtime: u32) {
        match file {
            None => drop(self.mkdir(path)),
            Some(data) => {
                if let Some(f) = self.writable(path, true, true, mtime) {
                    *f = data;
                }
            }
        }
    }
    fn loaded_remote(&mut self, path: &str, size: u64, mtime: u32) {
        Fs::loaded_remote(self, path, size, mtime);
    }
    fn evict_clean(&mut self, path: &str) {
        Fs::evict_clean(self, path);
    }
}

/// Put everything Storage keeps into /data. True if all of it was read (or
/// Storage has no data volume at all): only then does a missing file mean
/// it is not stored, which the passcode depends on (trusted_ui.rs `boot`).
/// False: the volume is there and could not be read whole. /data then
/// holds what was read, and nothing is written back this run, so that the
/// volume is not written over with less than it has.
pub fn load(fs: &mut Fs) -> bool {
    let (files, status) = load_counted(fs);
    log!("/data: {} saved files, status {}", files, status);
    status == 0 || status == writeback::ENXIO
}
/// `load`'s files read and status (0; ENXIO: no data volume; another errno:
/// not read whole).
pub fn load_counted(fs: &mut Fs) -> (usize, i32) {
    let _ = fs.mkdir(DIR);
    let mut found = Err(0);
    // An error is tried again (Storage may be starting), unless it has no volume.
    for _ in 0..3 {
        // The bridge holds the system's own names; the apps' files stay
        // on the volume (services/files/server.rs `stored`).
        found = saver().load_system(fs, &mut Storage(0));
        if !matches!(found, Err(e) if e != writeback::ENXIO) {
            break;
        }
        super::sys::pause();
    }
    fs.changed.clear();
    // Status -6: Storage has no data volume and nothing is kept. Any other
    // but 0: /data could not be read whole and nothing is written back.
    (found.unwrap_or(0), found.err().unwrap_or(0))
}

/// One request to Storage about a file the bridge does not hold (an app's:
/// writeback.rs `direct`), for the app `who`; the answer's data is copied
/// to the start of `out` and its length returned with the answer.
#[allow(clippy::too_many_arguments)]
pub fn direct(fs: &mut Fs, op: u32, flags: u32, offset: u64, mode: u32, time: u32, path: &[u8], path2: &[u8], who: &[u8], data: &[u8], out: &mut [u8]) -> Result<(writeback::Reply, usize), i32> {
    let mut port = Storage(0);
    let a = saver().direct(fs, &mut port, op, flags, offset, mode, time, path, path2, who, data)?;
    let d = writeback::Port::data(&port);
    let n = d.len().min(out.len());
    out[..n].copy_from_slice(&d[..n]);
    Ok((a, n))
}
/// An app's read or write of an open file handed to Storage and not waited
/// for (the answer: `job_take`). False: not now (the write-back's own
/// request or an earlier one is on its way, or there is no volume).
pub fn direct_send(op: u32, flags: u32, offset: u64, mode: u32, time: u32, handle: u64, data: &[u8]) -> bool {
    if job_busy() {
        return false;
    }
    let Some(r) = saver().direct_req(op, flags, offset, mode, time) else { return false };
    job_send(&r, &handle.to_le_bytes(), data)
}
/// Its answer, once Storage gave it.
pub fn direct_take() -> Option<(writeback::Reply, Vec<u8>)> {
    let got = job_take()?;
    saver().direct_landed(got.0.status);
    Some(got)
}
/// Is the write-back sending a file in pieces just now?
pub fn staging() -> bool {
    saver().staging()
}

/// Stream a chunk of a disk-backed `/data` file directly from Storage (VioletFS).
pub fn read_chunk(fs: &mut Fs, path: &str, offset: u64, max_len: usize) -> Result<Vec<u8>, i32> {
    saver().read_chunk(fs, &mut Storage(0), path, offset, max_len)
}

/// Mutate a disk-only file in Storage. The bridge keeps only its current
/// metadata. A short write is progress, including when quota stops it.
pub fn write_at(fs: &mut Fs, path: &str, at: u64, append: bool, data: &[u8], now: u32) -> Result<super::fileops::Written, i32> {
    let Some(size) = fs.remote_size(path).filter(|_| !data.is_empty()) else {
        return fs.write_at(path, at, append, data, now);
    };
    let start = if append { size } else { at };
    if start.saturating_add(data.len() as u64) > super::vma::FILE_MAX {
        return Err(super::vma::EFBIG);
    }
    let (count, end, size) = saver().write_remote(fs, &mut Storage(0), path, at, append, data, now)?;
    fs.loaded_remote(path, size, now);
    Ok(super::fileops::Written { count, end })
}

pub fn resize(fs: &mut Fs, path: &str, len: u64, now: u32) -> Result<(), i32> {
    if fs.remote_size(path).is_none() {
        return fs.resize(path, len, now);
    }
    if len > super::vma::FILE_MAX {
        return Err(super::vma::EFBIG);
    }
    saver().resize_remote(fs, &mut Storage(0), path, len, now)?;
    fs.loaded_remote(path, len, now);
    Ok(())
}

/// Materialize a disk-backed `/data` file into RAM before renaming it.
pub fn materialize(fs: &mut Fs, path: &str) -> Result<(), i32> {
    let Some(size) = fs.remote_size(path) else { return Ok(()) };
    if size > isize::MAX as u64 {
        return Err(writeback::ENOMEM);
    }
    let mut buf = Vec::new();
    if buf.try_reserve_exact(size as usize).is_err() {
        return Err(writeback::ENOMEM);
    }
    while (buf.len() as u64) < size {
        let chunk = match saver().read_chunk(fs, &mut Storage(0), path, buf.len() as u64, writeback::proto::DATA_MAX) {
            Ok(c) => c,
            Err(e) => {
                log!("/data: {} ({} bytes) could not be read from Storage at {}: error {}", path, size, buf.len(), e);
                return Err(e);
            }
        };
        if chunk.is_empty() {
            log!("/data: {} is {} bytes here but Storage has only {}", path, size, buf.len());
            return Err(super::syscall::EIO);
        }
        buf.extend_from_slice(&chunk);
    }
    fs.set_resident(path, buf);
    Ok(())
}

/// Write back every changed file now, however long it takes (the runtime's
/// own saves: settings, grants). True if all of them are on the volume and
/// committed when it returns.
pub fn sync(fs: &mut Fs) -> bool {
    loop {
        match saver().sync(fs, &mut Storage(0), None).0 {
            Err(Why::Later) => {}
            r => return r.is_ok(),
        }
    }
}

/// fsync and fdatasync of the file or directory at `scope`, or sync (None),
/// for app `app`: write back what is in scope and changed, and commit.
/// `Now(result)` is the call's answer at once; `Later(id)`: the thread waits
/// (mod.rs Wait::Sync) and `answer(id, app)` has its result after a pass of
/// the loop heard Storage commit it, while the loop serves every other call.
///   0        every file in scope is on the volume as it is now, durably
///   EIO      Storage failed, or /data could not be read at startup
///   ENOSPC   the volume is full; EDQUOT: the file's owner is at its quota.
///            The file is not stored (an older version may be), and a
///            failed save is tried again.
///   EINTR    not finished: one call sends a bounded number of requests, and
///            an app that has used up its allowance is not served until it is
///            back within it. Call again.
/// The allowance (writeback::Limiter) keeps one app's syncs from taking
/// more than a part of Storage's time.
pub enum Sync {
    Now(i32),
    Later(u32),
}
pub fn fsync(fs: &mut Fs, _who: &super::Who, scope: Option<&str>, app: usize, now_ns: u64) -> Sync {
    if scope.is_some_and(|s| s != DIR && !s.starts_with("/data/")) {
        return Sync::Now(0); // nothing outside /data is ever stored
    }
    let limit = limit();
    if !limit.ready(app, now_ns) {
        return Sync::Now(Why::Later as i32);
    }
    // 24 bits: the file bridge tells its starts apart by the rest (services/files).
    let id = {
        let n = next_want();
        *n = *n % 0xff_ffff + 1;
        *n
    };
    match saver().want(fs, id, scope) {
        Some(a) => Sync::Now(result(a, app, limit)),
        None => Sync::Later(id),
    }
}
/// The answer to the sync `id` of app `app`, once the write-back has it.
pub fn answer(id: u32, app: usize) -> Option<i32> {
    let a = saver().take_answer(id)?;
    Some(result(a, app, limit()))
}
fn result((r, used): writeback::Synced, app: usize, limit: &mut Limiter) -> i32 {
    limit.charge(app, used);
    // Why's numbers are the errors: EIO, ENOSPC, EDQUOT and EINTR.
    match r {
        Ok(()) => 0,
        Err(why) => why as i32,
    }
}
/// Threads never wait for a read or write of a file here (in the runtime
/// they do: datalink.rs `submit`).
pub fn files_busy() -> bool {
    false
}
pub fn files_tick(_alive: impl Fn(u32) -> bool) {}

/// A sync waits for its answer: the loop runs the write-back every pass
/// and wakes soon.
pub fn wanted() -> bool {
    saver().wanted()
}

/// Is what changes in /data written back? (It was loaded whole and
/// Storage is well; false with no data volume.)
pub fn kept() -> bool {
    saver().ready()
}

/// Is something on its way to Storage? The loop should come round again soon.
pub fn busy() -> bool {
    saver().busy()
}
/// Is a write-back request with Storage now, its answer not yet heard? The
/// loop then asks for it every pass and wakes within a millisecond.
pub fn waiting() -> bool {
    saver().waiting()
}

/// One pass of the runtime's loop: one piece of the file being written
/// back (or a folder, or a removal), so a save never holds the runtime for
/// long, and the commit when the last has gone. Runtime's Storage lane
/// takes the request on and this returns at once; a later pass hears the
/// answer (writeback.rs `Port::send`), so apps' calls are served while
/// Storage writes.
pub fn flush(fs: &mut Fs) {
    saver().pass(fs, &mut Storage(0));
}

/// The bridge started again after a fault (services/files/process.rs), its
/// heap empty: the request with Storage is heard, and all that is kept here
/// starts afresh, unloaded, but for the sync tickets' numbers (what it held
/// was on the heap, which is not freed but forgotten).
pub fn after_fault() {
    settle();
    let next_want = *next_want();
    unsafe { core::ptr::write(here(), Here { next_want, ..Here::new() }) };
}

#[cfg(target_os = "none")]
pub fn wipe_credential_window() { for b in storage_window() { unsafe { core::ptr::write_volatile(b,0) } } }
