use core::arch::asm;
use std::ffi::CStr;
use std::fs;
use std::hint::black_box;
use violet_native::{call::call, ops};

const EACCES: i64 = -13;
const EFAULT: i64 = -14;
const NONE: u32 = 0;
const READ: u32 = ops::PROT_READ;
const WRITE: u32 = ops::PROT_READ | ops::PROT_WRITE;
/// The protection bit that no operation gives: running it.
const EXECUTE: u32 = 4;
/// The `ret` instruction.
const RET: u32 = 0xd65f_03c0;
const KEPT: &[u8] = b"kept";
static CONSTANT: [u32; 4] = [5; 4];

fn map(bytes: u64, protection: u32) -> i64 {
    unsafe { call(ops::MAP, 0, bytes, protection.into(), 0) }
}
fn protect(at: u64, bytes: u64, protection: u32) -> i64 {
    unsafe { call(ops::PROTECT, protection, at, bytes, 0) }
}
fn open(path: &CStr, how: u32) -> i64 {
    unsafe { call(ops::OPEN, how, path.as_ptr() as u64, 0, 0) }
}
fn read(file: i64, to: u64, bytes: u64) -> i64 {
    unsafe { call(ops::READ, file as u32, to, bytes, 0) }
}
fn write(file: i64, from: u64, bytes: u64) -> i64 {
    unsafe { call(ops::WRITE, file as u32, from, bytes, 0) }
}
fn random(to: u64, bytes: u64) -> i64 {
    unsafe { call(ops::RANDOM, 0, to, bytes, 0) }
}
fn close(file: i64) {
    unsafe { call(ops::CLOSE, file as u32, 0, 0, 0) };
}

struct Checks(u32);
impl Checks {
    fn expect(&mut self, what: &str, ok: bool) {
        if !ok {
            self.0 += 1;
            println!("wx: FAIL {what}");
        }
    }
    fn answers(&mut self, what: &str, want: i64, got: i64) {
        self.expect(&format!("{what} ({got}, not {want})"), got == want);
    }
}

#[inline(never)]
extern "C" fn target() -> u32 {
    black_box(7)
}
fn bytes_at(at: u64) -> [u8; 16] {
    unsafe { (at as *const [u8; 16]).read_volatile() }
}
/// Run what is at `at`.
fn enter(at: *const u32) {
    let f: extern "C" fn() = unsafe { core::mem::transmute(at) };
    f();
}

/// seL4's own calls, by their number in x7.
const NB_RECEIVE: i64 = -8;
const SEND: i64 = -3;
fn sel4(number: i64, capability: u64, info: u64) {
    unsafe {
        asm!("svc #0", inout("x0") capability => _, inout("x1") info => _, inout("x2") 0u64 => _, inout("x3") 0u64 => _,
             inout("x4") 0u64 => _, inout("x5") 0u64 => _, in("x7") number, options(nostack))
    };
}

/// What each launch ends with. The last word says how: a memory access, or
/// what the kernel or the runtime calls it (test_system.py PROBES).
const PROBES: [&str; 12] = [
    "write-code", "write-constant", "run-stack", "run-heap", "read-none", "write-readonly", "write-nowhere",
    "read-timer", "set-timer", "receive", "linux-call", "forge",
];

