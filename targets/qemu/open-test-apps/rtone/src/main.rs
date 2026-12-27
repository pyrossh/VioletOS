//! Synthesizes a short chord and streams it to /dev/violet/audio.
#[cfg(target_os = "hermit")]
extern crate violet_native as _;

use std::io::Write;
use std::time::{Duration, Instant};

const RATE: usize = 48000;

fn main() {
    let mut audio = std::fs::OpenOptions::new().write(true).open("/dev/violet/audio").unwrap();
    let frames = RATE / 2; // half a second: A major
    let mut pcm = Vec::with_capacity(frames * 4);
    for n in 0..frames {
        let t = n as f64 / RATE as f64;
        let v = [440.0, 554.37, 659.25].iter().map(|f| (std::f64::consts::TAU * f * t).sin()).sum::<f64>() / 3.0;
        let s = (v * 12000.0 * ((frames - n) as f64 / 2400.0).min(1.0)) as i16;
        for _ in 0..2 {
            pcm.extend_from_slice(&s.to_le_bytes());
        }
    }
    let start = Instant::now();
    for chunk in pcm.chunks(16384) {
        audio.write_all(chunk).unwrap();
    }
    println!("rtone: queued {frames} frames in {:.2} s", start.elapsed().as_secs_f32());
    std::thread::sleep(Duration::from_millis(600));
    println!("rtone done");
}
