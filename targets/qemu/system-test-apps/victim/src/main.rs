//! Keeps private files under its own name in /data, for the policy probe
//! (targets/qemu/test_system.py) to fail to see. No manifest: its own /data,
//! the screen and touch.
#[cfg(target_os = "hermit")]
extern crate violet_native as _;

use std::fs::{File, OpenOptions};
use std::io::Write;

fn main() {
    for (path, secret) in [("/data/victim", "secret\n"), ("/data/victim.keys", "api-key\n")] {
        let mut file = File::create(path).unwrap();
        file.write_all(secret.as_bytes()).unwrap();
        file.sync_all().unwrap();
    }
    println!("victim: wrote /data/victim and /data/victim.keys");
    OpenOptions::new().write(true).open("/dev/violet/sys").unwrap().write_all(b"home\n").unwrap();
}
