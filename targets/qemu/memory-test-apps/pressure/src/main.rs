//! Allocates past the free pool in front, so the runtime must close `cache` behind it.
#[cfg(target_os = "hermit")]
extern crate violet_native as _;

use std::io::{Read, Write};

fn command(line: &str) -> String {
    let mut system = std::fs::OpenOptions::new().read(true).write(true).open("/dev/violet/sys").unwrap();
    system.write_all(line.as_bytes()).unwrap();
    let mut answer = vec![0; 4096];
    let n = system.read(&mut answer).unwrap();
    String::from_utf8_lossy(&answer[..n]).into_owned()
}

fn main() {
    let report = command("memory\n");
    let free_kib: usize = report.split_whitespace().next().and_then(|w| w.strip_prefix("free=")).and_then(|n| n.parse().ok()).expect(&report);
    assert!(free_kib >= 32 * 1024 && report.contains(" cache="), "{report}");
    println!("memory test: allocating past the free pool");
    let mut allocation = vec![0u8; (free_kib + 8192) * 1024];
    for page in allocation.chunks_mut(4096) {
        page[0] = 1;
    }
    std::hint::black_box(&mut allocation);
    let running = command("running\n");
    let running: Vec<&str> = running.split_whitespace().collect();
    assert!(!running.contains(&"/apps/cache") && running.contains(&"/apps/home"), "{running:?}");
    println!("memory test: foreground allocation survived");
}
