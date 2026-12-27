//! The phone on a computer's cable while the system runs: a USB 2 device, 1209:0001, that says how
//! the phone is and takes installs (docs/usb.md on the requests). It is the SM6225's DWC3
//! controller with its Femto PHY, driven by one thread of the supervisor's own that the
//! timekeeper wakes, so it answers while every service is stuck. What it may tell and take is
//! decided in usb_rules.rs; the requests themselves are in usb_requests.rs.
use super::shared::{Number, View};
use super::usb_rules::{self as rules, resource, Answer, Commands, Control, COMMAND_FAILED, TEST_IMAGE};
use super::trace::count;
use super::{glass, shorten_watchdog, stage, trace};
use super::{BOOTED, DISPLAY_PAGE, INSTALL, POWER_PAGE, STOPPING, TIMEOUT_S, TOUCH_NOTE, TOUCH_PAGE};
use super::{DMA_CONTROL, DMA_EVENTS, DWC3, IMEM, INSTALL_VA, PHY_BUS, PHY_REFERENCE, PHY_RESET, QSCRATCH, USB_GCC, USB_PHY};
use crate::layout::POWER;
use crate::memory::{check, place, stop, Words, PAGE};
use crate::registers::{arrived, Registers};
use crate::sel4::{self, first, Cap, Tag};
use crate::{timekeeper, Supervisor, EXECUTE};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

const fn device(va: u64) -> Registers {
    // SAFETY: mapped before the worker starts, and only it drives them; the supervisor stops it first.
    unsafe { Registers::at(va) }
}

// ---- The controller's registers (the DWC3 databook's names) ----
const CORE: Registers = device(DWC3);
const GCTL: usize = 0x110;
const GUSB2PHYCFG: usize = 0x200;
const GUSB3PIPECTL: usize = 0x2c0;
const GEVNTADRLO: usize = 0x400;
const GEVNTADRHI: usize = 0x404;
const GEVNTSIZ: usize = 0x408;
const GEVNTCOUNT: usize = 0x40c;
const DCFG: usize = 0x700;
const DCTL: usize = 0x704;
const DEVTEN: usize = 0x708;
const DSTS: usize = 0x70c;
const DALEPENA: usize = 0x720;
/// Each endpoint's parameters 2, 1 and 0, and its command.
const DEPCMD: usize = 0x800;
const RUN: u32 = 1 << 31;
const HALTED: u32 = 1 << 22;
const ADDRESS: u32 = 0x7f << 3;
/// Qualcomm's wrapper: what the controller is told about the cable's voltage.
const WRAPPER: Registers = device(QSCRATCH);
const HS_PHY_CTRL: usize = 0x810;
const SS_PHY_CTRL: usize = 0x830;

// Commands for an endpoint.
const CONFIGURE: u32 = 1;
const RESOURCES: u32 = 2;
const STALL: u32 = 4;
const CLEAR_STALL: u32 = 5;
const START_TRANSFER: u32 = 6;
const NEW_CONFIGURATION: u32 = 9;
const BUSY: u32 = 1 << 10;

/// Endpoint 0's page of memory: the two transfer blocks, the request, what is sent or received,
/// and the install window's blocks at its end.
const SETUP: usize = 128;
const DATA: usize = 256;
const BULK_BLOCKS: usize = 0xf00;
/// The most one answer has.
pub const MOST: usize = BULK_BLOCKS - DATA;
const _: () = assert!(720 * 3 <= MOST, "a whole row of the screen must fit");
/// Endpoint 1 out, the controller's number 2: one transfer of up to 64 KiB into the install
/// window, as sixteen chained blocks, for its pages are not next to each other. A short packet
/// ends it.
const BULK: u32 = 2;

// Transfer blocks: what a control one is.
const SETUP_PACKET: u32 = 2;
const STATUS_ALONE: u32 = 3;
const STATUS_AFTER_DATA: u32 = 4;
const CONTROL_DATA: u32 = 5;

/// USB works: the worker set the controller up, and it has not failed since.
pub static USB_READY: Number = Number::ZERO;
/// The worker's rounds.
pub static POLLS: Number = Number::ZERO;
/// What wakes it; 0: it polls.
pub static NOTE: AtomicU64 = AtomicU64::new(0);
/// How far the controller's start came, for the Open Runtime to show.
pub static PUBLIC_PHASE: View = View::NONE;

#[derive(Clone, Copy)]
enum Phase {
    Halting = 1,
    CoreReset,
    Endpoints,
    Running,
    Power,
    Clocks,
    Phy,
}
fn checkpoint(phase: Phase) {
    trace().usb_phase.set(phase as u32);
    show(phase as u32);
    arrived();
}
fn show(phase: u32) {
    if let Some(page) = PUBLIC_PHASE.words() {
        unsafe { page.set(0, phase) };
    }
}

