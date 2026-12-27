//! The capability policy from inside an app (targets/qemu/test_system.py).
//! No manifest, so it may use only its own /data, the screen, touch and the
//! unprivileged /dev/violet/sys commands. Each check prints a line; any
//! "policy: FAIL" fails the test.
#[cfg(target_os = "hermit")]
mod probe;

fn main() {
    #[cfg(target_os = "hermit")]
    probe::run();
}
