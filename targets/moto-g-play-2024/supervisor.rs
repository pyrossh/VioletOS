//! The Moto G Play 2024's part of the supervisor (fogona, Qualcomm's SM6225): its registers and
//! memory, where its catalogs are, and what only the supervisor does for a service. In files of
//! its own: which service has which page (devices.rs), the display engine (display_engine.rs),
//! the CPU's clocks and heat (cpu_clock.rs), how fast the GPU may run (gpu_guard.rs, and
//! gpu_limits.rs for the rules), USB (usb_device.rs drives it, usb_requests.rs answers, by the
//! rules of usb_rules.rs, usb_status.rs writes the status), the watchdog's rules
//! (boot_watchdog.rs), what a start leaves for the next one to show (trace.rs), the page Radio
//! and the loader write (wlan/handoff.rs), and the marks on the glass (glass.rs).
//!
//! The USB worker and the timekeeper's thread look at what the supervisor does, but change
//! nothing of it: all they share is in this file's statics, and a page they look into is behind a
//! `View`.

use crate::cores::{Cores, BIG_FIRST};
use crate::hooks::Hooks;
use crate::layout::*;
use crate::memory::{check, own, place, stop, Window, Words, PAGE};
use crate::package::{self, Package, Rules, ARCH};
use crate::registers::{arrived, Registers};
use crate::sel4::{self, first, Cap, ALL_RIGHTS, CACHEABLE, EXECUTE_NEVER, READ, WRITE};
use crate::{storage, ticks, timekeeper, Supervisor, MARK_SLOT};
use boot_watchdog::{Do, Watchdog};
use core::sync::atomic::{AtomicU64, Ordering::*};
use handoff::Handoff;
use shared::{Number, Shared, View};
use trace::Trace;

/// A word of the supervisor's own state, for the other threads.
macro_rules! root {
    ($($field:tt)*) => {
        // SAFETY: one volatile read; the supervisor's thread writes it whole.
        unsafe { core::ptr::addr_of!(crate::SUPERVISOR.$($field)*).read_volatile() }
    };
}

mod boot_watchdog;
mod cpu_clock;
mod devices;
mod display_engine;
mod glass;
mod gpu_guard;
mod gpu_limits;
#[path = "wlan/handoff.rs"]
mod handoff;
mod shared;
mod trace;
mod usb_device;
mod usb_requests;
mod usb_rules;
mod usb_status;

/// What only this board remembers.
pub struct State {
    pieces: devices::Pieces,
    watchdog: Watchdog,
    /// The modem is started once: its firmware cannot be again.
    modem_tried: bool,
    /// What the bootloader had the display engine show.
    boot_layers: u32,
    frame_interrupt: Cap,
    gpu_interrupt: Cap,
    /// The GPU service's deadlines are signalled on this.
    gpu_timer: Option<Cap>,
}
impl State {
    pub const NEW: State = State {
        pieces: devices::Pieces::NONE,
        watchdog: Watchdog::NEW,
        modem_tried: false,
        boot_layers: 0,
        frame_interrupt: 0,
        gpu_interrupt: 0,
        gpu_timer: None,
    };
}
pub struct Board;

// ---- What this image has (build.py) ----

/// The audio DSP plays and records.
const AUDIO_DSP: bool = cfg!(daily_audio);
const FINGER: bool = cfg!(fp_service);
/// A number the build is given; 0: none.
const fn number(text: Option<&str>) -> u64 {
    let Some(text) = text else { return 0 };
    let (text, mut i, mut value) = (text.as_bytes(), 0, 0);
    while i < text.len() {
        value = value * 10 + (text[i] - b'0') as u64;
        i += 1;
    }
    value
}
/// A developer's image restarts after this many seconds.
const TIMEOUT_S: u64 = number(option_env!("VIOLET_FOGONA_TIMEOUT_SEC"));

// ---- Where things are mapped here (0x0e000000 up; clear of the core's 0x00100000 to 0x0c100000) ----

const DWC3: u64 = 0x0e00_0000;
const QSCRATCH: u64 = 0x0e00_2000;
const IMEM: u64 = 0x0e00_3000;
const DMA_EVENTS: u64 = 0x0e00_4000;
const DMA_CONTROL: u64 = 0x0e00_5000;
const USB_GCC: u64 = 0x0e00_6000;
const USB_PHASE_VA: u64 = 0x0e00_7000;
const PHY_RESET: u64 = 0x0e00_8000;
const PHY_BUS: u64 = 0x0e00_9000;
const PHY_REFERENCE: u64 = 0x0e00_a000;
const USB_PHY: u64 = 0x0e00_b000;
const POWER_VA: u64 = 0x0e00_c000;
const ACCELEROMETER_VA: u64 = 0x0e00_d000;
const FINGER_STATUS_VA: u64 = 0x0e00_e000;
const FINGER_COMMAND_VA: u64 = 0x0e00_f000;
const LOG_VA: u64 = 0x0e02_0000;
const HANDOFF_VA: u64 = 0x0e05_0000;
const WATCHDOG_VA: u64 = 0x0e06_0000;
const OSM_LITTLE: u64 = 0x0e07_0000;
const OSM_BIG: u64 = 0x0e07_1000;
const SENSORS_VA: u64 = 0x0e07_3000;
const GPU_HANDOFF: u64 = 0x0e07_4000;
const MDSS_TOP: u64 = 0x0e07_5000;
const MDSS_CTL0: u64 = 0x0e07_6000;
const MDSS_VIG0: u64 = 0x0e07_7000;
const MDSS_HW: u64 = 0x0e07_8000;
const MDSS_INTF1: u64 = 0x0e07_9000;
const MDSS_SMMU_VA: u64 = 0x0e07_a000;
const DISPLAY_VA: u64 = 0x0e07_b000;
const TOUCH_PIN_VA: u64 = 0x0e07_d000;
const MDSS_DMA0: u64 = 0x0e07_e000;
const DWC3_HOST: u64 = 0x0e08_0000;
const USB_SCRATCH: u64 = 0x0e08_c000;
const GPU_LIMITS_VA: u64 = 0x0e09_0000;
/// The install window: a control page and 64 KiB of data.
const INSTALL_VA: u64 = 0x0e10_0000;
const INSTALL_PAGES: u64 = 17;
const SCREEN_SECOND_VA: u64 = 0x0e20_0000;
const SCREEN_VA: u64 = 0x0e80_0000;
/// The open apps' surfaces, read past the cache as the display engine reads them.
const SURFACES_VA: u64 = 0x1000_0000;

