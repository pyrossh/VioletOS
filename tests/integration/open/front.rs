//! The stand-in for runtime/open/syscall.rs's dispatch and device.rs's
//! /dev/violet/sys: the calls a scripted app makes, by the numbers of the
//! native protocol (runtime/arch/native_ops.rs), each calling the same shipped
//! decisions in the same order as the phone (the comments name the function of
//! syscall.rs they follow). Arguments are read from the app's own memory through the shipped address space
//! (procmgr.rs `Space`), so a pointer the app may not read is EFAULT here too.
//!
//! Every refusal comes from policy.rs, manifest.rs, shield.rs, sysui.rs,
//! vma.rs, procmgr.rs, slots.rs or fs.rs. What joins them is copied from the
//! shipped glue (guard.rs `gate_open`, `fd_write_error`, `gate_rename`;
//! syscall.rs `open`, `map`, `truncate`; mod.rs `handle_fault`): a change to the shipped copy is not seen here, and
//! docs/test-map.md marks the properties that rest on it as stand-in.
use super::arch::native_ops as ops;
use super::policy::{AccessMode, Action, Cap};
use super::shield::{self, ShieldVerdict};
use super::syscall::*;
use super::vma::{self, Access, Va};
use super::{lifecycle, trusted_ui, File, Runtime};
use crate::kernel::{clock, sys};
use alloc::string::String;
use alloc::vec::Vec;

/// A socket an app holds: its slot in the table Radio serves (slots.rs).
#[derive(Clone)]
pub struct Sock {
    pub slot: usize,
    pub udp: bool,
}
pub struct Listening;

/// The Shield's say (guard.rs `gate`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Gate {
    Allow,
    Deny,
    Frozen,
    Killed,
}

/// What an access to app memory ended as.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Touched {
    /// The hardware mapping serves it (after a fault the runtime resolved, or without one).
    Ok,
    /// The app was ended with this status.
    Ended(i32),
}

