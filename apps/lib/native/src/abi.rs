//! The C functions Rust's standard library calls on `aarch64-unknown-hermit`
//! (the `hermit-abi` crate declares them; its numbers for errors are Linux's,
//! which are the runtime's too). Each answers a negative error, or its result.
use crate::call::{self, call, control};
use crate::ops;
use crate::thread;
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering::*};

#[path = "../../../../runtime/arch/vdso64.rs"]
#[allow(dead_code)]
mod clock;

const EINVAL: i32 = 22;
const O_DIRECTORY: i32 = 0o200000;
const FIONBIO: i32 = 0x8008_667e_u32 as i32;
const NONBLOCK: u32 = 0x5421;
const CLOCK_REALTIME: i32 = 1;
const CLOCK_MONOTONIC: i32 = 4;

// ---- time ----

/// Where the runtime keeps the counter's frequency and the wall clock for
/// every app to read (vdso64.rs), or 0.
static CLOCK: AtomicU64 = AtomicU64::new(0);

/// `at`: what the program is started with as AT_SYSINFO_EHDR.
pub fn set_clock_page(at: u64) {
    CLOCK.store(at - clock::VVAR_BYTES as u64, Relaxed);
}

/// Nanoseconds since the counter started, and what to add for the time of day.
fn now() -> (u64, u64) {
    let (ticks, mut hz): (u64, u64);
    unsafe {
        core::arch::asm!("isb", "mrs {}, cntvct_el0", "mrs {}, cntfrq_el0", out(reg) ticks, out(reg) hz,
                         options(nomem, nostack, preserves_flags));
    }
    let page = CLOCK.load(Relaxed);
    let mut wall = 0;
    if page != 0 {
        let word = |at: usize| unsafe { ((page + at as u64) as *const u64).read_volatile() };
        let sequence = unsafe { &*((page + clock::VVAR_SEQ as u64) as *const AtomicU32) };
        loop {
            let before = sequence.load(Acquire);
            let (h, w) = (word(clock::VVAR_HZ), word(clock::VVAR_WALL));
            fence(Acquire);
            if before % 2 == 0 && sequence.load(Relaxed) == before {
                if h != 0 {
                    (hz, wall) = (h, w);
                }
                break;
            }
            // The runtime is writing it.
            unsafe { sys_yield() };
        }
    }
    (clock::ns(ticks, (hz & 0xffff_ffff).max(1)), wall)
}

#[repr(C)]
struct Timespec {
    seconds: i64,
    nanoseconds: i32,
}

#[no_mangle]
unsafe extern "C" fn sys_clock_gettime(which: c_int, out: *mut Timespec) -> c_int {
    let (since, wall) = now();
    let t = match which {
        CLOCK_REALTIME => since.saturating_add(wall),
        CLOCK_MONOTONIC => since,
        _ => return -EINVAL,
    };
    unsafe { out.write(Timespec { seconds: (t / 1_000_000_000) as i64, nanoseconds: (t % 1_000_000_000) as i32 }) };
    0
}
#[no_mangle]
unsafe extern "C" fn sys_usleep(microseconds: u64) {
    unsafe { call(ops::SLEEP, 0, microseconds.saturating_mul(1000), 0, 0) };
}
#[no_mangle]
unsafe extern "C" fn sys_yield() {
    unsafe { call(ops::YIELD, 0, 0, 0, 0) };
}

// ---- the program and its threads ----

#[no_mangle]
unsafe extern "C" fn sys_exit(status: c_int) -> ! {
    call::exit(status)
}
#[no_mangle]
unsafe extern "C" fn sys_abort() -> ! {
    call::exit(134)
}
#[no_mangle]
unsafe extern "C" fn sys_getpid() -> c_int {
    unsafe { call(ops::PID, 0, 0, 0, 0) as c_int }
}
#[no_mangle]
unsafe extern "C" fn sys_get_errno() -> c_int {
    unsafe { (*control()).errno }
}
#[no_mangle]
unsafe extern "C" fn sys_available_parallelism() -> usize {
    unsafe { call(ops::CORES, 0, 0, 0, 0).max(1) as usize }
}
/// (Every thread of an app has the app's priority, and the runtime its core.)
#[no_mangle]
unsafe extern "C" fn sys_spawn2(run: extern "C" fn(usize), argument: usize, _priority: u8, stack: usize, _core: isize) -> u32 {
    thread::spawn(run, argument, stack).unwrap_or(0)
}
#[no_mangle]
unsafe extern "C" fn sys_join(id: u32) -> c_int {
    thread::join(id);
    0
}

