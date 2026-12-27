//! QEMU's touch controller: the handset's (an NT36525B behind MT6765's SPI registers), played
//! behind the driver's own register accesses. It takes the firmware a byte at a time and checks it
//! against the image, fails in the ways a test asks for (tools/run.py --scenario), and reads the
//! finger from UART0. Power, pin multiplexing and electrical timing are outside it.

#[path = "touch_report.rs"]
mod touch_report;
use touch_report::{Report, STALE_MS};

extern "C" {
    fn ticks() -> u32;
    static ticks_per_ms: u32;
}
fn now() -> u32 {
    // SAFETY: the transport's clock, set before the task starts.
    unsafe { ticks() }
}
fn per_ms() -> u32 {
    unsafe { ticks_per_ms }
}

/// UART0 (PL011), and the page a test looks at and says its wishes in (targets/qemu/
/// test_open_apps.py): both are the supervisor's to map, for this process alone.
const UART: *mut u32 = 0x0900_3000 as *mut u32;
const PAGE: *mut u32 = 0x0900_5000 as *mut u32;
fn uart(word: usize) -> u32 {
    unsafe { UART.add(word).read_volatile() }
}
fn set_uart(word: usize, value: u32) {
    unsafe { UART.add(word).write_volatile(value) }
}
fn page(word: usize) -> u32 {
    unsafe { PAGE.add(word).read_volatile() }
}
fn count(word: usize) {
    unsafe { PAGE.add(word).write_volatile(page(word).wrapping_add(1)) }
}
/// Words of the page: the scenario, then counts.
const MODE: usize = 4;
const INJECTIONS: usize = 5;
const RECOVERIES: usize = 6;
const READBACKS: usize = 7;
const VIOLATIONS: usize = 8;
const POLLS: usize = 9;
/// The host rings for touches and frames (DOORBELL) instead of sending reports.
const HOW: usize = 15;
const DOORBELL: u32 = 0x4442_4c31;
/// Scenarios (0: nothing fails, 3: the answer to a transfer is dropped after it was done).
const DELAY: u32 = 1;
const DROP_BEFORE: u32 = 2;
const STUCK: u32 = 4;
const SETUP: u32 = 5;
const RESET1: u32 = 6;
const RESET2: u32 = 7;

/// PL011: words.
const DATA: usize = 0;
const FLAGS: usize = 6;
const LINE: usize = 11;
const CONTROL: usize = 12;
const LEVELS: usize = 13;
const MASK: usize = 14;
const RAW: usize = 16;
const CLEAR: usize = 17;
const FIFO: u32 = 0x10;
/// Interrupts: a byte is there, and one waits longer.
const RECEIVED: u32 = 1 << 4 | 1 << 6;
fn empty() -> bool {
    uart(FLAGS) & 16 != 0
}
fn barrier() {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags))
    }
}

/// The controller's registers its CRC engine is told each of the two banks in, and how wide each is.
const FIELDS: [usize; 6] = [0x3f128, 0x3f118, 0x3f100, 0x3f12c, 0x3f130, 0x3f104];
const WIDTHS: [usize; 3] = [3, 2, 4];
/// Room for a table of firmware parts.
const PARTS: usize = 16;

struct Fixture {
    // The bus controller's registers.
    command: u32,
    config: [u32; 3],
    pad: u32,
    fifo: [u8; 32],
    sent_words: usize,
    read_at: usize,
    read_len: usize,
    started: u32,
    latency: u32,
    active: bool,
    suppress: bool,
    // The chip behind it.
    base: usize,
    uploaded: [usize; PARTS],
    fields: usize,
    ready: bool,
    identified: bool,
    // The finger.
    report: Report,
    fifo_on: bool,
    saw_touch: bool,
    saw_frame: bool,
}
static mut FIXTURE: Fixture = Fixture {
    command: 0, config: [0; 3], pad: 0, fifo: [0; 32], sent_words: 0, read_at: 0, read_len: 0, started: 0, latency: 0,
    active: false, suppress: false, base: 0, uploaded: [0; PARTS], fields: 0, ready: false, identified: false,
    report: Report::NEW, fifo_on: false, saw_touch: false, saw_frame: false,
};
fn fixture() -> &'static mut Fixture {
    // SAFETY: Touch has one thread, and no call here is made during another.
    unsafe { &mut *core::ptr::addr_of_mut!(FIXTURE) }
}

