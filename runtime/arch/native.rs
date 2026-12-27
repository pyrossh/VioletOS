//! A native app's call (native_ops.rs), as the Open Runtime's one dispatcher
//! takes it. Every operation becomes the dispatcher's own call for the same
//! thing (runtime/open/syscall.rs), so the policy, Violet Shield, the waits
//! and the freezing of apps are the same code for every app; what the
//! dispatcher had no call for has a number of its own here (`SPAWN`...).
//! An operation that is not listed is ENOSYS: a native app has no signals,
//! fork or exec, and nothing here gives it one.
//!
//! Pure code, tested on the host (tests/host.rs).
#[path = "native_ops.rs"]
pub mod ops;

use super::compat;
use super::enter64::{narrow, widen, After, Entry, EINVAL, ENOSYS, EOVERFLOW, NOWHERE};
use super::Word;

/// The dispatcher's numbers for what only native apps ask: none that
/// linux.rs gives a Linux program's call, so none that one can reach.
pub const SPAWN: u32 = 0xf_0101;
pub const FUTEX_WAIT: u32 = 0xf_0102;
pub const SLEEP: u32 = 0xf_0103;
pub const CORES: u32 = 0xf_0104;

/// Where the dispatcher is told a native call was made. The runtime answers a
/// call by moving a thread's pc past it, or back onto it to have it made
/// again; a native thread's pc never travels, so `answer` reads this one.
pub const PC: u64 = 0x1000;

