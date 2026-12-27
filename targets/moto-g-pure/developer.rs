//! What a developer's computer may do through USB Diagnostics (services/usb-diagnostics): send a
//! new Radio or a new USB Diagnostics signed with the developer's key, name a Wi-Fi network to
//! join, and restart the phone. A release image pins no such key, so it takes no package this
//! way: packages come through Install Package on the phone, and USB Diagnostics, which that
//! excludes, only with the boot image.
//!
//! A new Radio is installed like any package. A new USB Diagnostics is first tried: the system
//! starts with it, and only when the computer has spoken to it (CONFIRM) is it installed. If it
//! faults, if another component does, or if nobody confirms in time, the old one starts again.

use super::{off_and_restart, Board, NOT_THERE};
use crate::hooks::Hooks;
use crate::layout::*;
use crate::memory::Words;
use crate::package::{self, Package, HEADER, SIGNATURE};
use crate::sel4::{self, tcb_resume};
use crate::{reply, set_word, set_words, storage, word, Next, Request, Supervisor, EXECUTE};
use core::ptr::addr_of;

// ---- The trial ----
// These four are also read by name from the memory of the emulated phone (test_boot.py).

/// The size of the package on trial; 0: there is none.
#[no_mangle]
#[allow(non_upper_case_globals)]
static mut usb_trial_bytes: u32 = 0;
/// The generation that runs it.
#[no_mangle]
#[allow(non_upper_case_globals)]
static mut usb_trial_generation: u32 = 0;
/// Why the last trial ended.
#[no_mangle]
#[allow(non_upper_case_globals)]
static mut usb_last_failure: u32 = HEALTHY;
/// How long one may take. In the image's read-only part, where that test shortens it.
#[no_mangle]
#[allow(non_upper_case_globals)]
static usb_trial_timeout_ms: u32 = 45_000;

const HEALTHY: u32 = 0;
pub const FAULT: u32 = 1;
pub const TIMEOUT: u32 = 2;
pub const OTHER_FAULT: u32 = 3;

// Requests: the key.
const START: u32 = 0x60;
const PIECE: u32 = 0x61;
const OFFER: u32 = 0x62;
const COMMAND: u32 = 0x63;
const STOPWATCH: u32 = 0x64;
const RESTART: u32 = 0x65;
const SIGNATURE_1: u32 = 0x66;
const SIGNATURE_2: u32 = 0x67;
const ACTIVATE: u32 = 0x68;
/// Join the network the phone knows; or the one named with NETWORK.
const REJOIN: u32 = 0x69;
const NETWORK: u32 = 0x6a;
const NETWORK_KEY: u32 = 0x6b;
const JOIN: u32 = 0x6c;
const HEALTH: u32 = 0x6d;
const CONFIRM: u32 = 0x6e;

/// Runtime's words in its page with Touch's lane: a command and its argument, and the number of
/// the last join asked for.
const LANE_COMMAND: usize = 980;
const LANE_JOIN: usize = 982;

/// The bytes a message carries from its fifth word on.
const CARRIED: usize = 40;
/// The first bytes of a signature come in one message, the rest (an ASN.1 one is at most 72) in another.
const MOST_SIGNATURE: usize = 72;
/// January 1, 2024: a computer's clock says no earlier time.
const EARLIEST_TIME: u32 = 1_704_067_200;

/// A Wi-Fi network that only Radio may ask for. It is never stored.
struct Network {
    name: [u8; 32],
    length: u32,
    key: [u32; 8],
    transaction: u32,
    /// The computer's time, and the counter when it said so.
    time: u32,
    at: u64,
    /// The name is there and the key is not; both are.
    pending: bool,
    ready: bool,
    /// The join Radio has not asked for yet; 0: none.
    job: u32,
}
pub struct Developer {
    /// The boot image's USB Diagnostics, and whether only that one runs.
    factory: Option<Package>,
    factory_only: bool,
    /// Where the package on trial waits: the system is taken apart in between, and the inbox
    /// with it. In the device memory after the installed catalog.
    scratch: *mut u8,
    deadline: u64,
    received: u32,
    size: u32,
    checksum: u32,
    signature: [u8; MOST_SIGNATURE],
    signature_begun: bool,
    /// The inbox holds what the developer signed.
    authorized: bool,
    network: Network,
}

