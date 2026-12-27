//! What the hardware and the kernel must stop, for `make test-system`
//! (targets/qemu/test_system.py).
//!
//! Every launch first makes the calls that must be refused without harm
//! (writable and executable memory, data turned into code, calls that write
//! where the app may not) and prints where its parts are. Then it does one
//! thing that must end it, a different one each launch (counted in
//! /tmp/wxprobe.n). The launch after the last does nothing fatal and exits 0.
#[cfg(target_os = "hermit")]
mod probe;

fn main() {
    #[cfg(target_os = "hermit")]
    probe::run();
}
