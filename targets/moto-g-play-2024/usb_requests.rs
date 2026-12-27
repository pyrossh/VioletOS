//! The requests a computer makes: those every USB device answers, and the vendor's own for
//! `violet-moto` (README "USB access"): the status, the log, the screen, a touch, installs and
//! restarts.
use super::usb_device::{allowed_now, allows, data, finger, install, Incoming, Restart, Usb, MOST};
use super::usb_rules::{self as rules, Answer, TEST_IMAGE};
use super::{gpu_guard, usb_status, wlan, TEST_REWIRE, TEST_REWIRE_NOW};
use super::{
    DISPLAY_PAGE, FINGER_COMMAND, FRAMEBUFFER, LOG, MDSS, MDSS_CTL0, MDSS_DMA0, MDSS_VIEW, MDSS_VIG0, OPEN_SURFACES, SCREEN,
    SCREEN_SECOND, SCREEN_SECOND_VA, SCREEN_VA, SECOND_FRAMEBUFFER, SURFACES_VA,
};
use crate::memory::place;
use crate::registers::{arrived, Registers};
use core::sync::atomic::{AtomicU32, Ordering::*};

const DEVICE: [u8; 18] = [18, 1, 0, 2, 0xff, 0, 0, 64, 0x09, 0x12, 1, 0, 0, 2, 1, 2, 3, 1];
/// One vendor interface with a high-speed bulk endpoint out (1, packets of 512 bytes) for
/// installs, as on the Moto G Pure: a computer that finds it sends each 64 KiB block as one bulk
/// transfer after request BLOCK.
const CONFIGURATION: [u8; 25] = [9, 2, 25, 0, 1, 1, 0, 0xc0, 50, 9, 4, 0, 0, 1, 0xff, 0, 0, 0, 7, 5, 1, 2, 0, 2, 0];
const QUALIFIER: [u8; 10] = [10, 6, 0, 2, 0xff, 0, 0, 64, 1, 0];
const LANGUAGES: [u8; 4] = [4, 3, 9, 4];

/// The columns and rows of a surface, and its pixels' bytes.
const WIDTH: usize = 720;
const HEIGHT: u32 = 1600;

/// The setup packet.
struct Request {
    kind: u32,
    request: u32,
    value: u32,
    index: u32,
    length: usize,
}

/// The descriptor's bytes in `out`, how many.
fn descriptor(which: u32, out: &mut [u8; MOST]) -> usize {
    let bytes: &[u8] = match (which >> 8, which & 0xff) {
        (1, _) => &DEVICE,
        (2, _) => &CONFIGURATION,
        (6, _) => &QUALIFIER,
        (3, 0) => &LANGUAGES,
        (3, i @ 1..=3) => {
            let text = ["VioletOS", "VioletOS Fogona", "VIOLETFOGONA"][i as usize - 1];
            out[0] = 2 + 2 * text.len() as u8;
            out[1] = 3;
            for (to, c) in out[2..].chunks_mut(2).zip(text.bytes()) {
                to.copy_from_slice(&[c, 0]);
            }
            return out[0] as usize;
        }
        _ => &[],
    };
    out[..bytes.len()].copy_from_slice(bytes);
    bytes.len()
}
/// A text is read in pieces: 256 bytes times the request's value into it.
fn piece(text: &[u8], r: &Request) -> usize {
    let rest = text.get(r.value as usize * 256..).unwrap_or(&[]);
    let length = rest.len().min(r.length).min(MOST);
    data()[..length].copy_from_slice(&rest[..length]);
    length
}
/// The loader's and the kernel's log, as pstore keeps it.
fn log() -> &'static [u8] {
    const MAGIC: u32 = 0x4347_4244;
    const BYTES: u32 = 0x1_0000;
    match LOG.words() {
        // SAFETY: mapped; the kernel only appends to it.
        Some(page) => unsafe {
            let length = page.get(2);
            if page.get(0) == MAGIC && length < BYTES - 16 {
                core::slice::from_raw_parts(page.0.add(3).cast(), length as usize)
            } else {
                &[]
            }
        },
        None => &[],
    }
}

