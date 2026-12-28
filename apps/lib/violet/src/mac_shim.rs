//! What a phone has and a Mac does not, for an app that runs on the Mac (mac_host.rs): the folders
//! /data and /apps, which are inside `VIOLET_HOST_DATA` and `VIOLET_HOST_SESSION`, and the
//! loudspeaker /dev/violet/audio, which is the Mac's. A library of its own (build.rs): the loader
//! gives a program its functions in place of the system's (`__interpose`), but not to itself.
//! The system calls some of them before a program has memory, so nothing here takes any for a path
//! or a file that is not the phone's.
//!
//! open, openat and ioctl take their last argument the variadic way, which on Apple silicon is on
//! the stack: where the ninth argument of any other function is. Hence the six empty ones.
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_ulong, c_void, CStr, CString, OsStr, OsString};
use std::io::{pipe, PipeReader, Read};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::Duration;

#[cfg(not(target_arch = "aarch64"))]
compile_error!("a Mac with Apple silicon");

extern "C" {
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn openat(folder: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(file: c_int) -> c_int;
    fn ioctl(file: c_int, request: c_ulong, ...) -> c_int;
    fn fcntl(file: c_int, command: c_int, ...) -> c_int;
    fn stat(path: *const c_char, out: *mut c_void) -> c_int;
    fn lstat(path: *const c_char, out: *mut c_void) -> c_int;
    fn fstatat(folder: c_int, path: *const c_char, out: *mut c_void, flags: c_int) -> c_int;
    fn access(path: *const c_char, mode: c_int) -> c_int;
    fn mkdir(path: *const c_char, mode: u16) -> c_int;
    fn rmdir(path: *const c_char) -> c_int;
    fn unlink(path: *const c_char) -> c_int;
    fn unlinkat(folder: c_int, path: *const c_char, flags: c_int) -> c_int;
    fn rename(from: *const c_char, to: *const c_char) -> c_int;
    fn renameat(old: c_int, from: *const c_char, new: c_int, to: *const c_char) -> c_int;
    fn opendir(path: *const c_char) -> *mut c_void;
    fn __error() -> *mut c_int;
}

/// Where the phone's folders are on this Mac.
struct Places {
    data: Option<PathBuf>,
    session: Option<PathBuf>,
}
static PLACES: LazyLock<Places> = LazyLock::new(|| {
    let place = |name: &str, folders: &[&str]| {
        let place = PathBuf::from(std::env::var_os(name).filter(|value| !value.is_empty())?);
        for folder in folders {
            let _ = std::fs::create_dir_all(place.join(folder));
        }
        Some(place)
    };
    Places { data: place("VIOLET_HOST_DATA", &["data"]), session: place("VIOLET_HOST_SESSION", &["apps", "tmp"]) }
});
/// The folders are there before the program begins.
extern "C" fn begin() {
    LazyLock::force(&PLACES);
}
#[used]
#[link_section = "__DATA,__mod_init_func"]
static BEGIN: extern "C" fn() = begin;

/// Where a path of the phone is on this Mac, if it is another place.
fn moved(path: &[u8]) -> Option<OsString> {
    // In this folder, or the folder itself.
    let within = |folder: &str| path.strip_prefix(folder.as_bytes()).is_some_and(|rest| matches!(rest, [] | [b'/', ..]));
    let place = if within("/data") {
        &PLACES.data
    } else if within("/apps") || path.starts_with(b"/tmp/.locomo") || path == b"/tmp/.agent-screen" {
        &PLACES.session
    } else {
        return None;
    };
    let mut there = place.clone()?.into_os_string();
    there.push(OsStr::from_bytes(path));
    Some(there)
}
/// Do something with a path, or with where it is on this Mac.
fn at<T>(path: *const c_char, act: impl FnOnce(*const c_char) -> T) -> T {
    let there = (!path.is_null())
        .then(|| moved(unsafe { CStr::from_ptr(path) }.to_bytes()))
        .flatten()
        .and_then(|path| CString::new(path.into_vec()).ok());
    act(there.as_ref().map_or(path, |there| there.as_ptr()))
}

const SPEAKER: &CStr = c"/dev/violet/audio";
/// "This is what my samples are" (services/audio): the Mac's loudspeaker takes them as they are.
const CONFIGURE: c_ulong = 0x5610;
/// Do not wait, as a Mac says it and as Linux does.
const NO_WAIT: c_int = 4;
const NO_WAIT_LINUX: c_int = 0o4000;
const CREATE: c_int = 0x200;
const GET_FLAGS: c_int = 3;
const SET_FLAGS: c_int = 4;
const NO_DEVICE: c_int = 19;

/// Samples on their way to the loudspeaker: as many as this, 0.3 seconds.
const ROOM: usize = 64 * 1024;
const PIECE: usize = 4096;
const PIECES: usize = 3;
#[derive(Default)]
struct Sound {
    waiting: Mutex<Waiting>,
    taken: Condvar,
}
#[derive(Default)]
struct Waiting {
    bytes: VecDeque<u8>,
    ended: bool,
}
/// The writing ends that a program has.
static SPEAKERS: [AtomicI32; 16] = [const { AtomicI32::new(NONE) }; 16];
const NONE: c_int = -1;
/// Put one file number in place of another in the list. False: it was not there.
fn instead(old: c_int, new: c_int) -> bool {
    SPEAKERS.iter().any(|speaker| speaker.compare_exchange(old, new, Relaxed, Relaxed).is_ok())
}

/// AudioToolbox's names for things, and what they look like (AudioQueue.h, CoreAudioBaseTypes.h).
#[repr(C)]
struct Format {
    rate: f64,
    kind: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}
#[repr(C)]
struct Buffer {
    capacity: u32,
    data: *mut u8,
    bytes: u32,
}
type Queue = *mut c_void;
type Next = extern "C" fn(*mut c_void, Queue, *mut Buffer);
#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioQueueNewOutput(format: *const Format, next: Next, own: *mut c_void, run_loop: *const c_void, mode: *const c_void,
                           flags: u32, out: *mut Queue) -> i32;
    fn AudioQueueAllocateBuffer(queue: Queue, bytes: u32, out: *mut *mut Buffer) -> i32;
    fn AudioQueueEnqueueBuffer(queue: Queue, buffer: *mut Buffer, packets: u32, described: *const c_void) -> i32;
    fn AudioQueueStart(queue: Queue, at: *const c_void) -> i32;
    fn AudioQueueStop(queue: Queue, now: u8) -> i32;
    fn AudioQueueDispose(queue: Queue, now: u8) -> i32;
}

