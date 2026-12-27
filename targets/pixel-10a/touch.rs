//! The Pixel 10a's touch driver, as services/touch/events.rs calls it: the controller (ft3683.rs)
//! over its own bus (spi.rs), read when its interrupt line says a report waits.

#[path = "ft3683.rs"]
mod ft3683;
#[path = "mapped.rs"]
mod mapped;
#[path = "regs.rs"]
mod regs;
#[path = "spi.rs"]
mod spi;

use ft3683::{Hand, Problem, Touch, REPORT_BYTES};
use mapped::Mapped;
use regs::{Pin, Regs};

/// Its bus, and the block of pins its interrupt line is one of (pixel_devices.h).
const PINS: u32 = 0x1506_0000;
static PAGES: [(u32, usize); 2] = [(spi::PORT, 0x0900_0000), (PINS, 0x0900_1000)];
/// The line (low: a report waits), and its part of the block's interrupt registers.
const LINE: Pin = Pin { bank: PINS, n: 0 };
const WHEN: u32 = PINS + 0x700; // four bits a pin
const FALLS: u32 = 2;
const MASKED: u32 = PINS + 0x900;
const CAME: u32 = PINS + 0xa00;

static mut READY: bool = false;
static mut HAND: Hand = Hand::new();

fn regs() -> Mapped {
    Mapped(&PAGES)
}

fn put(error: *mut u8, text: &[u8]) {
    for (i, &b) in text.iter().take(39).enumerate() {
        unsafe { error.add(i).write(b) };
    }
}

#[no_mangle]
pub extern "C" fn touch_initialize(error: *mut u8) {
    unsafe { core::ptr::write_bytes(error, 0, 40) };
    let mut r = regs();
    r.set(MASKED, 1, 1);
    // A pin that is not the interrupt's: the loader could not power the controller (touch_power.rs).
    if LINE.function(&mut r) != Pin::INTERRUPT {
        return put(error, b"TOUCH HAS NO POWER");
    }
    match ft3683::start(&mut r) {
        Ok(()) => unsafe { READY = true },
        Err(Problem::Bus) => put(error, b"TOUCH BUS STUCK"),
        Err(Problem::Interrupt) => put(error, b"TOUCH INTERRUPT REFUSED"),
        Err(Problem::Chip(said)) => {
            let mut text = *b"TOUCH CHIP 00 00";
            for (i, v) in said.iter().enumerate() {
                let v = v.unwrap_or(0xff);
                for (k, n) in [v >> 4, v & 15].into_iter().enumerate() {
                    text[11 + 3 * i + k] = b"0123456789ABCDEF"[n as usize];
                }
            }
            put(error, &text)
        }
    }
}

#[no_mangle]
pub extern "C" fn touch_irq_start() -> bool {
    if !unsafe { READY } {
        return false;
    }
    let mut r = regs();
    r.set(WHEN, 0xf, FALLS);
    r.w32(CAME, 1);
    r.set(MASKED, 1, 0);
    true
}
#[no_mangle]
pub extern "C" fn touch_irq_stop() {
    let mut r = regs();
    r.set(MASKED, 1, 1);
    r.w32(CAME, 1);
}
/// Did the line fall since the last call?
#[no_mangle]
pub extern "C" fn touch_irq_take() -> bool {
    let mut r = regs();
    let came = r.r32(CAME) & 1 != 0;
    if came {
        r.w32(CAME, 1);
        // Read back: it is quiet before the kernel lets the interrupt through again.
        let _ = r.r32(CAME);
    }
    came
}
#[no_mangle]
pub extern "C" fn touch_irq_still_low() -> bool {
    !LINE.high(&mut regs())
}

/// The next report, or how things stand if there is none.
fn sample() -> Option<Touch> {
    let hand = unsafe { &mut *(&raw mut HAND) };
    if unsafe { READY } && touch_irq_still_low() {
        let mut b = [0; REPORT_BYTES];
        if !ft3683::read(&mut regs(), ft3683::REPORT, &mut b) {
            return None;
        }
        if let Some(touch) = ft3683::parse(&b).and_then(|r| hand.take(&r)) {
            return Some(touch);
        }
    }
    Some(hand.last())
}

unsafe fn give<T>(to: *mut T, value: T) {
    if !to.is_null() {
        to.write(value);
    }
}

#[no_mangle]
pub unsafe extern "C" fn touch_sample(x: *mut u32, y: *mut u32, down: *mut bool) -> bool {
    let none = core::ptr::null_mut();
    touch_sample_multi(x, y, down, core::ptr::null_mut(), none, none, none, 0)
}

#[no_mangle]
pub unsafe extern "C" fn touch_sample_multi(
    x: *mut u32, y: *mut u32, down: *mut bool, any_down: *mut bool, primary_id: *mut u32, slot_count: *mut u32,
    slot_words: *mut u32, max_slots: u32,
) -> bool {
    let (mut up, none) = (false, core::ptr::null_mut());
    touch_sample_multi_irq(x, y, down, any_down, primary_id, &mut up, none, none, slot_count, slot_words, max_slots)
}

/// Display's look every half second, while reports come by interrupt: how things stand.
#[no_mangle]
pub unsafe extern "C" fn touch_sample_multi_liveness(
    x: *mut u32, y: *mut u32, down: *mut bool, any_down: *mut bool, primary_id: *mut u32, slot_count: *mut u32,
    slot_words: *mut u32, max_slots: u32,
) -> bool {
    touch_sample_multi(x, y, down, any_down, primary_id, slot_count, slot_words, max_slots)
}

#[no_mangle]
pub unsafe extern "C" fn touch_sample_multi_irq(
    x: *mut u32, y: *mut u32, down: *mut bool, any_down: *mut bool, primary_id: *mut u32, handoff_up: *mut bool,
    handoff_x: *mut u32, handoff_y: *mut u32, slot_count: *mut u32, slot_words: *mut u32, max_slots: u32,
) -> bool {
    let Some(t) = sample() else { return false };
    give(x, t.x);
    give(y, t.y);
    give(down, t.down);
    give(any_down, t.any);
    give(primary_id, t.primary as u32);
    give(handoff_up, t.before.is_some());
    if let Some((bx, by)) = t.before {
        give(handoff_x, bx);
        give(handoff_y, by);
    }
    let n = t.count.min(max_slots as usize);
    give(slot_count, n as u32);
    if !slot_words.is_null() {
        for (i, c) in t.contacts[..n].iter().enumerate() {
            let [a, b] = c.words();
            slot_words.add(2 * i).write(a);
            slot_words.add(2 * i + 1).write(b);
        }
    }
    true
}