/// The developer's key, an uncompressed P-256 point (build64.py writes it).
#[cfg(developer_key)]
mod key {
    include!(env!("VIOLET_DEVELOPER_KEY_RS"));
}
/// Whether the inbox holds a package signed with the developer's key, which only a developer's
/// image pins.
fn signed(s: &Supervisor, length: usize) -> bool {
    #[cfg(developer_key)]
    {
        extern "C" {
            // An ASN.1 P-256 signature by `key` over the SHA-256 of the data (verify.rs).
            fn package_detached_verify(key: *const u8, data: *const u8, bytes: u32, signature: *const u8, length: u32) -> bool;
        }
        let d = &s.board.developer;
        d.size != 0
            && d.received == d.size
            && replaceable(offered(s).id())
            && package::accepted(s.inbox, d.received)
            && unsafe { package_detached_verify(key::DEVELOPER_KEY.as_ptr(), s.inbox, d.received, d.signature.as_ptr(), length as u32) }
    }
    #[cfg(not(developer_key))]
    {
        let _ = (s.board.developer.signature.len(), length);
        false
    }
}
fn replaceable(id: u32) -> bool {
    id == RADIO as u32 || id == USB_DIAG as u32
}
fn offered(s: &Supervisor) -> Package {
    // SAFETY: only its words are read; the inbox is memory of its own.
    unsafe { Package::at(s.inbox) }
}
/// The words from the fifth on, as bytes.
fn carried() -> [u8; CARRIED] {
    let mut bytes = [0; CARRIED];
    for (i, four) in bytes.chunks_exact_mut(4).enumerate() {
        four.copy_from_slice(&word(4 + i).to_le_bytes());
    }
    bytes
}
fn trial() -> u32 {
    // SAFETY: only the supervisor's thread uses the four.
    unsafe { usb_trial_bytes }
}
/// The trial is over, and the old USB Diagnostics starts.
pub fn failed(why: u32) -> Next {
    unsafe { (usb_last_failure, usb_trial_bytes) = (why, 0) };
    Next::Rebuild
}

impl Developer {
    pub const NEW: Developer = Developer {
        factory: None,
        factory_only: false,
        scratch: core::ptr::null_mut(),
        deadline: 0,
        received: 0,
        size: 0,
        checksum: 0,
        signature: [0; MOST_SIGNATURE],
        signature_begun: false,
        authorized: false,
        network: Network { name: [0; 32], length: 0, key: [0; 8], transaction: 0, time: 0, at: 0, pending: false, ready: false, job: 0 },
    };
    /// A new group: the boot image's USB Diagnostics is known, the inbox is empty.
    pub fn begin(&mut self, factory: Package, scratch: *mut u8) {
        (self.factory, self.scratch) = (Some(factory), scratch);
    }
    pub fn empty(&mut self) {
        (self.received, self.size, self.authorized, self.signature_begun) = (0, 0, false, false);
    }
    pub fn trying() -> bool {
        trial() != 0
    }
    /// How much of the inbox is a package: all of a finished upload.
    pub fn inbox_bytes(&self) -> u32 {
        if self.received == self.size { self.size } else { 0 }
    }
    /// USB Diagnostics is replaced by a trial alone, and nothing else during one.
    pub fn may_update(id: u32, generation: u32) -> bool {
        let usb = id == USB_DIAG as u32;
        if Self::trying() { usb && unsafe { usb_trial_generation } == generation } else { !usb }
    }
    /// Whether the package on trial has had its time.
    pub fn out_of_time(&self) -> bool {
        Self::trying() && sel4::counter() >= self.deadline
    }
    /// USB Diagnostics faulted.
    pub fn faulted(s: &mut Supervisor) -> Next {
        if Self::trying() {
            return failed(FAULT);
        }
        if s.processes[USB_DIAG].package != s.board.developer.factory {
            s.board.developer.factory_only = true;
            return Next::Rebuild;
        }
        s.processes[USB_DIAG].suspend();
        Next::Done
    }

    /// Which USB Diagnostics runs now: the catalog's, the boot image's, or the one on trial.
    pub fn choose(s: &mut Supervisor) {
        if s.board.developer.factory_only {
            s.processes[USB_DIAG].package = s.board.developer.factory;
        }
        let bytes = trial();
        if bytes == 0 {
            return;
        }
        // SAFETY: the scratch and the inbox are mapped, each larger than any upload.
        unsafe { core::ptr::copy_nonoverlapping(s.board.developer.scratch, s.inbox, bytes as usize) };
        (s.board.developer.received, s.board.developer.size) = (bytes, bytes);
        let package = offered(s);
        if package.id() == USB_DIAG as u32 && s.inbox_valid() {
            s.processes[USB_DIAG].package = Some(package);
            unsafe {
                usb_trial_generation = s.generation;
                s.board.developer.deadline =
                    sel4::counter() + crate::ticks_per_ms as u64 * addr_of!(usb_trial_timeout_ms).read_volatile() as u64;
            }
        } else {
            unsafe { usb_trial_bytes = 0 };
        }
    }