/// The two framebuffers, 720 x 1600 pixels each.
const FRAMEBUFFER: u64 = 0x5c00_0000;
const SECOND_FRAMEBUFFER: u64 = 0x5c60_0000;
const SCREEN_BYTES: u64 = 720 * 1600 * 4;
/// The GPU's registers and memory in the GPU service.
const GPU_REGISTERS: u64 = 0x0a00_0000;
const GPU_MEMORY: u64 = 0x1000_0000;

// ---- What the USB worker and the timekeeper's thread look at ----

static ACCELEROMETER: View = View::NONE;
/// Display's own page: how it shows, and what USB may do (usb_rules.rs).
static DISPLAY_PAGE: View = View::NONE;
static FINGER_STATUS: View = View::NONE;
static FINGER_COMMAND: View = View::NONE;
/// What the loader and the GPU service left about the GPU.
static GPU_PAGE: View = View::NONE;
static INSTALL: View = View::NONE;
/// The console's log, which outlives a restart.
static LOG: View = View::NONE;
static MDSS: View = View::NONE;
static MDSS_SMMU: View = View::NONE;
static MDSS_VIEW: View = View::NONE;
static OPEN_LOG: View = View::NONE;
/// Power's readings, and whether a computer is on the cable.
static POWER_PAGE: View = View::NONE;
/// The first 64 KiB of the framebuffer; the second one.
static SCREEN: View = View::NONE;
static SCREEN_SECOND: View = View::NONE;
static TOUCH_PAGE: View = View::NONE;
static TOUCH_PIN: View = View::NONE;
static TOUCH_RING: View = View::NONE;
static WLAN: View = View::NONE;
/// Those that a rebuild takes away. (The rest are closed where they end.)
static VIEWS: [&View; 22] = [
    &ACCELEROMETER, &DISPLAY_PAGE, &FINGER_STATUS, &FINGER_COMMAND, &GPU_PAGE, &INSTALL, &LOG, &MDSS, &MDSS_SMMU, &MDSS_VIEW, &OPEN_LOG,
    &POWER_PAGE, &SCREEN, &SCREEN_SECOND, &TOUCH_PAGE, &TOUCH_PIN, &TOUCH_RING, &WLAN, &gpu_guard::PAGE, &cpu_clock::CLOCKS,
    &cpu_clock::SENSORS, &usb_device::PUBLIC_PHASE,
];
/// The open surfaces that are mapped, a bit each.
static OPEN_SURFACES: Number = Number::ZERO;

/// Its health check passed for this whole generation's first period.
static HEALTHY: Number = Number::ZERO;
/// It is stopping: from here the cable has the health text and a restart.
static STOPPING: Number = Number::ZERO;
static MARK_ATTEMPTS: Number = Number::ZERO;
/// boot_watchdog::mark_result.
static MARK_RESULT: Number = Number::ZERO;
/// The workers that were started, a bit each.
static STARTED: Number = Number::ZERO;
static TIMEKEEPER_TICKS: Number = Number::ZERO;
static WATCHDOG_ON: Number = Number::ZERO;
/// How far the wiring came.
static WIRE_STAGE: Number = Number::ZERO;
/// Wakes Touch for a sample from the cable; the GPU service for a new limit.
static TOUCH_NOTE: AtomicU64 = AtomicU64::new(0);
static GPU_NOTE: AtomicU64 = AtomicU64::new(0);
/// When this generation started; and when the timekeeper last served the watchdog. A developer's
/// image alone.
static BOOTED: AtomicU64 = AtomicU64::new(0);
static SERVED: AtomicU64 = AtomicU64::new(0);

/// A test image: `gpu-fault 12 MASK` has the supervisor wire the system anew although nothing
/// failed, and leave the services in MASK unstarted. From then on the trace's idle words say what
/// the supervisor and Radio were last doing: the installed system prints them after a hang.
static TEST_REWIRE: Number = Number::ZERO;
const TEST_REWIRE_NOW: u32 = 1 << 31;
/// The supervisor's messages, and the last one's badge.
static TEST_NOTE: Number = Number::ZERO;

static mut PREVIOUS: Trace<u32> = Trace::NONE;
/// What the last start left.
fn previous() -> Trace<u32> {
    // SAFETY: written before the worker starts.
    unsafe { PREVIOUS }
}
/// This start's, at the log's end. Only while LOG is open.
fn trace() -> &'static Trace<Shared<u32>> {
    unsafe { &*(place(LOG_VA + trace::OFFSET) as *const _) }
}
fn wlan() -> Option<&'static Handoff> {
    // SAFETY: its layout is asserted.
    unsafe { WLAN.at() }
}
fn print(text: &[u8]) {
    for c in text {
        unsafe { sel4::debug_put(*c) };
    }
}
/// The AP watchdog, armed by the loader.
const DOG: Registers = unsafe { Registers::at(WATCHDOG_VA) };
const DOG_SERVE: usize = 4;
const DOG_ENABLE: usize = 8;
const DOG_BARK: usize = 0x10;
const DOG_BITE: usize = 0x14;
/// One step of the wiring is done.
fn stage(n: u32) {
    WIRE_STAGE.set(n);
}
/// Memory just mapped here, zeroed.
fn wipe(va: u64, bytes: u64) {
    unsafe { core::ptr::write_bytes(place(va) as *mut u8, 0, bytes as usize) };
}

