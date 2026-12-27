//! What an app asks VioletOS for, and the message that carries it.
//!
//! An app is a Rust program that calls the Open Runtime with an ordinary
//! seL4_Call on its thread's own endpoint capability. This file is the whole
//! protocol. The runtime's side is ../open/syscall.rs and the app's is
//! apps/lib/native; both include this file, so the two cannot disagree.
//!
//! The message: label `LABEL` and four words, which is what fits in registers
//! (an app's thread has no IPC buffer).
//!   word 0: the operation in its low half, argument `n` in its high half
//!   words 1 to 3: arguments `a`, `b`, `c`
//! The answer: two words.
//!   word 0: the result; -4095..-1 is an error, by its number
//!   word 1: 1 if the call was not served and must be made again (the app was
//!           frozen meanwhile, or the user was being asked), else 0
//!
//! An address or a length is a whole 64-bit word. Paths end in a zero byte.

/// The message's label: none that the kernel gives a fault.
pub const LABEL: u32 = 0x200;
/// The capability a thread calls on is its number in the app plus one, and a
/// program starts as its thread 0.
pub const MAIN_ENDPOINT: u64 = 1;

/// What a program finds on its stack as it starts (system/procmgr/procmgr.rs
/// `load_finish`), 64-bit words: how many arguments, a pointer to each and a
/// 0; a pointer to each NAME=VALUE setting and a 0; then pairs of one of these
/// and its value, up to START_END.
pub const START_END: u64 = 0;
/// Where the program's own ELF program headers are, and how many.
pub const START_HEADERS: u64 = 3;
pub const START_HEADER_COUNT: u64 = 5;
/// Where the clock page is (clock.rs).
pub const START_CLOCK: u64 = 33;

/// End the program: `n` status.
pub const EXIT: u32 = 1;
/// End this thread; the word given to SPAWN is then cleared and woken.
pub const THREAD_EXIT: u32 = 2;
/// Start a thread: `a` entry, `b` stack pointer, `c` the word to clear when it
/// ends. It starts with the stack pointer in x0 and its endpoint in x1.
/// Answers its id.
pub const SPAWN: u32 = 3;
/// Wait while the 32-bit word at `a` is `n`, at most `b` nanoseconds
/// (`FOREVER`: no limit).
pub const FUTEX_WAIT: u32 = 4;
/// Wake at most `n` threads that wait on the word at `a`.
pub const FUTEX_WAKE: u32 = 5;
pub const YIELD: u32 = 6;
/// Sleep `a` nanoseconds.
pub const SLEEP: u32 = 7;
/// Answers how many threads of the app in front run side by side
/// (runtime/open/cores.rs `abreast`): no more than that are worth starting for speed.
pub const CORES: u32 = 8;
/// Answers this program's process id.
pub const PID: u32 = 9;
/// `b` random bytes at most to `a`; answers how many.
pub const RANDOM: u32 = 10;

/// Map `a` bytes with protection `b` (the PROT_ bits in the low half, a MAP_
/// kind in the high half), of file `n` from byte `c` unless it is
/// MAP_MEMORY. Answers the address.
pub const MAP: u32 = 16;
/// Unmap `b` bytes at `a`.
pub const UNMAP: u32 = 17;
/// Give `b` bytes at `a` protection `n`.
pub const PROTECT: u32 = 18;

/// Open path `a` with flags `n` (the OPEN_ bits). Answers a descriptor.
pub const OPEN: u32 = 32;
pub const CLOSE: u32 = 33;
/// Read at most `b` bytes of `n` to `a`.
pub const READ: u32 = 34;
/// Write at most `b` bytes at `a` to `n`.
pub const WRITE: u32 = 35;
/// The same with `b` pairs of (address, length) at `a`.
pub const READV: u32 = 36;
pub const WRITEV: u32 = 37;
/// Move `n`'s position by `a`, from `b`: 0 its start, 1 here, 2 its end.
pub const SEEK: u32 = 38;
/// The `STAT_BYTES` of path `a`, or of descriptor `n`, to `b`.
pub const STAT: u32 = 39;
pub const FSTAT: u32 = 40;
/// Entries of directory `n` to `a`, at most `b` bytes (the ENTRY_ layout
/// below); 0 after the last.
pub const LIST: u32 = 41;
pub const MKDIR: u32 = 42;
pub const RMDIR: u32 = 43;
pub const UNLINK: u32 = 44;
/// Give path `a` the name `b`, replacing what had it.
pub const RENAME: u32 = 45;
/// Make file `n` `a` bytes long.
pub const TRUNCATE: u32 = 46;
/// Until what was written to `n` is stored.
pub const SYNC: u32 = 47;
pub const DUP: u32 = 48;
/// A device's own request `a` with `b`, on `n`.
pub const IOCTL: u32 = 49;
/// Descriptor `n`'s flags: request `a` with `b`.
pub const FCNTL: u32 = 50;
/// Wait on `b` (descriptor, events, returned events) entries at `a`, at most
/// `n` milliseconds (-1: no limit).
pub const POLL: u32 = 51;