impl Fixture {
    /// Without the FIFO the PL011 holds one received byte, so QEMU passes the host's reports
    /// through a byte per poll: about 37 a second, against the 60 to 120 a dragging pointer sends,
    /// and a drag fell seconds behind. With it, a poll reads a whole report. QEMU empties the FIFO
    /// when it is switched, so only while nothing is waiting. A byte that lands between the look
    /// and the write is still lost; touch_report.rs recovers.
    fn enable_fifo(&mut self) {
        if !self.fifo_on && empty() {
            set_uart(LINE, uart(LINE) | FIFO);
            self.fifo_on = true;
        }
    }

    /// What the controller says of the finger.
    fn contact(&mut self) -> [u8; 6] {
        if page(HOW) == DOORBELL {
            return [0; 6];
        }
        // Reports already waiting when the driver started kept the FIFO off: again between reports.
        if self.report.count == 0 {
            self.enable_fifo();
        }
        if empty() {
            self.report.idle(now(), STALE_MS * per_ms());
        }
        // Down and up on separate polls, even for a fast click.
        while !empty() && !self.report.byte(uart(DATA) as u8, now()) {}
        self.report.current
    }

    /// The chip takes a transfer of `len` bytes and answers in their place. What is written to its
    /// memory must be the factory image, each part from its start on without a gap; a byte that was
    /// not written reads as one that is wrong. False: a transfer no driver of it makes.
    fn chip(&mut self, len: usize) -> bool {
        if self.fifo[0] == 255 && len == 3 {
            self.base = (self.fifo[1] as usize) << 15 | (self.fifo[2] as usize) << 7;
            return true;
        }
        let address = self.base + (self.fifo[0] & 127) as usize;
        let writing = self.fifo[0] & 128 != 0;
        let (image, parts) = crate::touch::firmware();
        for (part, &(start, offset, size, _)) in self.uploaded.iter_mut().zip(parts) {
            if address < start || address - start >= size {
                continue;
            }
            let (off, head) = (address - start, if writing { 1 } else { 2 });
            if len < head || len - head > size - off || writing && off > *part {
                return false;
            }
            if !writing {
                count(READBACKS);
            }
            for (off, byte) in (off..).zip(&mut self.fifo[head..len]) {
                let expected = image[offset + off];
                if writing && *byte != expected {
                    return false;
                }
                if !writing {
                    *byte = if off < *part { expected } else { !expected };
                }
            }
            if writing {
                *part = (*part).max(off + len - head);
            }
            return true;
        }
        if writing {
            if let Some(i) = FIELDS.iter().position(|&field| field == address) {
                let (start, _, size, crc) = parts[i / 3];
                let value = [start as u32, size as u32 - 1, crc][i % 3].to_le_bytes();
                if i != self.fields || len != WIDTHS[i % 3] + 1 || self.fifo[1..len] != value[..len - 1] {
                    return false;
                }
                self.fields += 1;
            }
            if address == 0x3f10d {
                if self.uploaded.iter().zip(parts).any(|(&done, part)| done != part.2) {
                    return false;
                }
                self.ready = self.fields == FIELDS.len();
            }
        } else if address == 0x3f004 && len == 8 {
            self.identified = true;
            self.fifo[2] = 11;
            self.fifo[5..8].copy_from_slice(&[0x25, 0x65, 3]);
        } else if address == 0x21c60 && self.ready {
            self.fifo[2] = 0xa1;
        } else if address == 0x21c00 && self.ready {
            let report = self.contact();
            self.fifo[2..8].copy_from_slice(&report);
        }
        true
    }

    /// The driver starts a transfer.
    fn activate(&mut self) {
        let len = (self.config[1] >> 16) as usize + 1;
        let set_up = self.command == 0x13001 && self.config[0] == 0x70007 && self.config[2] == 0x30003 && self.pad == 0;
        if self.active || self.read_at < self.read_len || !set_up || self.config[1] & 0xffff != 7 || len > 32 || self.sent_words != len.div_ceil(4) {
            count(VIOLATIONS);
            return;
        }
        (self.active, self.suppress, self.latency, self.started) = (true, false, 0, now());
        (self.sent_words, self.read_at, self.read_len) = (0, 0, len);
        let address = self.base + (self.fifo[0] & 127) as usize;
        let writing = self.fifo[0] & 128 != 0;
        let (mode, injected) = (page(MODE), page(INJECTIONS));
        // Its reset, before or after it said who it is.
        let resets = (mode == RESET1 && !self.identified || mode == RESET2 && self.identified)
            && self.fifo[..len] == [255, (0x3f0fe >> 15) as u8, (0x3f0fe >> 7 & 255) as u8];
        let sets_up = mode == SETUP && writing && (address == 0x3f0fe && injected == 0 || address == 0x3f100 && injected == 1);
        if resets || sets_up {
            count(INJECTIONS);
            self.suppress = true;
            return;
        }
        let target = writing && address == 128 && self.fifo[0] != 255;
        if target && mode != SETUP && mode != 0 && (mode == STUCK || injected < if mode == DROP_BEFORE { 2 } else { 1 }) {
            count(INJECTIONS);
            if mode == DELAY {
                self.latency = 3 * per_ms();
            } else {
                self.suppress = true;
            }
            if mode == DROP_BEFORE || mode == STUCK {
                return;
            }
        }
        if !self.chip(len) {
            count(VIOLATIONS);
            self.suppress = true;
        }
    }
    fn waits(&self) -> bool {
        now().wrapping_sub(self.started) < self.latency
    }
}

