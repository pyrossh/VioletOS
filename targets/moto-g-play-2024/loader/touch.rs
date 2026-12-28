//! The touch controller (Chipone ICNL9916C) forgets its program whenever it loses power: the
//! loader resets it and gives it the program over SPI, and the supervisor finds it running
//! (touch.rs). Without it the phone still starts.
use super::console::{line, say};
use super::machine::{change, get, put, wait_us};

const SPI: usize = 0x04a8_0000;
const CLOCKS: usize = 0x0141_f000;
const CLOCKS_ON: usize = 0x0147_900c;
/// Pins: what each does, and 4 bytes further what it is.
const PINS: usize = 0x0050_0000;
const RESET: usize = PINS + 86 * 4096;
const TOUCHED: usize = PINS + 80 * 4096;

/// Send, receive, or both at once.
fn transfer(out: &[u8], into: &mut [u8]) -> bool {
    put(SPI + 0x250, 0); // the one chip
    put(SPI + 0x618, !0);
    for (at, bytes) in [(0x26c, out.len()), (0x270, into.len())] {
        if bytes != 0 {
            put(SPI + at, bytes as u32);
        }
    }
    put(SPI + 0x25c, 0);
    put(SPI + 0x600, (!out.is_empty() as u32 | (!into.is_empty() as u32) << 1) << 27);
    let (mut sent, mut got) = (0, 0);
    for _ in 0..200_000 {
        while sent < out.len() && get(SPI + 0x800) & 0x0fff_ffff < 14 {
            put(SPI + 0x700, out[sent] as u32);
            sent += 1;
        }
        let mut take = || {
            while got < into.len() && get(SPI + 0x804) & 0x01ff_ffff != 0 {
                into[got] = get(SPI + 0x780) as u8;
                got += 1;
            }
        };
        take();
        let events = get(SPI + 0x610);
        if events & 1 != 0 && sent == out.len() {
            take(); // what came between the two
            if got == into.len() {
                put(SPI + 0x618, events);
                return true;
            }
        }
    }
    put(SPI + 0x604, 1);
    wait_us(500);
    put(SPI + 0x618, !0);
    false
}

/// Four bytes of its memory while it runs no program; 0 if it does not answer.
fn read(address: u32) -> u32 {
    let mut out = [0; 9];
    out[..4].copy_from_slice(&(0x6100_0000 | address).to_be_bytes());
    let mut into = [0; 9];
    if transfer(&out, &mut into) {
        u32::from_le_bytes([into[5], into[6], into[7], into[8]])
    } else {
        0
    }
}
fn write(address: u32, bytes: &[u8]) -> bool {
    let mut out = [0; 4 + 256];
    out[..4].copy_from_slice(&(0x6000_0000 | address).to_be_bytes());
    out[4..4 + bytes.len()].copy_from_slice(bytes);
    transfer(&out[..4 + bytes.len()], &mut [])
}

fn sum16(data: &[u8]) -> u16 {
    data.iter().fold(0, |sum, &b| (0..8).fold(sum ^ (b as u16) << 8, |s, _| s << 1 ^ if s >> 15 != 0 { 0x8005 } else { 0 }))
}
fn sum32(data: &[u8]) -> u32 {
    data.iter().fold(0, |sum, &b| (0..8).fold(sum ^ (b as u32) << 24, |s, _| s << 1 ^ if s >> 31 != 0 { 0x04c1_1db7 } else { 0 }))
}
/// Ask the running program for a value of up to four bytes: it, and bit 32 if it came whole.
fn ask(command: u16, bytes: usize) -> u64 {
    let mut out = [0; 7];
    out[0] = 0xf1;
    out[1..3].copy_from_slice(&command.to_le_bytes());
    out[3] = bytes as u8;
    let sum = sum16(&out[..5]);
    out[5..].copy_from_slice(&sum.to_le_bytes());
    let mut all = [0; 9];
    let into = &mut all[..bytes + 5];
    let sent = transfer(&out, &mut []);
    if sent {
        wait_us(150);
    }
    if !sent || !transfer(&[], into) {
        return 0;
    }
    let good = into[bytes..].starts_with(&[0]) && into[bytes + 3..] == sum16(&into[..bytes + 3]).to_le_bytes();
    (0..bytes).rev().fold(0, |v, i| v << 8 | into[i] as u64) | (good as u64) << 32
}

