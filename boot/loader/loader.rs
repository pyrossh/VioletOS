//! The Moto G Pure's loader, after its entry (loader64.S): it checks the phone and the memory it
//! was handed (handoff.rs) and the signatures of what it is about to start (verified.rs), keeps the
//! boot history, puts everything where it belongs, tells the services what it saw, and starts the
//! kernel. targets/moto-g-pure/build64.py links it.
//!
//! It runs at EL1 with the MMU and the data cache off, so every access must be aligned, and under
//! the watchdog LK armed, which it serves between bounded copies. A fault, and so a panic, resets
//! the phone; a refusal stops, and the watchdog ends the try.
#![no_std]
#![allow(static_mut_refs)]

use core::arch::asm;
use core::ptr::addr_of;

mod device_tree;
mod handoff;
mod verified_entry;
#[path = "../../targets/moto-g-pure/memory.rs"]
mod memory;
#[path = "../../services/storage/journal.rs"]
mod journal;
#[path = "../../targets/moto-g-pure/emmc.rs"]
#[allow(dead_code)]
mod emmc;
use emmc::PackageDisk as Disk;
#[path = "../../system/package-manager/catalog_volume.rs"]
#[allow(dead_code)]
mod catalog_volume;
#[cfg(fastboot_at)]
mod fastboot;

extern "C" {
    // What the image carries (build64.py payload.S, loader64.S), each with its end.
    static kernel: u8;
    static kernel_end: u8;
    static root: u8;
    static root_end: u8;
    static radio_firmware: u8;
    static radio_firmware_end: u8;
    static boot_manifest: u8;
    static boot_manifest_end: u8;
    static trampoline64: u8;
    static trampoline64_end: u8;
    static boot_tables: u8;
    static boot_tables_end: u8;
    // Where it goes: the addresses of these are the numbers build64.py linked.
    static KERNEL_STAGE: u8;
    static ROOT_PA: u8;
    static ROOT_BYTES: u8;
    static TABLES_PA: u8;
    /// CurrentEL as LK entered.
    static entry_el: u32;
}
/// The trampoline runs from here (loader64.S).
const TRAMPOLINE: usize = 0x4300_0000;
/// The bytes of what is between two labels.
macro_rules! linked {
    ($from:ident, $to:ident) => {
        // SAFETY: the linker put one after the other, and nothing writes there.
        unsafe { core::slice::from_raw_parts(addr_of!($from), addr_of!($to) as usize - addr_of!($from) as usize) }
    };
}

fn get(at: usize) -> u32 {
    // SAFETY: a register or a word of RAM that the loader owns; the MMU is off.
    unsafe { (at as *const u32).read_volatile() }
}
fn put(at: usize, value: u32) {
    unsafe { (at as *mut u32).write_volatile(value) }
}
fn put_all(at: usize, words: &[u32]) {
    words.iter().enumerate().for_each(|(i, &word)| put(at + 4 * i, word));
}
fn get_all<const N: usize>(at: usize) -> [u32; N] {
    core::array::from_fn(|i| get(at + 4 * i))
}
fn barrier() {
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) }
}

/// The clock, for the eMMC driver as well.
#[no_mangle]
static mut ticks_per_ms: u32 = 0;
#[no_mangle]
extern "C" fn ticks() -> u32 {
    let count: u64;
    unsafe { asm!("isb", "mrs {}, cntpct_el0", out(reg) count, options(nostack, preserves_flags)) };
    count as u32
}
/// Serve the watchdog, if LK left it on; its time stays as LK set it.
fn alive() {
    if get(0x1000_7000) & 1 != 0 {
        put(0x1000_7008, 0x1971);
    }
}

/// Write `bytes` at `to`, words at a time: zeros, or what is at `from`. The first `bytes` of a page.
fn stage(to: usize, from: Option<usize>, bytes: usize) {
    for at in (0..bytes & !3).step_by(4) {
        if at % 0x4000 == 0 {
            alive();
        }
        put(to + at, from.map_or(0, |from| get(from + at)));
    }
    for at in bytes & !3..bytes {
        // SAFETY: as in `get` and `put`.
        unsafe { ((to + at) as *mut u8).write_volatile(from.map_or(0, |from| ((from + at) as *const u8).read_volatile())) };
    }
}
fn stage_part(to: usize, part: &[u8]) {
    stage(to, Some(part.as_ptr() as usize), part.len());
}

// ---- The boot history (targets/moto-g-pure/README.md) ----

