//! Radio's network on the Internet (make test-moto-ip-live): the shipped sources, the TLS
//! client among them, with libslirp as the Wi-Fi network they join, and the computer's own beyond it.
#![allow(dead_code)]
#[path = "../mod.rs"]
mod ip;
#[path = "../../tls/mod.rs"]
mod tls;

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// An address, as C aligns it.
#[repr(C, align(4))]
struct Ip<const N: usize>([u8; N]);
/// libslirp.h's, version 6.
#[repr(C)]
struct Config {
    version: u32,
    restricted: c_int,
    four: bool,
    network: Ip<4>,
    mask: Ip<4>,
    host: Ip<4>,
    six: bool,
    prefix6: Ip<16>,
    bits6: u8,
    host6: Ip<16>,
    strings: [*const c_char; 4],
    first_address: Ip<4>,
    names: Ip<4>,
    names6: Ip<16>,
    search: *const *const c_char,
    domain: *const c_char,
    longest_out: usize,
    longest_in: usize,
    no_loopback: bool,
    emulate: bool,
    outbound: [*const c_void; 2],
    no_names: bool,
    no_addresses: bool,
    maker: u32,
    controller: [u8; 6],
}
#[repr(C)]
struct Calls {
    send: extern "C" fn(*const u8, usize, *mut c_void) -> isize,
    wrong: extern "C" fn(*const c_char, *mut c_void),
    clock: extern "C" fn(*mut c_void) -> i64,
    unused: [*const c_void; 5],
    notify: extern "C" fn(*mut c_void),
    unused4: [*const c_void; 2],
    socket: [extern "C" fn(c_int, *mut c_void); 2],
}
#[repr(C)]
struct Poll {
    file: c_int,
    events: i16,
    came: i16,
}
extern "C" {
    fn slirp_new(config: *const Config, calls: *const Calls, about: *mut c_void) -> *mut c_void;
    fn slirp_cleanup(slirp: *mut c_void);
    fn slirp_input(slirp: *mut c_void, frame: *const u8, bytes: c_int);
    fn slirp_pollfds_fill_socket(slirp: *mut c_void, wait: *mut u32, add: extern "C" fn(c_int, c_int, *mut c_void) -> c_int, about: *mut c_void);
    fn slirp_pollfds_poll(slirp: *mut c_void, failed: c_int, came: extern "C" fn(c_int, *mut c_void) -> c_int, about: *mut c_void);
    fn poll(files: *mut Poll, count: u32, wait: c_int) -> c_int;
    fn arc4random_buf(out: *mut u8, bytes: usize);

    fn station_net_join(mac: *const u8) -> i32;
    fn station_net_uuid(out: *mut u8) -> i32;
    fn station_net_close();
}

static FRAMES: Mutex<VecDeque<Vec<u8>>> = Mutex::new(VecDeque::new());
static mut SLIRP: *mut c_void = null_mut();
/// (libslirp's, poll's): IN, OUT, PRI, ERR, HUP.
const EVENTS: [(c_int, i16); 5] = [(1, 1), (2, 4), (4, 2), (8, 8), (16, 16)];

fn nanoseconds() -> i64 {
    static START: Mutex<Option<Instant>> = Mutex::new(None);
    START.lock().unwrap().get_or_insert_with(Instant::now).elapsed().as_nanos() as i64
}
extern "C" fn clock(_: *mut c_void) -> i64 {
    nanoseconds()
}
extern "C" fn notify(_: *mut c_void) {}
extern "C" fn socket(_: c_int, _: *mut c_void) {}
extern "C" fn wrong(text: *const c_char, _: *mut c_void) {
    eprintln!("{}", unsafe { CStr::from_ptr(text) }.to_string_lossy());
}
extern "C" fn arrived(frame: *const u8, bytes: usize, _: *mut c_void) -> isize {
    let mut frames = FRAMES.lock().unwrap();
    if frames.len() >= 128 {
        return -1;
    }
    frames.push_back(unsafe { std::slice::from_raw_parts(frame, bytes) }.to_vec());
    bytes as isize
}
extern "C" fn add(file: c_int, events: c_int, files: *mut c_void) -> c_int {
    let files = unsafe { &mut *files.cast::<Vec<Poll>>() };
    let events = EVENTS[..3].iter().filter(|(theirs, _)| events & theirs != 0).fold(0, |all, (_, ours)| all | ours);
    files.push(Poll { file, events, came: 0 });
    files.len() as c_int - 1
}
extern "C" fn came(index: c_int, files: *mut c_void) -> c_int {
    let came = unsafe { &*files.cast::<Vec<Poll>>() }[index as usize].came;
    EVENTS.iter().filter(|(_, ours)| came & ours != 0).fold(0, |all, (theirs, _)| all | theirs)
}

