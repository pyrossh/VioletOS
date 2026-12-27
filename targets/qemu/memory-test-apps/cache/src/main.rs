//! Holds 64 MiB in the background, for test_memory.py's reclaim.
#[cfg(target_os = "hermit")]
extern crate violet_native as _;

use std::io::Write;

fn main() {
    let mut cache = vec![0u8; 64 << 20];
    for page in cache.chunks_mut(65536) {
        page[0] = 1;
    }
    std::hint::black_box(&mut cache);
    println!("memory test: cache resident");
    std::fs::OpenOptions::new().write(true).open("/dev/violet/sys").unwrap().write_all(b"home\n").unwrap();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}