/// What has to be done as soon as a page is there, while the rows after it are still made.
fn made(s: &mut Supervisor, pa: u64, va: u64) {
    match pa {
        // The clocks go up early, with the heat in sight: the rest of the start is quicker.
        devices::SENSORS => {
            cpu_clock::SENSORS.open(va);
            cpu_clock::start();
        }
        devices::DSI => display_engine::begin(&mut s.board.boot_layers),
        // The rest of the wiring has its whole time.
        devices::WATCHDOG if !s.board.watchdog.late => DOG.put(DOG_SERVE, 1),
        // How much of the sockets' memory is mapped: a Radio never goes beyond it.
        devices::NET if cfg!(fogona_wlan) => unsafe { Words::at(va).set(5, Board::NET_EXTENT as u32) },
        _ => {}
    }
}
/// Memory of the USB controller's. Its address.
fn dma_page(s: &mut Supervisor, va: u64) -> u64 {
    let frame = s.memory.page();
    s.memory.map(frame, first::VSPACE, va, ALL_RIGHTS, EXECUTE_NEVER);
    // SAFETY: a new page, which nobody else has.
    unsafe {
        check(sel4::page_clean_invalidate(frame, 0, PAGE));
        wipe(va, PAGE);
    }
    address(frame)
}
fn address(frame: Cap) -> u64 {
    unsafe { sel4::page_address(frame) }.unwrap_or_else(|_| stop())
}
/// A page of a window that the device memory at `pa` makes in a process, 2^bits bytes at a time.
fn give_memory(s: &mut Supervisor, id: usize, pa: u64, va: u64, bytes: u64, bits: u32, rights: u32, attributes: u32) {
    let space = s.processes[id].space;
    for off in (0..bytes).step_by(1 << bits) {
        s.memory.map_device(space, pa + off, va + off, bits, rights, attributes);
    }
}

/// The open apps' memory, 2 GiB in six pieces (runtime/open/pages.rs BOARD_POOL_BITS_FOGONA).
/// Piece 0 holds the three heaps, piece 5 the unpacked /apps image at its top. Each is in an
/// untyped of its own, in ascending order with all that is mapped from the same.
const POOL: [(u64, u32); 6] = {
    let (third, fourth) = if cfg!(fogona_vulkan) { ((0xc800_0000, 26), (0xcc00_0000, 25)) } else { ((0xc800_0000, 27), (0xd800_0000, 27)) };
    [(0xe000_0000, 28), (0x8000_0000, 29), third, fourth, (0x1_0000_0000, 29), (0x1_2000_0000, 29)]
};
/// The read-only image of /apps, 96 MiB; and after it three surfaces, 16 MiB.
const APPS: u64 = 0xd000_0000;
const APPS_BYTES: u64 = 0x0600_0000;
const CAMERA_MEMORY: u64 = 0xf000_0000;
/// The GPU's memory. Its page GPU_NOTES says what the loader and the GPU service did.
const GPU_PA: u64 = 0xf100_0000;
const GPU_NOTES: u64 = 0xf103_f000;

/// The calls to the secure monitor that Fingerprint may make (the kernel lets a badged capability
/// make only the one it names), and the slot each is in.
const FINGERPRINT_CALLS: [(u64, u64); 14] = [
    (16, 0x0000_0001), // QCOM_SCM_INTERRUPTED
    (17, 0x4200_0c1c), // SHMBRIDGE_ENABLE
    (18, 0x4200_0c1e), // SHMBRIDGE_CREATE
    (19, 0x4200_0c1d), // SHMBRIDGE_DELETE
    (20, 0x4200_2402), // WAITQ_RESUME
    (21, 0x4200_2403), // WAITQ_ACK
    (22, 0x7200_0101), // QSEOS_APP_START
    (23, 0x7200_0102), // QSEOS_APP_SHUTDOWN
    (24, 0x7200_0103), // QSEOS_APP_LOOKUP
    (25, 0x7000_0001), // QSEOS_APP_SEND
    (26, 0x7000_0006), // QSEOS_APP_SEND_WL
    (27, 0x7200_0203), // QSEOS_LISTENER_RESP
    (6, 0x7200_0201),  // QSEOS_LISTENER_REGISTER
    (8, 0x7200_0202),  // QSEOS_LISTENER_DEREGISTER
];

impl Hooks for Board {
    /// The supervisor has its registers there.
    const PM_STATUS_VIEW: Option<u64> = None;
    const NET_EXTENT: u64 = 0xa4_3000;
    const CATALOG_LIMIT: u32 = 1 << 20;
    const CORES: Cores = BIG_FIRST;
    const TIMER_IRQ: u32 = 18;
    /// The TLMM's summary: GPIO 80 falls when the touch controller has a report.
    const TOUCH_IRQ: u32 = 259;
    const TOUCH_RING_VA: u64 = 0x0e07_c000;
    const SURFACE_BYTES: u64 = SURFACE_STEP;
    const RADIO_JOINS: bool = cfg!(fogona_wlan);