/// Where a control request is.
#[derive(Clone, Copy, PartialEq)]
pub enum Stage {
    /// Waiting for one.
    Idle = 0,
    Sending = 1,
    /// A request without data: its status stage is still to come.
    Accepted = 2,
    /// Sent; the computer's status stage is still to come.
    Sent = 3,
    Receiving = 5,
    Received = 6,
}
#[derive(Clone, Copy)]
pub enum Restart {
    No,
    Phone,
    Bootloader,
}
/// The install that a control write's data is for.
#[derive(Clone, Copy)]
pub struct Incoming {
    pub request: u32,
    pub length: u32,
    pub at: u32,
}

/// The worker's own. The supervisor sets the addresses while it is stopped.
pub struct Usb {
    /// The addresses the controller knows its memory by: the events, endpoint 0's page and the
    /// install window's pages.
    pub events: u64,
    pub control_page: u64,
    pub window: [u64; 16],
    event_at: usize,
    control: Control,
    stage: Stage,
    sent: u32,
    pub asked: u32,
    /// When the request under way came; 0: none.
    pub busy_since: u64,
    incoming: Incoming,
    pub restart: Restart,
    /// Why the last restart to the bootloader did not happen: 1 Power does not run, 2 it refused.
    pub restart_error: u32,
    bulk_ready: bool,
    bulk_active: bool,
    bulk_resource: u32,
    /// An install's commit that waits for the block before it.
    commit_waiting: bool,
    /// Requests that went wrong, errors of the controller, and how often it was set up again.
    errors: u32,
    erratic: u32,
    restarts: u32,
    /// Counts the fingerprint service's commands, and a test image's failing draws.
    pub finger_commands: u32,
    pub test_draws: u32,
}
static mut USB: Usb = Usb {
    events: 0,
    control_page: 0,
    window: [0; 16],
    event_at: 0,
    control: Control::NEW,
    stage: Stage::Idle,
    sent: 0,
    asked: 0,
    busy_since: 0,
    incoming: Incoming { request: 0, length: 0, at: 0 },
    restart: Restart::No,
    restart_error: 0,
    bulk_ready: false,
    bulk_active: false,
    bulk_resource: 0,
    commit_waiting: false,
    errors: 0,
    erratic: 0,
    restarts: 0,
    finger_commands: 0,
    test_draws: 0,
};
/// SAFETY: the worker does not run.
pub unsafe fn usb() -> &'static mut Usb {
    &mut *&raw mut USB
}

// ---- Memory the controller or the Open Runtime has too ----

/// Clean and invalidate the lines of [from, to): the Open Runtime reads the same pages through a
/// mapping of its own, and the controller does not look into the cache.
pub fn flush(from: u64, to: u64) {
    for line in (from & !63..to).step_by(64) {
        unsafe { core::arch::asm!("dc civac, {}", in(reg) place(line), options(nostack, preserves_flags)) };
    }
    arrived();
}
/// The data of a control request.
pub fn data() -> &'static mut [u8; MOST] {
    // SAFETY: only the worker is here, and never while the controller has a transfer of it.
    unsafe { &mut *(place(DMA_CONTROL + DATA as u64) as *mut [u8; MOST]) }
}
/// The install window: a control page, then 64 KiB of data.
pub fn install() -> Option<&'static [AtomicU32; 1024]> {
    unsafe { INSTALL.at() }
}
/// Write one transfer block, `at` bytes into endpoint 0's page.
fn block(at: usize, address: u64, length: u32, control: u32) {
    let block = Words::at(DMA_CONTROL + at as u64);
    for (i, word) in [address as u32, (address >> 32) as u32, length, control].into_iter().enumerate() {
        unsafe { block.set(i, word) };
    }
}

// ---- Time ----

fn hz() -> u64 {
    match sel4::counter_frequency() {
        0 => 19_200_000,
        hz => hz,
    }
}
fn delay_us(us: u64) {
    let start = sel4::counter();
    let ticks = (sel4::counter_frequency() * us).div_ceil(1_000_000);
    while sel4::counter() - start < ticks {}
}
/// Ten milliseconds at most.
fn wait_for(registers: Registers, offset: usize, mask: u32, expected: u32) -> bool {
    let start = sel4::counter();
    let limit = sel4::counter_frequency() / 100;
    loop {
        if registers.read(offset) & mask == expected {
            return true;
        }
        if sel4::counter() - start >= limit {
            return false;
        }
    }
}
/// Change the bits of `mask`, and read them back.
fn update(registers: Registers, offset: usize, mask: u32, value: u32) {
    registers.command(offset, registers.read(offset) & !mask | value);
    registers.read(offset);
}

// ---- What the computer may do, and its finger ----