/// The driver calls this first, before Home is on the screen to be touched, so the FIFO is normally
/// on before any report. With doorbells the UART is set up for them.
pub fn clock_start() -> bool {
    if page(HOW) != DOORBELL {
        fixture().enable_fifo();
    }
    true
}
pub fn write(offset: u32, value: u32) {
    let f = fixture();
    match offset {
        0 => f.config[0] = value,
        4 => f.config[1] = value,
        0x24 => f.pad = value,
        0x28 => f.config[2] = value,
        0x10 if f.sent_words < 8 && !f.active => {
            f.fifo[4 * f.sent_words..][..4].copy_from_slice(&value.to_le_bytes());
            f.sent_words += 1;
        }
        0x18 => {
            f.command = value;
            if value & 4 != 0 {
                if f.active {
                    count(RECOVERIES);
                }
                f.active = false;
                (f.sent_words, f.read_len, f.read_at) = (0, 0, 0);
                (f.config[0], f.config[2]) = (0, 0);
            } else if value & 1 != 0 {
                f.activate();
                f.command &= !1;
            }
        }
        _ => count(VIOLATIONS),
    }
}
pub fn read(offset: u32) -> u32 {
    let f = fixture();
    match offset {
        0x18 => return f.command,
        0x20 => {
            if f.active && f.waits() {
                count(POLLS);
                return 0;
            }
            return 1;
        }
        0x1c if !f.active || f.suppress => return 0,
        0x1c if !f.waits() => {
            f.active = false;
            return 1;
        }
        0x14 if !f.active && f.read_at < f.read_len => {
            let mut word = [0; 4];
            let some = &f.fifo[f.read_at..f.read_len.min(f.read_at + 4)];
            word[..some.len()].copy_from_slice(some);
            f.read_at += some.len();
            return u32::from_le_bytes(word);
        }
        _ => {}
    }
    count(VIOLATIONS);
    0
}

// ---- The interrupt line (GIC 33, UART0) ----
// On when the host rings for touches and frames; without that Touch polls.

#[no_mangle]
extern "C" fn touch_irq_dbl_mode() -> bool {
    page(HOW) == DOORBELL
}
/// What the bells taken were for.
#[no_mangle]
unsafe extern "C" fn touch_irq_take_signals(touch: *mut bool, frame: *mut bool) {
    let f = fixture();
    *touch = core::mem::take(&mut f.saw_touch);
    *frame = core::mem::take(&mut f.saw_frame);
}
#[no_mangle]
extern "C" fn touch_irq_start() -> bool {
    if page(HOW) != DOORBELL {
        return false;
    }
    while !empty() {
        uart(DATA);
    }
    set_uart(LINE, uart(LINE) & !0xff | 0x70); // Eight bits, no parity, the FIFO on
    set_uart(CONTROL, uart(CONTROL) & 0xffff | 0x301); // The UART, sending and receiving
    set_uart(LEVELS, 0); // An interrupt from two bytes on
    set_uart(CLEAR, 0x7ff);
    set_uart(MASK, RECEIVED);
    barrier();
    let f = fixture();
    (f.saw_touch, f.saw_frame) = (false, false);
    true
}
#[no_mangle]
extern "C" fn touch_irq_take() -> bool {
    if page(HOW) != DOORBELL {
        return false;
    }
    let f = fixture();
    let mut got = false;
    for _ in 0..64 {
        if empty() {
            break;
        }
        got = true;
        match uart(DATA) as u8 {
            0x5a => f.saw_touch = true,
            0xa5 => f.saw_frame = true,
            _ => {}
        }
    }
    got |= uart(RAW) & RECEIVED != 0;
    set_uart(CLEAR, RECEIVED); // Before the interrupt itself is acknowledged
    barrier();
    got
}
#[no_mangle]
extern "C" fn touch_irq_stop() {
    if page(HOW) == DOORBELL {
        set_uart(MASK, 0);
        set_uart(CLEAR, 0x7ff);
    }
}