    fn rules() -> &'static Rules {
        static RULES: Rules = Rules::plain(if cfg!(fogona_wlan) { 2 } else { 0 } | if cfg!(no_bluetooth) { 0 } else { 4 });
        &RULES
    }
    fn radio_memory(package: Package) -> u64 {
        const ONE: u32 = 5 | ARCH;
        // With a window of its own for each connection (services/radio/ip/mod.rs `PLAY`).
        const WINDOWS: u32 = 8 | ARCH;
        match package.abi() {
            ONE if cfg!(fogona_wlan) => 0x10_0000,
            WINDOWS if cfg!(fogona_wlan) => 0xc0_0000,
            _ => 0,
        }
    }

    // ---- Wiring ----

    fn begin(s: &mut Supervisor) {
        for view in VIEWS {
            view.close();
        }
        for number in [&HEALTHY, &usb_device::USB_READY, &usb_device::POLLS, &OPEN_SURFACES] {
            number.set(0);
        }
        for note in [&TOUCH_NOTE, &GPU_NOTE] {
            note.store(0, Release);
        }
        s.board.pieces = devices::Pieces::NONE;
        s.board.gpu_timer = None;
    }
    fn catalogs(s: &mut Supervisor) {
        stage(1);
        devices::make(s, &devices::FIRST);
        cpu_clock::CLOCKS.open(OSM_LITTLE);
        SCREEN.open(SCREEN_VA);
        glass::mark(0, glass::GREEN);
        devices::make(s, devices::REGISTERS);
        MDSS_SMMU.open(MDSS_SMMU_VA);
        // The controller's memory. USB starts once the trace is mapped.
        // SAFETY: the worker does not run.
        let usb = unsafe { usb_device::usb() };
        usb.events = dma_page(s, DMA_EVENTS);
        usb.control_page = dma_page(s, DMA_CONTROL);
        #[cfg(fogona_usb_host)]
        for i in 0..4 {
            let address = dma_page(s, USB_SCRATCH + i * PAGE);
            if address >> 32 != 0 {
                stop();
            }
            unsafe { (*usb_device::host_scratch())[i as usize] = address as u32 };
        }
        arrived();
        stage(2);
        glass::mark(1, glass::GREEN);
        devices::make(s, devices::MEMORY);
        let mut window = |pa, va, bits| s.device(0, pa, va, bits).first;
        window(0xc530_0000, 0x0910_0000, 12);
        window(0xc540_0000, 0x0940_0000, 20);
        window(0xc550_0000, 0x0950_0000, 20);
        window(0xc560_0000, 0x0960_0000, 20);
        window(0xc570_0000, 0x0970_0000, 20);
        window(0xc580_0000, 0x0980_0000, 20);
        s.report = Words::at(0x0910_0000);
        s.inbox = place(0x0960_0000) as *mut u8;
        s.local_catalog = place(0x0970_0000) as *mut u8;
        s.new_catalog = place(0x0980_0000) as *mut u8;
        s.choose_catalog(place(0x0940_0000) as *const u8, place(0x0950_0000) as *const u8);
        stage(3);
        devices::make(s, &devices::MODEM);
        if cfg!(fogona_wlan) {
            s.memory.map_copy(s.board.pieces.frame(devices::HANDOFF), first::VSPACE, HANDOFF_VA, ALL_RIGHTS, 0);
            WLAN.open(HANDOFF_VA);
        }
        if let Some(wlan) = wlan() {
            if cfg!(fogona_gpu_governor) {
                // No answer and no request of an earlier Radio. The request comes back with the
                // next look at the GPU service's words.
                unsafe { (&raw const wlan.votes_wanted).cast_mut().cast::<u8>().write_bytes(0, 4 + size_of::<handoff::Votes>()) };
                arrived();
            }
            // Before any component runs: a Storage that cannot read the disk does not say that
            // this is a trial.
            if wlan.firmware.slot_trial.get() != 0 {
                s.board.watchdog.trial = true;
            }
        }
        devices::make(s, &devices::FIRMWARE);
        glass::mark(2, glass::GREEN);
    }
    fn service(s: &mut Supervisor, id: usize) {
        if id == GPU {
            gpu_interrupt(s);
        }
    }
    fn fingerprint(s: &mut Supervisor, state: Cap, command: Cap) {
        s.map_frame(state, &[(0, FINGER_STATUS_VA, READ)]);
        s.map_frame(command, &[(0, FINGER_COMMAND_VA, ALL_RIGHTS)]);
        FINGER_STATUS.open(FINGER_STATUS_VA);
        FINGER_COMMAND.open(FINGER_COMMAND_VA);
        // SAFETY: the worker does not run.
        unsafe { usb_device::usb() }.finger_commands = 0;
    }
    fn devices(s: &mut Supervisor) {
        // Power's calls to the secure monitor: off (power.rs), and PSCI's SYSTEM_RESET to restart
        // into another slot. The kernel compares the call's number with the badge.
        for (slot, call) in [(14, 0xc200_0902), (16, 0x8400_0009)] {
            s.processes[POWER].give_badged(slot, first::SMC, ALL_RIGHTS, call);
        }
        if FINGER && s.processes[FINGERPRINT].exists() {
            for (slot, call) in FINGERPRINT_CALLS {
                s.processes[FINGERPRINT].give_badged(slot, first::SMC, ALL_RIGHTS, call);
            }
        }
        stage(4);
        glass::mark(3, glass::GREEN);
        const DRAM: u64 = 0x4000_0000;
        devices::give(s, |row| row.id == RADIO);
        devices::give(s, |row| row.pa < DRAM && row.id != RADIO && row.id != GPU);
        // Its interrupt is not wired yet: Touch asks for the falling edge once it is ready.
        silence_touch();
        devices::give(s, |row| row.id == GPU);
        display_engine::give(s);
        devices::give(s, |row| row.pa >= DRAM && row.id != RADIO);
        stage(5);
        display_engine::interrupt(s);
    }
    fn open_wake(s: &mut Supervisor, wake: Cap) -> bool {
        let display = s.processes[DISPLAY];
        if display.exists() {
            display.grant(DISPLAY_SLOT_OPEN_WAKE, wake, OPEN_TOUCH_BADGE);
        }
        // The GPU service says here that a draw it answered when it began has ended.
        if s.processes[GPU].exists() {
            s.processes[GPU].give_badged(GPU_SLOT_OPEN_WAKE, wake, WRITE, OPEN_GPU_BADGE);
        }
        display.exists()
    }
    fn touch_ring(_s: &mut Supervisor, _ring: Words) {
        TOUCH_RING.open(Self::TOUCH_RING_VA);
    }
    fn touch_signals(s: &mut Supervisor, _wake: Cap, notification: Cap) {
        const FROM_USB: u64 = 1 << 21;
        let badged = s.badged(notification, FROM_USB);
        TOUCH_NOTE.store(badged, Release);
    }
    /// The process manager's page tables (about 7.5 MiB for the pool) are made of 8 MiB of their
    /// own, so all 64 MiB of the first piece stay aligned: 16 apps' 4 MiB. Then 32, 16 and 16 MiB
    /// more, never of the RAM the components share: 32 apps in all.
    fn kernel_memory(s: &mut Supervisor) {
        s.apps_kernel_memory(true);
        for (slot, bits) in [(PM_SLOT_TABLES, 23), (PM_SLOT_KERNEL2, 25), (PM_SLOT_KERNEL3, 24), (PM_SLOT_KERNEL4, 24)] {
            let m = &mut s.memory;
            let memory = m.spare(sel4::OBJECT_UNTYPED, bits, false).or_else(|| if bits == 23 { m.spare(sel4::OBJECT_UNTYPED, bits, true) } else { None });
            if let Some(memory) = memory {
                s.give_pm(slot, memory);
            }
        }
    }
    fn open_memory(s: &mut Supervisor) {
        if cfg!(fogona_gpu_governor) {
            // The GPU's limits: the timekeeper writes them, the GPU service only reads.
            if !s.processes[GPU].exists() {
                stop();
            }
            s.share(&[(0, GPU_LIMITS_VA, ALL_RIGHTS), (GPU, 0x0942_0000, READ)]);
            wipe(GPU_LIMITS_VA, PAGE);
            // The timekeeper runs already, and is the only writer from here.
            gpu_guard::PAGE.open(GPU_LIMITS_VA);
        }
        // Power's readings of the battery and the charger, which a computer on the cable changes.
        let readings = s.share(&[(POWER, 0x0901_5000, ALL_RIGHTS), (0, POWER_VA, ALL_RIGHTS)]);
        POWER_PAGE.open(POWER_VA);
        usb_device::tell_power();
        if AUDIO_DSP {
            s.map_frame(readings, &[(AUDIO, 0x0902_0000, READ)]);
            // The accelerometer is behind the DSP, so Radio, which speaks to that, writes here.
            s.share(&[(RADIO, 0x0c00_1000, ALL_RIGHTS), (POWER, 0x0901_a000, READ), (0, ACCELEROMETER_VA, READ)]);
            ACCELEROMETER.open(ACCELEROMETER_VA);
        }
        // How far USB came, and a serial adapter's replies (usb_device.rs `host`).
        s.share(&[(0, USB_PHASE_VA, ALL_RIGHTS), (OPEN_RT, 0x09b1_0000, READ)]);
        usb_device::PUBLIC_PHASE.open(USB_PHASE_VA);
        // Installs over USB (violet-moto): the USB controller fills the window, the Open Runtime
        // reads it (runtime/open/mod.rs `usb_installs`). The sockets listed at the same address
        // in devices.rs are the network bridge's.
        // SAFETY: the worker does not run.
        let usb = unsafe { usb_device::usb() };
        for i in 0..INSTALL_PAGES {
            let frame = s.share(&[(0, INSTALL_VA + i * PAGE, ALL_RIGHTS), (OPEN_RT, 0x0950_0000 + i * PAGE, ALL_RIGHTS)]);
            if i != 0 {
                usb.window[i as usize - 1] = address(frame);
            }
        }
        wipe(INSTALL_VA, INSTALL_PAGES * PAGE);
        usb_device::flush(INSTALL_VA, INSTALL_VA + INSTALL_PAGES * PAGE);
        INSTALL.open(INSTALL_VA);
        glass::mark(4, if timekeeper::ready() { glass::GREEN } else { glass::YELLOW });
        stage(6);
        give_memory(s, OPEN_RT, APPS, 0x1000_0000, APPS_BYTES, 24, READ, CACHEABLE);
        s.open_surface(APPS + APPS_BYTES, 0);
        s.open_surface(APPS + APPS_BYTES + SURFACE_STEP, 1);
        for (i, (pa, bits)) in POOL.into_iter().enumerate() {
            let piece = s.memory.device_untyped(pa, bits);
            s.give_pm(Self::PM_SLOT_POOL + i as u64, piece);
        }
        if cfg!(fogona_vulkan) {
            // A game's vertices, 160 MiB in a row: only the GPU service has them, uncached. The
            // first 32 follow the pool's fourth piece in the same untyped, so before any memory
            // above is mapped.
            if !s.processes[GPU].exists() {
                stop();
            }
            give_memory(s, GPU, 0xce00_0000, 0x1400_0000, 0x0200_0000, 21, ALL_RIGHTS, 0);
            give_memory(s, GPU, 0xd800_0000, 0x1600_0000, 0x0800_0000, 21, ALL_RIGHTS, 0);
        }
        stage(7);
        glass::mark(5, glass::GREEN);
    }
    fn surface_frame(s: &mut Supervisor, frame: Cap, surface: u64, offset: u64) {
        let copy = s.memory.copy(frame, READ);
        s.memory.map(copy, first::VSPACE, SURFACES_VA + surface * SURFACE_STEP + offset, READ, EXECUTE_NEVER);
        if offset + (1 << 21) == Self::SURFACE_BYTES {
            OPEN_SURFACES.set(OPEN_SURFACES.get() | 1 << surface);
        }
    }
    fn camera_frame(s: &mut Supervisor, offset: u64, va: u64) -> Option<Window> {
        const FRAME: u64 = 1 << CAMERA_FRAME_BITS;
        let space = s.processes[CAMERA].space;
        let window = s.memory.map_device(space, CAMERA_MEMORY + offset, va, CAMERA_FRAME_BITS, ALL_RIGHTS, CACHEABLE);
        if offset + FRAME == CAMERA_FRAME_BYTES {
            // Where the camera's hardware writes, 12 MiB: a frame of either sensor. Camera has
            // the frames, to invalidate its cache once one is there.
            for off in (0..0xc0_0000).step_by(FRAME as usize) {
                let at = CAMERA_FRAME_BYTES + off;
                let target = s.memory.map_device(space, CAMERA_MEMORY + at, CAMERA_FRAMES + at, CAMERA_FRAME_BITS, ALL_RIGHTS, CACHEABLE);
                s.processes[CAMERA].give(CAMERA_FRAME_SLOT + off / FRAME, target.first, ALL_RIGHTS);
            }
        }
        Some(window)
    }
    fn scanout(s: &mut Supervisor) {
        stage(8);
        let display = s.space(DISPLAY);
        if display.is_some() {
            s.share(&[(DISPLAY, 0x0981_1000, ALL_RIGHTS), (0, DISPLAY_VA, READ)]);
            DISPLAY_PAGE.open(DISPLAY_VA);
        }
        // Both framebuffers, uncached, for Display flips between them; and here, for pictures
        // over USB.
        let first = s.board.pieces.window(FRAMEBUFFER);
        share_screen(s, display, first, 0x0800_0000);
        for (pa, va, to, from) in [(FRAMEBUFFER, SCREEN_VA, 0x0800_0000, 0x1_0000), (SECOND_FRAMEBUFFER, SCREEN_SECOND_VA, 0x0880_0000, 0)] {
            for off in (from..SCREEN_BYTES).step_by(0x1_0000) {
                let window = s.device(0, pa + off, va + off, 16);
                share_screen(s, display, window, to + off);
            }
        }
        SCREEN_SECOND.open(SCREEN_SECOND_VA);
        // The console's log, which this start's trace is in.
        s.device(0, 0xaf00_0000, LOG_VA, 16);
        unsafe { PREVIOUS = trace().begin(9, arrived) };
        LOG.open(LOG_VA);
        if cfg!(fogona_gpu) {
            gpu_memory(s);
        }
        if FINGER && s.processes[FINGERPRINT].exists() {
            // The signed fpctzapp.fpta that the loader staged, and what the trusted
            // application shares with the service.
            give_memory(s, FINGERPRINT, 0xf200_0000, 0x0a00_0000, 0x0040_0000, 21, READ, CACHEABLE);
            give_memory(s, FINGERPRINT, 0xf240_0000, 0x0b00_0000, 0x0080_0000, 21, ALL_RIGHTS, 0);
        }
        // The GPU's buffers, after Fingerprint's memory, which the GPU service never maps.
        if cfg!(fogona_gpu) && s.processes[GPU].exists() {
            give_memory(s, GPU, GPU_PA + 0x01c0_0000, GPU_MEMORY + 0x01c0_0000, 0x0140_0000, 21, ALL_RIGHTS, 0);
        }
        stage(9);
        glass::mark(6, glass::GREEN);
    }
    fn gpu_timer(s: &mut Supervisor) -> Option<Cap> {
        s.board.gpu_timer
    }

    // ---- Running ----

    fn started(s: &mut Supervisor) {
        usb_device::start_worker(s);
        if let Some(wlan) = wlan() {
            start_modem(s, wlan);
        }
    }
    fn skips(id: usize) -> bool {
        let bit = match id {
            RADIO => 1,
            GPU => 2,
            AUDIO => 4,
            FINGERPRINT => 8,
            CAMERA => 16,
            _ => 0,
        };
        let skipped = usb_rules::TEST_IMAGE && root!(generation) > 1 && TEST_REWIRE.get() & bit != 0;
        if !skipped && id >= FIRST_WORKER {
            STARTED.set(STARTED.get() | 1 << id);
        }
        skipped
    }
    fn out_of_time(_s: &mut Supervisor, badge: u64) -> bool {
        if usb_rules::TEST_IMAGE {
            TEST_NOTE.set(TEST_NOTE.get().wrapping_add(0x1_0000) & 0xffff_0000 | badge as u32 & 0xffff);
        }
        false
    }
    fn tick(s: &mut Supervisor) -> bool {
        serve_watchdog(s);
        let again = TEST_REWIRE.get();
        if again & TEST_REWIRE_NOW == 0 {
            return false;
        }
        TEST_REWIRE.set(again & !TEST_REWIRE_NOW);
        true
    }
    fn settled(_s: &mut Supervisor) {
        HEALTHY.set(1);
    }
    /// A system that is only tried is held, not marked: the next restart goes back unless its
    /// owner keeps it (Display).
    fn mark_slot(_s: &mut Supervisor, second: u32) {
        MARK_ATTEMPTS.count();
        let mut answer = [0; 12];
        unsafe {
            let ok = storage::ask(MARK_SLOT, 0, core::ptr::null(), &mut answer);
            let result = boot_watchdog::mark_result(ok, answer[0]);
            MARK_RESULT.set(result);
            package::ota_mark_result(result != boot_watchdog::FAILED, ticks(), second);
            if result == boot_watchdog::HELD {
                package::ota_mark_hold();
            }
        }
    }
    fn on_timekeeper(_badge: u64) {
        TIMEKEEPER_TICKS.count();
        gpu_guard::tick();
        cpu_clock::guard();
        note_trace();
        match usb_device::NOTE.load(Acquire) {
            0 => {}
            note => unsafe { sel4::try_signal(note) },
        }
        if TIMEOUT_S != 0 {
            limit_time();
        }
    }
    /// USB is polled, and the GPU's limits renewed, at least every 5 ms.
    fn timer_value(asked: u32) -> u32 {
        let most = 5 * (sel4::counter_frequency() as u32 / 1000);
        if asked == 0 { most } else { asked.min(most) }
    }
    /// The GPU service has the Sentinel's place, as its own number is past the timekeeper's.
    fn timer_client(id: usize) -> Option<usize> {
        match id {
            SENTINEL => None,
            GPU => Some(SENTINEL),
            id => Some(id),
        }
    }

    // ---- Taking apart ----

    fn stopping(_s: &mut Supervisor) {
        usb_device::stop_worker();
    }
    fn suspended(s: &mut Supervisor) {
        display_engine::release(s.board.boot_layers);
        TOUCH_RING.close();
        TOUCH_NOTE.store(0, Release);
        if TOUCH_PIN.mapped() {
            silence_touch();
            TOUCH_PIN.close();
        }
    }
    fn released(s: &mut Supervisor) {
        let (gpu, display) = (core::mem::take(&mut s.board.gpu_interrupt), core::mem::take(&mut s.board.frame_interrupt));
        s.release(gpu);
        s.release(display);
    }
    /// USB is kept for 20 s, so that a computer can read why, and then the phone restarts.
    fn on_stop() {
        STOPPING.set(1);
        glass::stopped();
        glass::mark(9, glass::RED);
        let start = sel4::counter();
        let hz = match sel4::counter_frequency() {
            0 => 19_200_000,
            hz => hz,
        };
        loop {
            if sel4::counter() - start > 20 * hz {
                if usb_device::USB_READY.get() != 0 {
                    usb_device::restart_phone();
                } else {
                    unsafe { sel4::debug_put(4) };
                }
            }
            unsafe { sel4::yield_now() };
        }
    }
}