const RELATIVE: u32 = 1;

#[no_mangle]
unsafe extern "C" fn sys_futex_wait(at: *mut u32, expected: u32, timeout: *const Timespec, flags: u32) -> c_int {
    let limit = if timeout.is_null() {
        ops::FOREVER
    } else {
        let t = unsafe { &*timeout };
        let t = (t.seconds.max(0) as u64).saturating_mul(1_000_000_000).saturating_add(t.nanoseconds.max(0) as u64);
        // Else a time of the monotonic clock. (FOREVER is no time at all.)
        if flags & RELATIVE != 0 { t } else { t.saturating_sub(now().0) }.min(ops::FOREVER - 1)
    };
    unsafe { call(ops::FUTEX_WAIT, expected, at as u64, limit, 0) as c_int }
}
#[no_mangle]
unsafe extern "C" fn sys_futex_wake(at: *mut u32, count: i32) -> c_int {
    unsafe { call(ops::FUTEX_WAKE, count.max(0) as u32, at as u64, 0, 0) as c_int }
}
#[no_mangle]
unsafe extern "C" fn sys_read_entropy(buf: *mut u8, len: usize, _flags: u32) -> isize {
    unsafe { call(ops::RANDOM, 0, buf as u64, len as u64, 0) as isize }
}

// ---- files ----

#[no_mangle]
unsafe extern "C" fn sys_open(path: *const c_char, flags: c_int, mode: c_int) -> c_int {
    // Every flag has the runtime's number but this one.
    let mut own = (flags & !O_DIRECTORY) as u32;
    if flags & O_DIRECTORY != 0 {
        own |= ops::OPEN_DIRECTORY;
    }
    unsafe { call(ops::OPEN, own, path as u64, mode as u64, 0) as c_int }
}
#[no_mangle]
unsafe extern "C" fn sys_opendir(path: *const c_char) -> c_int {
    unsafe { sys_open(path, O_DIRECTORY, 0) }
}
#[no_mangle]
unsafe extern "C" fn sys_close(fd: c_int) -> c_int {
    unsafe { call(ops::CLOSE, fd as u32, 0, 0, 0) as c_int }
}
#[no_mangle]
unsafe extern "C" fn sys_read(fd: c_int, buf: *mut u8, len: usize) -> isize {
    unsafe { call(ops::READ, fd as u32, buf as u64, len as u64, 0) as isize }
}
#[no_mangle]
unsafe extern "C" fn sys_write(fd: c_int, buf: *const u8, len: usize) -> isize {
    unsafe { call(ops::WRITE, fd as u32, buf as u64, len as u64, 0) as isize }
}
/// (`iov`: pairs of an address and a length.)
#[no_mangle]
unsafe extern "C" fn sys_readv(fd: c_int, iov: *const [usize; 2], count: usize) -> isize {
    unsafe { call(ops::READV, fd as u32, iov as u64, count as u64, 0) as isize }
}
#[no_mangle]
unsafe extern "C" fn sys_writev(fd: c_int, iov: *const [usize; 2], count: usize) -> isize {
    unsafe { call(ops::WRITEV, fd as u32, iov as u64, count as u64, 0) as isize }
}
#[no_mangle]
unsafe extern "C" fn sys_lseek(fd: c_int, offset: isize, whence: c_int) -> isize {
    unsafe { call(ops::SEEK, fd as u32, offset as u64, whence as u64, 0) as isize }
}
#[no_mangle]
unsafe extern "C" fn sys_fsync(fd: c_int) -> c_int {
    unsafe { call(ops::SYNC, fd as u32, 0, 0, 0) as c_int }
}
#[no_mangle]
unsafe extern "C" fn sys_dup(fd: c_int) -> c_int {
    unsafe { call(ops::DUP, fd as u32, 0, 0, 0) as c_int }
}
#[no_mangle]
unsafe extern "C" fn sys_ioctl(fd: c_int, request: c_int, argument: *mut c_void) -> c_int {
    // `set_nonblocking` asks for this, by a number of its own.
    let request = if request == FIONBIO { NONBLOCK } else { request as u32 };
    unsafe { call(ops::IOCTL, fd as u32, request.into(), argument as u64, 0) as c_int }
}
#[no_mangle]
unsafe extern "C" fn sys_fcntl(fd: c_int, request: c_int, argument: c_int) -> c_int {
    unsafe { call(ops::FCNTL, fd as u32, request as u64, u64::from(argument as u32), 0) as c_int }
}
#[no_mangle]
unsafe extern "C" fn sys_poll(fds: *mut c_void, count: usize, milliseconds: c_int) -> c_int {
    unsafe { call(ops::POLL, milliseconds as u32, fds as u64, count as u64, 0) as c_int }
}