/// The loudspeaker has played a piece: the next one, with silence where nothing waits.
extern "C" fn next(own: *mut c_void, queue: Queue, buffer: *mut Buffer) {
    // SAFETY: the queue is stopped before `play` lets go of its sound, and a buffer has room for a piece.
    let (sound, buffer) = unsafe { (&*own.cast::<Sound>(), &mut *buffer) };
    let piece = unsafe { std::slice::from_raw_parts_mut(buffer.data, PIECE) };
    let mut waiting = sound.waiting.lock().unwrap();
    let bytes = waiting.bytes.read(piece).unwrap_or(0);
    let more = waiting.bytes.read(&mut piece[bytes..]).unwrap_or(0);
    piece[bytes + more..].fill(0);
    let over = waiting.ended && waiting.bytes.is_empty();
    drop(waiting);
    sound.taken.notify_one();
    buffer.bytes = PIECE as u32;
    if !over {
        unsafe { AudioQueueEnqueueBuffer(queue, buffer, 0, null()) };
    }
}
/// What a program writes goes to the loudspeaker, until it closes its end; what is left then has 0.6 seconds.
fn play(mut from: PipeReader, sound: Arc<Sound>, queue: usize) {
    let mut piece = [0; PIECE];
    while let Ok(bytes @ 1..) = from.read(&mut piece) {
        let waiting = sound.waiting.lock().unwrap();
        let mut waiting = sound.taken.wait_while(waiting, |waiting| waiting.bytes.len() + bytes > ROOM).unwrap();
        waiting.bytes.extend(&piece[..bytes]);
    }
    let mut waiting = sound.waiting.lock().unwrap();
    waiting.ended = true;
    drop(sound.taken.wait_timeout_while(waiting, Duration::from_millis(600), |waiting| !waiting.bytes.is_empty()));
    unsafe {
        AudioQueueStop(queue as Queue, 1);
        AudioQueueDispose(queue as Queue, 1);
    }
}
fn speaker(flags: c_int) -> Option<c_int> {
    let (from, to) = pipe().ok()?;
    if flags & (NO_WAIT | NO_WAIT_LINUX) != 0 {
        unsafe { fcntl(to.as_raw_fd(), SET_FLAGS, fcntl(to.as_raw_fd(), GET_FLAGS) | NO_WAIT) };
    }
    // Two channels of 16 bits, 48,000 times a second: signed (4) and packed (8).
    let format = Format {
        rate: 48_000.0, kind: u32::from_be_bytes(*b"lpcm"), flags: 4 | 8, bytes_per_packet: 4, frames_per_packet: 1,
        bytes_per_frame: 4, channels: 2, bits: 16, reserved: 0,
    };
    let sound = Arc::new(Sound::default());
    let mut queue = null_mut();
    unsafe {
        if AudioQueueNewOutput(&format, next, Arc::as_ptr(&sound).cast_mut().cast(), null(), null(), 0, &mut queue) != 0 {
            *__error() = NO_DEVICE;
            return None;
        }
        for _ in 0..PIECES {
            let mut buffer = null_mut();
            if AudioQueueAllocateBuffer(queue, PIECE as u32, &mut buffer) == 0 {
                next(Arc::as_ptr(&sound).cast_mut().cast(), queue, buffer);
            }
        }
        AudioQueueStart(queue, null());
    }
    let queue = queue as usize;
    std::thread::spawn(move || play(from, sound, queue));
    let to = to.into_raw_fd();
    instead(NONE, to);
    Some(to)
}
fn is_speaker(path: *const c_char) -> bool {
    !path.is_null() && unsafe { CStr::from_ptr(path) } == SPEAKER
}