/// The GPU's interrupt, and its service's deadlines: both wake the notification bound to its
/// thread. A short deadline is kept while the phone is suspended to idle.
fn gpu_interrupt(s: &mut Supervisor) {
    const IRQ: u32 = 209;
    let note = s.memory.create(sel4::OBJECT_NOTIFICATION);
    let (badged, handler) = (s.memory.slot(), s.memory.slot());
    s.memory.mint_into(badged, note, GPU_IRQ_BADGE);
    let core = Board::CORES.core(Board::CORES.runtime, s.memory.cores());
    let gpu = s.processes[GPU];
    unsafe {
        if sel4::irq_handler_trigger(first::IRQ_CONTROL, IRQ, false, own(handler), core) != 0 {
            return;
        }
        s.board.gpu_interrupt = handler;
        if sel4::irq_set_notification(handler, badged) != 0 || sel4::tcb_bind_notification(gpu.thread, note) != 0 {
            return;
        }
    }
    gpu.give(GPU_SLOT_IRQ, handler, ALL_RIGHTS);
    gpu.give(GPU_SLOT_NOTE, note, READ);
    gpu.give(crate::deadlines::WAIT_SLOT, note, READ);
    s.board.gpu_timer = timekeeper::mint_notification(&mut s.memory, note, GPU_TIMER_BADGE);
    GPU_NOTE.store(s.board.gpu_timer.unwrap_or(0), Release);
}
/// GPIO 80's interrupt off, and what was pending gone.
fn silence_touch() {
    if let Some(pin) = TOUCH_PIN.registers() {
        pin.put(8, 0xe0);
        pin.write(0xc, 0);
    }
}
fn share_screen(s: &mut Supervisor, display: Option<Cap>, window: Window, va: u64) {
    let Some(display) = display else { return };
    for k in 0..window.count {
        s.memory.map_copy(window.first + k, display, va + (k << window.bits), ALL_RIGHTS, 0);
    }
}
/// The GPU's memory, uncached: 16 MiB, then its buffers (`scanout`). One page of it, read-only,
/// is the supervisor's.
fn gpu_memory(s: &mut Supervisor) {
    if s.processes[GPU].exists() {
        const PAGES: u64 = 0x4_0000;
        let space = s.processes[GPU].space;
        for off in (0..PAGES).step_by(PAGE as usize) {
            let window = s.memory.map_device(space, GPU_PA + off, GPU_MEMORY + off, 12, ALL_RIGHTS, 0);
            if GPU_PA + off == GPU_NOTES {
                let copy = s.memory.copy(window.first, READ);
                s.memory.map(copy, first::VSPACE, GPU_HANDOFF, READ, EXECUTE_NEVER);
            }
        }
        give_memory(s, GPU, GPU_PA + PAGES, GPU_MEMORY + PAGES, 0x20_0000 - PAGES, 16, ALL_RIGHTS, 0);
        give_memory(s, GPU, GPU_PA + 0x20_0000, GPU_MEMORY + 0x20_0000, 0xe0_0000, 21, ALL_RIGHTS, 0);
    } else {
        s.device_rights(0, GPU_NOTES, GPU_HANDOFF, 12, READ);
    }
    GPU_PAGE.open(GPU_HANDOFF);
}

