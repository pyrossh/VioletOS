// SPDX-License-Identifier: GPL-2.0-or-later
//! The emulator's Radio: a virtual Wi-Fi of up to eight networks, as services/radio/process.rs has
//! it for the QEMU target, without that one's test of its network card. The networks are in a page
//! the Mac fills before the start (start.py); what apps send and receive goes through the Mac
//! (tools/net_relay.py), not through here.

use crate::protocol::*;

/// Word 0: the radio is there; word 1: it was switched off here.
const PAGE: usize = 0x0900_0000;
/// Eight records of an identity and a name of 16 bytes, and eight of flags and a WPA2 key.
const NAMES: usize = PAGE + 0x100;
const KEYS: usize = PAGE + 0x200;
/// "GPS1", then a position for tests.
const FIX: usize = PAGE + 0x400;
const NETWORKS: u32 = 8;

fn word(at: usize) -> u32 {
    unsafe { (at as *const u32).read_volatile() }
}
fn bytes<const N: usize>(at: usize) -> [u8; N] {
    core::array::from_fn(|i| unsafe { ((at + i) as *const u8).read_volatile() })
}
fn identity(i: u32) -> u32 {
    if i < NETWORKS { word(NAMES + i as usize * 20) } else { 0 }
}
/// A secured network's key.
fn key(i: u32) -> Option<[u8; 32]> {
    let at = KEYS + i as usize * 36;
    (i < NETWORKS && word(at) & 1 != 0).then(|| bytes(at + 4))
}
/// Its handshake never ends, as with a weak signal.
fn stalls(i: u32) -> bool {
    i < NETWORKS && word(KEYS + i as usize * 36) & 2 != 0
}
fn scan(i: u32) -> Message {
    let id = identity(i);
    let mut r = Message::result(id);
    if id != 0 {
        r.put_text(&bytes::<16>(NAMES + i as usize * 20 + 4));
        r.arg = if key(i).is_some() { SCAN_WPA2 } else { SCAN_OPEN };
    }
    r
}
fn refuse(op: u32, why: u32) -> Message {
    let mut r = Message::error(op);
    r.value = why;
    r
}

pub fn run() -> ! {
    let mut joined = 0;
    serve(|m| {
        let on = word(PAGE) & 1 != 0 && word(PAGE + 4) == 0;
        if !on {
            joined = 0;
        }
        match (m.op, m.key) {
            (GET, RADIO) => Message::result(on as u32),
            (EXECUTE, RADIO) if m.value <= 1 => {
                unsafe { ((PAGE + 4) as *mut u32).write_volatile(1 - m.value) };
                Message::result(m.value)
            }
            (GET, SCAN) if on => scan(m.value),
            // For WPA3 and company networks: none of these is one.
            (EXECUTE, WIFI_SECRET) => Message::result(0),
            (GET, NETWORK) => Message::result((joined != 0) as u32).with_arg(on as u32),
            (GET, PROFILE) => Message::result(joined).with_arg(on as u32),
            (EXECUTE, NETWORK | PROFILE) if on => {
                let wanted = if m.key == NETWORK && m.value == 1 { identity(0) } else { m.value };
                let place = (0..NETWORKS).find(|&i| wanted != 0 && identity(i) == wanted);
                if m.value != 0 && place.is_none() {
                    return refuse(OFFLINE, JOIN_NOT_FOUND);
                }
                // A secured network needs its key, unless it is the one already joined.
                if let Some((i, key)) = place.filter(|_| wanted != joined).and_then(|i| Some((i, key(i)?))) {
                    if stalls(i) {
                        return refuse(OFFLINE, JOIN_HANDSHAKE_TIMEOUT);
                    }
                    if m.data != key {
                        return refuse(INVALID, if m.data == [0; 32] { JOIN_NO_KEY } else { JOIN_AUTH });
                    }
                }
                joined = wanted;
                Message::result(if m.key == NETWORK { (wanted != 0) as u32 } else { wanted })
            }
            (GET, LOCATION_FIX) if m.value != 0 && word(FIX) == 0x4750_5331 => {
                let mut r = Message::result(1).with_arg(1);
                r.data[..16].copy_from_slice(&bytes::<16>(FIX + 4));
                r
            }
            _ => Message::error(OFFLINE),
        }
    })
}
