//! VioletOS' loader for the Pixel 10a. The phone's bootloader starts it in Linux's place; it
//! checks that this is the phone it was built for, wakes the touchscreen, puts the kernel, the
//! supervisor and the apps where they belong, and starts seL4 on all eight processors.
//!
//! It says what it does on the screen and in the RAM console, stops at the first thing that is
//! not as expected, and then restarts the phone: a slot that never starts well is given up by
//! the bootloader after three tries, and Android is back.
#![no_std]
#![no_main]

#[path = "../acpm.rs"]
mod acpm;
mod console;
#[path = "../dpu.rs"]
#[allow(dead_code)] // flips and brightness are the Display service's
mod dpu;
mod elf;
#[path = "../../../boot/loader/device_tree.rs"]
#[allow(dead_code)] // fdt.rs reads it in one pass
mod device_tree;
#[path = "../fdt.rs"]
mod fdt;
#[path = "../i2c.rs"]
#[allow(dead_code)] // the Power service reads with it
mod i2c;
#[path = "../keys.rs"]
#[allow(dead_code)]
mod keys;
#[path = "../memory.rs"]
#[allow(dead_code)]
mod memory;
mod mmu;
#[path = "../regs.rs"]
#[allow(dead_code)]
mod regs;
#[path = "../rtc.rs"]
mod rtc;
mod screen;
#[path = "../touch_power.rs"]
mod touch_power;

use core::arch::asm;
use core::fmt::Write;
use memory::Span;
use mmu::Kind;
use regs::Regs;

extern "C" {
    fn translate(mair: u64, tcr: u64, ttbr0: u64, ttbr1: u64);
    fn firmware(function: u64, a: u64, b: u64, c: u64) -> i64;
    fn refused() -> u64;
    fn secondary_entry();
    fn enter_kernel(number: u64) -> !;
    // payload.S (build.py)
    static payload: [Part; PARTS];
}

/// The processors, by the number the kernel gives them: the services on a middle one (A720), the
/// app in front on the fastest (X4), the rest behind. The bootloader starts us on 0x000.
const PROCESSORS: [u64; 8] = [0x400, 0x700, 0x500, 0x600, 0x000, 0x100, 0x200, 0x300];
const HERE: usize = 4;

/// What the processors need to enter the kernel (head.S knows the offsets).
#[repr(C, align(64))]
struct Handoff {
    mair: u64,
    tcr: u64,
    roots: [u64; 2],
    start: u64,
    end: u64,
    offset: u64,
    entry: u64,
    kernel: u64,
    go: u64,
    pad: [u64; 6],
    here: [u64; 8],
}
const _: () = assert!(core::mem::offset_of!(Handoff, start) == 32 && core::mem::offset_of!(Handoff, kernel) == 64);
const _: () = assert!(core::mem::offset_of!(Handoff, go) == 72 && core::mem::offset_of!(Handoff, here) == 128);

#[no_mangle]
#[allow(non_upper_case_globals)]
static mut handoff: Handoff = Handoff {
    mair: mmu::MAIR,
    tcr: 0,
    roots: [0; 2],
    start: memory::ROOT.start,
    end: memory::ROOT.end,
    offset: memory::ROOT.start - ROOT_VA,
    entry: ROOT_VA,
    kernel: 0,
    go: 0,
    pad: [0; 6],
    here: [0; 8],
};
static mut MAPS: mmu::Maps = mmu::Maps::new();

/// Where the supervisor is linked (build.py's root.ld), and where it starts.
const ROOT_VA: u64 = 0x10_0000;
/// The registers: every block of them this port uses.
const DEVICES: Span = Span { start: 0x1000_0000, end: 0x2000_0000 };
const CONSOLE: Span = Span { start: 0xfd3f_f000, end: 0xfd40_f000 };
/// The two watchdogs: bit 0 of their control word restarts the phone, bit 5 is the clock.
const WATCHDOGS: [u32; 2] = [0x1006_0000, 0x1007_0000];
const WATCHDOG_ON: u32 = 1 << 5 | 1;
/// Each processor's own part of the interrupt controller, in the order of their numbers
/// (board.dts and kernel.py name the same).
const REDISTRIBUTORS: u32 = 0x1044_0000;
const REDISTRIBUTOR: u32 = 0x2_0000;
/// The page with the root key, among the shared ones (system/supervisor: ROOT_KEY_PAGE).
const ROOT_KEY_PAGE: u64 = memory::SHARED.start + 0x3000;
/// And the one with the time (supervisor.rs TIME, runtime/open/timesync.rs).
const TIME_PAGE: u64 = memory::SHARED.start + 0x10_0000;

