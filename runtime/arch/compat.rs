//! The structures of AArch64 Linux calls that the Open Runtime's dispatcher
//! does not read or write as they are (the `Layout::Words` calls of
//! linux.rs). Pure code. Two kinds:
//! - Pointer-free structures a handler fills in (stat, rusage): the handlers
//!   write the forms the dispatcher's own numbering has (enter64.rs), with
//!   32-bit longs, and the app's bytes are made from those.
//! - Structures that hold pointers or longs a program passes in (iovec,
//!   msghdr, sigaction, sigaltstack, itimerval, sigevent, a queued siginfo):
//!   read here into 64-bit fields.

use super::PAGE_SIZE;

fn get(b: &[u8], at: usize, bytes: usize) -> Option<u64> {
    let s = b.get(at..at.checked_add(bytes)?)?;
    let mut w = [0u8; 8];
    w[..bytes].copy_from_slice(s);
    Some(u64::from_le_bytes(w))
}
fn put(b: &mut [u8], at: usize, bytes: usize, v: u64) {
    b[at..at + bytes].copy_from_slice(&v.to_le_bytes()[..bytes]);
}

// ---- stat ----

/// The `struct stat64` the handlers of fstat64 and fstatat64 write, and
/// AArch64's `struct stat` (fstat, newfstatat).
pub const STAT32: usize = 104;
pub const STAT64: usize = 128;
/// The `struct stat` holding what a handler's `struct stat64` holds.
pub fn stat_to_aarch64(s: &[u8; STAT32]) -> [u8; STAT64] {
    let g = |at, n| get(s, at, n).unwrap_or(0);
    let mut d = [0u8; STAT64];
    put(&mut d, 0, 8, g(0, 8)); // st_dev
    put(&mut d, 8, 8, g(96, 8)); // st_ino (the 64-bit one)
    for at in [16, 20, 24, 28] {
        put(&mut d, at, 4, g(at, 4)); // mode, nlink, uid, gid
    }
    put(&mut d, 32, 8, g(32, 8)); // st_rdev
    put(&mut d, 48, 8, g(48, 8)); // st_size
    put(&mut d, 56, 4, g(56, 4)); // st_blksize
    put(&mut d, 64, 8, g(64, 8)); // st_blocks
    // atime, mtime, ctime: 32-bit seconds and nanoseconds become 64-bit.
    for (k, at) in [72usize, 80, 88].iter().enumerate() {
        put(&mut d, 72 + 16 * k, 8, g(*at, 4) as u32 as i32 as i64 as u64);
        put(&mut d, 80 + 16 * k, 8, g(at + 4, 4));
    }
    d
}

/// struct rusage: two timevals, then fourteen longs.
pub const RUSAGE32: usize = 72;
pub const RUSAGE64: usize = 144;
pub fn rusage_to_aarch64(s: &[u8; RUSAGE32]) -> [u8; RUSAGE64] {
    let mut d = [0u8; RUSAGE64];
    for k in 0..18 {
        let v = get(s, 4 * k, 4).unwrap_or(0) as u32 as i32 as i64;
        put(&mut d, 8 * k, 8, v as u64);
    }
    d
}

// ---- pointer-holding structures ----

/// struct iovec: base, length.
pub const IOVEC: usize = 16;
pub fn iovec(b: &[u8]) -> Option<(u64, u64)> {
    Some((get(b, 0, 8)?, get(b, 8, 8)?))
}

/// struct msghdr.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Msghdr {
    pub name: u64,
    pub namelen: u32,
    pub iov: u64,
    pub iovlen: u64,
    pub control: u64,
    pub controllen: u64,
    pub flags: u32,
}
pub const MSGHDR: usize = 56;
pub fn msghdr(b: &[u8]) -> Option<Msghdr> {
    // name 8, namelen 4 + pad, iov 8, iovlen 8, control 8, controllen 8, flags 4 + pad.
    let g = |at, n| get(b, at, n);
    Some(Msghdr { name: g(0, 8)?, namelen: g(8, 4)? as u32, iov: g(16, 8)?, iovlen: g(24, 8)?, control: g(32, 8)?, controllen: g(40, 8)?, flags: g(48, 4)? as u32 })
}