type Empty = usize;
extern "C" fn my_open(path: *const c_char, flags: c_int, _: Empty, _: Empty, _: Empty, _: Empty, _: Empty, _: Empty, mode: c_int) -> c_int {
    if is_speaker(path) {
        return speaker(flags).unwrap_or(-1);
    }
    at(path, |path| unsafe { open(path, flags, if flags & CREATE != 0 { mode } else { 0 }) })
}
extern "C" fn my_openat(folder: c_int, path: *const c_char, flags: c_int, _: Empty, _: Empty, _: Empty, _: Empty, _: Empty, mode: c_int) -> c_int {
    if is_speaker(path) {
        return speaker(flags).unwrap_or(-1);
    }
    at(path, |path| unsafe { openat(folder, path, flags, if flags & CREATE != 0 { mode } else { 0 }) })
}
extern "C" fn my_ioctl(file: c_int, request: c_ulong, _: Empty, _: Empty, _: Empty, _: Empty, _: Empty, _: Empty, argument: *mut c_void) -> c_int {
    if request == CONFIGURE && file != NONE && instead(file, file) {
        return 0;
    }
    unsafe { ioctl(file, request, argument) }
}
extern "C" fn my_close(file: c_int) -> c_int {
    instead(file, NONE);
    unsafe { close(file) }
}
extern "C" fn my_stat(path: *const c_char, out: *mut c_void) -> c_int {
    at(path, |path| unsafe { stat(path, out) })
}
extern "C" fn my_lstat(path: *const c_char, out: *mut c_void) -> c_int {
    at(path, |path| unsafe { lstat(path, out) })
}
extern "C" fn my_fstatat(folder: c_int, path: *const c_char, out: *mut c_void, flags: c_int) -> c_int {
    at(path, |path| unsafe { fstatat(folder, path, out, flags) })
}
extern "C" fn my_access(path: *const c_char, mode: c_int) -> c_int {
    at(path, |path| unsafe { access(path, mode) })
}
extern "C" fn my_mkdir(path: *const c_char, mode: u16) -> c_int {
    at(path, |path| unsafe { mkdir(path, mode) })
}
extern "C" fn my_rmdir(path: *const c_char) -> c_int {
    at(path, |path| unsafe { rmdir(path) })
}
extern "C" fn my_unlink(path: *const c_char) -> c_int {
    at(path, |path| unsafe { unlink(path) })
}
extern "C" fn my_unlinkat(folder: c_int, path: *const c_char, flags: c_int) -> c_int {
    at(path, |path| unsafe { unlinkat(folder, path, flags) })
}
extern "C" fn my_rename(from: *const c_char, to: *const c_char) -> c_int {
    at(from, |from| at(to, |to| unsafe { rename(from, to) }))
}
extern "C" fn my_renameat(old: c_int, from: *const c_char, new: c_int, to: *const c_char) -> c_int {
    at(from, |from| at(to, |to| unsafe { renameat(old, from, new, to) }))
}
extern "C" fn my_opendir(path: *const c_char) -> *mut c_void {
    at(path, |path| unsafe { opendir(path) })
}

/// The loader's table: what a program gets, and in place of what.
#[repr(transparent)]
struct Table([[*const c_void; 2]; 15]);
// SAFETY: addresses of functions, which nobody changes.
unsafe impl Sync for Table {}
macro_rules! in_place_of {
    ($($ours:ident $theirs:ident,)*) => { Table([$([$ours as *const c_void, $theirs as *const c_void]),*]) };
}
#[used]
#[link_section = "__DATA,__interpose"]
static TABLE: Table = in_place_of![
    my_open open, my_openat openat, my_close close, my_ioctl ioctl, my_stat stat, my_lstat lstat, my_fstatat fstatat,
    my_access access, my_mkdir mkdir, my_rmdir rmdir, my_unlink unlink, my_unlinkat unlinkat, my_rename rename,
    my_renameat renameat, my_opendir opendir,
];