const CPU_ON: u64 = 0xc400_0003;
const SYSTEM_RESET: u64 = 0x8400_0009;

macro_rules! read_register {
    ($name:literal) => {{
        let v: u64;
        unsafe { asm!(concat!("mrs {}, ", $name), out(reg) v, options(nomem, nostack, preserves_flags)) };
        v
    }};
}

fn ticks() -> u64 {
    unsafe { asm!("isb", options(nomem, nostack, preserves_flags)) };
    read_register!("cntpct_el0")
}
const HZ: u64 = 24_576_000;

struct Phone;
impl Regs for Phone {
    fn r32(&mut self, pa: u32) -> u32 {
        unsafe { (pa as usize as *const u32).read_volatile() }
    }
    fn w32(&mut self, pa: u32, value: u32) {
        unsafe {
            (pa as usize as *mut u32).write_volatile(value);
            // It has arrived before the next one leaves: to two devices the order is not given.
            asm!("dsb st", options(nostack, preserves_flags));
        }
    }
    fn us(&mut self, us: u32) {
        let from = ticks();
        while ticks() - from < us as u64 * HZ / 1_000_000 + 1 {}
    }
}

/// Where words go: the RAM console always, the screen once there is one.
struct Say {
    console: Option<console::Console>,
    screen: Option<screen::Screen>,
}
static mut SAY: Say = Say { console: None, screen: None };

const WHITE: u32 = 0xe0e0e0;
const RED: u32 = 0xff5040;

fn say(colour: Option<u32>, words: core::fmt::Arguments) {
    struct Line {
        text: [u8; 96],
        n: usize,
    }
    impl Write for Line {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            for b in s.bytes().take(self.text.len() - self.n) {
                self.text[self.n] = b;
                self.n += 1;
            }
            Ok(())
        }
    }
    let say = unsafe { &mut *core::ptr::addr_of_mut!(SAY) };
    if let Some(c) = &mut say.console {
        let _ = writeln!(c, "loader: {words}");
    }
    if let (Some(colour), Some(s)) = (colour, &mut say.screen) {
        let mut line = Line { text: [0; 96], n: 0 };
        let _ = write!(line, "{words}");
        s.line(core::str::from_utf8(&line.text[..line.n]).unwrap_or("?"), colour);
    }
}
/// For the log only.
macro_rules! log { ($($t:tt)*) => { say(None, format_args!($($t)*)) } }
/// For the log and the screen: a step is done.
macro_rules! tell { ($($t:tt)*) => { step(WHITE, format_args!($($t)*)) } }
macro_rules! stop { ($($t:tt)*) => { stop(format_args!($($t)*)) } }

/// The words of a step, and whether the phone refused one of its accesses. The phone goes on
/// without it. Nothing after the loader would tell: seL4 holds such errors back for good.
fn step(colour: u32, words: core::fmt::Arguments) {
    say(Some(colour), words);
    let what = unsafe { refused() };
    if what != 0 {
        say(Some(RED), format_args!("(AN ACCESS WAS REFUSED: {what:x})"));
    }
}

/// Say why, leave time to read it, and restart.
fn stop(why: core::fmt::Arguments) -> ! {
    step(RED, format_args!("STOPPED: {why}"));
    say(Some(RED), format_args!("Restarting in 30 s"));
    Phone.us(30_000_000);
    unsafe { firmware(SYSTEM_RESET, 0, 0, 0) };
    loop {
        unsafe { asm!("wfe") };
    }
}

#[panic_handler]
fn panic(p: &core::panic::PanicInfo) -> ! {
    stop!("{}", p.message())
}

#[no_mangle]
extern "C" fn loader_fault(what: u64, at: u64, address: u64) -> ! {
    stop!("fault {what:x} at {at:x} for {address:x}")
}