/// The dispatcher's call for the message words `w`.
pub fn translate(w: &[Word; 4]) -> Entry {
    let (op, n) = (w[0] as u32, w[0] >> 32);
    let (a, b, c) = (w[1], w[2], w[3]);
    // The arguments whole, and as the 32-bit words the dispatcher reads its
    // ints and flags from: a word that does not fit names nothing (enter64.rs).
    let after = |number: u32, wide: [Word; 6], after: After| {
        Entry::Call { number, args: wide.map(|v| narrow(v).unwrap_or(NOWHERE)), wide, after }
    };
    let call = |number: u32, wide: [Word; 6]| after(number, wide, After::None);
    match op {
        ops::EXIT => call(248, [n, 0, 0, 0, 0, 0]),
        ops::THREAD_EXIT => call(1, [0; 6]),
        ops::SPAWN => call(SPAWN, [a, b, c, 0, 0, 0]),
        ops::FUTEX_WAIT => call(FUTEX_WAIT, [a, n, b, 0, 0, 0]),
        ops::FUTEX_WAKE => call(240, [a, 1, n, 0, 0, 0]),
        ops::YIELD => call(158, [0; 6]),
        ops::SLEEP => call(SLEEP, [a, 0, 0, 0, 0, 0]),
        ops::CORES => call(CORES, [0; 6]),
        ops::PID => call(20, [0; 6]),
        ops::RANDOM => call(384, [a, b, 0, 0, 0, 0]),
        ops::MAP => {
            // The dispatcher's MAP_SHARED, MAP_PRIVATE, MAP_ANONYMOUS and pages.
            let flags = match (b >> 32) as u32 {
                ops::MAP_MEMORY => 0x22,
                ops::MAP_SHARED => 0x01,
                ops::MAP_COPY => 0x02,
                _ => return Entry::Answer(EINVAL),
            };
            match compat::mmap_pages(c).and_then(|p| u32::try_from(p).ok()) {
                Some(pages) => call(192, [0, a, b & 0xffff_ffff, flags, n, pages.into()]),
                None => Entry::Answer(EINVAL),
            }
        }
        ops::UNMAP => call(91, [a, b, 0, 0, 0, 0]),
        ops::PROTECT => call(125, [a, b, n, 0, 0, 0]),
        ops::OPEN => call(5, [a, n, 0, 0, 0, 0]),
        ops::CLOSE => call(6, [n, 0, 0, 0, 0, 0]),
        ops::READ => call(3, [n, a, b, 0, 0, 0]),
        ops::WRITE => call(4, [n, a, b, 0, 0, 0]),
        ops::READV => call(145, [n, a, b, 0, 0, 0]),
        ops::WRITEV => call(146, [n, a, b, 0, 0, 0]),
        // The position is answered as an int.
        ops::SEEK => match i32::try_from(a as i64) {
            Ok(offset) => call(19, [n, (offset as u32).into(), b, 0, 0, 0]),
            Err(_) => Entry::Answer(EOVERFLOW),
        },
        ops::STAT => after(195, [a, b, 0, 0, 0, 0], After::Stat(b)),
        ops::FSTAT => after(197, [n, b, 0, 0, 0, 0], After::Stat(b)),
        ops::LIST => call(217, [n, a, b, 0, 0, 0]),
        ops::MKDIR => call(39, [a, 0, 0, 0, 0, 0]),
        ops::RMDIR => call(40, [a, 0, 0, 0, 0, 0]),
        ops::UNLINK => call(10, [a, 0, 0, 0, 0, 0]),
        ops::RENAME => call(38, [a, b, 0, 0, 0, 0]),
        ops::TRUNCATE => call(194, [n, 0, a & 0xffff_ffff, a >> 32, 0, 0]),
        ops::SYNC => call(118, [n, 0, 0, 0, 0, 0]),
        ops::DUP => call(41, [n, 0, 0, 0, 0, 0]),
        ops::IOCTL => call(54, [n, a, b, 0, 0, 0]),
        ops::FCNTL => call(221, [n, a, b, 0, 0, 0]),
        ops::POLL => call(168, [a, b, n, 0, 0, 0]),
        // The dispatcher also makes sockets that never leave the phone's own
        // programs, and asks nobody for those: a native app has no use for them.
        ops::SOCKET => match n as u32 {
            ops::IPV4 | ops::IPV6 => call(281, [n, a, 0, 0, 0, 0]),
            _ => Entry::Answer(EINVAL),
        },
        ops::BIND => call(282, [n, a, LENGTH, 0, 0, 0]),
        ops::CONNECT => call(283, [n, a, LENGTH, 0, 0, 0]),
        ops::LISTEN => call(284, [n, a, 0, 0, 0, 0]),
        ops::ACCEPT => call(285, [n, a, room(a), 0, 0, 0]),
        ops::LOCAL => call(286, [n, a, room(a), 0, 0, 0]),
        ops::PEER => call(287, [n, a, room(a), 0, 0, 0]),
        ops::SEND => call(290, [n, a, b, 0, c, LENGTH]),
        ops::RECEIVE => call(292, [n, a, b, 0, c, room(c)]),
        ops::SHUTDOWN => call(293, [n, a, 0, 0, 0, 0]),
        // Of the socket's own options (level 1), these two.
        ops::PATIENCE => call(294, [n, 1, 66, a, 16, 0]),
        ops::FAILURE => call(295, [n, 1, 4, a, 0, 0]),
        _ => Entry::Answer(ENOSYS),
    }
}

/// The bytes of a socket's address, and where in one its room is said.
const LENGTH: Word = ops::ADDRESS_LENGTH as Word;
fn room(address: Word) -> Word {
    if address == 0 { 0 } else { address.wrapping_add(LENGTH) }
}

/// The 16 message words of `entry`'s call as a fault would have brought them:
/// its arguments, and `PC` where the thread's would be.
pub fn message(wide: &[Word; 6]) -> [Word; 16] {
    let mut m = [0; 16];
    m[..6].copy_from_slice(wide);
    m[8] = PC;
    m
}

/// The two words that answer a native call: `mrs` is what the runtime would
/// answer a fault with, and the rest as `enter64::widen` takes it.
pub fn answer(wide: &[Word; 16], shown: &[u32; 16], mrs: &[u32], result: Option<(u32, u64)>) -> [Word; 2] {
    let mut out = [0; 16];
    let n = widen(true, wide, shown, mrs, result, &mut out);
    let served = n > 8 && mrs[8] != shown[8];
    if served { [out[0], 0] } else { [0, 1] }
}