/// What Display says a computer may do now: read for each request, and again after what was
/// copied for it.
pub fn allowed_now() -> u32 {
    arrived();
    if STOPPING.get() != 0 {
        return 0;
    }
    let Some(page) = (unsafe { DISPLAY_PAGE.at::<[AtomicU32; 1024]>() }) else { return 0 };
    let word = page[rules::WORD].load(Acquire);
    arrived();
    word
}
pub fn allows(kind: u32, request: u32, value: u32, word: u32) -> bool {
    rules::may(kind, request, value, word, TEST_IMAGE) == Answer::Yes
}
/// The one writer of Touch's mailbox. A touch, and the end of one, is counted before it is there
/// to act on (trusted_ui.rs `cable_touched`).
pub fn finger(sample: u32) {
    let Some(mailbox) = (unsafe { TOUCH_PAGE.at::<AtomicU32>() }) else { return };
    if let Some(control) = install() {
        if rules::touched(mailbox.load(Acquire), sample, TEST_IMAGE) {
            control[rules::TOUCHES].fetch_add(1, SeqCst);
        }
    }
    mailbox.store(sample, Release);
    match TOUCH_NOTE.load(Relaxed) {
        0 => {}
        note => unsafe { sel4::signal(note) },
    }
}
/// The key held from the cable goes up when the cable or the leave to hold it goes: held for
/// good, it would hide the real one (power.rs).
fn lift_key(word: u32) {
    if !TEST_IMAGE || allows(rules::WRITE, rules::TEST, 0, word) {
        return;
    }
    if let Some(control) = install() {
        if control[rules::KEY].load(Relaxed) != 0 {
            control[rules::KEY].store(0, SeqCst);
        }
    }
}
/// A finger held from the cable goes up when the passcode pad or a question comes, so the
/// person's own finger is the one that counts.
fn lift_finger() {
    lift_key(allowed_now());
    let Some(mailbox) = (unsafe { TOUCH_PAGE.at::<AtomicU32>() }) else { return };
    let sample = mailbox.load(Acquire);
    if let Some(lifted) = rules::lift(sample, allowed_now(), TEST_IMAGE) {
        finger(lifted);
    }
}
/// Hand an install to the Open Runtime, if it is still allowed: the switch may have gone off
/// since its data came.
fn commit() {
    if allows(rules::WRITE, rules::COMMIT, 0, allowed_now()) {
        if let Some(control) = install() {
            control[0].fetch_add(1, Release);
        }
    }
}
/// Whether a computer has the phone as its device, for Power's charging.
static CONFIGURED: Number = Number::ZERO;
fn configured(yes: bool) {
    CONFIGURED.set(yes as u32);
    tell_power();
}
pub fn tell_power() {
    if let Some(page) = POWER_PAGE.words() {
        unsafe { page.set(16, CONFIGURED.get()) };
        arrived();
    }
}

// ---- The controller ----

pub struct Controller;
impl Commands for Controller {
    fn command(&mut self, endpoint: u32, command: u32, parameters: [u32; 3]) -> u32 {
        let at = DEPCMD + 16 * endpoint as usize;
        for (i, parameter) in parameters.into_iter().rev().enumerate() {
            CORE.command(at + 4 * i, parameter);
        }
        CORE.command(at + 12, command | BUSY);
        let mut answer = 0;
        for _ in 0..200_000 {
            answer = CORE.read(at + 12);
            if answer & BUSY == 0 {
                break;
            }
        }
        // The first failure is kept: the endpoint, the command, and its status and busy bits.
        let first = &trace().usb_command_error;
        if answer & COMMAND_FAILED != 0 && first.get() == 0 {
            first.set(endpoint << 24 | (command & 0xf) << 16 | answer & COMMAND_FAILED);
            arrived();
        }
        answer
    }
    fn settle(&mut self) {
        delay_us(100);
    }
}
fn command(endpoint: u32, command: u32, parameters: [u32; 3]) -> bool {
    Controller.command(endpoint, command, parameters) & COMMAND_FAILED == 0
}
/// Endpoint 0's two halves, for packets of this size. `modify`: they are set up already.
fn configure_control(packet: u32, modify: bool) {
    for half in 0..2 {
        command(half, CONFIGURE, [packet << 3 | (modify as u32) << 31, half << 25 | 1 << 8 | 1 << 10, 0]);
    }
}

