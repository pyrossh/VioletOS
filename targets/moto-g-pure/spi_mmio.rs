//! The Moto G Pure's way to its touch controller: MT6765's SPI3, chip select 0, a word at a time
//! (services/touch/spi.rs waits a bounded time for each transfer), and the controller's interrupt.

/// Where the supervisor maps the registers for Touch (supervisor.rs).
const TOP: usize = 0x0900_0000;
const INFRA: usize = 0x0900_1000;
const GPIO: usize = 0x0900_2000;
const SPI: usize = 0x0900_3000;
const PAD: usize = 0x0900_4000;
const EINT: usize = 0x0900_6000;

fn get(at: usize) -> u32 {
    // SAFETY: a register of a page mapped for this process alone, for as long as it runs.
    unsafe { (at as *const u32).read_volatile() }
}
fn set(at: usize, value: u32) {
    unsafe { (at as *mut u32).write_volatile(value) }
}
fn barrier() {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags))
    }
}
/// What a pin is used for (0: as GPIO, 1: SPI3).
fn pin_mode(pin: usize, mode: u32) {
    let (at, shift) = (GPIO + 0x300 + 16 * (pin / 8), pin % 8 * 4);
    set(at, get(at) & !(15 << shift) | mode << shift);
}

pub fn read(offset: u32) -> u32 {
    get(SPI + offset as usize)
}
pub fn write(offset: u32, value: u32) {
    set(SPI + offset as usize, value)
}
/// The 26 MHz oscillator for SPI, and SPI3's clock alone let through. False: it stayed off.
pub fn clock_start() -> bool {
    set(TOP + 0x68, 3 << 24 | 1 << 31);
    set(TOP + 0x04, 1 << 11);
    set(INFRA + 0xa8, 1 << 10);
    barrier();
    if get(INFRA + 0xac) & 1 << 10 != 0 || get(TOP + 0x60) & 0x8300_0000 != 0 {
        return false;
    }
    (21..=24).for_each(|pin| pin_mode(pin, 1));
    // IO_CFG_LB: these four pads are inputs too.
    set(PAD + 0x424, 15 << 20);
    barrier();
    true
}

// ---- The interrupt ----
// The Novatek controller pulls GPIO10 low for each report: EINT 10 (Android's /proc/interrupts:
// "mt-eint 10 Edge NVT-ts"). MediaTek's EINT controller at 0x1000b000 has 32 lines a word: status
// 0x000, acknowledge 0x040, mask set 0x0c0 and clear 0x100, sensitivity clear (edge) 0x1c0,
// polarity clear (falling) 0x380, for the application processor 0x400. Every other line stays
// masked, so only the touch controller raises GIC interrupt 203 (SPI 171).
const LINE: usize = 10;
const BIT: u32 = 1 << LINE;
const WORDS: usize = 8;

#[no_mangle]
extern "C" fn touch_irq_start() -> bool {
    pin_mode(LINE, 0); // As GPIO, which feeds the EINT
    set(GPIO + 0x008, BIT); // An input
    (0..WORDS).for_each(|word| set(EINT + 0x0c0 + 4 * word, !0));
    set(EINT + 0x1c0, BIT);
    set(EINT + 0x380, BIT);
    set(EINT + 0x400, get(EINT + 0x400) | BIT);
    set(EINT + 0x040, BIT);
    barrier();
    set(EINT + 0x100, BIT);
    barrier();
    true
}
/// Whether it was the touch controller's. Anything latched is cleared, ours or not, so that the
/// shared line drops.
#[no_mangle]
extern "C" fn touch_irq_take() -> bool {
    let mine = get(EINT) & BIT != 0;
    for word in 0..WORDS {
        let pending = get(EINT + 4 * word);
        if pending != 0 {
            set(EINT + 0x040 + 4 * word, pending);
        }
    }
    barrier();
    mine
}
#[no_mangle]
extern "C" fn touch_irq_stop() {
    set(EINT + 0x0c0, BIT);
    barrier();
}
