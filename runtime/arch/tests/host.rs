//! Host tests for the arch module (make test-unit), on any host.
#[path = "../mod.rs"]
mod arch;
use arch::*;

#[test]
fn a_fresh_context_follows_the_register_layout() {
    let c = start_context(0x1234_5678_9abc, 0x7fff_0000_1239, [7, 9]);
    assert_eq!(c.words[CONTEXT_PC], 0x1234_5678_9abc);
    assert_eq!(c.words[CONTEXT_SP], 0x7fff_0000_1230, "the stack is 16-byte aligned");
    assert_eq!(c.words[CONTEXT_ARG0..CONTEXT_ARG0 + 2], [7, 9], "x0 and x1");
    assert!(c.words.iter().enumerate().all(|(i, &w)| w == 0 || matches!(i, 0 | 1 | 3 | 4)), "nothing else is set");
}

#[test]
fn the_counter_becomes_nanoseconds_exactly() {
    // What a rounded multiplier would get wrong: every rate a phone or QEMU
    // has, near zero, a second apart and years on.
    for hz in [13_000_000u64, 19_200_000, 24_000_000, 26_000_000, 62_500_000, 1_000_000_000] {
        for counter in [0, 1, hz - 1, hz, hz + 1, 3 * hz + 7, hz * 86_400 * 3650 + 11] {
            let whole = u128::from(counter) * 1_000_000_000 / u128::from(hz);
            assert_eq!(u128::from(clock::ns(counter, hz)), whole, "counter {counter} at {hz} Hz");
        }
    }
}

/// A page the writer and the readers share, aligned as one is.
#[repr(align(8))]
struct Page([u8; clock::BYTES]);

#[test]
fn a_clock_page_says_what_was_written() {
    let mut page = Page([0; clock::BYTES]);
    let at = page.0.as_mut_ptr();
    assert_eq!(unsafe { clock::read(at) }, Some((0, 0)), "never written: a frequency of 0");
    unsafe { clock::publish(at, 19_200_000, 1_700_000_000_000_000_000) };
    assert_eq!(unsafe { clock::read(at) }, Some((19_200_000, 1_700_000_000_000_000_000)));
    unsafe { clock::publish(at, 19_200_000, 5) };
    assert_eq!(unsafe { clock::read(at) }, Some((19_200_000, 5)));
    assert_eq!(page.0[clock::SEQUENCE], 4, "two steps for each time it was written");
    // A writer that stopped half way: the reader is told so, not given half.
    page.0[clock::SEQUENCE] = 5;
    assert_eq!(unsafe { clock::read(page.0.as_ptr()) }, None);
}

#[test]
fn a_reader_never_sees_half_a_change() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut page = Page([0; clock::BYTES]);
    let at = page.0.as_mut_ptr() as usize;
    unsafe { clock::publish(at as *mut u8, 1, 1) };
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                let (mut last, mut seen) = (0, 0);
                while !done.load(Ordering::Relaxed) || seen == 0 {
                    let Some((hz, wall)) = (unsafe { clock::read(at as *const u8) }) else { continue };
                    assert_eq!(hz, wall, "one half of a change");
                    assert!(wall >= last, "an older time after a newer one");
                    (last, seen) = (wall, seen + 1);
                }
            });
        }
        for n in 2..200_000u64 {
            unsafe { clock::publish(at as *mut u8, n, n) };
        }
        done.store(true, Ordering::Relaxed);
    });
}

#[test]
fn operations_have_numbers_of_their_own() {
    use native_ops::*;
    let mut all = [
        EXIT, THREAD_EXIT, SPAWN, FUTEX_WAIT, FUTEX_WAKE, YIELD, SLEEP, PID, CORES, RANDOM, MAP, UNMAP, PROTECT, OPEN, CLOSE, READ, WRITE, READV, WRITEV,
        SEEK, FSTAT, STAT, SYNC, TRUNCATE, UNLINK, RENAME, MKDIR, RMDIR, LIST, DUP, FCNTL, IOCTL, POLL, SOCKET, BIND, CONNECT, LISTEN, ACCEPT, LOCAL, PEER,
        SEND, RECEIVE, SHUTDOWN, PATIENCE, FAILURE,
    ];
    all.sort_unstable();
    assert!(all.windows(2).all(|w| w[0] != w[1]), "{all:?}");
    // The kernel's fault labels are small numbers: a call is never one.
    assert!(LABEL > 16);
}
