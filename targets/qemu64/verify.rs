//! Verified boot for the system on QEMU (stack.py), as the handset's loader has it
//! (boot/loader/loader.rs). entry.S calls `verify64` with the MMU and caches on, after stage.S put
//! the kernel and the supervisor where they run and before either starts. They are checked in place
//! against the boot manifest linked beside this (tools/boot_manifest.py, signed by a key the
//! supervisor's build pins), and against the rollback floor the bootloader keeps, which
//! tools/run.py puts at FLOOR_PA. What is signed is the kernel's region and the root task's whole
//! window, its zeroed stack included.
#![no_std]

#[path = "../../boot/loader/verified_entry.rs"]
mod verified_entry;
use core::ptr::addr_of;

extern "C" {
    static boot_manifest: u8;
    static boot_manifest_end: u8;
    // Numbers, as the addresses of these (build.py `boot_image`).
    static UART_PA: u8;
    static FLOOR_PA: u8;
    static KERNEL_PA: u8;
    static KERNEL_END: u8;
    static ROOT_PA: u8;
    static ROOT_END: u8;
    /// The open apps' image, where run.py loads it, and the most a manifest may cover there.
    static APPS_PA: u8;
    static APPS_END: u8;
}
macro_rules! between {
    ($from:ident, $to:ident) => {
        // SAFETY: memory QEMU has, which nothing writes while this runs.
        unsafe { core::slice::from_raw_parts(addr_of!($from), addr_of!($to) as usize - addr_of!($from) as usize) }
    };
}

/// To QEMU's PL011. tools/boot_manifest.py `LOADER_MARKS` looks for the texts in the image.
fn say(what: &str, number: u32) {
    let send = |byte: u8| unsafe { (addr_of!(UART_PA) as *mut u32).write_volatile(byte as u32) };
    what.bytes().for_each(send);
    let digits = number.checked_ilog10().unwrap_or(0);
    (0..=digits).rev().for_each(|i| send(b'0' + (number / 10u32.pow(i) % 10) as u8));
    send(b'\n');
}

/// Whether the kernel may start.
#[no_mangle]
extern "C" fn verify64() -> bool {
    // SAFETY: three words QEMU was started with.
    let floor = [0, 1, 2].map(|i| unsafe { (addr_of!(FLOOR_PA) as *const u32).add(i).read_volatile() });
    let verdict = verified_entry::verified_boot(
        between!(boot_manifest, boot_manifest_end), between!(KERNEL_PA, KERNEL_END), between!(ROOT_PA, ROOT_END),
        between!(APPS_PA, APPS_END), floor);
    match verdict {
        Ok(version) => say("VioletOS loader: verified boot, system version ", version),
        Err(why) => say("VioletOS loader: boot refused, reason ", why),
    }
    verdict.is_ok()
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    // Nothing boots after a fault in the check.
    loop {
        core::hint::spin_loop()
    }
}
