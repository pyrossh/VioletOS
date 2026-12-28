//! What the images that `fastboot boot` starts from memory have in common: to look at the phone's
//! storage, to copy or to reset it. The bootloader starts them as a kernel, on one core and with
//! interrupts off; without translation or caches, so every access must be aligned.
//!
//! The crate's root has an `Image`, what it answers over USB, and `run`, what it does.
use core::arch::asm;
use core::cell::UnsafeCell;

pub mod usb;
pub type Usb = usb::Usb<Phone, crate::Image>;

const CONTROLLER: usize = 0x04e0_0000;
/// The bootloader's picture, which the screen still shows.
const SPLASH: *mut u32 = 0x5c00_0000 as *mut u32;
const VIOLET: u32 = 0xffb0_30c0;
const WHITE: u32 = 0xffff_ffff;

pub struct Phone;
impl usb::Machine for Phone {
    fn get(&self, register: usize) -> u32 {
        // SAFETY: one of the controller's registers.
        unsafe { ((CONTROLLER + register) as *const u32).read_volatile() }
    }
    fn put(&self, register: usize, value: u32) {
        self.barrier();
        // SAFETY: as above.
        unsafe { ((CONTROLLER + register) as *mut u32).write_volatile(value) };
        self.barrier();
    }
    fn barrier(&self) {
        unsafe { asm!("dsb sy", options(nostack, preserves_flags)) }
    }
    fn now(&self) -> u64 {
        let ticks;
        unsafe { asm!("isb", "mrs {}, cntpct_el0", out(reg) ticks, options(nostack, preserves_flags)) };
        ticks
    }
    fn hz(&self) -> u64 {
        let hz;
        unsafe { asm!("mrs {}, cntfrq_el0", out(reg) hz, options(nomem, nostack, preserves_flags)) };
        hz
    }
    fn restart(&self) -> ! {
        restart()
    }
}

struct Only(UnsafeCell<Usb>);
// SAFETY: one core, and no interrupts.
unsafe impl Sync for Only {}
static USB: Only = Only(UnsafeCell::new(Usb::new(Phone, crate::Image::NEW)));

pub fn wait() -> ! {
    loop {
        unsafe { asm!("wfe", options(nomem, nostack)) };
    }
}
/// Start the phone again, the way the bootloader finds out for itself.
pub fn restart() -> ! {
    const PSCI_SYSTEM_RESET: u64 = 0x8400_0009;
    unsafe { asm!("smc #0", inlateout("x0") PSCI_SYSTEM_RESET => _, options(nostack)) };
    wait()
}

macro_rules! register {
    ($name:literal) => {{
        let value: u64;
        unsafe { asm!(concat!("mrs {}, ", $name), out(reg) value, options(nomem, nostack, preserves_flags)) };
        value
    }};
}

/// From head.S: the device tree, and where this image begins and ends.
#[no_mangle]
extern "C" fn image_main(tree: u64, begin: u64, end: u64) -> ! {
    // SAFETY: the only call, and `image_fault` never comes back to what this does.
    let usb = unsafe { &mut *USB.0.get() };
    usb.say(b"=== VioletOS DWC3 Live Console on fogona (Moto G Play 2024) ===\n");
    for (name, value) in [("EL=", register!("CurrentEL") >> 2), (" MIDR=", register!("midr_el1")), (" MPIDR=", register!("mpidr_el1")),
                          (" PFR0=", register!("id_aa64pfr0_el1")), (" SCTLR=", register!("sctlr_el1")), (" CNTFRQ=", register!("cntfrq_el0")),
                          ("\nimg=", begin), ("..", end), (" fdt=", tree)] {
        usb.say(name.as_bytes());
        usb.hex(value);
    }
    usb.say(b"\n");
    usb.describe();
    // A violet stripe, and a white one: this image runs.
    for i in 0..0x18_0000 / 4 {
        // SAFETY: the picture's memory, which only the screen reads.
        unsafe { SPLASH.add(i).write_volatile(if i < 0x10_0000 / 4 { VIOLET } else { WHITE }) };
    }
    usb.say(b"splash_region painted @ 0x5c000000\n");
    usb.start();
    crate::run(usb)
}

/// From head.S: something above did what this phone cannot do. Say so for three seconds.
#[no_mangle]
extern "C" fn image_fault() -> ! {
    // SAFETY: what it interrupted does not go on.
    let usb = unsafe { &mut *USB.0.get() };
    if usb.live {
        let [what, at, address] = if register!("CurrentEL") == 4 {
            [register!("esr_el1"), register!("elr_el1"), register!("far_el1")]
        } else {
            [register!("esr_el2"), register!("elr_el2"), register!("far_el2")]
        };
        usb.line(b"loader fault ESR ", what);
        usb.line(b"loader fault ELR ", at);
        usb.line(b"loader fault FAR ", address);
        usb.serve(3 * usb.hz());
    }
    restart()
}