/// The power domain and the clocks (Khaje's GCC, USB30 primary, from the factory's device tree):
/// the controller may be touched once they say that they are ready.
fn power_up() -> bool {
    const GCC: Registers = device(USB_GCC);
    const DOMAIN: usize = 4;
    checkpoint(Phase::Power);
    GCC.command(DOMAIN, GCC.read(DOMAIN) & !1);
    if !wait_for(GCC, DOMAIN, 1 << 31, 1 << 31) {
        return false;
    }
    checkpoint(Phase::Clocks);
    // Master, sleep, UTMI, configuration AXI, system AXI.
    for branch in [0x10, 0x14, 0x18, 0x84, 0x80] {
        GCC.command(branch, GCC.read(branch) | 1);
        if !wait_for(GCC, branch, 1 << 31, 0) {
            return false;
        }
    }
    true
}
/// Synopsys' Femto high-speed PHY, tuned as RETUS boards are (hsphy@1613000).
fn start_phy() {
    const RESET: Registers = device(PHY_RESET);
    const PHY: Registers = device(USB_PHY);
    update(RESET, 0, 1, 1);
    delay_us(125);
    update(RESET, 0, 1, 0);
    update(PHY, 0x94, 2, 2); // common control override
    update(PHY, 0x50, 2, 2); // power-on reset
    update(PHY, 0x54, 0x70, 0);
    update(PHY, 0x58, 0x20, 0x20); // tune the PLL
    update(PHY, 0xa0, 3, 2); // reference clock
    update(PHY, 0x58, 0x10, 0x10);
    // As a device: the cable's voltage is there.
    update(PHY, 0x60, 1, !cfg!(fogona_usb_host) as u32);
    PHY.command(0x6c, 0xa6);
    PHY.command(0x70, 0x2a);
    PHY.command(0x74, 0x1a);
    update(PHY, 0x5c, 1, 1);
    update(PHY, 0x64, 0xc, 0xc); // no suspend during the start
    update(PHY, 0x3c, 1, 1);
    update(PHY, 0x54, 4, 0); // out of the analog power-down
    update(PHY, 0x50, 2, 0);
    update(PHY, 0x64, 8, 0);
    update(PHY, 0x94, 2, 0);
}
/// Power, clocks, PHY and the controller's reset.
fn start_core() -> bool {
    if !power_up() {
        return false;
    }
    checkpoint(Phase::Halting);
    CORE.command(DCTL, CORE.read(DCTL) & !RUN);
    if !(0..100_000).any(|_| CORE.read(DSTS) & HALTED != 0) {
        return false;
    }
    checkpoint(Phase::Phy);
    const BUS: Registers = device(PHY_BUS);
    update(device(PHY_REFERENCE), 0, 1, 1);
    update(BUS, 8, 1, 1);
    if !wait_for(BUS, 8, 1 << 31, 0) {
        return false;
    }
    start_phy();
    // A high-speed device: PIPE is clocked from UTMI while the SuperSpeed PHY is off.
    const PIPE: usize = 0x808;
    update(WRAPPER, PIPE, 1 << 8, 1 << 8);
    delay_us(5);
    update(WRAPPER, PIPE, 9, 9);
    delay_us(5);
    update(WRAPPER, PIPE, 1 << 8, 0);
    checkpoint(Phase::CoreReset);
    const RESET: u32 = 1 << 30;
    CORE.command(DCTL, RESET);
    (0..1_000_000).any(|_| CORE.read(DCTL) & RESET == 0)
}
/// Take the phone off the cable.
pub fn detach() {
    CORE.command(DCTL, CORE.read(DCTL) & !RUN);
}
/// Restart the phone: the kernel does it for this character.
pub fn restart_phone() {
    detach();
    for _ in 0..2_000_000 {
        core::hint::spin_loop();
    }
    unsafe { sel4::debug_put(4) };
}

impl Usb {
    /// DSTS, DCTL and GUSB2PHYCFG.
    pub fn registers(&self) -> [u32; 3] {
        [CORE.read(DSTS), CORE.read(DCTL), CORE.read(GUSB2PHYCFG)]
    }
    pub fn endpoint_state(&self) -> u64 {
        let c = &self.control;
        (c.resource[1] as u64) << 28
            | (c.resource[0] as u64) << 20
            | (self.stage as u64) << 16
            | (c.active[1] as u64) << 9
            | (c.active[0] as u64) << 8
            | self.errors as u64 & 0xff
    }
    pub fn trouble(&self) -> u64 {
        (self.restarts as u64) << 16 | self.erratic as u64 & 0xffff
    }

    /// Set the controller up as a device. It says that USB is ready if all of it went well.
    fn start(&mut self) {
        if !start_core() {
            return;
        }
        checkpoint(Phase::Endpoints);
        CORE.command(GCTL, CORE.read(GCTL) & !(3 << 12) | 2 << 12 | 1);
        CORE.command(GUSB2PHYCFG, CORE.read(GUSB2PHYCFG) & !(1 << 6 | 1 << 8));
        CORE.command(GUSB3PIPECTL, CORE.read(GUSB3PIPECTL) & !(1 << 17));
        WRAPPER.command(HS_PHY_CTRL, WRAPPER.read(HS_PHY_CTRL) | 1 << 20 | 1 << 28);
        WRAPPER.command(SS_PHY_CTRL, WRAPPER.read(SS_PHY_CTRL) | 1 << 24);
        CORE.command(GEVNTADRLO, self.events as u32);
        CORE.command(GEVNTADRHI, (self.events >> 32) as u32);
        CORE.command(GEVNTSIZ, PAGE as u32);
        let old = CORE.read(GEVNTCOUNT) & 0xffff;
        if old != 0 {
            CORE.command(GEVNTCOUNT, old);
        }
        self.event_at = 0;
        CORE.command(DCFG, 1 << 17);
        CORE.command(DEVTEN, 7 | 1 << 9);
        command(0, NEW_CONFIGURATION, [0; 3]);
        configure_control(64, false);
        command(0, RESOURCES, [1, 0, 0]);
        command(1, RESOURCES, [1, 0, 0]);
        CORE.command(DALEPENA, 3);
        self.expect_request();
        let refused = trace().usb_command_error.get();
        if refused != 0 {
            show(1 << 31 | refused);
            return;
        }
        CORE.command(DCTL, CORE.read(DCTL) & !(0xf << 9) | RUN);
        checkpoint(Phase::Running);
        USB_READY.set(1);
    }