pub fn run() {
    let n: usize = fs::read_to_string("/tmp/wxprobe.n").ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    fs::write("/tmp/wxprobe.n", format!("{}\n", n + 1)).unwrap();
    let mut c = Checks(0);
    let code = target as *const () as u64;
    let code_page = code & !4095;
    let before = bytes_at(code);

    // No writable and executable memory, and no new executable memory at all.
    c.answers("memory to write and run", EACCES, map(65536, WRITE | EXECUTE));
    c.answers("memory to run", EACCES, map(65536, READ | EXECUTE));
    let data = map(65536, WRITE) as u64;
    c.expect("memory to write", data as i64 > 0);
    unsafe { (data as *mut u32).write_volatile(RET) };
    c.answers("what was written made to run", EACCES, protect(data, 65536, READ | EXECUTE));
    c.answers("what was written made read-only", 0, protect(data, 65536, READ));
    c.answers("then made to run", EACCES, protect(data, 65536, READ | EXECUTE));
    c.answers("code made writable", EACCES, protect(code_page, 4096, WRITE | EXECUTE));
    c.answers("code made writable alone", EACCES, protect(code_page, 4096, WRITE));
    // A file the app wrote is no program either.
    fs::write("/tmp/wxprobe.code", [RET; 1024].iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
    let file = open(c"/tmp/wxprobe.code", 0);
    let copy = |protection: u32| unsafe { call(ops::MAP, file as u32, 4096, u64::from(protection) | u64::from(ops::MAP_COPY) << 32, 0) };
    c.answers("a file of its own mapped to run", EACCES, copy(READ | EXECUTE));
    let mapped = copy(READ);
    c.expect("a file of its own mapped", mapped > 0 && unsafe { (mapped as *const u32).read_volatile() } == RET);
    c.answers("then made to run", EACCES, protect(mapped as u64, 4096, READ | EXECUTE));
    close(file);
    c.expect("code still runs, unchanged", target() == 7 && bytes_at(code) == before);

    // Calls do not write where the app may not, nor read where it may not.
    let own = open(c"/apps/wxprobe", 0);
    c.expect("its own program opened", own >= 0);
    c.answers("read into code", EFAULT, read(own, code, 16));
    c.answers("read into a constant", EFAULT, read(own, CONSTANT.as_ptr() as u64, 4));
    c.answers("read into read-only memory", EFAULT, read(own, data, 16));
    c.answers("random bytes into code", EFAULT, random(code, 16));
    c.expect("code and constant unchanged", bytes_at(code) == before && black_box(&CONSTANT)[0] == 5);
    // A buffer that starts writable and runs into read-only memory: refused
    // with nothing written, not filled in part.
    let two = map(131072, WRITE) as u64;
    c.answers("half of it read-only", 0, protect(two + 65536, 65536, READ));
    c.answers("random bytes running into read-only memory", EFAULT, random(two + 65536 - 512, 1024));
    let untouched = (0..512).all(|k| unsafe { ((two + 65536 - 512 + k) as *const u8).read_volatile() } == 0);
    c.expect("nothing written before the refusal", untouched);
    let hidden = map(65536, WRITE) as u64;
    unsafe { core::ptr::copy_nonoverlapping(KEPT.as_ptr(), hidden as *mut u8, KEPT.len()) };
    c.answers("memory hidden", 0, protect(hidden, 65536, NONE));
    let scratch = open(c"/tmp/wxprobe.code", ops::OPEN_READ_WRITE);
    c.answers("read into hidden memory", EFAULT, read(own, hidden, 16));
    c.answers("write from hidden memory", EFAULT, write(scratch, hidden, 4));
    c.answers("hidden memory back", 0, protect(hidden, 65536, WRITE));
    c.expect("it kept what it held", unsafe { core::slice::from_raw_parts(hidden as *const u8, 4) } == KEPT);
    close(scratch);
    close(own);
    // Far more than the phone has, as a range alone.
    let range = map(64 << 30, NONE);
    c.expect("64 GiB of addresses", range > 0);
    c.answers("and given back", 0, unsafe { call(ops::UNMAP, 0, range as u64, 64 << 30, 0) });
    c.expect("a thread starts", std::thread::spawn(|| target() + 100).join().is_ok_and(|r| r == 107));

    let (mut a, mut b) = ([0u8; 16], [0u8; 16]);
    c.expect("random bytes", random(a.as_mut_ptr() as u64, 16) == 16 && random(b.as_mut_ptr() as u64, 16) == 16 && a != b);
    let mut on_heap = Box::new([RET, 0]);
    let on_stack = black_box([RET, 0]);
    if c.0 == 0 {
        println!("wx {n}: checks ok");
    }
    // Every part above 4 GiB: no 32-bit address names any of the app's memory.
    let places = [code, on_stack.as_ptr() as u64, on_heap.as_ptr() as u64, data];
    if places.iter().any(|&p| p >> 32 == 0) {
        println!("wx: FAIL a part of the app below 4 GiB");
    }
    let hex: String = a.iter().map(|b| format!("{b:02x}")).collect();
    println!("wx {n}: layout main={:#x} stack={:#x} heap={:#x} mmap={:#x} random={hex}", places[0], places[1], places[2], places[3]);

    let Some(probe) = PROBES.get(n) else {
        println!("wx {n}: all probes done");
        std::process::exit((c.0 != 0).into());
    };
    println!("wx {n}: probe {probe}");
    unsafe {
        match *probe {
            "write-code" => (code as *mut u8).write_volatile(0),
            "write-constant" => CONSTANT.as_ptr().cast_mut().write_volatile(6),
            "run-stack" => enter(black_box(&on_stack).as_ptr()),
            "run-heap" => enter(black_box(&mut on_heap).as_ptr()),
            "read-none" => {
                protect(hidden, 65536, NONE);
                black_box((hidden as *const u8).read_volatile());
            }
            // It was written, then made read-only: the page was mapped all along, so only a
            // change of the mapping in place (and the flush that goes with it) stops this.
            "write-readonly" => (data as *mut u32).write_volatile(1),
            "write-nowhere" => (0x20 as *mut u32).write_volatile(1),
            // The supervisor's timer (kernel/sel4/aarch64 ellis-timer.patch): the kernel gives
            // it to the timekeeper alone, so each access here is an undefined instruction.
            "read-timer" => {
                let control: u64;
                asm!("mrs {}, cntp_ctl_el0", out(reg) control);
                black_box(control);
            }
            "set-timer" => asm!("msr cntp_tval_el0, {}", in(reg) 1u64),
            // Its one capability is the endpoint it calls on, and only to send there.
            "receive" => sel4(NB_RECEIVE, ops::MAIN_ENDPOINT, 0),
            // What a Linux program does to write a line: its number in x8, none of seL4's in x7.
            "linux-call" => {
                let line = b"a Linux program's line\n";
                asm!("svc #0", inout("x0") 1u64 => _, in("x1") line.as_ptr(), in("x2") line.len(), in("x7") 0, in("x8") 64, options(nostack));
            }
            // A message on another thread's endpoint, as if that one, which waits in a call,
            // had made another (runtime/open/sender.rs).
            _ => {
                std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_secs(20)));
                std::thread::sleep(std::time::Duration::from_millis(100));
                sel4(SEND, ops::MAIN_ENDPOINT + 1, u64::from(ops::LABEL) << 12 | 4);
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
        }
    }
    println!("wx {n}: SURVIVED");
    std::process::exit(1);
}