/// Write the stage this boot has come to. The last one of the boot before, or None if the history
/// cannot be read.
fn record(stage: u8) -> Option<u8> {
    emmc::Disk::open_checked().ok()?.boot_record(stage).ok()
}
/// The eMMC's clock, as LK had it, before the history is opened.
fn disk_clock() {
    put(0x1000_108c, 1 << 2);
    put(0x1000_10c4, 1 << 9);
    barrier();
}
/// Nothing is started: the next boot reports the reason over USB.
fn refuse(reason: u8) {
    disk_clock();
    record(reason);
}
/// "LAST" and the stage the boot before ended at, large, before any app or USB starts.
fn show_last(stage: u8) {
    const LETTERS: [[u8; 5]; 4] = [[4, 4, 4, 4, 7], [2, 5, 7, 5, 5], [7, 4, 7, 1, 7], [7, 2, 2, 2, 2]];
    /// Which of the seven segments a digit has: the top, then clockwise, the middle last.
    const DIGITS: [u8; 7] = [0x3f, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d];
    let segments = DIGITS[stage as usize % 7];
    for y in 0..58 {
        for x in 0..212 {
            let mut on = false;
            if x < 144 && (8..48).contains(&y) && x % 36 < 24 {
                on = LETTERS[x / 36][(y - 8) / 8] & 4 >> (x % 36 / 8) != 0;
            }
            if (158..192).contains(&x) && (5..54).contains(&y) {
                let (a, b) = (x - 158, y - 5);
                let across = match b { 0..5 => 1, 44.. => 8, 22..27 => 64, _ => 0 };
                let down = match (a, b < 24) { (0..5, true) => 32, (0..5, false) => 16, (29.., true) => 2, (29.., false) => 4, _ => 0 };
                let inside = if (5..29).contains(&a) { across } else { 0 } | if (5..44).contains(&b) { down } else { 0 };
                on = segments & inside != 0;
            }
            put(memory::FRAMEBUFFER.0 as usize + 4 * ((240 + y) * 720 + 64 + x), if on { 0xffff_ffff } else { 0xff10_1010 });
        }
    }
    barrier();
}

/// Verified boot: nothing is copied or started unless the boot manifest, signed by a key pinned in
/// this loader, matches the kernel, the root task and, when it covers them, the open apps' image:
/// the ramdisk, where LK put it. LK hands over no rollback floor, so there is none here (version 0
/// is still refused). No console: a refusal is a red band and boot stage 90 + the reason.
fn verified(apps: (u32, u32)) -> Result<u32, u32> {
    // SAFETY: `handoff::check` found no reservation there, and it lies in the phone's RAM.
    let apps = unsafe { core::slice::from_raw_parts(apps.0 as usize as *const u8, apps.1.saturating_sub(apps.0) as usize) };
    alive();
    let verdict = verified_entry::verified_boot(linked!(boot_manifest, boot_manifest_end), linked!(kernel, kernel_end), linked!(root, root_end), apps, [0; 3]);
    alive();
    if verdict.is_err() {
        (32 * 720..64 * 720).for_each(|pixel| put(memory::FRAMEBUFFER.0 as usize + 4 * pixel, 0xffff_0000));
    }
    verdict
}

/// The stage a bring-up image stops at (fastboot.rs); others go on.
fn come_to(stage: u32) {
    #[cfg(fastboot_at)]
    fastboot::at(stage);
    let _ = stage;
}

/// A device tree in memory: Linux's protocol has it in x0.
unsafe fn device_tree(at: usize) -> Result<&'static [u8], u8> {
    if at < memory::START.end() as usize || at > 0x7f00_0000 || at % 8 != 0 {
        return Err(1);
    }
    let bytes = |n| core::slice::from_raw_parts(at as *const u8, n);
    match device_tree::size(bytes(8), usize::MAX) {
        Some(n @ ..=0x10_0000) => Ok(bytes(n)),
        Some(_) => Err(2),
        None => Err(1),
    }
}