/// struct sigaction as rt_sigaction takes it (the kernel's, not libc's):
/// handler, flags, restorer, mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Sigaction {
    pub handler: u64,
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64,
}
pub const SIGACTION: usize = 32;
pub fn sigaction(b: &[u8]) -> Option<Sigaction> {
    Some(Sigaction { handler: get(b, 0, 8)?, flags: get(b, 8, 8)?, restorer: get(b, 16, 8)?, mask: get(b, 24, 8)? })
}
pub fn put_sigaction(a: &Sigaction) -> [u8; SIGACTION] {
    let mut b = [0u8; SIGACTION];
    for (k, v) in [a.handler, a.flags, a.restorer, a.mask].into_iter().enumerate() {
        put(&mut b, 8 * k, 8, v);
    }
    b
}
/// stack_t: ss_sp, ss_flags (an int, then padding), ss_size.
pub const STACK_T: usize = 24;
pub fn stack_t(b: &[u8]) -> Option<(u64, u32, u64)> {
    Some((get(b, 0, 8)?, get(b, 8, 4)? as u32, get(b, 16, 8)?))
}
pub fn put_stack_t(sp: u64, flags: u32, size: u64) -> [u8; STACK_T] {
    let mut b = [0u8; STACK_T];
    put(&mut b, 0, 8, sp);
    put(&mut b, 8, 4, u64::from(flags));
    put(&mut b, 16, 8, size);
    b
}

// ---- timers and queued signals ----

/// struct itimerval: the interval, then the time left, each a timeval of two longs.
pub const ITIMERVAL: usize = 32;
/// (interval, time left) in nanoseconds, at most i64::MAX as Linux's ktime.
/// None for a time Linux refuses: negative, or a second and more of microseconds.
pub fn itimerval(b: &[u8]) -> Option<(u64, u64)> {
    let time = |at| {
        let (s, us) = (get(b, at, 8)? as i64, get(b, at + 8, 8)?);
        (s >= 0 && us < 1_000_000).then(|| (s as u64).saturating_mul(1_000_000_000).saturating_add(us * 1000).min(i64::MAX as u64))
    };
    Some((time(0)?, time(16)?))
}
pub fn put_itimerval(every: u64, left: u64) -> [u8; ITIMERVAL] {
    let mut b = [0u8; ITIMERVAL];
    for (k, ns) in [every, left].into_iter().enumerate() {
        put(&mut b, 16 * k, 8, ns / 1_000_000_000);
        put(&mut b, 16 * k + 8, 8, ns % 1_000_000_000 / 1000);
    }
    b
}
/// struct sigevent, the fields timer_create reads: the value (an int or a
/// pointer), the signal, how to notify, the thread for SIGEV_THREAD_ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Sigevent {
    pub value: u64,
    pub signo: u32,
    pub notify: u32,
    pub tid: u32,
}
pub const SIGEVENT: usize = 20;
pub fn sigevent(b: &[u8]) -> Option<Sigevent> {
    Some(Sigevent { value: get(b, 0, 8)?, signo: get(b, 8, 4)? as u32, notify: get(b, 12, 4)? as u32, tid: get(b, 16, 4)? as u32 })
}
/// The siginfo a program queues (rt_sigqueueinfo): si_code, then the sender's
/// pid and uid at 16 and the value (an int or a pointer) at 24.
pub const QUEUED: usize = 32;
pub fn queued(b: &[u8]) -> Option<(i32, u32, u32, u64)> {
    Some((get(b, 8, 4)? as u32 as i32, get(b, 16, 4)? as u32, get(b, 20, 4)? as u32, get(b, 24, 8)?))
}

// ---- register packing ----

/// mmap's offset, in bytes, as the dispatcher's mmap2 takes it: in pages. One
/// that is not page aligned is EINVAL (None).
pub fn mmap_pages(offset: u64) -> Option<u64> {
    (offset % PAGE_SIZE == 0).then_some(offset / PAGE_SIZE)
}
