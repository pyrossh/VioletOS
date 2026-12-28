//! The apps (initfs.cpio) come with the boot image, or as the bootloader's ramdisk, and go to where
//! the supervisor maps them. The image knows the digest of its ramdisk (build.py): another one does
//! not start.
use super::bootconfig::split;
use super::caches;
use super::chosen::Chosen;
use super::console::{die, line};
use super::machine::memory;
use super::sha256::Sha256;
use core::ops::Range;

/// 96 MiB, also for what is only checked there (firmware.rs).
pub const APPS: Range<u64> = 0xd000_0000..0xd600_0000;

/// Behind the image's first words (head.S), written by build.py.
#[repr(C)]
pub struct Expected {
    magic: [u8; 8],
    /// None: the apps are in the image.
    bytes: u64,
    digest: [u8; 32],
}

/// Where it starts in there: at the end, or up to a page before it, by how a packed one begins.
fn find(all: &[u8], bytes: usize) -> Option<&[u8]> {
    let last = all.len().checked_sub(bytes)?;
    let starts = |from: &usize| {
        let d = &all[*from..];
        d.starts_with(b"VGZ1") && d.get(4..8).is_some_and(|n| (1..=bytes - 8).contains(&(u32::from_le_bytes([n[0], n[1], n[2], n[3]]) as usize)))
    };
    let from = (last.saturating_sub(4096)..=last).rev().find(starts).unwrap_or(last);
    Some(&all[from..from + bytes])
}

/// Bring the apps to their place, with a page of nothing behind them. Where that ends.
pub fn load(expected: &Expected, embedded: &[u8], chosen: Option<Chosen>) -> u64 {
    if expected.magic != *b"FGINITFS" {
        die("missing FGINITFS metadata");
    }
    let image = caches::image();
    let inside = !embedded.is_empty();
    let bytes = if inside { embedded.len() } else { expected.bytes as usize };
    if inside && expected.bytes != 0 {
        die("unexpected FGINITFS metadata with embedded initfs");
    }
    if !(8..=(APPS.end - APPS.start) as usize - 4096).contains(&bytes) {
        die(if inside { "invalid embedded initfs length" } else { "invalid FGINITFS length" });
    }
    let from = if inside {
        embedded.as_ptr_range().start as u64..embedded.as_ptr_range().end as u64
    } else {
        match chosen.and_then(|c| c.ramdisk(&image)) {
            Some(r) => r,
            None => die("missing /chosen initrd (check init_boot)"),
        }
    };
    let end = (APPS.start + bytes as u64 + 4096).next_multiple_of(64);
    let cached = [APPS.start..end, from.clone()];
    let mut used = from.end;
    let good = caches::with(&cached[..if inside { 1 } else { 2 }], &[], || {
        // SAFETY: the apps' own place, and what the bootloader read; the caches were made for both.
        let (to, all): (_, &[u8]) = unsafe { (memory(APPS.start, bytes + 4096), &*memory(from.start, (from.end - from.start) as usize)) };
        let source = if inside {
            Some(all)
        } else {
            let all = split(all).map_or(all, |(rest, _)| rest);
            used = from.start + all.len() as u64;
            find(all, bytes)
        };
        let Some(source) = source else { return false };
        let (to, rest) = to.split_at_mut(bytes);
        to.copy_from_slice(source);
        rest.fill(0);
        let mut sum = Sha256::new();
        sum.update(to);
        let good = inside || sum.finish() == expected.digest;
        if !good {
            to.fill(0);
        }
        good
    });
    if !good {
        line("loader: initrd0   ", from.start);
        line("loader: initrd1   ", from.end);
        line("loader: pay_end   ", used);
        line("loader: want_len  ", bytes as u64);
        die("initfs missing/corrupt in initrd (check init_boot)");
    }
    line("loader: initfs    ", bytes as u64);
    end
}