/// Write the caches back over `s` and empty them: others read or write it without them from here.
fn write_back(s: Span) {
    let mut at = s.start & !63;
    while at < s.end {
        unsafe { asm!("dc civac, {}", in(reg) at, options(nostack, preserves_flags)) };
        at += 64;
    }
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}

fn zero(s: Span) {
    unsafe { core::ptr::write_bytes(s.start as *mut u8, 0, s.bytes() as usize) };
}

/// What this image carries, in build.py's order. The apps are in two parts (link.ld).
#[repr(C)]
struct Part {
    start: *const u8,
    end: *const u8,
    /// zlib's crc32 of it: a bootloader that overwrote a piece of the image is found out here.
    sum: u64,
}
const PARTS: usize = 5;
const NAMES: [&str; PARTS] = ["kernel", "supervisor", "root key", "apps", "apps, second part"];

/// zlib's crc32, by the processor's own instructions.
#[target_feature(enable = "crc")]
unsafe fn sum(bytes: &[u8]) -> u32 {
    use core::arch::aarch64::{__crc32b, __crc32d};
    let (head, words, tail) = bytes.align_to::<u64>();
    let mut sum = !0;
    for b in head {
        sum = __crc32b(sum, *b);
    }
    for w in words {
        sum = __crc32d(sum, *w);
    }
    for b in tail {
        sum = __crc32b(sum, *b);
    }
    !sum
}

fn part(i: usize) -> &'static [u8] {
    let bytes = unsafe {
        let p = &payload[i];
        core::slice::from_raw_parts(p.start, p.end.offset_from(p.start) as usize)
    };
    let (found, meant) = unsafe { (sum(bytes) as u64, payload[i].sum) };
    if found != meant {
        stop!("the image was damaged on its way here: {} ({found:x}, not {meant:x})", NAMES[i]);
    }
    bytes
}

/// Put `bytes` at `s.start`; stops if they do not fit.
fn place(name: &str, s: Span, bytes: &[u8]) {
    if bytes.len() as u64 > s.bytes() {
        stop!("{name} is {} bytes too big", bytes.len() as u64 - s.bytes());
    }
    unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), s.start as *mut u8, bytes.len()) };
}

/// The bootloader's picture becomes ours to write words on, and the panel shows it.
fn find_screen(maps: &mut mmu::Maps) {
    if !dpu::POWER.iter().all(|&part| regs::powered(&mut Phone, part)) {
        // Nothing here could switch the panel on again.
        stop!("the bootloader switched the display off");
    }
    let p = match dpu::picture(&mut Phone) {
        Ok(p) => p,
        Err(e) => return log!("no picture to write on: {e:?}"),
    };
    log!("picture {:x}, {} x {}, {} bytes a row, format {}", p.at, p.width, p.height, p.stride, p.format);
    if (p.width as usize, p.height as usize) != (memory::PANEL_W, memory::PANEL_H) {
        return log!("not this phone's panel");
    }
    let memory = Span { start: p.at as u64, end: p.at as u64 + p.stride as u64 * p.height as u64 };
    if maps.identity(memory, Kind::Uncached) {
        let say = unsafe { &mut *core::ptr::addr_of_mut!(SAY) };
        say.screen = Some(unsafe { screen::Screen::new(p.at as usize as *mut u32, p.stride as usize / 4, p.width as usize, p.height as usize) });
        dpu::run(&mut Phone);
    }
}

/// The phone's own description of itself: is it a Pixel 10a, and is the memory free?
fn check_phone(maps: &mut mmu::Maps, tree: u64, image: Span) {
    let bytes = |n: u64| Span { start: tree, end: tree + n };
    if tree < 0x8000_0000 || tree % 8 != 0 || !maps.identity(bytes(8), Kind::Cached) {
        stop!("no device tree ({tree:x})");
    }
    let read = |n: u64| unsafe { core::slice::from_raw_parts(tree as *const u8, n as usize) };
    let size = fdt::size(read(8)).unwrap_or(0) as u64;
    if !maps.identity(bytes(size), Kind::Cached) {
        stop!("no room to map the device tree");
    }
    let Some(f) = fdt::facts(read(size)) else { stop!("no device tree at {tree:x}") };
    log!("phone \"{}\"", f.model);
    log!("panel {}", fdt::argument(f.bootargs, "exynos_drm.panel_name").unwrap_or("?"));
    for r in f.ram.all() {
        log!("memory {:x}-{:x}", r.start, r.end);
    }
    if !f.model.contains("STALLION") {
        stop!("this image is for the Pixel 10a, not for \"{}\"", f.model);
    }
    if f.ram.full || f.reserved.full {
        stop!("the device tree lists too much memory");
    }
    // (The device tree itself and the stock ramdisk may be overwritten: this was their last reader.)
    if let Err(e) = memory::check(f.ram.all(), f.reserved.all().iter().copied().chain([image])) {
        for r in f.reserved.all() {
            log!("reserved {:x}-{:x}", r.start, r.end);
        }
        match e {
            memory::Problem::Missing(name, at) => stop!("no memory for {name} at {at:x}"),
            memory::Problem::Taken(name, by) => stop!("{name} is taken by {:x}-{:x}", by.start, by.end),
        }
    }
}