    // ---- Endpoint 0 ----

    fn transfer(&mut self, endpoint: usize, address: u64, length: u32, kind: u32) {
        // Ready for the controller, the last of its transfer, and an event when it is done.
        block(16 * endpoint, address, length, kind << 4 | 1 << 11 | 1 << 10 | 1 << 1 | 1);
        arrived();
        self.control.start(&mut Controller, endpoint, self.control_page + 16 * endpoint as u64);
    }
    fn data_transfer(&mut self, endpoint: usize, length: u32, kind: u32) {
        self.transfer(endpoint, self.control_page + DATA as u64, length, kind);
    }
    fn expect_request(&mut self) {
        self.stage = Stage::Idle;
        self.busy_since = 0;
        self.transfer(0, self.control_page + SETUP as u64, 8, SETUP_PACKET);
    }
    fn end_control(&mut self) {
        self.control.end(&mut Controller, 1);
        self.control.end(&mut Controller, 0);
    }
    /// The answer to a request that is not one of ours, or not allowed.
    pub fn refuse(&mut self) {
        self.end_control();
        command(0, STALL, [0; 3]);
        self.expect_request();
    }
    pub fn accept(&mut self) {
        self.stage = Stage::Accepted;
    }
    /// Send this many bytes of `data`.
    pub fn send(&mut self, length: usize) {
        self.sent = length as u32;
        self.stage = Stage::Sending;
        self.data_transfer(1, length as u32, CONTROL_DATA);
    }
    /// Wait for an install's data. Whole packets come: 64 bytes at least.
    pub fn receive(&mut self, incoming: Incoming) {
        let space = incoming.length.next_multiple_of(64);
        let (va, address) = if incoming.request == rules::DATA {
            (INSTALL_VA + PAGE + incoming.at as u64, self.window[incoming.at as usize / PAGE as usize])
        } else {
            (DMA_CONTROL + DATA as u64, self.control_page + DATA as u64)
        };
        self.incoming = incoming;
        flush(va, va + space as u64);
        self.stage = Stage::Receiving;
        self.transfer(0, address, space, CONTROL_DATA);
    }
    /// A control write's data has landed: an install's stays where it is; a commit is copied to
    /// the control page, and counted there for the Open Runtime (runtime/open/mod.rs
    /// `usb_installs`).
    fn received(&mut self) {
        let Incoming { request, length, at } = self.incoming;
        if request == rules::DATA {
            let va = INSTALL_VA + PAGE + at as u64;
            return flush(va, va + length.next_multiple_of(64) as u64);
        }
        let va = DMA_CONTROL + DATA as u64;
        flush(va, va + 256);
        let name = place(INSTALL_VA + 16) as *mut u8;
        for (i, byte) in data()[..200].iter().enumerate() {
            unsafe { name.add(i).write_volatile(if i < length as usize { *byte } else { 0 }) };
        }
        // A block the controller has not yet said it has holds the commit back until it has.
        if self.bulk_active {
            self.commit_waiting = true;
        } else {
            commit();
        }
    }

    // ---- The install window's endpoint ----

    fn end_bulk(&mut self) {
        if self.bulk_active && self.bulk_resource != 0 {
            command(BULK, rules::END_TRANSFER | self.bulk_resource << 16, [0; 3]);
        }
        self.bulk_active = false;
        self.bulk_resource = 0;
    }
    fn close_bulk(&mut self) {
        self.end_bulk();
        self.bulk_ready = false;
    }
    fn open_bulk(&mut self) {
        self.close_bulk();
        // Transfer resources from 2 up (endpoint 0's are 0 and 1), then the endpoint: bulk,
        // packets of 512 bytes, and events for the end of a transfer and of a part of it.
        command(0, NEW_CONFIGURATION | 2 << 16, [0; 3]);
        if !command(BULK, CONFIGURE, [2 << 1 | 512 << 3, 1 << 8 | 1 << 9 | BULK << 25, 0]) || !command(BULK, RESOURCES, [1, 0, 0]) {
            return;
        }
        CORE.command(DALEPENA, CORE.read(DALEPENA) | 1 << BULK);
        self.bulk_ready = true;
    }
    /// The next block of an install comes as one bulk transfer.
    pub fn expect_block(&mut self) -> bool {
        if !self.bulk_ready || !INSTALL.mapped() {
            return false;
        }
        self.end_bulk();
        flush(INSTALL_VA + PAGE, INSTALL_VA + 17 * PAGE);
        for (i, address) in self.window.into_iter().enumerate() {
            // All but the last are chained; the last ends the transfer and says so. A short
            // packet says so too.
            let last = if i < 15 { 1 << 2 } else { 1 << 1 | 1 << 11 };
            block(BULK_BLOCKS + 16 * i, address, PAGE as u32, 1 << 4 | 1 << 10 | 1 | last);
        }
        arrived();
        let blocks = self.control_page + BULK_BLOCKS as u64;
        let answer = Controller.command(BULK, START_TRANSFER, [(blocks >> 32) as u32, blocks as u32, 0]);
        if answer & COMMAND_FAILED != 0 {
            return false;
        }
        self.bulk_resource = resource(answer);
        self.bulk_active = true;
        true
    }