/// Where the glass gets a row from: the app's surface or the system's, and what the display's
/// second pipe lays over it.
fn row(y: u32) -> (*const u32, Option<*const u32>) {
    // SAFETY: the display's pages are mapped while the views say so.
    let at = |va| unsafe { Registers::at(va) };
    let pixels = |base: u64, y: u32| (place(base) as *const u32).wrapping_add(y as usize * WIDTH);
    let system = |address: u32| if SCREEN_SECOND.mapped() && address as u64 == SECOND_FRAMEBUFFER { SCREEN_SECOND_VA } else { SCREEN_VA };
    let whole = (pixels(SCREEN_VA, y), None);
    if !MDSS.mapped() {
        return whole;
    }
    let shown = at(MDSS_VIG0).get(0x14);
    let from = at(MDSS_VIG0).get(0x10) >> 16;
    let on = at(MDSS_CTL0).get(0xfc) & 1 != 0;
    let views = MDSS_VIEW.mapped();
    const SURFACES: u32 = 0xd600_0000;
    if shown & 0xff00_0000 == SURFACES && y >= from {
        // One of the three surfaces in these 16 MiB, if both halves are mapped.
        let offset = shown & 0xff_ffff;
        let app = if OPEN_SURFACES.get() == 3 && [0x600, 0x60_0600, 0xb0_0600].contains(&offset) {
            pixels(SURFACES_VA + offset as u64, y)
        } else {
            whole.0
        };
        // CTL_FETCH_PIPE_ACTIVE can read zero while the app's plane and the second pipe's header
        // are both shown (fogona): Display says so itself.
        const BOTH: u32 = 128;
        let both = DISPLAY_PAGE.words().is_some_and(|page| unsafe { page.get(2) } & BOTH != 0);
        if (on || both) && views {
            let header = at(MDSS_DMA0);
            let (top, height) = (header.get(0x10) >> 16, header.get(0xc) >> 16);
            if y >= top && y < top + height {
                let address = header.get(0x14);
                if address as u64 == FRAMEBUFFER || SCREEN_SECOND.mapped() && address as u64 == SECOND_FRAMEBUFFER {
                    return (app, Some(pixels(system(address), y - top)));
                }
            }
        }
        return (app, None);
    }
    if shown & 0xff00_0000 == SURFACES && on && views {
        return (pixels(system(at(MDSS_DMA0).get(0x14)), y), None);
    }
    if SCREEN_SECOND.mapped() && shown as u64 == SECOND_FRAMEBUFFER {
        return (pixels(SCREEN_SECOND_VA, y), None);
    }
    whole
}
/// One pixel over another, by its alpha.
fn over(top: u32, below: u32) -> u32 {
    let alpha = top >> 24;
    match alpha {
        0 => below,
        255 => top,
        _ => [16, 8, 0].iter().fold(0, |pixel, shift| {
            let (a, b) = (top >> shift & 0xff, below >> shift & 0xff);
            pixel | (a * alpha + b * (255 - alpha) + 127) / 255 << shift
        }),
    }
}

/// The serials of a test image's failing draws.
fn next_serial(serial: u32) -> u32 {
    (serial.wrapping_add(1) & 0xffff).max(1)
}