/// Sockets. An address in memory is `ADDRESS_BYTES`: its family (2 bytes) and,
/// most significant byte first, its port (2); an IPv4 address (4), or a word
/// that means nothing (4) and an IPv6 address (16); and at `ADDRESS_LENGTH`
/// how many of the bytes before it there is room for (4).
///
/// Make a socket of family `n` and kind `a`, which may have OPEN_NONBLOCK.
pub const SOCKET: u32 = 64;
/// Give `n` the address at `a`.
pub const BIND: u32 = 65;
/// Connect `n` to the address at `a`.
pub const CONNECT: u32 = 66;
/// Let others connect to `n`.
pub const LISTEN: u32 = 67;
/// A descriptor for the next that connected to `n`; its address to `a`.
pub const ACCEPT: u32 = 68;
/// The address of `n` itself, and of what it is connected to, to `a`.
pub const LOCAL: u32 = 69;
pub const PEER: u32 = 70;
/// Send `b` bytes at `a` on `n`, to the address at `c` (0: its peer).
pub const SEND: u32 = 71;
/// Receive at most `b` bytes on `n` to `a`, and who sent them to `c` (0: nowhere).
pub const RECEIVE: u32 = 72;
/// No more is received (`a` 0), sent (1), or either (2) on `n`.
pub const SHUTDOWN: u32 = 73;
/// How long a receive on `n` waits: seconds and microseconds, two 64-bit words
/// at `a`; both zero is for ever.
pub const PATIENCE: u32 = 74;
/// Why `n` could not connect, or 0, to the 32-bit word at `a`.
pub const FAILURE: u32 = 75;

pub const IPV4: u32 = 2;
pub const IPV6: u32 = 10;
pub const STREAM: u32 = 1;
pub const DATAGRAMS: u32 = 2;
pub const ADDRESS_LENGTH: usize = 28;
pub const ADDRESS_BYTES: usize = 32;

/// FUTEX_WAIT's time when there is no limit.
pub const FOREVER: u64 = u64::MAX;

pub const PROT_READ: u32 = 1;
pub const PROT_WRITE: u32 = 2;
/// Fresh zeroed memory, a file shared with whoever else maps it, a file's
/// bytes as this app's own copy.
pub const MAP_MEMORY: u32 = 0;
pub const MAP_SHARED: u32 = 1;
pub const MAP_COPY: u32 = 2;

pub const OPEN_WRITE: u32 = 1;
pub const OPEN_READ_WRITE: u32 = 2;
pub const OPEN_CREATE: u32 = 0o100;
pub const OPEN_NEW: u32 = 0o200;
pub const OPEN_EMPTY: u32 = 0o1000;
pub const OPEN_APPEND: u32 = 0o2000;
pub const OPEN_NONBLOCK: u32 = 0o4000;
pub const OPEN_DIRECTORY: u32 = 0o40000;

/// STAT's structure, and where its fields are: inode (8 bytes), mode (4),
/// size (8) and the time it was last changed (seconds, 8).
pub const STAT_BYTES: usize = 128;
pub const STAT_INODE: usize = 8;
pub const STAT_MODE: usize = 16;
pub const STAT_SIZE: usize = 48;
pub const STAT_MTIME: usize = 88;

/// One of LIST's entries, a multiple of 8 bytes long: where its own length (2
/// bytes), its kind (1) and its name are, the name ending in a zero byte. Each
/// of its first two words is its number in the folder.
pub const ENTRY_BYTES: usize = 16;
pub const ENTRY_KIND: usize = 18;
pub const ENTRY_NAME: usize = 19;
pub const ENTRY_FOLDER: u8 = 4;
pub const ENTRY_FILE: u8 = 8;