/// `syscall`'s answer when the calling thread waits for the GPU: its place
/// is the last of `Runtime::gpu_parked`. (No system call result is this.)
pub const PARKED: i32 = i32::MIN;
/// A thread that waits in a GPU ioctl (mod.rs `Wait::GpuDraw`, `GpuTurn`, `Held`).
#[derive(Clone)]
pub struct GpuParked {
    pub thread: u32,
    pub app: usize,
    pub client: alloc::rc::Rc<core::cell::RefCell<super::gpu::GpuClient>>,
    /// The ioctl as made: command, argument.
    pub call: (u32, Va),
    pub wait: GpuWait,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GpuWait {
    Draw(u64),
    Turn(u64),
    Held(i32),
}

/// syscall.rs `round_up`: None past the top.
fn round_up(v: Va, a: Va) -> Option<Va> {
    v.checked_add(a - 1).map(|v| v & !(a - 1))
}
/// syscall.rs `telemetry`: a whole value for the Shield's record.
fn telemetry(v: Va) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}
fn setting_key(k: &str) -> bool {
    (1..=24).contains(&k.len()) && k.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

impl Runtime {
    fn rstr(&mut self, i: usize, ptr: Va) -> Option<String> {
        let app = self.apps[i].as_mut()?;
        app.space.read_string(&mut self.k, &mut self.pool, ptr, 4096)
    }
    /// syscall.rs `path`.
    fn path(&mut self, i: usize, ptr: Va) -> Result<String, i32> {
        let path = super::fs::normalize("/", &self.rstr(i, ptr).ok_or(EFAULT)?);
        if path == trusted_ui::LOCK_FILE {
            return Err(ENOENT);
        }
        Ok(path)
    }
    fn new_fd(&mut self, i: usize, f: File) -> i32 {
        let fds = &mut self.apps[i].as_mut().unwrap().fds;
        let n = fds.iter().position(|f| f.is_none()).unwrap_or_else(|| {
            fds.push(None);
            fds.len() - 1
        });
        fds[n] = Some(f);
        n as i32
    }

    /// guard.rs `gate_with_flags`: the Shield's verdict on `action`.
    pub fn gate(&mut self, i: usize, action: &Action<'_>) -> Gate {
        let who = self.subject(i);
        match self.shield.evaluate(clock::now_ns(), &who, action) {
            ShieldVerdict::Allow | ShieldVerdict::LogAlert { .. } => Gate::Allow,
            ShieldVerdict::Deny { shield_id } => {
                crate::log!("shield {}: denied (pid {})", shield_id, who.app.0);
                Gate::Deny
            }
            ShieldVerdict::FreezeApp { shield_id } => {
                crate::log!("shield {}: froze pid {}", shield_id, who.app.0);
                Gate::Frozen
            }
            ShieldVerdict::KillApp { shield_id } => {
                crate::log!("shield {}: ended pid {}", shield_id, who.app.0);
                self.end(i, 137);
                Gate::Killed
            }
        }
    }
    fn gate_errno(&mut self, i: usize, path: &str, mode: AccessMode) -> Option<i32> {
        match self.gate(i, &Action::OpenPath { path, mode }) {
            Gate::Allow => None,
            _ => Some(EACCES),
        }
    }
    /// guard.rs `gate_open`.
    fn gate_open(&mut self, i: usize, path: &str, flags: u32) -> Gate {
        let exists = self.fs.stat(path).is_some();
        let mode = shield::open_mode(flags, exists);
        if mode != AccessMode::Read && shield::fd_reads(flags) && exists && shield::cross_app(path, self.subject(i).name()) {
            match self.gate(i, &Action::OpenPath { path, mode: AccessMode::Read }) {
                Gate::Allow => {}
                other => return other,
            }
        }
        self.gate(i, &Action::OpenPath { path, mode })
    }

    /// guard.rs `fd_write_error`: a write or truncate through a descriptor
    /// only if it was opened for writing, and the built-in rules are asked
    /// again (the file may be another app's program).
    fn fd_write_error(&mut self, i: usize, path: &str, flags: u32) -> Option<i32> {
        if !shield::fd_writes(flags) {
            return Some(EBADF);
        }
        let who = self.subject(i);
        if self.shield.write_refused(clock::now_ns(), &who, path) {
            crate::log!("shield: denied write to {} through an open file (pid {})", path, who.app.0);
            return Some(EACCES);
        }
        None
    }

    /// An app ends (mod.rs `reap`, the part the tests see).
    pub fn end(&mut self, i: usize, status: i32) {
        self.gpu_ended(i);
        let Some(app) = self.apps[i].as_mut() else { return };
        app.exit_code = Some(status);
        self.gpu_parked.retain(|p| p.app != i); // its saved replies go with it
        crate::log!("{} (pid {}) exited with status {}", app.name, app.pid, status);
        let pid = app.pid;
        app.space.destroy(&mut self.k, &mut self.pool);
        // powerctl.rs keeps its holders in a static (the runtime is one
        // thread): only the one scenario that serves Power touches it.
        if crate::kernel::ipc::served(sys::SLOT_RUNTIME) {
            super::powerctl::app_gone(pid);
        }
        if trusted_ui::screen_share_app_gone(pid) {
            let _ = self.fs.unlink("/tmp/.agent-screen", false);
        }
        if self.apps[i].as_ref().is_some_and(|app| !app.new_hash && app.path == super::INSTALLER) {
            trusted_ui::call(super::snapshot::process_ended(pid));
            let _ = self.fs.unlink(super::snapshot::PATH, false);
        }
        for s in 0..super::slots::SLOTS {
            if self.slots.owner(s) == Some(pid) {
                self.slots.free(s);
            }
        }
        self.names.purge(pid);
        if self.foreground == Some(i) {
            self.foreground = None;
        }
        self.apps[i] = None;
    }

    /// One call by app `i`, as the phone's dispatcher gets it (syscall.rs
    /// `syscall`): operation `op` with the arguments its message holds. Returns
    /// what the app is answered.
    pub fn syscall(&mut self, i: usize, op: u32, n: u32, [a, b, c]: [u64; 3]) -> i64 {
        if self.apps[i].is_none() {
            return ENOENT.into();
        }
        match op {
            ops::MAP => self.map(i, a, b as u32, (b >> 32) as u32, n as i32, c).map_or_else(i64::from, |at| at as i64),
            _ => self.dispatch(i, op, n, a, b).into(),
        }
    }
    /// The same, for a call whose answer is not an address.
    pub fn call(&mut self, i: usize, op: u32, n: u32, args: [u64; 3]) -> i32 {
        self.syscall(i, op, n, args) as i32
    }
    fn dispatch(&mut self, i: usize, op: u32, n: u32, a: u64, b: u64) -> i32 {
        let fd = n as i32;
        match op {
            ops::OPEN => self.open(i, a, n),
            ops::CLOSE => {
                let closed = {
                    let fds = &mut self.apps[i].as_mut().unwrap().fds;
                    fds.get_mut(n as usize).and_then(|f| f.take())
                };
                match closed {
                    Some(File::Socket { kind }) => {
                        self.slots.free(kind.slot);
                        0
                    }
                    Some(File::Device { .. }) => {
                        self.refresh_reason(i);
                        0
                    }
                    Some(_) => 0,
                    None => EBADF,
                }
            }
            ops::READ => self.read(i, fd, a, b),
            ops::WRITE => self.write(i, fd, a, b),
            // Seen only if the policy lets it be.
            ops::STAT => {
                let p = match self.path(i, a) { Ok(p) => p, Err(e) => return e };
                if let Err(e) = self.path_allowed(i, &p, false) { return e; }
                if p == "/dev/violet/gpu" {
                    return if super::gpu::present() { 0 } else { ENOENT };
                }
                if self.fs.stat(&p).is_some() { 0 } else { ENOENT }
            }
            ops::MKDIR => {
                let p = match self.path(i, a) { Ok(p) => p, Err(e) => return e };
                if self.fs.stat(&p).is_none() { if let Some(e) = self.gate_errno(i, &p, AccessMode::Write) { return e; } }
                if self.fs.stat(&p).is_some() && self.path_allowed(i, &p, false).is_ok() { return EEXIST; }
                if let Err(e) = self.path_allowed(i, &p, true) { return e; }
                match self.fs.mkdir(&p) { Ok(()) => 0, Err(e) => e }
            }
            ops::RMDIR | ops::UNLINK => {
                let p = match self.path(i, a) { Ok(p) => p, Err(e) => return e };
                if let Some(e) = self.gate_errno(i, &p, AccessMode::Write) { return e; }
                if let Err(e) = self.path_allowed(i, &p, true) { return e; }
                match self.fs.unlink(&p, op == ops::RMDIR) { Ok(()) => 0, Err(e) => e }
            }
            ops::RENAME => {
                let from = match self.path(i, a) { Ok(p) => p, Err(e) => return e };
                let to = match self.path(i, b) { Ok(p) => p, Err(e) => return e };
                // guard.rs `gate_rename`
                if shield::cross_app(&from, self.subject(i).name()) {
                    if let Some(e) = self.gate_errno(i, &from, AccessMode::Read) { return e; }
                }
                if let Some(e) = self.gate_errno(i, &from, AccessMode::Write) { return e; }
                if let Some(e) = self.gate_errno(i, &to, AccessMode::Write) { return e; }
                if let Err(e) = self.path_allowed(i, &from, true).and(self.path_allowed(i, &to, true)) { return e; }
                match self.fs.rename(&from, &to) { Ok(()) => 0, Err(e) => e }
            }
            // Only a descriptor opened for writing, and the rules are asked again.
            ops::TRUNCATE => {
                let (path, flags) = match self.apps[i].as_ref().unwrap().fds.get(n as usize).and_then(|f| f.as_ref()) {
                    Some(File::Regular { path, flags, .. }) => (path.clone(), *flags),
                    Some(_) => return EINVAL,
                    None => return EBADF,
                };
                if let Some(e) = self.fd_write_error(i, &path, flags) { return e; }
                match self.fs.writable(&path, false, false, 0) {
                    Some(data) => {
                        data.resize(a as usize, 0);
                        0
                    }
                    None => ENOENT,
                }
            }
            // A socket needs the Net capability, then a slot.
            ops::SOCKET => {
                if !self.may(i, Cap::Net) {
                    return if trusted_ui::pending(self.apps[i].as_ref().unwrap().pid, Cap::Net) { EAGAIN } else { EACCES };
                }
                let pid = self.apps[i].as_ref().unwrap().pid;
                match self.slots.alloc(pid, super::slots::SLOTS, self.app_limit()) {
                    Ok(slot) => self.new_fd(i, File::Socket { kind: Sock { slot, udp: a as u32 & 0xf == ops::DATAGRAMS } }),
                    Err(e) => e,
                }
            }
            ops::UNMAP => {
                if a & 0xfff != 0 || b == 0 {
                    return EINVAL;
                }
                let app = self.apps[i].as_mut().unwrap();
                let top = app.space.layout.user_top;
                let end = round_up(b, 4096).map_or(top, |l| a.saturating_add(l).min(top));
                if app.space.pinned(a, end) {
                    return EINVAL;
                }
                app.space.remove(&mut self.k, &mut self.pool, a, end);
                0
            }
            ops::PROTECT => {
                if n & 6 == 6 && self.gate(i, &Action::MapWriteExec { addr: telemetry(a), len: telemetry(b) }) != Gate::Allow {
                    return EACCES;
                }
                let Some(end) = round_up(b, 4096).and_then(|l| a.checked_add(l)) else { return ENOMEM };
                match self.apps[i].as_mut().unwrap().space.protect(a, end, n & 7) {
                    Ok(()) => 0,
                    Err(e) => e,
                }
            }
            // All of it must be writable before any of it is written; nothing
            // unless the generator was seeded.
            ops::RANDOM => {
                let len = b.min(256 << 10);
                if !self.apps[i].as_ref().unwrap().space.writable(a, len as usize) {
                    return EFAULT;
                }
                let mut bytes = alloc::vec![0u8; len as usize];
                if !self.entropy.fill(&mut bytes) {
                    return EIO;
                }
                let app = self.apps[i].as_mut().unwrap();
                if app.space.write(&mut self.k, &mut self.pool, a, &bytes) { len as i32 } else { EFAULT }
            }
            ops::IOCTL => self.ioctl(i, fd, a as u32, b),
            ops::EXIT => {
                self.end(i, n as i32 & 0xff);
                0
            }
            ops::PID => self.apps[i].as_ref().unwrap().pid as i32,
            _ => ENOSYS,
        }
    }

    /// syscall.rs `ioctl`.
    fn ioctl(&mut self, i: usize, fd: i32, cmd: u32, arg: Va) -> i32 {
        let gpu_client = match self.apps[i].as_ref().unwrap().fds.get(fd as usize).and_then(|f| f.as_ref()) {
            Some(File::Gpu(c)) => Some(c.clone()),
            Some(_) => None,
            None => return EBADF,
        };
        if let Some(client) = gpu_client {
            let answer = client.borrow_mut().ioctl(self, i, cmd, arg);
            let wait = match answer {
                super::gpu::Answer::Done(r) => return r,
                super::gpu::Answer::Vsync { .. } => {
                    self.gpu_vsync_paced += 1;
                    return 0;
                }
                #[cfg(fogona_vulkan)]
                super::gpu::Answer::Draw(token) => GpuWait::Draw(token),
                #[cfg(fogona_vulkan)]
                super::gpu::Answer::Turn(order) => GpuWait::Turn(order),
            };
            #[allow(unreachable_code)]
            {
                static THREAD: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);
                let thread = THREAD.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                self.gpu_parked.push(GpuParked { thread, app: i, client, call: (cmd, arg), wait });
                return PARKED;
            }
        }
        ENOTTY
    }

    /// mod.rs `gpu_tick`: the thread whose draw ended, and its answer unless
    /// its app is frozen (`wake`). None: no draw ended, or nobody waits for it.
    #[cfg(fogona_vulkan)]
    pub fn gpu_tick(&mut self, serving: bool) -> Option<(u32, i32)> {
        let done = super::gpu::collect(clock::now_ns(), serving)?;
        let mut woken = None;
        if let Some(k) = self.gpu_parked.iter().position(|p| p.wait == GpuWait::Draw(done.token)) {
            let p = self.gpu_parked[k].clone();
            let result = match done.result {
                Ok(answer) if self.wr(p.app, p.call.1 + super::gpu::DRAW_ANSWER, &answer) => 0,
                Ok(_) => EFAULT,
                Err(e) => e,
            };
            if self.gpu_held(p.app) {
                self.gpu_parked[k].wait = GpuWait::Held(result);
            } else {
                self.gpu_parked.remove(k);
                woken = Some((p.thread, result));
            }
        }
        super::gpu::retry_retirements();
        woken
    }
    #[cfg(fogona_vulkan)]
    fn gpu_held(&self, i: usize) -> bool {
        self.apps[i].as_ref().is_some_and(|a| lifecycle::held(false, &a.life))
    }

    /// The parked GPU ioctls' part of one pass, after motion: mod.rs
    /// `check_waiters` for an app that thawed, then `gpu_turns`. Answers what
    /// each call it made came to (PARKED: a draw, now on the GPU).
    #[cfg(fogona_vulkan)]
    pub fn gpu_pass(&mut self) -> Vec<(u32, i32)> {
        let mut out = Vec::new();
        let frozen = (0..self.apps.len()).fold(0, |m, i| m | u32::from(self.gpu_held(i)) << i);
        if core::mem::replace(&mut self.gpu_frozen, frozen) != frozen {
            super::gpu::hold();
        }
        for p in core::mem::take(&mut self.gpu_parked) {
            match p.wait {
                GpuWait::Held(r) if !self.gpu_held(p.app) => out.push((p.thread, r)),
                _ => self.gpu_parked.push(p),
            }
        }
        for _ in 0..8 {
            if !super::gpu::turns() {
                break;
            }
            let mut turns: Vec<(u64, usize)> = self.gpu_parked.iter().enumerate()
                .filter(|(_, p)| !self.gpu_held(p.app))
                .filter_map(|(k, p)| match p.wait { GpuWait::Turn(order) => Some((order, k)), _ => None })
                .collect();
            turns.sort();
            let Some(&(_, k)) = turns.first() else { break };
            let p = self.gpu_parked[k].clone();
            let answer = p.client.borrow_mut().ioctl(self, p.app, p.call.0, p.call.1);
            out.push((p.thread, match answer {
                super::gpu::Answer::Done(r) => {
                    self.gpu_parked.remove(k);
                    r
                }
                super::gpu::Answer::Vsync { .. } => {
                    self.gpu_parked.remove(k);
                    self.gpu_vsync_paced += 1;
                    0
                }
                super::gpu::Answer::Draw(token) => {
                    self.gpu_parked[k].wait = GpuWait::Draw(token);
                    PARKED
                }
                super::gpu::Answer::Turn(_) => panic!("its turn, and it parked again"),
            }));
            if turns.len() > 1 {
                super::gpu::hold();
            }
        }
        out
    }

    /// syscall.rs `open`.
    fn open(&mut self, i: usize, ptr: Va, flags: u32) -> i32 {
        let path = match self.path(i, ptr) { Ok(p) => p, Err(e) => return e };
        let mode = shield::open_mode(flags, self.fs.stat(&path).is_some());
        match self.gate_open(i, &path, flags) {
            Gate::Allow => {}
            _ => return EACCES,
        }
        if let Err(e) = self.open_allowed(i, &path, mode == AccessMode::Write) {
            let asking = super::policy::device_cap(&path).ok().flatten().is_some_and(|c| trusted_ui::pending(self.apps[i].as_ref().unwrap().pid, c));
            return if asking { EAGAIN } else { e };
        }
        if path == "/dev/violet/gpu" {
            if !super::gpu::present() {
                return ENOENT;
            }
            let client = match super::gpu::GpuClient::new(i, &self.apps[i].as_ref().unwrap().owner) {
                Ok(client) => client,
                Err(e) => return e,
            };
            return self.new_fd(i, File::Gpu(alloc::rc::Rc::new(core::cell::RefCell::new(client))));
        }
        if let Some(node) = path.strip_prefix("/dev/violet/") {
            if matches!(node, "mic" | "camera" | "hci" | "bluetooth" | "audio") {
                self.apps[i].as_mut().unwrap().reason = true;
            }
            return self.new_fd(i, File::Device { node: String::from(node), answer: Vec::new(), revoked: false });
        }
        let st = self.fs.stat(&path);
        if st.is_some_and(|s| s.mode & super::fs::S_IFMT == super::fs::S_IFDIR) {
            let entries = self.visible(i, &path, self.fs.list(&path));
            return self.new_fd(i, File::Dir { path, entries });
        }
        let write = flags & 3 != O_RDONLY || flags & O_TRUNC != 0;
        if st.is_none() && flags & O_CREAT == 0 {
            return ENOENT;
        }
        if write || st.is_none() {
            if self.fs.writable(&path, flags & O_CREAT != 0, flags & O_TRUNC != 0, 0).is_none() {
                return if st.is_none() { ENOENT } else { EACCES };
            }
        }
        self.new_fd(i, File::Regular { path, flags, pos: 0 })
    }

    fn read(&mut self, i: usize, fd: i32, buf: Va, len: Va) -> i32 {
        let mic_revoked = match self.apps[i].as_ref().unwrap().fds.get(fd as usize) {
            Some(Some(File::Device { node, revoked, .. })) if node == "mic" => Some(*revoked),
            _ => None,
        };
        if let Some(revoked) = mic_revoked {
            if super::mic_policy::mic_fd_revoked(revoked, self.holds(i, Cap::Mic)) {
                return EACCES;
            }
        }
        let Some(Some(f)) = self.apps[i].as_mut().unwrap().fds.get_mut(fd as usize) else { return EBADF };
        let data = match f {
            File::Regular { path, flags, pos } => {
                if !shield::fd_reads(*flags) {
                    return EBADF;
                }
                let all = self.fs.contents(path).unwrap_or(&[]);
                let part = all[(*pos).min(all.len())..(*pos + len as usize).min(all.len())].to_vec();
                *pos += part.len();
                part
            }
            File::Device { answer, .. } => {
                let n = answer.len().min(len as usize);
                answer.drain(..n).collect()
            }
            _ => return EINVAL,
        };
        let app = self.apps[i].as_mut().unwrap();
        // Copies into app memory go by the app's own regions (procmgr.rs `write`).
        if app.space.write(&mut self.k, &mut self.pool, buf, &data) { data.len() as i32 } else { EFAULT }
    }

    fn write(&mut self, i: usize, fd: i32, buf: Va, len: Va) -> i32 {
        let mut data = alloc::vec![0u8; len.min(64 << 10) as usize];
        {
            let app = self.apps[i].as_mut().unwrap();
            if !app.space.read(&mut self.k, &mut self.pool, buf, &mut data) {
                return EFAULT;
            }
        }
        let Some(Some(f)) = self.apps[i].as_ref().unwrap().fds.get(fd as usize).cloned() else { return EBADF };
        match f {
            File::Regular { path, flags, pos } => {
                if let Some(e) = self.fd_write_error(i, &path, flags) {
                    return e;
                }
                let Some(file) = self.fs.writable(&path, false, false, 0) else { return EBADF };
                let end = pos + data.len();
                if file.len() < end {
                    file.resize(end, 0);
                }
                file[pos..end].copy_from_slice(&data);
                if let Some(Some(File::Regular { pos, .. })) = self.apps[i].as_mut().unwrap().fds.get_mut(fd as usize) {
                    *pos = end;
                }
                data.len() as i32
            }
            File::Device { node, .. } if node == "sys" => {
                let line = String::from_utf8_lossy(&data).trim().to_string();
                let answer = self.system_bytes(i, &line);
                if let Some(Some(File::Device { answer: a, .. })) = self.apps.get_mut(i).and_then(|a| a.as_mut()).and_then(|a| a.fds.get_mut(fd as usize)) {
                    *a = answer;
                }
                data.len() as i32
            }
            File::Device { .. } => data.len() as i32,
            _ => EINVAL,
        }
    }

    /// syscall.rs `map`.
    fn map(&mut self, i: usize, len: Va, prot: u32, kind: u32, fd: i32, offset: u64) -> Result<Va, i32> {
        if len == 0 || len > vma::USER_TOP || kind > ops::MAP_COPY {
            return Err(EINVAL);
        }
        if prot & 6 == 6 && self.gate(i, &Action::MapWriteExec { addr: 0, len: telemetry(len) }) != Gate::Allow {
            return Err(EACCES);
        }
        let Some(len) = round_up(len, 4096) else { return Err(EINVAL) };
        let app = self.apps[i].as_mut().unwrap();
        let start = app.space.free_range(len).ok_or(ENOMEM)?;
        // The W^X policy (vma.rs).
        if app.space.refuses(start, start + len, prot & 7) {
            return Err(EACCES);
        }
        app.space.add(start, start + len, prot & 7);
        if kind != ops::MAP_MEMORY {
            let (path, flags) = match app.fds.get(fd as usize).and_then(|f| f.as_ref()) {
                Some(File::Regular { path, flags, .. }) => (path.clone(), *flags),
                other => {
                    let e = if other.is_some() { ENODEV } else { EBADF };
                    app.space.remove(&mut self.k, &mut self.pool, start, start + len);
                    return Err(e);
                }
            };
            if !shield::fd_reads(flags) {
                app.space.remove(&mut self.k, &mut self.pool, start, start + len);
                return Err(EACCES);
            }
            let data = self.fs.contents(&path).map(|c| {
                let s = (offset as usize).min(c.len());
                c[s..(s + len as usize).min(c.len())].to_vec()
            });
            if let Some(data) = data {
                let app = self.apps[i].as_mut().unwrap();
                if !app.space.poke(&mut self.k, &mut self.pool, start, &data) {
                    return Err(ENOMEM);
                }
            }
        }
        Ok(start)
    }

    /// The app reads, writes or runs the byte at `va`: what the MMU and then
    /// the runtime's fault handler make of it (mod.rs, FAULT_VM). The fake
    /// hardware holds the mappings procmgr.rs made; an access they do not
    /// serve is a fault, which `Space::fault` resolves or refuses.
    pub fn touch(&mut self, i: usize, va: Va, access: Access) -> Touched {
        let (write, exec) = (access == Access::Write, access == Access::Exec);
        let pd = self.apps[i].as_ref().unwrap().space.pd;
        if sys::mmu(pd, va, write, exec).is_ok() {
            return Touched::Ok;
        }
        let mut resolved = self.apps[i].as_mut().unwrap().space.fault(&mut self.k, &mut self.pool, va, access);
        // Out of pages: close an app that matters less and try again
        // (lifecycle.rs `fault_victim`).
        let valid = self.apps[i].as_ref().unwrap().space.find(va).is_some_and(|v| access.allowed(v.prot));
        while !resolved && valid && self.pool.available() == 0 {
            match self.fault_victim_for(i) {
                Some(v) if v != i => self.close_for_memory(v),
                _ => break,
            }
            resolved = self.apps[i].as_mut().unwrap().space.fault(&mut self.k, &mut self.pool, va, access);
        }
        if !resolved && valid && self.pool.available() == 0 {
            self.close_for_memory(i);
            return Touched::Ended(lifecycle::EXIT_CLOSED);
        }
        if resolved {
            assert!(sys::mmu(pd, va, write, exec).is_ok(), "the fault handler said yes but the hardware would fault again at {va:#x}");
            return Touched::Ok;
        }
        let app = self.apps[i].as_ref().unwrap();
        crate::log!("{} (pid {}): bad memory access ({:?}) at {:#x}", app.name, app.pid, access, va);
        self.end(i, 139);
        Touched::Ended(139)
    }

    /// device.rs `system`: a command written to /dev/violet/sys.
    fn host_twin_bundle(&self, name: &str) -> Option<&[u8]> {
        if !super::twin::is_mirrorable_bundle_name(name) {
            return None;
        }
        let e = self.store.entries.iter().find(|e| e.name == name)?;
        if e.package || !e.bundle {
            return None;
        }
        let raw = self.store.bundle_archives.iter().find(|(n, _)| n == name).map(|(_, b)| b.as_slice())?;
        if raw.is_empty() || raw.len() > super::twin::MAX_TWIN_BUNDLE_BYTES as usize {
            return None;
        }
        let path = super::appstore::app_path(name);
        if !self.fs.stat(&path).is_some_and(|st| st.mode & super::fs::S_IFMT == super::fs::S_IFDIR) {
            return None;
        }
        Some(raw)
    }

    /// Mirror of `device.rs::system_bytes`: serves binary `twin-apps read` frames
    /// for built-in `/apps/agent` and delegates all text commands to `system`.
    pub fn system_bytes(&mut self, i: usize, line: &str) -> Vec<u8> {
        let mut words = line.split_whitespace();
        if words.next() == Some("twin-apps") && words.next() == Some("read") {
            let image_agent = self.apps[i].as_ref().is_some_and(|a| {
                !a.new_hash && !self.fs.from_layer(&a.path) && a.path == super::INSTALLER
            });
            if self.sys_refused(i, line).is_some() || !image_agent {
                return b"ERR\n".to_vec();
            }
            let (Some(name), Some(off_s), Some(len_s), None) = (words.next(), words.next(), words.next(), words.next()) else {
                return b"ERR\n".to_vec();
            };
            let (Ok(offset), Ok(req_len)) = (off_s.parse::<usize>(), len_s.parse::<usize>()) else {
                return b"ERR\n".to_vec();
            };
            if req_len > super::twin::MAX_TWIN_BUNDLE_READ_BYTES {
                return b"ERR\n".to_vec();
            }
            let Some(raw) = self.host_twin_bundle(name) else {
                return b"ERR\n".to_vec();
            };
            if offset > raw.len() {
                return b"ERR\n".to_vec();
            }
            let end = (offset + req_len).min(raw.len());
            let bytes = &raw[offset..end];
            let mut out = Vec::with_capacity(8 + bytes.len());
            out.extend_from_slice(b"OK\0\0");
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(bytes);
            return out;
        }
        self.system(i, line).into_bytes()
    }

    pub fn system(&mut self, i: usize, line: &str) -> String {
        // The capability each command needs (policy.rs `sys_cap`).
        if let Some(refused) = self.sys_refused(i, line) {
            return refused;
        }
        // Who may give it, in front or not, locked or not (sysui.rs `may`).
        if let Err(refused) = self.ui_may(i, line) {
            return String::from(refused);
        }
        let mut words = line.split_whitespace();
        let verb = words.next().unwrap_or("");
        match verb {
            "home" => {
                if self.foreground == Some(i) {
                    self.set_foreground(self.home.filter(|&h| h != i));
                }
                String::from("ok\n")
            }
            "open" | "launch" => match words.next() {
                Some(path) => match self.launch(path, Some(i)) {
                    Ok(n) => {
                        self.set_foreground(Some(n));
                        String::from("ok\n")
                    }
                    Err(e) => alloc::format!("error {}\n", e),
                },
                None => String::from("error\n"),
            },
            "get" => match words.next().filter(|k| setting_key(k)) {
                Some(key) => alloc::format!("{}\n", self.setting(key).unwrap_or_default()),
                None => String::from("error\n"),
            },
            "set" => match (words.next().filter(|k| setting_key(k)), words.next()) {
                (Some(key), Some(value)) if value.len() <= 64 && words.next().is_none() => {
                    let mut lines: Vec<String> = self.settings_text().lines().filter(|l| l.split_once('=').map_or(false, |(k, _)| k != key)).map(String::from).collect();
                    lines.push(alloc::format!("{}={}", key, value));
                    let text = lines.join("\n") + "\n";
                    match self.fs.writable(super::manifest::SETTINGS, true, true, 0) {
                        Some(f) if text.len() <= 4096 => {
                            f.extend_from_slice(text.as_bytes());
                            String::from("ok\n")
                        }
                        _ => String::from("error\n"),
                    }
                }
                _ => String::from("error\n"),
            },
            "front" => {
                let image_agent = self.apps[i].as_ref().is_some_and(|a| {
                    !a.new_hash && !self.fs.from_layer(&a.path) && a.path == super::INSTALLER
                });
                if !image_agent {
                    return String::from("error only the agent may query the foreground app\n");
                }
                if !self.focused || trusted_ui::locked() || trusted_ui::covers() || trusted_ui::with(|s| s.asleep) {
                    return String::from("error unavailable\n");
                }
                let front = self.foreground.and_then(|f| self.apps[f].as_ref()).map_or("apps", |a| a.name.as_str());
                alloc::format!("ok {}\n", front)
            }
            // device.rs `system` ("ui-tree") + `sys_ui_tree`.
            "ui-tree" => {
                let image_agent = self.apps[i].as_ref().is_some_and(|a| {
                    !a.new_hash && !self.fs.from_layer(&a.path) && a.path == super::INSTALLER
                });
                if !image_agent {
                    return String::from("error only the agent may query ui-tree\n");
                }
                self.sys_ui_tree()
            }
            "screen-access" => {
                let app = self.apps[i].as_ref().unwrap();
                let image = !app.new_hash && !self.fs.from_layer(&app.path);
                self.screen_access_command(app.pid, image && app.path == super::SETTINGS_APP, image && app.path == super::INSTALLER, words)
            }
            "screen-share" => match words.next() {
                Some("stop") => {
                    trusted_ui::screen_share_revoke();
                    self.cancel_display_capture();
                    let _ = self.fs.unlink("/tmp/.agent-screen", false);
                    String::from("ok\n")
                }
                Some("status") => match trusted_ui::screen_share_active() {
                    Some((_, owner, one_shot)) => alloc::format!("active {} {}\n", owner, if one_shot { "once" } else { "app" }),
                    None => String::from("off\n"),
                },
                _ => String::from("error usage: screen-share stop|status\n"),
            },
            "screenshot" => {
                let image_agent = self.apps[i].as_ref().is_some_and(|a| {
                    !a.new_hash && !self.fs.from_layer(&a.path) && a.path == super::INSTALLER
                });
                if !image_agent {
                    return String::from("error only the agent sees and touches the screen\n");
                }
                if words.clone().next() == Some("display") {
                    words.next();
                    let requester = self.apps[i].as_ref().unwrap().pid;
                    return self.screenshot_display(requester, words);
                }
                let _ = self.fs.unlink("/tmp/.agent-screen", false);
                trusted_ui::screen_share_revoke();
                String::from("error denied\n")
            }
            "twin-apps" => {
                let image_agent = self.apps[i].as_ref().is_some_and(|a| {
                    !a.new_hash && !self.fs.from_layer(&a.path) && a.path == super::INSTALLER
                });
                if !image_agent {
                    return String::from("error only the agent may list twin apps\n");
                }
                if let Some(sub) = words.next() {
                    if sub == "stat" {
                        let (Some(name), None) = (words.next(), words.next()) else {
                            return String::from("error usage: twin-apps stat NAME\n");
                        };
                        let Some(raw) = self.host_twin_bundle(name) else {
                            return String::from("error not found\n");
                        };
                        return alloc::format!("ok {} 0\n", raw.len());
                    }
                    return String::from("error invalid twin-apps subcommand\n");
                }
                let mut paths: alloc::collections::BTreeSet<String> = alloc::collections::BTreeSet::new();
                for e in &self.store.entries {
                    if e.package {
                        continue;
                    }
                    if e.bundle {
                        if self.host_twin_bundle(&e.name).is_some() {
                            paths.insert(super::appstore::app_path(&e.name));
                        }
                        continue;
                    }
                    let p = super::appstore::app_path(&e.name);
                    if super::twin::is_mirrorable_app_path(&p) && self.fs.stat(&p).is_some() {
                        paths.insert(p);
                    }
                }
                for meta in [super::appstore::TITLES, super::manifest::MANIFESTS] {
                    if super::twin::is_mirrorable_app_path(meta)
                        && self.fs.stat(meta).is_some_and(|st| st.mode & super::fs::S_IFMT == super::fs::S_IFREG)
                    {
                        paths.insert(String::from(meta));
                    }
                }
                let mut out = String::new();
                for p in paths {
                    out.push_str(&p);
                    out.push('\n');
                }
                out
            }
            "passcode" | "usb" | "lock" | "consent" | "notify" | "notifications" => self.ui_sys(i, verb, line),
            // device.rs: "shield-agent" is off unless the Mac link is on;
            // guard.rs `shield_link_sys` (the Sentinel's link is not here).
            "shield-agent" if !self.shield.link => String::from("error off"),
            "shield-link" => {
                let mut on = self.shield.link;
                let fs = &mut self.fs;
                let answer = super::shield::link_sys(&mut on, words.next(), |text| match fs.writable(super::shield::LINK_FILE, true, true, 0) {
                    Some(f) => {
                        f.extend_from_slice(text);
                        true
                    }
                    None => false,
                });
                self.shield.link = on;
                answer
            }
            "shield" => alloc::format!("on={} linked=0 rules={} frozen=- warnings=0\n", self.shield.link as u32, self.shield.active()),
            "wakelock" | "wakelocks" | "power" if crate::kernel::ipc::served(sys::SLOT_RUNTIME) => {
                let (pid, name) = self.apps[i].as_ref().map(|a| (a.pid, a.name.clone())).unwrap();
                super::powerctl::command(pid, &name, line)
            }
            "update" => {
                let path = self.apps[i].as_ref().map_or(String::new(), |a| a.path.clone());
                let replaced = self.fs.from_layer(&path);
                super::update::command(&path, replaced, &mut self.fs, words)
            }
            "memory" => {
                let mut out = self.lifecycle_report((!self.holds(i, Cap::System)).then_some(i));
                out.push('\n');
                out
            }
            // A command the policy and the trusted UI let through and that
            // this stand-in does not carry out.
            _ => String::from("ok\n"),
        }
    }
    /// device.rs `sys_ui_tree`: aggregate live compositor/lock/foreground state with
    /// `/tmp/.ui-tree-<app>.json` (or `/tmp/.home-tiles` fallback for Home), omitting
    /// `"tree"` whenever locked, covered by trusted UI, asleep, or unfocused.
    pub fn sys_ui_tree(&self) -> String {
        use core::fmt::Write as _;
        const WIDTH: usize = crate::kernel::WIDTH;
        const HEIGHT: usize = crate::kernel::HEIGHT;
        const HOME_TILES: &str = "/tmp/.home-tiles";
        let fg_app = self
            .foreground
            .and_then(|f| self.apps[f].as_ref())
            .map_or("home", |a| a.name.as_str());
        let active_app = if fg_app.is_empty() || fg_app == "apps" { "home" } else { fg_app };
        let locked = trusted_ui::locked();
        let covers = trusted_ui::covers();
        let asleep = trusted_ui::with(|s| s.asleep);
        let focused = self.focused;
        let frame_seq = 0u32;
        let expose_tree = focused && !locked && !covers && !asleep;

        let app_tree: Option<String> = if expose_tree {
            let mut tree_path = String::with_capacity(24 + active_app.len());
            tree_path.push_str("/tmp/.ui-tree-");
            tree_path.push_str(active_app);
            tree_path.push_str(".json");

            self.fs.contents(&tree_path).and_then(|bytes| {
                if bytes.len() <= 24 * 1024 {
                    core::str::from_utf8(bytes)
                        .ok()
                        .map(|s| s.trim())
                        .filter(|s| is_valid_json_object(s))
                        .map(String::from)
                } else {
                    None
                }
            })
        } else {
            None
        };

        let mut out = String::with_capacity(256 + app_tree.as_ref().map_or(256, |s| s.len()));
        out.push_str("{\"ok\":true,\"schema\":\"violet.ui_tree.v1\",\"active_app\":\"");
        for ch in active_app.chars() {
            if ch == '"' || ch == '\\' { out.push('\\'); }
            out.push(ch);
        }
        let _ = core::write!(
            &mut out,
            "\",\"focused\":{},\"locked\":{},\"covers\":{},\"asleep\":{},\"frame_seq\":{},\"screen\":[{},{}]",
            focused, locked, covers, asleep, frame_seq, WIDTH, HEIGHT
        );
        if expose_tree {
            if let Some(raw_tree) = app_tree {
                out.push_str(",\"tree\":");
                out.push_str(&raw_tree);
            } else if active_app == "home" {
                let synth: Option<String> = self.fs.contents(HOME_TILES).and_then(|bytes| {
                    let text = core::str::from_utf8(bytes).ok()?;
                    let mut s = String::from("{\"schema\":\"violet.ui_tree.v1\",\"app\":\"home\",\"screen\":[720,1600],\"elements\":[");
                    let mut first = true;
                    for line in text.lines() {
                        let mut it = line.split_whitespace();
                        let Some(path) = it.next() else { continue };
                        let Some(pkg) = path.strip_prefix("/apps/") else { continue };
                        let (Some(x), Some(y), Some(w), Some(h)) = (
                            it.next().and_then(|v| v.parse::<i32>().ok()),
                            it.next().and_then(|v| v.parse::<i32>().ok()),
                            it.next().and_then(|v| v.parse::<i32>().ok()),
                            it.next().and_then(|v| v.parse::<i32>().ok()),
                        ) else { continue };
                        if !first { s.push(','); }
                        first = false;
                        let visible = w > 0 && h > 0 && x + w > 0 && x < WIDTH as i32 && y + h > 0 && y < HEIGHT as i32;
                        let _ = core::write!(
                            &mut s,
                            "{{\"id\":\"tile.{pkg}\",\"role\":\"app_tile\",\"package\":\"{pkg}\",\"label\":\"{pkg}\",\"rect\":[{x},{y},{w},{h}],\"visible\":{visible}}}"
                        );
                    }
                    s.push_str("]}");
                    Some(s)
                });
                if let Some(s) = synth {
                    out.push_str(",\"tree\":");
                    out.push_str(&s);
                }
            }
        }
        out.push_str("}\n");
        out
    }

    fn settings_text(&self) -> String {
        self.fs.contents(super::manifest::SETTINGS).map(|d| String::from_utf8_lossy(d).into_owned()).unwrap_or_default()
    }
    pub(super) fn setting(&self, key: &str) -> Option<String> {
        self.settings_text().lines().find_map(|l| l.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| String::from(v)))
    }
}