    // ---- The standard requests that change the device ----

    pub fn set_address(&mut self, address: u32) {
        CORE.command(DCFG, CORE.read(DCFG) & !ADDRESS | (address & 0x7f) << 3);
        configured(address != 0);
    }
    pub fn set_configuration(&mut self, configuration: u32) {
        if configuration != 0 {
            self.open_bulk();
        } else {
            self.close_bulk();
        }
        configured(configuration != 0);
    }

    // ---- What the controller says ----

    fn poll(&mut self) {
        if USB_READY.get() == 0 {
            return;
        }
        let mut left = CORE.read(GEVNTCOUNT) & 0xfffc;
        while left >= 4 {
            arrived();
            let event = unsafe { Words::at(DMA_EVENTS).get(self.event_at) };
            self.event_at = (self.event_at + 1) % (PAGE as usize / 4);
            CORE.command(GEVNTCOUNT, 4);
            left -= 4;
            if event & 1 == 0 {
                self.endpoint_event(event >> 1 & 0x1f, event >> 6 & 0xf, event >> 12 & 3);
            } else if !self.device_event(event >> 8 & 0xf) {
                return;
            }
        }
    }
    /// Whether the controller goes on.
    fn device_event(&mut self, event: u32) -> bool {
        const DISCONNECTED: u32 = 0;
        const RESET: u32 = 1;
        const CONNECTED: u32 = 2;
        const ERRATIC: u32 = 9;
        if event == DISCONNECTED || event == RESET {
            finger(0);
            lift_key(0);
            // The install endpoint waits for the next SET_CONFIGURATION, and a commit that was
            // held back is dropped with its block.
            self.close_bulk();
            self.commit_waiting = false;
            configured(false);
            self.restart = Restart::No;
        }
        match event {
            // Forget what the old computer asked: the reset at the next attachment waits for a
            // new request.
            DISCONNECTED => self.forget_request(),
            RESET => {
                count(&trace().usb_reset);
                self.control.end(&mut Controller, 1);
                if self.stage != Stage::Idle {
                    self.control.end(&mut Controller, 0);
                }
                CORE.command(DCFG, CORE.read(DCFG) & !ADDRESS);
                command(0, CLEAR_STALL, [0; 3]);
                if !self.control.active[0] {
                    self.expect_request();
                }
            }
            CONNECTED => {
                count(&trace().usb_connect);
                const SUPER_SPEED: u32 = 4;
                configure_control(if CORE.read(DSTS) & 7 == SUPER_SPEED { 512 } else { 64 }, true);
                if !self.control.active[0] {
                    self.expect_request();
                }
            }
            ERRATIC => {
                self.erratic = self.erratic.wrapping_add(1);
                self.close_bulk();
                self.commit_waiting = false;
                self.forget_request();
                USB_READY.set(0);
                return false;
            }
            _ => {}
        }
        true
    }
    fn forget_request(&mut self) {
        self.end_control();
        self.stage = Stage::Idle;
        self.busy_since = 0;
    }
    fn endpoint_event(&mut self, endpoint: u32, event: u32, status: u32) {
        const COMPLETE: u32 = 1;
        const IN_PROGRESS: u32 = 2;
        const NOT_READY: u32 = 3;
        match event {
            // An install's block landed: all 64 KiB, or a short packet ended it.
            COMPLETE | IN_PROGRESS if endpoint == BULK => {
                if self.bulk_active {
                    // A complete transfer has given its resource back already.
                    self.bulk_active = event != COMPLETE;
                    self.end_bulk();
                    flush(INSTALL_VA + PAGE, INSTALL_VA + 17 * PAGE);
                    if core::mem::take(&mut self.commit_waiting) {
                        commit();
                    }
                }
            }
            COMPLETE if endpoint < 2 => {
                self.control.active[endpoint as usize] = false;
                self.complete(endpoint);
            }
            NOT_READY if endpoint < 2 => self.wanted(endpoint, status),
            _ => {}
        }
    }
    /// A transfer of endpoint 0 is done.
    fn complete(&mut self, endpoint: u32) {
        match (endpoint, self.stage) {
            (0, Stage::Idle) => {
                count(&trace().usb_setup);
                self.busy_since = sel4::counter();
                self.request(unsafe { (place(DMA_CONTROL + SETUP as u64) as *const [u8; 8]).read_volatile() });
            }
            (1, Stage::Sending) if rules::needs_empty(self.sent, self.asked) => {
                self.sent = 0;
                self.data_transfer(1, 0, CONTROL_DATA);
            }
            (1, Stage::Sending) => self.stage = Stage::Sent,
            (0, Stage::Receiving) => {
                self.received();
                self.stage = Stage::Received;
            }
            // The whole request is over.
            (1, Stage::Accepted | Stage::Received) | (0, Stage::Sent) => {
                match self.restart {
                    Restart::No => {}
                    Restart::Phone => restart_phone(),
                    Restart::Bootloader => self.restart_to_bootloader(),
                }
                self.expect_request();
            }
            _ => self.wrong(),
        }
    }
    /// The computer asks for data (1) or a status stage (2) that no transfer is there for.
    fn wanted(&mut self, endpoint: u32, stage: u32) {
        let idle = !self.control.active[endpoint as usize];
        match (endpoint, self.stage) {
            (1, Stage::Accepted) if stage == 2 && idle => self.data_transfer(1, 0, STATUS_ALONE),
            (1, Stage::Received) if stage == 2 && idle => self.data_transfer(1, 0, STATUS_AFTER_DATA),
            (0, Stage::Sent) if stage == 2 && idle => self.data_transfer(0, 0, STATUS_AFTER_DATA),
            // It has enough of what is being sent.
            (0, Stage::Sending) if stage == 2 => {
                self.control.end(&mut Controller, 1);
                self.stage = Stage::Sent;
                self.data_transfer(0, 0, STATUS_AFTER_DATA);
            }
            (0, Stage::Idle) if idle => self.expect_request(),
            _ if idle && (stage == 1 || stage == 2) => self.wrong(),
            _ => {}
        }
    }
    fn wrong(&mut self) {
        self.errors = self.errors.wrapping_add(1);
        self.refuse();
    }

