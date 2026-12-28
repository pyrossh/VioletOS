//! What the loader says: text in memory that lasts across a restart, where the system and the next
//! start find it (violet-pstore.c). Every line also serves the watchdog, which is armed first and
//! left armed for the supervisor, so that a start that hangs anywhere resets the phone (README
//! "Going back by itself"). A step that says nothing must end well within its time.
use super::machine::{barrier, get, put, secure, ticks, until, wait_us, Only};

const LOG: usize = 0xaf00_0000;
/// "DBGC": the mark, where it starts and how long it is, each 32 bits, then the text.
const MARK: u32 = 0x4347_4244;
/// The numbers at its end are the supervisor's (trace.rs).
const ROOM: usize = 0xffc0 - 16;

const WATCHDOG: usize = 0x0f01_7000;
const WATCHDOG_HZ: u32 = 32765;
const BITE: u32 = 30 * WATCHDOG_HZ;

struct Said {
    bytes: usize,
    served: u64,
    quiet: u64,
}
static SAID: Only<Said> = Only::new(Said { bytes: 0, served: 0, quiet: 0 });

pub fn serve() {
    put(WATCHDOG + 4, 1);
    // SAFETY: held for these lines only.
    let said = unsafe { SAID.get() };
    let now = ticks();
    if said.served != 0 {
        said.quiet = said.quiet.max(now - said.served);
    }
    said.served = now;
}
/// The longest time between two of them, in ticks.
pub fn longest_quiet() -> u64 {
    unsafe { SAID.get() }.quiet
}

/// Say it, a byte at a time.
fn characters(text: impl Iterator<Item = u8>) {
    let said = unsafe { SAID.get() };
    for c in text {
        if said.bytes < ROOM {
            unsafe { ((LOG + 12 + said.bytes) as *mut u8).write_volatile(c) };
            said.bytes += 1;
        }
    }
    let bytes = said.bytes as u32;
    for (at, v) in [(4, bytes), (8, bytes), (0, MARK)] {
        unsafe { ((LOG + at) as *mut u32).write_volatile(v) };
    }
    barrier();
    // Last: a fault that cannot reach the text must not serve it for ever.
    serve();
}
pub fn say(text: &str) {
    characters(text.bytes());
}
/// Text from elsewhere, all in one line.
pub fn quote(text: &[u8]) {
    characters(text.iter().map(|&c| match c {
        b' '..=b'~' => c,
        0 => b'|',
        b'\n' | b'\r' | b'\t' => b' ',
        _ => b'.',
    }));
}
/// A number, with what it is before it.
pub fn line(what: &str, value: u64) {
    let digits = (64 - value.leading_zeros()).div_ceil(4).max(1);
    let hex = (0..digits).rev().map(|i| b"0123456789abcdef"[(value >> (4 * i)) as usize & 15]);
    characters(what.bytes().chain(*b"0x").chain(hex).chain(*b"\n"));
}

/// Begin: nothing was said, and the phone resets if it stays so.
pub fn begin() {
    characters([].into_iter());
    say("\n=== VioletOS AArch64 loader (fogona) ===\n");
    put(WATCHDOG + 8, 0);
    put(WATCHDOG + 4, 1);
    put(WATCHDOG + 0x10, BITE - 2 * WATCHDOG_HZ);
    put(WATCHDOG + 0x14, BITE);
    wait_us(200); // several of its clocks
    let kept = get(WATCHDOG + 0x14);
    if kept == BITE {
        put(WATCHDOG + 8, 1);
    }
    line("loader: wdt kept  ", kept as u64);
    // 0: the register did not keep it, and the watchdog stays off rather than biting early.
    line("loader: wdt bite  ", if get(WATCHDOG + 8) & 1 != 0 { BITE as u64 } else { 0 });
}

/// The start ends here: say why, and restart the phone.
pub fn die(why: &str) -> ! {
    say("loader: FATAL ");
    say(why);
    say("\n");
    until(2_000_000, || false);
    secure(0x8400_0009, 0, [0; 4]);
    loop {
        unsafe { core::arch::asm!("wfe", options(nomem, nostack)) };
    }
}