/// Mirror of `runtime/open/device.rs::is_valid_json_object`.
fn is_valid_json_object(s: &str) -> bool {
    const MAX_DEPTH: usize = 32;
    struct Parser<'a> {
        b: &'a [u8],
        i: usize,
        depth: usize,
    }
    fn hex_val(b: u8) -> Option<u16> {
        match b {
            b'0'..=b'9' => Some(u16::from(b - b'0')),
            b'a'..=b'f' => Some(u16::from(b - b'a' + 10)),
            b'A'..=b'F' => Some(u16::from(b - b'A' + 10)),
            _ => None,
        }
    }
    impl<'a> Parser<'a> {
        fn peek(&self) -> Option<u8> {
            self.b.get(self.i).copied()
        }
        fn next(&mut self) -> Option<u8> {
            let c = self.peek()?;
            self.i += 1;
            Some(c)
        }
        fn skip_ws(&mut self) {
            while self.peek() == Some(b' ') {
                self.i += 1;
            }
        }
        fn hex4(&mut self) -> Option<u16> {
            let mut v = 0u16;
            for _ in 0..4 {
                v = (v << 4) | hex_val(self.next()?)?;
            }
            Some(v)
        }
        fn eat(&mut self, lit: &[u8]) -> bool {
            if self.b[self.i..].starts_with(lit) {
                self.i += lit.len();
                true
            } else {
                false
            }
        }
        fn string(&mut self) -> bool {
            if self.next() != Some(b'"') {
                return false;
            }
            while let Some(c) = self.next() {
                match c {
                    b'"' => return true,
                    b'\\' => match self.next() {
                        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {}
                        Some(b'u') => {
                            let Some(code) = self.hex4() else { return false };
                            if (0xD800..=0xDBFF).contains(&code) {
                                if self.next() != Some(b'\\') || self.next() != Some(b'u') {
                                    return false;
                                }
                                let Some(low) = self.hex4() else { return false };
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return false;
                                }
                            } else if (0xDC00..=0xDFFF).contains(&code) {
                                return false;
                            }
                        }
                        _ => return false,
                    },
                    c if c < 0x20 => return false,
                    _ => {}
                }
            }
            false
        }
        fn number(&mut self) -> bool {
            if self.peek() == Some(b'-') {
                self.i += 1;
            }
            match self.next() {
                Some(b'0') => {}
                Some(b'1'..=b'9') => {
                    while matches!(self.peek(), Some(b'0'..=b'9')) {
                        self.i += 1;
                    }
                }
                _ => return false,
            }
            if self.peek() == Some(b'.') {
                self.i += 1;
                if !matches!(self.next(), Some(b'0'..=b'9')) {
                    return false;
                }
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.i += 1;
                }
            }
            if matches!(self.peek(), Some(b'e' | b'E')) {
                self.i += 1;
                if matches!(self.peek(), Some(b'+' | b'-')) {
                    self.i += 1;
                }
                if !matches!(self.next(), Some(b'0'..=b'9')) {
                    return false;
                }
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.i += 1;
                }
            }
            true
        }
        fn array(&mut self) -> bool {
            if self.next() != Some(b'[') || self.depth >= MAX_DEPTH {
                return false;
            }
            self.depth += 1;
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.i += 1;
                self.depth -= 1;
                return true;
            }
            loop {
                if !self.value() {
                    return false;
                }
                self.skip_ws();
                match self.next() {
                    Some(b',') => self.skip_ws(),
                    Some(b']') => {
                        self.depth -= 1;
                        return true;
                    }
                    _ => return false,
                }
            }
        }
        fn object(&mut self) -> bool {
            if self.next() != Some(b'{') || self.depth >= MAX_DEPTH {
                return false;
            }
            self.depth += 1;
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.i += 1;
                self.depth -= 1;
                return true;
            }
            loop {
                if !self.string() {
                    return false;
                }
                self.skip_ws();
                if self.next() != Some(b':') {
                    return false;
                }
                self.skip_ws();
                if !self.value() {
                    return false;
                }
                self.skip_ws();
                match self.next() {
                    Some(b',') => self.skip_ws(),
                    Some(b'}') => {
                        self.depth -= 1;
                        return true;
                    }
                    _ => return false,
                }
            }
        }
        fn value(&mut self) -> bool {
            match self.peek() {
                Some(b'{') => self.object(),
                Some(b'[') => self.array(),
                Some(b'"') => self.string(),
                Some(b'-' | b'0'..=b'9') => self.number(),
                Some(b't') => self.eat(b"true"),
                Some(b'f') => self.eat(b"false"),
                Some(b'n') => self.eat(b"null"),
                _ => false,
            }
        }
    }
    if s.is_empty() || s.as_bytes().iter().any(|&b| b < 0x20) {
        return false;
    }
    let mut p = Parser { b: s.as_bytes(), i: 0, depth: 0 };
    p.object() && p.i == p.b.len()
}