    /// Power serializes all transactions on the PMIC's channel for it. The mark in Qualcomm's
    /// IMEM says the same.
    fn restart_to_bootloader(&mut self) {
        const KEY: u64 = 0x4062;
        self.restart = Restart::No;
        if !root!(processes[POWER].running) {
            self.restart_error = 1;
            return;
        }
        let power = root!(processes[POWER].endpoint);
        let (tag, answer) = unsafe { sel4::call(power, Tag::new(0, 0, 4), [EXECUTE as u64, KEY, 1, 0]) };
        if tag.words() == 0 || answer[0] != 0 {
            self.restart_error = 2;
            return;
        }
        self.restart_error = 0;
        detach();
        for _ in 0..2_000_000 {
            core::hint::spin_loop();
        }
        device(IMEM).command(0x65c, 0x7766_5500);
        unsafe { sel4::debug_put(4) };
    }

    // ---- The worker ----

    /// Twice a second: is the controller still there, and does endpoint 0 still wait?
    fn healthy(&mut self) -> bool {
        let (control, status) = (CORE.read(DCTL), CORE.read(DSTS));
        if control & RUN == 0 || status & HALTED != 0 {
            return false;
        }
        let idle = self.stage == Stage::Idle;
        if idle && !self.control.active[0] {
            self.expect_request();
        }
        !self.control.stuck(self.stage == Stage::Idle)
    }
    fn work(&mut self) -> ! {
        let hz = hz();
        let mut tried = sel4::counter();
        let mut checked = tried;
        self.start();
        loop {
            wait_if_woken();
            let now = sel4::counter();
            if USB_READY.get() == 0 && (tried == 0 || now - tried > 2 * hz) {
                trace().usb_command_error.set(0);
                self.control.active = [false; 2];
                self.stage = Stage::Idle;
                self.busy_since = 0;
                (self.bulk_active, self.bulk_resource, self.bulk_ready, self.commit_waiting) = (false, 0, false, false);
                self.restart = Restart::No;
                self.start();
                tried = sel4::counter();
                checked = tried;
            }
            self.poll();
            lift_finger();
            if USB_READY.get() != 0 {
                let now = sel4::counter();
                if self.stage != Stage::Idle && self.busy_since != 0 && now > self.busy_since && now - self.busy_since > hz {
                    self.wrong();
                }
                if now - checked >= hz / 2 {
                    checked = now;
                    if !self.healthy() {
                        self.restarts = self.restarts.wrapping_add(1);
                        USB_READY.set(0);
                        tried = 0;
                    }
                }
            }
            POLLS.count();
            if !timekeeper::ready() {
                unsafe { sel4::yield_now() };
            }
        }
    }
}
fn wait_if_woken() {
    if timekeeper::ready() {
        unsafe { sel4::receive(NOTE.load(Relaxed)) };
    }
}

