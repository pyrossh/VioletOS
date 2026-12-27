//! What a native VioletOS app stands on: an ordinary Rust program, with the
//! unmodified standard library, that runs on seL4 with no Linux under it.
//!
//! Rust's standard library already has a port that expects no particular
//! kernel, only some thirty C functions named `sys_*` (sys_read, sys_spawn2,
//! sys_futex_wait...): the one for the Hermit unikernel, `aarch64-unknown-hermit`.
//! This crate is those functions, over the Open Runtime's native calls
//! (runtime/arch/native_ops.rs), so the app is built for that target and
//! nothing in Rust has to be changed. Hermit itself is not used.
//!
//! - start.rs: from the first instruction to `main`: relocation, the main
//!   thread's thread-local storage, read-only RELRO.
//! - call.rs: one call to the Open Runtime.
//! - thread.rs: threads, and joining them.
//! - heap.rs: malloc.
//! - abi.rs: the `sys_*` functions.
//! - net.rs: those for sockets and names; wire.rs: their addresses and packets.
//! - os.rs: what the standard library has no name for (rename, a mapped
//!   screen), for lib/violet.
//!
//! On any other target (a preview or a test on the Mac) the crate is only the
//! numbers.
#![cfg_attr(target_os = "hermit", no_std)]

#[cfg(target_os = "hermit")]
mod abi;
/// The call itself, for the test programs that try what no app should.
#[cfg(target_os = "hermit")]
pub mod call;
#[cfg(target_os = "hermit")]
mod heap;
#[cfg(target_os = "hermit")]
mod net;
#[cfg(target_os = "hermit")]
mod start;
#[cfg(target_os = "hermit")]
mod thread;

/// What an app can ask for, by number.
#[path = "../../../../runtime/arch/native_ops.rs"]
pub mod ops;
#[cfg(any(target_os = "hermit", test))]
#[cfg_attr(test, allow(dead_code))]
mod wire;

#[cfg(target_os = "hermit")]
pub mod os;