/// The secure monitor starts the modem (PAS, "authenticate and reset", peripheral 4), once. A
/// Radio of a later generation finds the modem as the last one left it.
fn start_modem(s: &mut Supervisor, wlan: &Handoff) {
    if s.generation > 1 {
        wlan.ready.set(handoff::LEFT);
        // The link to the audio DSP is made anew too (dsp/mod.rs).
        wlan.dsp_ready.set(0);
        arrived();
        return;
    }
    if s.board.modem_tried || wlan.ready.get() != handoff::PREPARED {
        return;
    }
    s.board.modem_tried = true;
    const INTERRUPTED: u64 = 1;
    let mut call = [0x4200_0205, 1, 4, 0, 0, 0, 0, 0];
    let (mut error, mut answer) = (0, [0; 8]);
    for _ in 0..32 {
        (error, answer) = unsafe { sel4::smc(first::SMC, call) };
        if error != 0 || answer[0] != INTERRUPTED {
            break;
        }
        // It goes on where it was.
        call[0] = INTERRUPTED;
        call[6] = answer[6];
    }
    wlan.detail.set(if error != 0 { error as u32 as u64 } else { answer[0] as u32 as u64 });
    wlan.ready.set(if error == 0 && answer[0] == 0 && answer[1] == 0 { handoff::READY } else { 0 });
}