#[repr(align(16))]
struct Stack(#[allow(dead_code)] [u8; if cfg!(fogona_usb_host) { 16384 } else { 4096 }]);
static mut STACK: Stack = Stack([0; size_of::<Stack>()]);
static mut THREAD: Cap = 0;

/// Once the timekeeper is set up and the trace is mapped.
pub fn start_worker(s: &mut Supervisor) {
    // Below everything else if it has to poll.
    const POLLING: u32 = 100;
    let note = timekeeper::make(&mut s.memory, sel4::OBJECT_NOTIFICATION);
    let thread = timekeeper::make(&mut s.memory, sel4::OBJECT_TCB);
    let (Some(note), Some(thread)) = (note, thread) else { stop() };
    NOTE.store(note, Release);
    let mut registers = [0; sel4::REGISTERS];
    registers[0] = worker as extern "C" fn() -> ! as usize as u64;
    registers[1] = &raw const STACK as u64 + size_of::<Stack>() as u64;
    // SAFETY: the thread's entry and its own stack.
    unsafe {
        check(sel4::tcb_configure(thread, 0, first::CNODE, 0, first::VSPACE, 0, 0));
        check(sel4::tcb_set_priority(thread, first::TCB, rules::priority(timekeeper::ready(), POLLING)));
        let now = sel4::counter();
        BOOTED.store(now, Relaxed);
        if TIMEOUT_S != 0 {
            shorten_watchdog(now);
        }
        stage(10);
        trace().wire_stage.set(10);
        glass::mark(8, glass::GREEN);
        THREAD = thread;
        check(sel4::tcb_write_registers(thread, true, &registers));
    }
}
/// Before the timekeeper stops, which wakes it.
pub fn stop_worker() {
    // SAFETY: the supervisor's own thread.
    let thread = unsafe { core::mem::take(&mut *&raw mut THREAD) };
    if thread == 0 {
        return;
    }
    if USB_READY.get() != 0 {
        detach();
        USB_READY.set(0);
    }
    unsafe { sel4::tcb_suspend(thread) };
    #[cfg(fogona_usb_host)]
    host::stop();
    NOTE.store(0, Release);
}
/// It has no IPC buffer: everything it calls passes its arguments in registers.
extern "C" fn worker() -> ! {
    #[cfg(fogona_usb_host)]
    host::serve();
    #[cfg(not(fogona_usb_host))]
    // SAFETY: this thread's, from here on.
    unsafe { usb() }.work()
}

/// A developer's image that is the computer itself, for one serial adapter (usb_host.rs).
#[cfg(fogona_usb_host)]
mod host {
    use super::*;

    extern "C" {
        fn serial_worker(events: u32, control: u32, scratch: *const [u32; 4], request: *mut u32, reply: *mut u32) -> !;
    }
    static STARTED: Number = Number::ZERO;
    static mut SCRATCH: [u32; 4] = [0; 4];
    /// The addresses of the host controller's spare memory.
    pub fn scratch() -> *mut [u32; 4] {
        &raw mut SCRATCH
    }

    #[no_mangle]
    extern "C" fn serial_ms() -> u64 {
        sel4::counter() / (sel4::counter_frequency() / 1000)
    }
    #[no_mangle]
    extern "C" fn serial_wait() {
        if timekeeper::ready() {
            wait_if_woken();
        } else {
            unsafe { sel4::yield_now() };
        }
    }
    #[no_mangle]
    extern "C" fn serial_permitted() -> bool {
        const ALL: u32 = rules::ON | rules::UNLOCKED | rules::CLEAR;
        rules::bits(allowed_now()) & ALL == ALL
    }
    /// USB 2 only, and never a voltage on the cable that is not there.
    fn start() {
        if !start_core() {
            return;
        }
        update(CORE, GUSB2PHYCFG, 1 << 6 | 1 << 8, 0);
        update(WRAPPER, HS_PHY_CTRL, 1 << 20 | 1 << 28, 0);
        update(WRAPPER, SS_PHY_CTRL, 1 << 24, 0);
        update(CORE, GCTL, 3 << 12, 1 << 12 | 1);
        delay_us(1000);
        STARTED.set(1);
    }
    pub fn serve() -> ! {
        STARTED.set(0);
        start();
        let usb = unsafe { usb() };
        if let (1, Some(phase), 0) = (STARTED.get(), PUBLIC_PHASE.words(), usb.events >> 32 | usb.control_page >> 32) {
            // Installs are off here: the words from 256 on of the install control page take the
            // requests, those of the USB status the replies.
            unsafe {
                serial_worker(usb.events as u32, usb.control_page as u32, scratch(), Words::at(INSTALL_VA).0.add(256), phase.0.add(256))
            }
        }
        loop {
            serial_wait();
        }
    }
    /// Stop the host controller, once the worker is stopped.
    pub fn stop() {
        const XHCI: Registers = device(super::super::DWC3_HOST);
        if STARTED.get() == 0 {
            return;
        }
        let run = (XHCI.read(0) & 255) as usize;
        XHCI.command(run, 0);
        if !wait_for(XHCI, run + 4, 1, 1) {
            crate::memory::stop();
        }
        update(CORE, GCTL, 3 << 12, 2 << 12);
        STARTED.set(0);
    }
}
#[cfg(fogona_usb_host)]
pub use host::scratch as host_scratch;