    // ---- Its requests ----

    pub fn request(s: &mut Supervisor, r: &Request) -> Next {
        let count = word(3);
        let mut ok = false;
        match r.key {
            HEALTH => {
                set_word(0, 0);
                set_word(2, s.package(USB_DIAG).crc());
                set_word(3, if Self::trying() { s.generation } else { 0 });
                set_word(4, unsafe { usb_last_failure });
                reply(5);
                return Next::Done;
            }
            CONFIRM if Self::trying() && r.value == unsafe { usb_trial_generation } => {
                if s.update_catalog(USB_DIAG as u32, false) {
                    s.board.developer.factory_only = false;
                    return failed(HEALTHY);
                }
            }
            // One on trial may say how it is; what only USB Diagnostics may do waits for CONFIRM.
            key if Self::trying() && key != COMMAND => {}
            NETWORK | NETWORK_KEY => {
                let ok = s.board.developer.network.set(r, count);
                crate::clear_words();
                set_word(0, if ok { 0 } else { 2 });
                reply(1);
                return Next::Done;
            }
            SIGNATURE_1 => {
                s.board.developer.authorized = false;
                ok = s.inbox_valid() && replaceable(offered(s).id()) && count == CARRIED as u32;
                let d = &mut s.board.developer;
                d.signature_begun = ok;
                if ok {
                    d.signature[..CARRIED].copy_from_slice(&carried());
                }
            }
            SIGNATURE_2 => {
                s.board.developer.authorized = false;
                let d = &mut s.board.developer;
                let count = count as usize;
                if core::mem::take(&mut d.signature_begun) && (1..=MOST_SIGNATURE - CARRIED).contains(&count) {
                    d.signature[CARRIED..CARRIED + count].copy_from_slice(&carried()[..count]);
                    ok = signed(s, CARRIED + count);
                    s.board.developer.authorized = ok;
                }
            }
            ACTIVATE => {
                if core::mem::take(&mut s.board.developer.authorized) {
                    let package = offered(s);
                    // (An older version than one that has already run is no trial, and no update.)
                    if package.installs() && package.id() == USB_DIAG as u32 {
                        let d = &s.board.developer;
                        // SAFETY: as in choose.
                        unsafe {
                            usb_trial_bytes = d.received;
                            core::ptr::copy_nonoverlapping(s.inbox, d.scratch, d.received as usize);
                        }
                        return Next::Rebuild;
                    }
                    if s.update_catalog(RADIO as u32, false) {
                        return Next::Rebuild;
                    }
                }
            }
            STOPWATCH => {
                // Only the stopwatch's checkpoint, through the storage's owner.
                set_words(0, &[0, 0]);
                let there = storage::call(2).words() == 2;
                let saved = word(1);
                ok = there && word(0) != 0;
                set_word(0, if ok { 0 } else { NOT_THERE });
                set_word(2, saved);
                reply(14);
                return Next::Done;
            }
            RESTART if storage::serving() => Self::restart(s),
            REJOIN | JOIN if r.key == REJOIN || r.value != 0 && s.board.developer.network.ready => {
                s.board.developer.network.job = if r.key == JOIN { r.value } else { 0 };
                let lane = Words::at(LANE_BASE);
                unsafe {
                    let next = lane.get(LANE_JOIN).wrapping_add(1);
                    lane.set(LANE_JOIN, if next == 0 { 1 } else { next });
                }
                ok = true;
            }
            COMMAND => {
                let lane = Words::at(LANE_BASE);
                unsafe {
                    lane.set(LANE_COMMAND, r.value);
                    lane.set(LANE_COMMAND + 1, count);
                }
                ok = true;
            }
            START => {
                // Whatever part of a package was there is gone.
                let d = &mut s.board.developer;
                d.empty();
                if (HEADER + SIGNATURE..=HEADER + SERVICE_WINDOW + SIGNATURE).contains(&r.value) {
                    (d.size, d.checksum, ok) = (r.value, count, true);
                }
            }
            PIECE => ok = Self::piece(s, r.value, count),
            OFFER => ok = true,
            _ => {}
        }
        set_word(0, if ok { 0 } else { 2 });
        set_word(1, s.board.developer.size);
        set_word(2, s.board.developer.received);
        set_word(3, s.processes[RADIO].package.map_or(0, Package::crc));
        set_word(4, if r.key == OFFER && s.inbox_valid() { offered(s).id() } else { 0 });
        set_word(5, storage::bank());
        reply(14);
        Next::Done
    }
    /// The next bytes of an upload, which come in order.
    fn piece(s: &mut Supervisor, at: u32, count: u32) -> bool {
        let d = &mut s.board.developer;
        if count == 0 || count > CARRIED as u32 || at != d.received || count > d.size - d.received {
            return false;
        }
        // SAFETY: the inbox is larger than the largest size START takes.
        unsafe { core::ptr::copy_nonoverlapping(carried().as_ptr(), s.inbox.add(at as usize), count as usize) };
        d.received += count;
        if d.received < d.size {
            return true;
        }
        let (bytes, checksum) = (d.received, d.checksum);
        let whole = unsafe { package::catalog_crc32(s.inbox, bytes) } == checksum
            && package::accepted(s.inbox, bytes)
            && HEADER + offered(s).size() + SIGNATURE == bytes;
        if !whole {
            (s.board.developer.received, s.board.developer.size) = (0, 0);
        }
        whole
    }
    /// Every process stops but Storage, which then writes back what it still has; and the phone
    /// restarts. If it cannot, they go on.
    fn restart(s: &mut Supervisor) {
        let others = || (1..TOTAL).filter(|id| *id != STORAGE);
        for id in others().filter(|id| s.processes[*id].running) {
            s.processes[id].suspend();
        }
        set_word(0, 0x5646_4c53);
        if storage::call(14).words() == 14 && word(0) == 0 {
            off_and_restart(s);
        }
        for id in others().filter(|id| s.processes[*id].running) {
            crate::memory::check(unsafe { tcb_resume(s.processes[id].thread) });
        }
    }