/// Serve the watchdog, by boot_watchdog.rs. Only the supervisor's health check does: a loop that
/// stops, or is stuck in a call, stops serving it. A developer's timed image serves it from the
/// timekeeper instead, and never switches it off.
fn serve_watchdog(s: &mut Supervisor) {
    if TIMEOUT_S == 0 {
        let hz = match sel4::counter_frequency() {
            0 => 19_200_000,
            hz => hz,
        };
        let on_trial = storage::ready_page().is_some_and(|page| unsafe { page.get(boot_watchdog::TRIAL_WORD) } == boot_watchdog::TRIAL);
        match s.board.watchdog.step(sel4::counter(), hz, on_trial, MARK_RESULT.get()) {
            Do::Serve => DOG.put(DOG_SERVE, 1),
            // Again on the next check should it still be on.
            Do::Off if DOG.get(DOG_ENABLE) & 1 != 0 => {
                DOG.put(DOG_SERVE, 1);
                DOG.put(DOG_ENABLE, 0);
            }
            _ => {}
        }
    }
    WATCHDOG_ON.set(DOG.get(DOG_ENABLE) & 1);
}
/// A timed image can be recovered even if a stalled bus stops the CPU's timer: the watchdog
/// bites sooner than the loader set it.
fn shorten_watchdog(now: u64) {
    const HZ: u32 = 32765;
    DOG.put(DOG_ENABLE, 0);
    DOG.put(DOG_SERVE, 1);
    DOG.put(DOG_BARK, 8 * HZ);
    DOG.put(DOG_BITE, 12 * HZ);
    DOG.put(DOG_ENABLE, 1);
    if DOG.get(DOG_ENABLE) & 1 != 0 {
        SERVED.store(now, Relaxed);
    }
}
fn limit_time() {
    let booted = BOOTED.load(Relaxed);
    if booted == 0 {
        return;
    }
    let hz = match sel4::counter_frequency() {
        0 => 19_200_000,
        hz => hz,
    };
    let (now, served) = (sel4::counter(), SERVED.load(Relaxed));
    if served != 0 && now - served >= hz {
        DOG.put(DOG_SERVE, 1);
        SERVED.store(now, Relaxed);
    }
    if now - booted > TIMEOUT_S * hz {
        unsafe { sel4::debug_put(4) };
    }
}

