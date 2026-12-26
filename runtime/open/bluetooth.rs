//! The Bluetooth host's pass (services/bluetooth): it keeps the host fed and
//! joins it to the phone. The Bluetooth service runs it. Pure, behind the
//! `Edge` trait, so tests/integration builds it unchanged:
//!
//! - The host is one client of the HCI multiplexer (hcimux.rs), held while
//!   anything needs Bluetooth: an open /dev/violet/bluetooth, or a bonded
//!   keyboard or mouse to wait for.
//! - Its bond store is a runtime dot file in /data (server.rs `seal`; no app
//!   can open, list or rename it). Nothing starts until /data is open, so a
//!   store is never written over unread.
//! - Pairing asks the user on Display's trusted UI (server.rs `Prompt`).
//! - A HID keyboard's or mouse's input goes to the app in front, as events
//!   on /dev/violet/events (`input_events`), and never while system UI
//!   covers the screen: a Bluetooth keyboard cannot type on the lock
//!   screen or the passcode pad (device.rs and mod.rs drop it there).
#[path = "../../services/bluetooth/mod.rs"]
pub mod bt;

use super::abi::*;
use alloc::string::String;
use alloc::vec::Vec;
use bt::host::{Host, State};
use bt::smp::Method;

/// What the host needs of the phone.
pub trait Edge {
    /// The controller is on (hci.rs `up`).
    fn up(&self) -> bool;
    /// A multiplexer client for the host (a system one: hci.rs `open`).
    fn open(&mut self) -> Option<u8>;
    fn close(&mut self, c: u8);
    /// One H4 packet to the multiplexer.
    fn send(&mut self, c: u8, p: &[u8]) -> Sent;
    fn take(&mut self, c: u8) -> Option<Vec<u8>>;
    fn random(&mut self, out: &mut [u8]) -> bool;
    /// The bond store, once /data is open (Some(empty) when there is none yet).
    fn load(&mut self) -> Option<Vec<u8>>;
    fn store(&mut self, bytes: &[u8]);
    fn log(&mut self, line: &str);
}

/// What became of a packet handed to the multiplexer.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sent {
    Taken,
    /// No room now: hand it again later.
    Full,
    /// Refused (ACL for a link that is already gone): dropped.
    Refused,
}

pub struct Service {
    pub host: Host,
    place: Option<u8>,
    loaded: bool,
}

impl Service {
    pub fn new() -> Service {
        Service { host: Host::new(), place: None, loaded: false }
    }
    /// The bond store is read: clients may open.
    pub fn loaded(&self) -> bool {
        self.loaded
    }
    /// One pass of the runtime's loop.
    pub fn poll(&mut self, e: &mut dyn Edge, now_ms: u64) {
        if !self.loaded {
            let Some(b) = e.load() else { return };
            self.host.load(&b);
            self.loaded = true;
        }
        while self.host.wants_random() {
            let mut b = [0u8; 64];
            if !e.random(&mut b) {
                break;
            }
            self.host.feed(&b);
        }
        let up = e.up();
        if self.place.is_none() && self.host.needed() && up {
            self.place = e.open();
        }
        if let Some(c) = self.place {
            if !up && self.host.state != State::Down {
                self.host.down();
            }
            if up && self.host.state == State::Down {
                self.host.up(now_ms);
            }
            self.host.tick(now_ms);
            // A few rounds, while anything moves: an answer the controller
            // has already given lets the next command go in the same pass.
            for _ in 0..8 {
                let mut moved = false;
                while let Some(p) = e.take(c) {
                    self.host.receive(&p, now_ms);
                    moved = true;
                }
                while let Some(p) = self.host.out.front() {
                    if e.send(c, p) == Sent::Full {
                        break;
                    }
                    self.host.out.pop_front();
                    moved = true;
                }
                if !moved {
                    break;
                }
            }
            if !self.host.needed() {
                // Nothing needs Bluetooth: the multiplexer's place goes (and
                // with the last client, the controller's state).
                e.close(c);
                self.place = None;
                self.host.down();
            }
        }
        if self.host.dirty {
            let b = self.host.save();
            e.store(&b);
        }
        for l in core::mem::take(&mut self.host.log) {
            e.log(&l);
        }
    }
}

/// PAIR_* in data[30] of the prompt (system/compositor/trusted.rs).
pub const PAIR_NUMERIC: u8 = 1;
pub const PAIR_JUST_WORKS: u8 = 2;
pub const PAIR_PASSKEY: u8 = 3;

/// The prompt's text: the device's name (data[0..24]), the six digits
/// (data[24..30]) and which kind of prompt (data[30]).
pub fn prompt_text(name: &str, method: Method, digits: Option<u32>) -> [u8; 40] {
    let mut t = [0u8; 40];
    for (d, b) in t.iter_mut().zip(name.bytes().take(24)) {
        *d = b;
    }
    if let Some(mut n) = digits {
        for k in (24..30).rev() {
            t[k] = b'0' + (n % 10) as u8;
            n /= 10;
        }
    }
    t[30] = match method {
        Method::Numeric => PAIR_NUMERIC,
        Method::JustWorks => PAIR_JUST_WORKS,
        Method::Passkey => PAIR_PASSKEY,
    };
    t
}

/// /dev/violet/events codes for a HID keyboard: KEY_HID | usage of the
/// keyboard page (7), KEY_CONSUMER | usage of the consumer page (0x0c).
pub const KEY_HID: u16 = 0x100;
pub const KEY_CONSUMER: u16 = 0x1000;

/// The events a HID device's input makes for the app in front: a key
/// down and up for every key (code KEY_HID | usage), EVENT_TEXT with the
/// character for a key that types one (value: the Unicode scalar), and
/// EVENT_POINTER for mouse motion (x, y: the motion; code: the wheel;
/// value: the buttons held).
pub fn input_events(keys: &[bt::hid::Key], motion: &[bt::host::Motion], now_us: u64) -> Vec<InputEvent> {
    let mut out = Vec::new();
    for k in keys {
        let (page, id) = ((k.usage >> 16) as u16, (k.usage & 0xffff) as u16);
        let code = match page {
            bt::hid::KEYBOARD if id < 0x100 => KEY_HID | id,
            bt::hid::CONSUMER if id < 0x1000 => KEY_CONSUMER | id,
            _ => continue,
        };
        let kind = if k.down { EVENT_KEY_DOWN } else { EVENT_KEY_UP };
        out.push(InputEvent { timestamp_us: now_us, kind, code, x: 0, y: 0, value: 0 });
        if let Some(c) = k.text.filter(|c| *c >= ' ' && *c != '\u{7f}') {
            out.push(InputEvent { timestamp_us: now_us, kind: EVENT_TEXT, code: 0, x: 0, y: 0, value: c as i32 });
        }
    }
    for m in motion {
        out.push(InputEvent { timestamp_us: now_us, kind: EVENT_POINTER, code: m.wheel as u16, x: m.dx, y: m.dy, value: m.buttons as i32 });
    }
    out
}

/// Who gets a HID device's input: the app on screen, and only while the
/// open apps are in front and nothing of the system covers the screen.
/// Under the lock screen, the passcode pad or a prompt it goes to no one
/// (it is not queued for later either).
pub fn recipient(focused: bool, covered: bool, front: Option<usize>) -> Option<usize> {
    if focused && !covered { front } else { None }
}

/// One line for a client of /dev/violet/bluetooth to read, newline ended.
pub fn line_bytes(s: String) -> Vec<u8> {
    let mut b = s.into_bytes();
    b.push(b'\n');
    b
}