/// Kernel, supervisor and apps to their places, and every page services share empty.
fn load(maps: &mut mmu::Maps) -> u64 {
    for (_, s) in memory::USES {
        // The apps' pool is theirs: Process Manager empties each page it hands out.
        if s != memory::POOL && !maps.identity(s, Kind::Cached) {
            stop!("no room to map memory");
        }
    }
    let [kernel, root, key, files, more_files] = core::array::from_fn(part);
    let Some(k) = elf::Elf::new(kernel) else { stop!("the kernel is not a program") };
    let room = Span { start: memory::KERNEL.start, end: memory::ROOT.start };
    let mut end = room.start;
    let mut first: Option<elf::Piece> = None;
    for p in k.pieces() {
        let whole = Span { start: p.pa, end: p.pa.saturating_add(p.memory) };
        if p.pa < room.start || whole.end > room.end {
            stop!("the kernel does not fit ({:x}-{:x})", whole.start, whole.end);
        }
        zero(whole);
        place("kernel", whole, k.bytes(&p));
        end = end.max(whole.end);
        first = first.or(Some(p));
    }
    let Some(first) = first else { stop!("the kernel is empty") };
    if first.pa != room.start || !maps.kernel(first.va, first.pa, end - first.pa) {
        stop!("the kernel's address {:x} is not one", first.va);
    }

    zero(memory::ROOT);
    place("supervisor", memory::ROOT, root);

    for s in [memory::PICTURE, memory::PANEL[0], memory::PANEL[1], memory::SHARED, memory::SURFACES, memory::DISK] {
        zero(s);
    }
    let mut at = memory::APPS.start;
    for files in [files, more_files] {
        place("apps", Span { start: at, end: memory::APPS.end - 4096 }, files);
        at += files.len() as u64;
    }
    // An empty page after the archive ends it, whatever the memory held before.
    zero(Span { start: at, end: at + 4096 });

    // The root key, and what the processor's instructions can do (ramdisk.rs, runtime/open/sentinel.rs).
    place("root key", Span { start: ROOT_KEY_PAGE, end: ROOT_KEY_PAGE + 512 }, key);
    let words = [0x5241_5349u32, read_register!("id_aa64isar0_el1") as u32];
    unsafe { ((ROOT_KEY_PAGE + 0x200) as *mut [u32; 2]).write(words) };

    log!("kernel {:x}-{end:x}, supervisor {} bytes, apps {} bytes", first.pa, root.len(), at - memory::APPS.start);
    k.entry
}

/// What UTC was when the counter was at 0, for the Open Runtime.
fn tell_time() {
    let read = acpm::Channel::open(&mut Phone, acpm::PMIC).and_then(|mut chip| rtc::unix_time(&mut Phone, &mut chip));
    let now = match read {
        Ok(Some(now)) => now,
        Ok(None) => return log!("the phone's clock was never set"),
        Err(e) => return log!("no clock: {e:?}"),
    };
    let since = read_register!("cntvct_el0") as u128 * 1_000_000_000 / HZ as u128;
    let page = [u64::from_le_bytes(*b"OWNCLOCK"), now * 1_000_000_000 - since as u64];
    unsafe { (TIME_PAGE as *mut [u64; 2]).write(page) };
    log!("the clock says {now}");
}