impl Usb {
    pub fn request(&mut self, setup: [u8; 8]) {
        let word = |i: usize| setup[i] as u32 | (setup[i + 1] as u32) << 8;
        let r = Request { kind: setup[0] as u32, request: setup[1] as u32, value: word(2), index: word(4), length: word(6) as usize };
        self.asked = r.length as u32;
        let known = match r.kind & 0x60 {
            0 => self.standard(&r),
            0x40 => {
                // The one check of what the cable may ask.
                let allowed = allowed_now();
                rules::may(r.kind, r.request, r.value, allowed, TEST_IMAGE) != Answer::Refuse && self.vendor(&r, allowed)
            }
            _ => false,
        };
        if !known {
            self.refuse();
        }
    }
    fn standard(&mut self, r: &Request) -> bool {
        const GET_STATUS: u32 = 0;
        const SET_ADDRESS: u32 = 5;
        const GET_DESCRIPTOR: u32 = 6;
        const SET_CONFIGURATION: u32 = 9;
        const SET_INTERFACE: u32 = 11;
        match r.request {
            SET_ADDRESS => self.set_address(r.value),
            SET_CONFIGURATION => self.set_configuration(r.value),
            SET_INTERFACE => {}
            GET_DESCRIPTOR => {
                let length = descriptor(r.value, data());
                if length != 0 {
                    self.send(length.min(r.length));
                }
                return length != 0;
            }
            GET_STATUS if r.length == 2 => {
                data()[..2].copy_from_slice(&[1, 0]);
                self.send(2);
                return true;
            }
            _ => return false,
        }
        self.accept();
        true
    }
    /// Whether it was one of ours. `allowed`: Display's word, by which it is allowed.
    fn vendor(&mut self, r: &Request, allowed: u32) -> bool {
        let empty = r.length == 0;
        match r.request {
            rules::WIFI if cfg!(fogona_wlan) => {
                const TEXT: usize = 3072;
                let length = usb_status::wifi(&mut data()[..r.length.min(TEXT)]);
                self.send(length);
            }
            rules::STATUS => {
                static mut TEXT: [u8; 8192] = [0; 8192];
                // SAFETY: the worker's own; its stack is too small for it.
                let text = unsafe { &mut *&raw mut TEXT };
                let length = usb_status::answer(self, text, allowed);
                self.send(piece(&text[..length], r));
            }
            rules::LOG => self.send(piece(log(), r)),
            rules::SCREEN => return self.screen(r, allowed),
            // An install's serial, the last one done, and what came of it.
            rules::INSTALLS => {
                let Some(control) = install() else { return false };
                let length = r.length.min(12);
                for (to, from) in data()[..length].chunks_mut(4).zip(control) {
                    to.copy_from_slice(&from.load(Relaxed).to_le_bytes()[..to.len()]);
                }
                self.send(length);
            }
            rules::BLOCK if empty && self.expect_block() => self.accept(),
            // Up to 4 KiB of data for a page of the window, or a file's offset, length and name
            // (9 to 200 bytes) that end an install.
            rules::DATA | rules::COMMIT => {
                let at = r.value | r.index << 16;
                let fits = if r.request == rules::DATA {
                    (1..=4096).contains(&r.length) && at & 0xfff == 0 && at < 65536
                } else {
                    at == 0 && (9..=200).contains(&r.length)
                };
                if install().is_none() || !fits {
                    return false;
                }
                self.receive(Incoming { request: r.request, length: r.length as u32, at });
            }
            rules::AUDIO_BENCH if cfg!(fogona_audio_bench) && empty => {
                const TESTS: [u32; 5] = [0x0400_0000, 0x0400_0001, 0x0600_0002, 0x0600_0000, 0x0700_0000];
                let test = r.index << 16 | r.value;
                let Some(w) = wlan().filter(|_| TESTS.contains(&test)) else { return false };
                w.audio_request.set(test);
                arrived();
                w.audio_serial.set(w.audio_serial.get().wrapping_add(1));
                arrived();
                self.accept();
            }
            // x and, in the top bit, whether it is down; y.
            rules::TOUCH => {
                finger(1 << 31 | r.value >> 15 << 30 | (r.index & 0x7fff) << 15 | r.value & 0x7fff);
                self.accept();
            }
            rules::TEST if TEST_IMAGE && empty => {
                self.test(r);
                self.accept();
            }
            // For the fingerprint service: an operation and its argument.
            rules::FINGER => {
                if let Some(page) = unsafe { FINGER_COMMAND.at::<[AtomicU32; 1024]>() } {
                    self.finger_commands = self.finger_commands.wrapping_add(1);
                    page[17].store(r.value, Relaxed);
                    page[18].store(r.index, Relaxed);
                    page[16].store(self.finger_commands, Release);
                }
                self.accept();
            }
            rules::BOOTLOADER | rules::RESTART => {
                self.restart = if r.request == rules::BOOTLOADER { Restart::Bootloader } else { Restart::Phone };
                self.accept();
            }
            _ => return false,
        }
        true
    }
    /// One row of the glass, `value`, as red, green and blue bytes: every second column (index 0)
    /// or all of them (1).
    fn screen(&mut self, r: &Request, allowed: u32) -> bool {
        if r.index > 1 || r.index == 1 && r.length != WIDTH * 3 {
            return false;
        }
        let step = if r.index == 1 { 1 } else { 2 };
        let mut length = 0;
        if SCREEN.mapped() && r.value < HEIGHT {
            let (row, above) = row(r.value);
            length = (WIDTH / step * 3).min(r.length);
            for (i, to) in data()[..length].chunks_exact_mut(3).enumerate() {
                // SAFETY: a row of a surface that is mapped.
                let read = |row: *const u32| unsafe { row.add(i * step).read_volatile() };
                let mut pixel = read(row);
                if let Some(above) = above {
                    pixel = over(read(above), pixel);
                }
                to.copy_from_slice(&[(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8]);
            }
            // Display changes its word before it draws the pad or a question: the same word after
            // the copy means that none of it is in this row.
            let now = allowed_now();
            if now != allowed && !(TEST_IMAGE && allows(rules::READ, rules::SCREEN, 0, now)) {
                data()[..length].fill(0);
                return false;
            }
        }
        self.send(length);
        true
    }
    /// A test image's request: the power key from the cable, the next draw that fails, or a
    /// system that is put together anew although nothing failed.
    fn test(&mut self, r: &Request) {
        const REWIRE: u32 = 12;
        match r.index {
            rules::TEST_KEY => {
                if let Some(control) = install() {
                    control[rules::KEY].store(r.value & 1, SeqCst);
                }
            }
            rules::TEST_GPU if r.value >> 12 == REWIRE => TEST_REWIRE.set(TEST_REWIRE_NOW | r.value & 0xfff),
            rules::TEST_GPU if cfg!(fogona_gpu_governor) => {
                if let Some(page) = gpu_guard::PAGE.words() {
                    self.test_draws = next_serial(self.test_draws);
                    unsafe { page.set(32, self.test_draws << 16 | r.value) };
                    arrived();
                }
            }
            _ => {}
        }
    }
}