/// `hermit_abi::stat`.
#[repr(C)]
struct Stat {
    device: u64,
    inode: u64,
    links: u64,
    mode: u32,
    user: u32,
    group: u32,
    special: u64,
    size: i64,
    block: i64,
    blocks: i64,
    read: Timespec,
    written: Timespec,
    changed: Timespec,
}

unsafe fn stat(op: u32, fd: c_int, path: *const c_char, out: *mut Stat) -> c_int {
    let mut raw = [0u8; ops::STAT_BYTES];
    let r = unsafe { call(op, fd as u32, path as u64, raw.as_mut_ptr() as u64, 0) };
    if r < 0 {
        return r as c_int;
    }
    let word = |at: usize| u64::from_le_bytes([0, 1, 2, 3, 4, 5, 6, 7].map(|k| raw[at + k]));
    let time = || Timespec { seconds: word(ops::STAT_MTIME) as i64, nanoseconds: 0 };
    let size = word(ops::STAT_SIZE) as i64;
    unsafe {
        out.write(Stat {
            device: 1,
            inode: word(ops::STAT_INODE),
            links: 1,
            mode: word(ops::STAT_MODE) as u32,
            user: 0,
            group: 0,
            special: 0,
            size,
            block: 4096,
            blocks: (size + 511) / 512,
            read: time(),
            written: time(),
            changed: time(),
        })
    };
    0
}
#[no_mangle]
unsafe extern "C" fn sys_stat(path: *const c_char, out: *mut Stat) -> c_int {
    unsafe { stat(ops::STAT, 0, path, out) }
}
/// (VioletOS has no symbolic links.)
#[no_mangle]
unsafe extern "C" fn sys_lstat(path: *const c_char, out: *mut Stat) -> c_int {
    unsafe { stat(ops::STAT, 0, path, out) }
}
#[no_mangle]
unsafe extern "C" fn sys_fstat(fd: c_int, out: *mut Stat) -> c_int {
    unsafe { stat(ops::FSTAT, fd, core::ptr::null(), out) }
}
#[no_mangle]
unsafe extern "C" fn sys_getdents64(fd: c_int, buf: *mut c_void, len: usize) -> i64 {
    unsafe { call(ops::LIST, fd as u32, buf as u64, len as u64, 0) }
}
#[no_mangle]
unsafe extern "C" fn sys_mkdir(path: *const c_char, _mode: u32) -> c_int {
    unsafe { call(ops::MKDIR, 0, path as u64, 0, 0) as c_int }
}
#[no_mangle]
unsafe extern "C" fn sys_rmdir(path: *const c_char) -> c_int {
    unsafe { call(ops::RMDIR, 0, path as u64, 0, 0) as c_int }
}
#[no_mangle]
unsafe extern "C" fn sys_unlink(path: *const c_char) -> c_int {
    unsafe { call(ops::UNLINK, 0, path as u64, 0, 0) as c_int }
}