/// The kernel looks for each processor's part by the number in it, and without it could only stop
/// where nobody sees why.
fn check_interrupts() {
    for n in 0..8 {
        let owner = Phone.r32(REDISTRIBUTORS + n * REDISTRIBUTOR + 0xc);
        if owner != n << 8 {
            stop!("interrupt part {n} belongs to processor {owner:x}");
        }
    }
}

/// All eight processors, waiting in head.S for `go`.
fn start_processors() {
    let shared = core::ptr::addr_of_mut!(handoff);
    write_back(Span { start: shared as u64, end: shared as u64 + core::mem::size_of::<Handoff>() as u64 });
    let me = read_register!("mpidr_el1");
    unsafe { core::ptr::addr_of_mut!((*shared).here[HERE]).write_volatile(me) };
    for (n, &id) in PROCESSORS.iter().enumerate().filter(|&(n, _)| n != HERE) {
        let r = unsafe { firmware(CPU_ON, id, secondary_entry as *const () as u64, n as u64) };
        if r != 0 {
            stop!("processor {id:x} did not start ({r})");
        }
    }
    let from = ticks();
    for (n, id) in PROCESSORS.iter().enumerate() {
        let here = unsafe { core::ptr::addr_of!((*shared).here[n]) };
        loop {
            let v = unsafe { here.read_volatile() };
            if v != 0 {
                if v & 0xff_ffff != *id {
                    stop!("processor {id:x} says it is {v:x}");
                }
                break;
            }
            if ticks() - from > HZ {
                stop!("processor {id:x} never came");
            }
        }
    }
}

#[no_mangle]
extern "C" fn loader_main(tree: u64, image: u64, image_end: u64, level: u64) -> ! {
    let started = ticks();
    let maps = unsafe { &mut *core::ptr::addr_of_mut!(MAPS) };
    let image = Span { start: image, end: image_end };
    // Still without translation: the tables are written straight to memory.
    let mapped = maps.identity(image, Kind::Code) && maps.identity(DEVICES, Kind::Device) && maps.identity(CONSOLE, Kind::Device);
    let tcr = mmu::tcr(read_register!("id_aa64mmfr0_el1"));
    let roots = maps.roots();
    unsafe {
        handoff.tcr = tcr;
        handoff.roots = roots;
        translate(mmu::MAIR, tcr, roots[0], roots[1]);
        SAY.console = Some(console::Console::start(CONSOLE.start as *mut u32));
    }
    if !mapped {
        stop!("the image does not fit the tables");
    }
    log!("VioletOS for the Pixel 10a, at {:x}-{:x}, EL{level}", image.start, image.end);
    log!("processor {:x}, {:x}", read_register!("midr_el1"), read_register!("mpidr_el1"));
    for w in WATCHDOGS {
        // Left running they would restart the phone in the middle of this; nothing here feeds them.
        log!("watchdog {w:x} was {:x}", Phone.r32(w));
        Phone.set(w, WATCHDOG_ON, 0);
    }
    find_screen(maps);
    tell!("VIOLETOS");
    if read_register!("cntfrq_el0") != HZ {
        stop!("the timer says {} Hz, not {HZ}", read_register!("cntfrq_el0"));
    }
    check_phone(maps, tree, image);
    check_interrupts();
    tell!("1 PHONE AND MEMORY OK");

    keys::prepare(&mut Phone);
    log!("battery bus {:x?}", i2c::prepare(&mut Phone));
    match touch_power::wake(&mut Phone) {
        Ok(()) => tell!("2 TOUCH IS ON"),
        // The phone starts without it: the buttons work, and the log says what was wrong.
        Err(e) => step(RED, format_args!("2 NO TOUCH: {e:?}")),
    }

    unsafe { handoff.kernel = load(maps) };
    tell_time();
    tell!("3 SYSTEM LOADED");
    // Services may map these without a cache.
    for s in [memory::PICTURE, memory::PANEL[0], memory::PANEL[1], memory::SHARED, memory::APPS, memory::SURFACES] {
        write_back(s);
    }
    start_processors();
    tell!("4 EIGHT PROCESSORS, STARTING THE KERNEL");
    log!("{} ms", (ticks() - started) / (HZ / 1000));
    unsafe {
        core::ptr::addr_of_mut!(handoff.go).write_volatile(1);
        asm!("dsb sy", "sev");
        enter_kernel(HERE as u64)
    }
}