/// Give it its program.
pub fn start(program: &[u8]) {
    change(CLOCKS_ON, 0x7c0, 0x7c0);
    put(CLOCKS + 0x14c, 0); // 19.2 MHz
    put(CLOCKS + 0x148, 1);
    let settled = |at: usize, bit: u32| (0..100_000).any(|_| get(at) & bit == 0);
    settled(CLOCKS + 0x148, 1);
    [0x4, 0x8, 0xc, 0x14, 0x144].into_iter().for_each(|at| _ = settled(CLOCKS + at, 1 << 31));
    (0..4).for_each(|pin| put(PINS + pin * 4096, 0x84));
    put(TOUCHED, 3);

    put(RESET, 0x2c0);
    [(2, 1000), (0, 10_000), (2, 50_000)].into_iter().for_each(|(level, us)| {
        put(RESET + 4, level);
        wait_us(us);
    });

    let kind = get(SPI + 0x68);
    line("touch: geni_fwrev ", kind as u64);
    if kind >> 8 & 0xff != 1 {
        return; // the engine is not an SPI one
    }
    let sampling = get(SPI + 0x2b0);
    line("touch: r2b0_init  ", sampling as u64);
    line("touch: r2b4_init  ", get(SPI + 0x2b4) as u64);
    change(SPI + 0x28, 0x7f, 0x7f);
    // Bytes, one at a time through its queues, at 2.4 MHz.
    for (at, v) in [
        (0x24, 0x7f), (0x20, 1), (0xe18, 0), (0x258, 0), (0x7c, 0), (0x48, 1 | 8 << 4), (0x22c, 0), (0x24c, 0), (0x254, 0), (0x268, 4), (0x260, 0xff), (0x264, 0),
        (0x284, 0xff), (0x288, 0), (0x274, 0), (0x278, 0), (0x614, 0),
    ] {
        put(SPI + at, v);
    }
    // It answers to one of the four ways of sampling, on every phone so far to the first.
    let ways = [(0, 0, 0, "touch: hwid_m0_0  "), (1, 4, 1, "touch: hwid_m3_1  "), (0, 0, 1, "touch: hwid_m0_1  "), (1, 4, 0, "touch: hwid_m3_0  ")];
    let answers = ways.iter().enumerate().any(|(i, &(phase, idle, delay, what))| {
        put(SPI + 0x224, phase);
        put(SPI + 0x230, idle);
        put(SPI + 0x2b0, sampling);
        put(SPI + 0x2b4, delay);
        if i == 0 {
            put(SPI + 0x84, 1);
        }
        transfer(&[0xcc, 0x33, 0x55, 0x5a], &mut []);
        wait_us(5000);
        let id = read(0x3_0000);
        line(what, id as u64);
        id & 0x00ff_fff0 == 0x0099_c160
    });
    if !answers {
        say("touch: HWID not matched cleanly\n");
        return;
    }

    line("touch: fw_len     ", program.len() as u64);
    if !(0x200..=96 << 10).contains(&program.len()) {
        return;
    }
    for (i, part) in program.chunks(256).enumerate() {
        if !write(256 * i as u32, part) {
            line("touch: sram_err   ", 256 * i as u64);
            return;
        }
        wait_us(40);
    }
    line("touch: sram0_vfy  ", read(0) as u64);
    let sum = sum32(program);
    line("touch: fw_crc32   ", sum as u64);
    for (at, v) in [(0x1_fff0, 0xcc33_555a), (0x1_fff8, sum), (0x1_fffc, program.len() as u32)] {
        write(at, &v.to_le_bytes());
    }
    write(0x3_0010, &[3]); // start what is in its memory
    wait_us(50_000);

    line("touch: tcs_fwid   ", ask(0x4003, 2));
    line("touch: tcs_fwver  ", ask(0x4005, 2));
    let size = ask(0x4007, 4);
    line("touch: tcs_res    ", size >> 32 << 32 | (size & 0xffff) << 16 | size >> 16 & 0xffff);
    line("touch: gpio80_run ", get(TOUCHED + 4) as u64);
}