// The rest of Radio, as exports.rs calls it.
mod protocol {
    pub fn ticks() -> u32 {
        (super::nanoseconds() / 1000) as u32
    }
    #[allow(non_upper_case_globals)]
    pub static ticks_per_ms: u32 = 1000;
}
fn milliseconds() -> i64 {
    nanoseconds() / 1_000_000
}
#[no_mangle]
extern "C" fn radio_unix_time() -> u32 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as u32
}
#[no_mangle]
extern "C" fn radio_random(out: *mut u8, bytes: usize) -> i32 {
    unsafe { arc4random_buf(out, bytes) };
    0
}
#[no_mangle]
extern "C" fn radio_l2_send(frame: *const u8, bytes: usize) -> i32 {
    unsafe { slirp_input(SLIRP, frame, bytes as c_int) };
    0
}
#[no_mangle]
extern "C" fn radio_l2_recv(out: *mut u8, room: usize) -> i32 {
    if FRAMES.lock().unwrap().is_empty() {
        let mut files: Vec<Poll> = Vec::new();
        let about = (&raw mut files).cast();
        unsafe {
            let mut wait = 1;
            slirp_pollfds_fill_socket(SLIRP, &mut wait, add, about);
            let failed = poll(files.as_mut_ptr(), files.len() as u32, wait.min(1) as c_int) < 0;
            slirp_pollfds_poll(SLIRP, failed as c_int, came, about);
        }
    }
    let Some(frame) = FRAMES.lock().unwrap().pop_front() else { return 0 };
    assert!(frame.len() <= room);
    unsafe { out.copy_from_nonoverlapping(frame.as_ptr(), frame.len()) };
    frame.len() as i32
}

fn main() {
    let config = Config {
        version: 6, restricted: 0, four: true, network: Ip([10, 0, 2, 0]), mask: Ip([255, 255, 255, 0]), host: Ip([10, 0, 2, 2]),
        six: false, prefix6: Ip([0; 16]), bits6: 0, host6: Ip([0; 16]), strings: [null(); 4], first_address: Ip([10, 0, 2, 15]),
        names: Ip([10, 0, 2, 3]), names6: Ip([0; 16]), search: null(), domain: null(), longest_out: 0, longest_in: 0, no_loopback: true,
        emulate: false, outbound: [null(); 2], no_names: false, no_addresses: false, maker: 0, controller: [0; 6],
    };
    let calls = Calls { send: arrived, wrong, clock, unused: [null(); 5], notify, unused4: [null(); 2], socket: [socket; 2] };
    let mut uuid = [0u8; 36];
    unsafe {
        SLIRP = slirp_new(&config, &calls, null_mut());
        assert!(!SLIRP.is_null());
        assert!(station_net_join([2, 0, 0, 0, 0, 1].as_ptr()) != 0, "no address");
        println!("Radio has an address after {} ms", milliseconds());
        let good = station_net_uuid(uuid.as_mut_ptr()) != 0;
        station_net_close();
        slirp_cleanup(SLIRP);
        assert!(good, "no answer over HTTPS");
    }
    println!("HTTPS: UUID {} after {} ms", std::str::from_utf8(&uuid).unwrap(), milliseconds());
}