/// What the timekeeper leaves in the trace, every 32nd time.
fn note_trace() {
    let Some(log) = LOG.words() else { return };
    let trace = trace();
    if TIMEKEEPER_TICKS.get() & 31 == 0 {
        trace.ticks.set(TIMEKEEPER_TICKS.get());
        trace.usb.set(usb_device::POLLS.get());
        trace.wire_stage.set(WIRE_STAGE.get());
        trace.console_bytes.set(unsafe { log.get(2) });
        if let Some(wlan) = wlan() {
            trace.enter.set(wlan.poll_enter.get());
            trace.exit.set(wlan.poll_exit.get());
            trace.stage.set(wlan.stage.get());
            trace.modem.set(wlan.modem_state.get());
        }
    }
    // A test image after a rewire: what Radio and the supervisor were last doing.
    let Some(wlan) = wlan().filter(|_| usb_rules::TEST_IMAGE && root!(generation) > 1) else { return };
    let event = |i: usize| unsafe { (&raw const wlan.last_event).cast::<u32>().add(i).read_volatile() };
    let fault = |i: usize| unsafe { (&raw const crate::last_fault).cast::<u32>().add(i).read_volatile() };
    trace.ticks.set(TIMEKEEPER_TICKS.get());
    trace.usb.set(usb_device::POLLS.get());
    trace.stage.set(wlan.stage.get() | wlan.poll_enter.get() << 8);
    trace.enter.set(event(0));
    trace.exit.set(event(1));
    trace.modem.set(event(2));
    trace.usb_reset.set(event(3));
    trace.usb_connect.set(event(4));
    trace.usb_setup.set(fault(0) << 24 | fault(3) & 0xff_ffff);
    trace.console_bytes.set(TEST_NOTE.get());
    arrived();
}