/// Called once, by loader64.S. It returns only if nothing may start.
#[no_mangle]
unsafe extern "C" fn prepare(mut at: usize) {
    let hz: u64;
    asm!("mrs {}, cntfrq_el0", out(reg) hz, options(nomem, nostack, preserves_flags));
    ticks_per_ms = (hz / 1000) as u32;
    come_to(1);
    // Should LK's 64-bit path leave it elsewhere: the boot header's tags_addr is where it loads it.
    let elsewhere = at % 4 != 0 || get(at) != 0xd00d_feedu32.swap_bytes();
    if elsewhere {
        at = 0x4788_0000;
    }
    let phone = match device_tree(at).and_then(handoff::check) {
        Ok(phone) => phone,
        Err(check) => return refuse(40 + check + if elsewhere { 20 } else { 0 }),
    };
    come_to(2);
    let version = match verified(phone.apps) {
        Ok(version) => version,
        Err(why) => return refuse(90 + why as u8),
    };
    disk_clock();
    alive();
    // This loader's stages are 21 to 23; the boot that follows says which was the last.
    let last = record(21);
    come_to(3);
    if let Some(stage @ 1..=5) = last {
        // To be read even while the phone restarts again and again.
        show_last(stage);
        let start = ticks();
        while ticks().wrapping_sub(start) < 8000 * ticks_per_ms {
            alive();
        }
    }

    // The Wi-Fi firmware for Radio, in memory cleared for it; but what earlier boots left near its
    // end is kept: how far a sleep that ended in a reset came (kernel/sel4/aarch64/power_invoke.h;
    // the DRAM keeps it through the watchdog's reset), and where every thread stood when the last
    // boot ended (watch.rs), which becomes the boot before's.
    let firmware = linked!(radio_firmware, radio_firmware_end);
    if firmware.len() > 0x1f_fe00 {
        return;
    }
    let crumbs: [u32; 32] = get_all(0x43ff_fa00);
    let watch: [[u32; 128]; 2] = [get_all(0x43ff_e000), get_all(0x43ff_e400)];
    stage(0x43e0_0000, None, 0x20_0000);
    stage_part(0x43e0_0000, firmware);
    if firmware.len() <= 0x1f_fa00 {
        put_all(0x43ff_fa00, &crumbs);
    }
    if firmware.len() <= 0x1f_e000 {
        put_all(0x43ff_e200, &watch[0]);
        put_all(0x43ff_e600, &watch[1]);
    }

    // What the services are told (supervisor.rs `handoff`, services/usb-diagnostics).
    if firmware.len() <= 0x1f_f800 {
        put_all(0x43ff_f800, phone.reserved.words());
    }
    put_all(0x43ff_ff60, &phone.devinfo());
    put_all(0x43ff_ff50, &phone.serial());
    put_all(0x43ff_fe00, &phone.i2c());
    put_all(0x43ff_fb00, &phone.dram());
    put(0x43ff_fff8, phone.radio());
    // "PAN" and the panel, so that Touch can tell the first one from no word at all.
    put(0x43ff_fff0, 0x5041_4e00 | phone.panel);
    match last {
        // Why the history cannot be read.
        None => {
            let why: &[u8] = emmc::Disk::open_checked().err().unwrap_or(b"OK");
            let letter = |i| why.get(i).copied().unwrap_or(0);
            put_all(0x43ff_ffc0, &[0, 4, 8, 12].map(|i| u32::from_le_bytes([letter(i), letter(i + 1), letter(i + 2), letter(i + 3)])));
        }
        Some(_) => _ = record(22),
    }
    put(0x43ff_fff4, last.map_or(u32::MAX, u32::from));

    // The open apps' file system image, and "OPEN" for the supervisor if all their memory is free.
    let (apps, end) = phone.apps;
    put(0x43ff_ffec, 0);
    let in_the_way = phone.in_open.map_or([0; 2], |r| [r.0 as u32, r.1 as u32]);
    put_all(0x43ff_ffd8, &[end, apps, in_the_way[1], in_the_way[0]]);
    if phone.in_open.is_none() && end > apps && end - apps <= 0x600_0000 {
        stage(memory::OPEN.0 as usize, Some(apps as usize), (end - apps).next_multiple_of(4) as usize);
        put(0x43ff_ffe8, end - apps);
        put(0x43ff_ffec, u32::from_le_bytes(*b"OPEN"));
    }
    put(0x43ff_ffd4, if phone.camera_free { u32::from_le_bytes(*b"CAMM") } else { 0 });
    put(0x43ff_ffac, if phone.storage_free { u32::from_le_bytes(*b"SDMA") } else { 0 });
    // "ISAR" and what the processor can do, which user level cannot read: Storage encrypts with its
    // AES instructions if it has them (services/storage/crypt/aes.rs).
    let isar: u64;
    asm!("mrs {}, id_aa64isar0_el1", out(reg) isar, options(nomem, nostack, preserves_flags));
    put_all(0x43ff_ffa4, &[u32::from_le_bytes(*b"ISAR"), isar as u32]);
    // "POOL" and the free pieces. The first and the last lie in the open apps' memory.
    put_all(0x43ff_ffb0, &[u32::from_le_bytes(*b"POOL"), if phone.in_open.is_none() { phone.pool_free } else { 0 }]);
    // "EL" and the level LK entered at; "SL" and the slot; "VB" and the version that was accepted.
    put(0x43ff_ffd0, 0x454c_0000 | if elsewhere { 0x100 } else { 0 } | entry_el >> 2);
    put_all(0x43ff_ffb8, &[phone.slot(), 0x5642_0000 | version & 0xffff]);
    put(0x43df_fffc, catalog_volume::volume_load(0x43c0_0000 as *mut u8));
    // The USB controller's clocks, as LK had them, for Diagnostics.
    put(0x1000_0098, 1 << 23 | 1 << 16);
    put(0x1000_0094, 1 << 16);
    put(0x1000_0004, 1 << 22);
    put(0x1000_1084, 1 << 8);
    barrier();

    // The kernel is staged: the trampoline moves it into place, over this image. LK's picture stays.
    stage_part(addr_of!(KERNEL_STAGE) as usize, linked!(kernel, kernel_end));
    stage(addr_of!(ROOT_PA) as usize, None, addr_of!(ROOT_BYTES) as usize);
    stage_part(addr_of!(ROOT_PA) as usize, linked!(root, root_end));
    stage_part(TRAMPOLINE, linked!(trampoline64, trampoline64_end));
    stage_part(addr_of!(TABLES_PA) as usize, linked!(boot_tables, boot_tables_end));
    if last.is_some() {
        record(23);
    }
    alive();
    come_to(4);
    core::mem::transmute::<usize, extern "C" fn() -> !>(TRAMPOLINE)()
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { asm!("udf #1", options(noreturn)) }
}