    // ---- What Radio may ask of the network ----

    /// The network to join, once.
    pub fn join(&mut self) -> bool {
        let n = &mut self.network;
        if n.job == 0 || !n.ready {
            return false;
        }
        set_word(0, 0);
        set_word(2, n.length);
        set_word(3, core::mem::take(&mut n.job));
        for (i, four) in n.name.chunks_exact(4).enumerate() {
            set_word(4 + i, u32::from_le_bytes([four[0], four[1], four[2], four[3]]));
        }
        true
    }
    /// Its key, for the name Radio gives.
    pub fn network_key(&self, length: u32) {
        let n = &self.network;
        let known = n.ready && length == n.length && carried()[..length as usize] == n.name[..length as usize];
        crate::clear_words();
        if known {
            set_words(4, &n.key);
        }
        set_word(0, if known { 0 } else { NOT_THERE });
    }
    /// The time, from what the computer said it was then.
    pub fn time(&self) -> Option<u32> {
        let n = &self.network;
        if !n.ready {
            return None;
        }
        let seconds = (sel4::counter() - n.at).checked_div(sel4::counter_frequency())?;
        n.time.checked_add(u32::try_from(seconds).ok()?)
    }
}
impl Network {
    fn set(&mut self, r: &Request, count: u32) -> bool {
        if r.key == NETWORK {
            if r.value == 0 || count == 0 || count > 32 {
                return false;
            }
            self.key = [0; 8];
            self.name = [0; 32];
            self.name[..count as usize].copy_from_slice(&carried()[..count as usize]);
            (self.length, self.transaction, self.ready, self.pending) = (count, r.value, false, true);
            return true;
        }
        let time = word(12);
        if !self.pending || r.value != self.transaction || count != 36 || time < EARLIEST_TIME {
            return false;
        }
        self.key = core::array::from_fn(|i| word(4 + i));
        (self.time, self.at, self.ready, self.pending) = (time, sel4::counter(), true, false);
        true
    }
}
/// A request of USB Diagnostics' alone: anything else of it is answered like anyone's.
pub fn is_request(r: &Request) -> bool {
    r.badge == USB_TRANSFER_BADGE && r.op == EXECUTE && r.words == 14
}
// The scratch, after the installed catalog and before the loader's word for its bank.
const _: () = assert!(0x20_0000 - 4 - Board::CATALOG_LIMIT >= HEADER + SERVICE_WINDOW + SIGNATURE);
