//! Keeps private files under its own name in /data, for the policy probe
//! (targets/qemu/test_system.py) to fail to see. No manifest: its own /data,
//! the screen and touch.
use std::io::Write;

extern "C" {
    fn sync();
}

fn main() {
    std::fs::write("/data/victim", "secret\n").unwrap();
    std::fs::write("/data/victim.keys", "api-key\n").unwrap();
    unsafe { sync() };
    println!("victim: wrote /data/victim and /data/victim.keys");
    std::fs::OpenOptions::new().write(true).open("/dev/violet/sys").unwrap().write_all(b"home\n").unwrap();
}
