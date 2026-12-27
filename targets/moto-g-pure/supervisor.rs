//! The Moto G Pure's part of the supervisor: its registers and memory, the installed catalog's
//! place, and what only the supervisor may do for a service. In files of its own: the display
//! engine's confinement (engine.rs), sleep (sleep.rs), the connectivity chip's domain
//! (connectivity.rs) and memory window (radio_window.rs), Audio's and Camera's clocks and pins
//! (platform.rs), what USB may do (developer.rs), and two aids: the CPU load meters
//! (load_meter.rs) and the watch words (watch.rs).

use crate::hooks::Hooks;
use crate::layout::*;
use crate::memory::{barrier, own, place, stop, Memory, Window, Words, PAGE, SECTION, SHARED};
use crate::package::{self, Package, Rules, ARCH};
use crate::registers::Registers;
use crate::sel4::{self, first, Cap, Tag, ALL_RIGHTS, CACHEABLE, EXECUTE_NEVER, READ};
use crate::wiring::{open_setup, progress};
use crate::{clear_words, reply, set_word, set_words, storage, ticks, timekeeper, word, Answered, Next, Request, Supervisor};
use crate::{EXECUTE, GET, MARK_SLOT};

mod connectivity;
mod developer;
mod engine;
mod load_meter;
mod monitor;
mod platform;
mod radio_window;
mod sleep;
mod watch;
use developer::Developer;
use monitor::{Answer, Monitor};
use sleep::{Clock, Sleep};

/// What only this board remembers.
pub struct State {
    /// The pool's pieces that were made (POOL).
    pool: [Cap; POOL.len()],
    /// The first 64 KiB of the bootloader's framebuffer.
    first_scanout: Cap,
    /// The two sections in which the next catalog is composed.
    next_catalog: [Cap; 2],
    /// The page of the watch words, and who has it.
    watch_frame: Cap,
    watched: u32,
    /// Touch's ring, and the last heartbeat written there.
    heartbeat: Option<Words>,
    beat: u32,
    engine: engine::Engine,
    meters: load_meter::Meters,
    sleep: Sleep,
    domain: connectivity::Domain,
    window: radio_window::Window,
    /// The window is programmed: the connectivity chip may be switched on.
    window_ready: bool,
    developer: Developer,
}
impl State {
    pub const NEW: State = State {
        pool: [0; POOL.len()],
        first_scanout: 0,
        next_catalog: [0; 2],
        watch_frame: 0,
        watched: 0,
        heartbeat: None,
        beat: 0,
        engine: engine::Engine::NEW,
        meters: load_meter::Meters::NEW,
        sleep: Sleep::NEW,
        domain: connectivity::Domain::NEW,
        window: radio_window::Window::NEW,
        window_ready: false,
        developer: Developer::NEW,
    };
}
pub struct Board;

// ---- Its registers ----

/// Pages of registers or device memory, and the process that has them (0: the supervisor).
#[derive(Clone, Copy)]
struct Row {
    id: usize,
    /// Left out unless this component is there; 0: always made.
    needs: usize,
    pa: u64,
    va: u64,
    count: u64,
    /// Each window has 2^bits bytes.
    bits: u32,
    rights: u32,
    /// The supervisor has the page too, writable, at this address; 0: it does not.
    here: u64,
}
const fn page(id: usize, pa: u64, va: u64) -> Row {
    Row { id, needs: 0, pa, va, count: 1, bits: 12, rights: ALL_RIGHTS, here: 0 }
}
/// For a service this image may lack.
const fn page_if(id: usize, pa: u64, va: u64) -> Row {
    Row { needs: id, ..page(id, pa, va) }
}
/// Megabytes of device memory.
const fn sections(id: usize, pa: u64, va: u64, count: u64) -> Row {
    Row { count, bits: 20, ..page(id, pa, va) }
}
impl Row {
    const fn read_only(self) -> Row {
        Row { rights: READ, ..self }
    }
    const fn pages(self, count: u64) -> Row {
        Row { count, ..self }
    }
    const fn needed_by(self, needs: usize) -> Row {
        Row { needs, ..self }
    }
    const fn here(self, here: u64) -> Row {
        Row { here, ..self }
    }
}
// Rows after which something more is done (`devices`).
const SPM_PA: u64 = 0x1000_6000;
const WATCHDOG_PA: u64 = 0x1000_7000;
const STORAGE_PA: u64 = 0x1123_0000;
const PORT_PA: u64 = 0x1400_3000;
const LAYERS_PA: u64 = 0x1400_b000;
/// Every register page, with the one service that drives it, in the order they are made: device
/// memory of one untyped is given out in ascending order.
static DEVICES: [Row; 49] = [
    // topckgen: the clocks' muxes.
    page(TOUCH, 0x1000_0000, 0x0900_0000).here(0x0970_8000),
    // infracfg: clock gates, bus protection.
    page(TOUCH, 0x1000_1000, 0x0900_1000).here(0x0970_1000),
    page(TOUCH, 0x1000_2000, 0x0900_4000),
    // GPIO.
    page(TOUCH, 0x1000_5000, 0x0900_2000).here(0x0970_2000),
    // The SPM: every power domain.
    page(0, SPM_PA, 0x0970_0000),
    // The watchdog, and the resets.
    page(TOUCH, WATCHDOG_PA, 0x0900_5000).here(0x0970_3000),
    // EINT: the touch controller's interrupt line (Touch's), and the PMIC's (sleep.rs).
    page(TOUCH, 0x1000_b000, 0x0900_6000).here(0x0971_3000),
    // APMIXED: the MIPI receivers' 26 MHz gates (the supervisor's) and the CPU PLLs (Power's,
    // services/power/README.md).
    page(POWER, 0x1000_c000, 0x0900_1000).here(0x0970_d000),
    page(POWER, 0x1000_d000, 0x0900_0000),
    // The keypad (Volume Down): Audio cannot change the scan.
    page_if(AUDIO, 0x1001_0000, 0x0900_0000).read_only(),
    // MCUCFG: the CPU clusters' clock dividers and muxes, for Power's frequency scaling; and the
    // interrupts' polarity (engine.rs).
    page(POWER, 0x1020_0000, 0x0900_2000).here(0x0970_c000),
    // The M4U, the IOMMU between the display engine and memory: Display reports it, the
    // supervisor programs it (engine.rs).
    page(DISPLAY, 0x1020_5000, 0x0982_2000).read_only().here(engine::M4U_VA),
    // Channel A's DDR PHY and DRAM controller: the DRAM's data rate (sleep.rs).
    page(0, 0x1022_8000, 0x0971_6000).read_only(),
    page(0, 0x1022_9000, 0x0971_7000).read_only(),
    page(0, 0x1022_a000, 0x0971_8000).read_only(),
    // The SSPM's mailbox 1 and its control, its mailbox 3 and MCDI's memory (sleep.rs).
    page(0, 0x1046_0000, 0x0971_4000),
    page(0, 0x1046_1000, 0x0971_5000),
    page(0, 0x1048_0000, 0x0971_9000),
    page(0, 0x0011_0000, 0x0971_a000),
    // I2C0: the speaker's amplifier (FS1603). I2C2: the rear camera's control bus.
    page_if(AUDIO, 0x1100_7000, 0x0900_4000),
    page_if(CAMERA, 0x1100_9000, 0x0900_2000),
    // The connectivity chip's UART (BTIF). SPI3, to the touch controller. I2C5: the charger
    // (bq25601, charger.rs).
    page(RADIO, 0x1100_c000, 0x0901_0000),
    page(TOUCH, 0x1101_3000, 0x0900_3000),
    page(POWER, 0x1101_6000, 0x0900_5000),
    page(USB_DIAG, 0x1120_0000, 0x0900_0000),
    // AFE, then its 36 KiB of SRAM (the playback buffer).
    page_if(AUDIO, 0x1122_0000, 0x0901_0000).pages(10),
    // The eMMC's controller.
    page(STORAGE, STORAGE_PA, 0x0a00_0000).here(0x0a00_0000),
    // The MIPI receivers' analog front ends (CSI0A/B, CSI1A/B, CSI2A/B).
    page_if(CAMERA, 0x11c1_0000, 0x0902_0000).pages(6),
    // The eFuses: Power shows a few of the words (`power hw 2`) and never programs a fuse.
    page(POWER, 0x11c5_0000, 0x0900_3000).read_only(),
    page(USB_DIAG, 0x11cc_0000, 0x0900_1000),
    // MMSYS (the camera's bridge to the bus is one of its gates) and SMI common (the camera
    // domain's bus clamp), for platform.rs.
    page(0, 0x1400_0000, 0x0970_f000).needed_by(CAMERA),
    page(0, 0x1400_2000, 0x0970_e000).needed_by(CAMERA),
    // SMI larb0, the display engine's port to memory; and its layers (DISP_OVL0), which Display
    // may write only if the engine is confined (engine.rs).
    page(DISPLAY, PORT_PA, 0x0982_1000).read_only().here(engine::PORT_VA),
    page(DISPLAY, LAYERS_PA, 0x0982_0000).read_only().here(engine::LAYERS_VA),
    // DISP_RDMA0: the Open Runtime reads the panel's scan line there to present without tearing
    // (docs/8ms-frame-pipeline-rfc.md).
    page_if(OPEN_RT, 0x1400_d000, 0x0980_4000).read_only(),
    // DSI0: the panel's brightness, by a command in its video stream.
    page(DISPLAY, 0x1401_4000, 0x0982_3000),
    // The connectivity chip: its processor and ROM mailbox, the bus to it, the packet scheduler,
    // its always-on clock's state, its ID, and the oscillator's control.
    page(RADIO, 0x1800_2000, 0x0901_5000).here(0x0970_6000),
    page(RADIO, 0x1800_4000, 0x0901_1000),
    page(RADIO, 0x1800_6000, 0x0901_4000),
    page(RADIO, 0x1800_7000, 0x0901_2000).here(0x0970_4000),
    page(0, 0x180b_1000, 0x0970_5000).read_only(),
    page(RADIO, 0x180c_1000, 0x0901_3000).here(0x0970_7000),
    // The camera subsystem, powered when Camera asks (platform.rs): its clock gates, SMI larb3
    // (its memory port), the four sensor interfaces, and CAMSV1, which writes what one receives
    // to memory.
    page_if(CAMERA, 0x1a00_0000, 0x0900_0000),
    page_if(CAMERA, 0x1a00_2000, 0x0900_1000),
    page_if(CAMERA, 0x1a04_0000, 0x0901_0000).pages(8),
    page_if(CAMERA, 0x1a05_0000, 0x0901_8000),
    // From here on memory: Radio's buffers and its chip's, and the firmware the loader staged.
    // The last page of all is the loader's (HANDOFF), the one before it the watch words'.
    sections(RADIO, 0x4240_0000, 0x09c0_0000, 3),
    sections(RADIO, 0x4200_0000, 0x0980_0000, 4),
    sections(RADIO, 0x43e0_0000, 0x0940_0000, 2).read_only(),
];

// Those the supervisor has, while the system is wired.
const fn here(va: u64) -> Registers {
    // SAFETY: DEVICES maps each there; what uses one says what its writes do.
    unsafe { Registers::at(va) }
}
const SPM: Registers = here(0x0970_0000);
const INFRA: Registers = here(0x0970_1000);
const GPIO: Registers = here(0x0970_2000);
const WATCHDOG: Registers = here(0x0970_3000);
const CLOCK: Registers = here(0x0970_4000);
const CHIP: Registers = here(0x0970_5000);
const MCU: Registers = here(0x0970_6000);
const OSCILLATOR: Registers = here(0x0970_7000);
const TOP: Registers = here(0x0970_8000);
const APMIXED: Registers = here(0x0970_d000);
const SMI: Registers = here(0x0970_e000);
const MMSYS: Registers = here(0x0970_f000);
const EMMC: Registers = here(0x0a00_0000);
/// The connectivity processor's reset, and the whole phone's, in the watchdog's page.
const RESET: usize = 0x18;
const RESTART: usize = 0x14;

// ---- Its memory ----

/// The loader's words, at the end of the memory it leaves alone (boot/loader): here, in Touch
/// (which firmware the panel takes) and in Power (the chip's speed bin).
const HANDOFF_VA: u64 = 0x09ff_f000;
/// The loader's word at 0x43fff000 + `offset`.
fn handoff(offset: usize) -> u32 {
    // SAFETY: `devices` maps it.
    unsafe { Words::at(HANDOFF_VA).get(offset / 4) }
}
// A word that says "I looked, and no reservation touches it", and what it speaks of.
/// "OPEN": 0xc0000000-0xdfffffff, with the /apps image at its start.
const OPEN_FREE: (usize, u32) = (0xfec, 0x4e45_504f);
/// "CAMM": Camera's frames.
const CAMERA_FREE: (usize, u32) = (0xfd4, 0x4d4d_4143);
/// "SDMA": Storage's DMA memory.
const DMA_FREE: (usize, u32) = (0xfac, 0x414d_4453);
/// "POOL": the pool's pieces that are free, a bit each, are in the next word.
const POOL_FREE: (usize, u32) = (0xfb0, 0x4c4f_4f50);
fn free((offset, word): (usize, u32)) -> bool {
    handoff(offset) == word
}

/// The pool: 2 GiB of DRAM beyond the kernel's in 21 pieces, each aligned to its size, in its
/// order (runtime/open/pages.rs BOARD_POOL_BITS_MOTO64 has the same sizes; the loader's table,
/// with what the pieces avoid, is platform/sel4/board/moto_pool.h).
///
/// Device memory is given out in ascending order, so the pieces below the framebuffer and at
/// 0xa0000000-0xc0000000 are made first (`begin`), those in the open apps' window after the
/// surfaces, and those above Camera's frames last. Only a piece the loader found free goes to
/// the process manager; the others' slots stay empty.
const POOL: [(u64, u32); 21] = [
    (0xc800_0000, 27), // The heaps, inside the open apps' window.
    (0x4800_0000, 27), (0x5000_0000, 28), (0x6000_0000, 28), (0x7000_0000, 25),
    (0xa000_0000, 28), (0xb000_0000, 27), (0xb800_0000, 26), (0xbc00_0000, 25), (0xbe00_0000, 24),
    (0xe080_0000, 23), (0xe100_0000, 24), (0xe200_0000, 25), (0xe400_0000, 26), (0xe800_0000, 27),
    (0xf000_0000, 27), (0xf800_0000, 26), (0xfc00_0000, 25), (0xfe00_0000, 24), (0xff00_0000, 23),
    (0xd000_0000, 28), // The unpacked /apps image, there too.
];
fn pool_free() -> u32 {
    if free(POOL_FREE) { handoff(POOL_FREE.0 + 4) } else { 0 }
}
fn make_pool(s: &mut Supervisor, from: u64, to: u64, free: u32) {
    for (i, (pa, bits)) in POOL.into_iter().enumerate() {
        if (from..to).contains(&pa) && free >> i & 1 != 0 {
            s.board.pool[i] = s.memory.device_untyped(pa, bits);
        }
    }
}
/// Give the process manager the pieces from `from` on that are there and free.
fn give_pool(s: &mut Supervisor, from: u64, free: u32) {
    for (i, (pa, _)) in POOL.into_iter().enumerate() {
        if s.board.pool[i] != 0 && pa >= from && free >> i & 1 != 0 {
            s.give_pm(Board::PM_SLOT_POOL + i as u64, s.board.pool[i]);
        }
    }
}

/// 0x43c00000-0x43e00000: the installed catalog the loader read from its bank, then the package
/// on trial (developer.rs), then, in the last word, the loader's word for that bank.
const INSTALLED_PA: u64 = 0x43c0_0000;
const INSTALLED: u64 = 0x0d00_0000;
const BANK_WORD: usize = (0x20_0000 - 4) / 4;
/// The inbox, and where the next catalog is composed (two sections, read-only in Storage): RAM,
/// made again with every group.
const INBOX: u64 = 0x0d20_0000;
const NEXT_CATALOG: u64 = 0x0d40_0000;
const STORAGE_NEXT_CATALOG: u64 = 0x0d10_0000;
/// Storage's request to write it.
const STORE: u32 = 0x5643_4d54;

/// Camera's frames, which its hardware writes; and 68 KiB for Storage's DMA (emmc.rs), after
/// them and below the pool's pieces above them. Its first page holds the controller's
/// descriptors, the other sixteen the 64 KiB a run of blocks moves.
const CAMERA_PA: u64 = 0xe000_0000;
const DMA_PA: u64 = 0xe040_0000;
const DMA_PAGES: u64 = 17;
const STORAGE_DMA: u64 = 0x0a01_0000;
const STORAGE_DMA_WORDS: u64 = 0x0a00_f000;
/// Scanout, in Display.
const DISPLAY_SCANOUT: u64 = 0x0800_0000;
const BLOCK: u64 = 0x1_0000;

/// The firmware of the touch controllers, in this image, which Touch reads.
const TOUCH_ASSETS: u64 = 0x18_0000;
const TOUCH_ASSETS_ABI: u32 = 6 | ARCH;
fn touch_assets() -> &'static [u8] {
    extern "C" {
        #[link_name = "touch_assets"]
        static BEGIN: [u8; 0];
        #[link_name = "touch_assets_end"]
        static END: [u8; 0];
    }
    // SAFETY: two labels, one after the other (build64.py).
    unsafe { core::slice::from_raw_parts(BEGIN.as_ptr(), END.as_ptr().offset_from(BEGIN.as_ptr()) as usize) }
}

// ---- What others read ----

/// The page USB Diagnostics shows (services/usb-diagnostics, `moto-debug`): what the supervisor
/// and the loader found.
const DIAGNOSTICS_VA: u64 = 0x0920_2000;
const DIAGNOSTICS: Words = Words::at(DIAGNOSTICS_VA);
fn show(at: usize, words: &[u32]) {
    for (i, word) in words.iter().enumerate() {
        // SAFETY: `devices` maps it.
        unsafe { DIAGNOSTICS.set(at + i, *word) };
    }
}
/// The supervisor's report (Supervisor::report), and how far the start came, a bit each; by name
/// for test_boot.py.
#[no_mangle]
#[allow(non_upper_case_globals)]
static mut handset_report: [u32; 6] = [0; 6];
#[no_mangle]
#[allow(non_upper_case_globals)]
static mut boot_stages: u32 = 0;
fn stage(stage: u32) {
    unsafe { boot_stages |= 1 << stage };
    barrier();
}
extern "C" {
    // The boot history the loader and the supervisor keep across restarts (boot_trace.rs).
    fn record_boot_stage(stage: u8) -> u32;
    fn package_sha256(data: *const u8, bytes: usize, digest: *mut u8);
}

/// Milliseconds as the counter's ticks.
fn millis(ms: u32) -> u32 {
    ms * (sel4::counter_frequency() as u32 / 1000)
}

// ---- The secure monitor, through the kernel ----

struct Kernel;
impl Monitor for Kernel {
    fn operate(&mut self, operation: u32, arguments: &[u32]) -> Answer {
        for i in 0..2 {
            set_word(i, arguments.get(i).copied().unwrap_or(0));
        }
        let tag = crate::call(first::SMC, Tag::new(operation as u64, 0, arguments.len()));
        let mut answer = Answer { count: -1, words: [0; 4] };
        if tag.label() == 0 && tag.words() <= 4 {
            answer.count = tag.words() as i32;
            for i in 0..tag.words() {
                answer.words[i] = word(i);
            }
        }
        answer
    }
}
impl Clock for Kernel {
    fn now(&self) -> u64 {
        sel4::counter()
    }
    fn per_ms(&self) -> u32 {
        millis(1)
    }
    fn deadline(&self) -> Option<(u64, usize)> {
        timekeeper::earliest()
    }
}
/// Sleep's registers (sleep.rs).
const SLEEP: sleep::Io = sleep::Io {
    watchdog: WATCHDOG,
    eint: here(0x0971_3000),
    mailbox: here(0x0971_4000),
    mailbox_control: here(0x0971_5000),
    spm: SPM,
    dram: here(0x0971_8000),
    dram_phy: here(0x0971_6000),
    dram_words: here(HANDOFF_VA + 0xb00),
    mcdi: here(0x0971_9000),
    mcdi_memory: here(0x0971_a000),
};
/// Four words of the monitor's random numbers. An error of its firmware is one word: never
/// taken as entropy.
fn random() -> Option<[u32; 4]> {
    Kernel.operate(monitor::RANDOM, &[]).random()
}
/// The connectivity chip's window of memory: look, or program it. Radio reports what is said.
/// It is only programmed while the chip is off, and for one the loader knows.
fn radio_window(s: &mut Supervisor, prepare: bool, reader: u32) -> u32 {
    const CHIP_ON: u32 = 0x30;
    const UNKNOWN_CHIP: u32 = 0x31;
    const POWER_BITS: u32 = 1 << 1 | 1 << 30;
    if prepare {
        let state = (SPM.get(0x180) | SPM.get(0x184)) & POWER_BITS;
        if !s.board.domain.idle() || state != 0 {
            return CHIP_ON;
        }
    }
    // Which of the chip's firmwares the loader staged.
    let profile = handoff(0xff8);
    if prepare && profile != 1 && profile != 2 {
        return UNKNOWN_CHIP;
    }
    let found = s.board.window.request(&mut Kernel, prepare, reader);
    if found == radio_window::REFUSED {
        return found;
    }
    show(18, s.board.window.seen.as_flattened());
    unsafe {
        wifi_memory_checks = wifi_memory_checks.wrapping_add(1);
        show(17, &[0x3155_504d]);
        show(26, &[wifi_memory_checks]);
    }
    found
}
// What came of the last request, and how many there were; by name for test_boot.py.
#[no_mangle]
#[allow(non_upper_case_globals)]
static mut wifi_memory_policy: u32 = 0;
#[no_mangle]
#[allow(non_upper_case_globals)]
static mut wifi_memory_checks: u32 = 0;

/// Restart the phone. With the connectivity chip still on (while the phone is an access point,
/// say) a warm restart can stop the next start.
fn off_and_restart(s: &mut Supervisor) -> ! {
    s.board.domain.off();
    loop {
        WATCHDOG.write(RESTART, 0x1209);
    }
}

// ---- Requests ----

const AUDIO_PLATFORM: u32 = 0x4071;
const CAMERA_PLATFORM: u32 = 0x4043;
const SLEEP_PLATFORM: u32 = 0x4072;
// Radio's.
const NETWORK: u32 = 0x4060;
const NETWORK_KEY: u32 = 0x405d;
const NETWORK_TIME: u32 = 0x405e;
const RANDOM: u32 = 0x405c;
const STATION_ADDRESS: u32 = 0x4063;
const WINDOW: u32 = 0x4058;
/// A request's error: there is no such thing now.
const NOT_THERE: u32 = 3;

/// An answer with ten words of what the hardware shows.
fn surveyed((result, survey): (u32, [u32; 10])) -> Next {
    set_words(4, &survey);
    set_word(0, 0);
    set_word(2, result);
    reply(14);
    Next::Done
}

impl Hooks for Board {
    const PM_SLOT_POOL: u64 = 32;
    const PM_STATUS_VIEW: Option<u64> = Some(0x0974_0000);
    /// A slot's receive ring alone is 64 KiB here (net.rs `wide_sockets`).
    const NET_EXTENT: u64 = 0x24_d000;
    const CATALOG_LIMIT: u32 = 0x17_0000;
    const TOUCH_IRQ: u32 = 203;
    const TOUCH_EVENT_PRIORITY: u32 = EVENT_PRIORITY;
    const TOUCH_STARTS_URGENT: bool = false;
    const TOUCH_RING_VA: u64 = 0x0970_a000;
    const RADIO_JOINS: bool = true;
    const STAGES: bool = false;

    fn rules() -> &'static Rules {
        static mut RULES: Rules = Rules::plain(if cfg!(no_bluetooth) { 1 } else { 1 | 4 });
        static mut DIGEST: [u8; 32] = [0; 32];
        // SAFETY: only the supervisor's thread asks.
        unsafe {
            let rules = &mut *core::ptr::addr_of_mut!(RULES);
            let assets = touch_assets();
            if rules.touch_digest.is_null() && !assets.is_empty() && assets.len() as u64 <= IPC_BUFFER - TOUCH_ASSETS {
                package_sha256(assets.as_ptr(), assets.len(), core::ptr::addr_of_mut!(DIGEST).cast());
                rules.touch_digest = core::ptr::addr_of!(DIGEST);
            }
            rules
        }
    }
    fn inbox_bytes(s: &Supervisor) -> u32 {
        s.board.developer.inbox_bytes()
    }
    fn may_update(s: &Supervisor, id: u32) -> bool {
        Developer::may_update(id, s.generation)
    }
    /// Storage reads it where it was composed.
    unsafe extern "C" fn store(_catalog: *const u8, bytes: u32) -> bool {
        set_words(0, &[STORE, 0, bytes, storage::bank()]);
        if storage::call(14).words() != 14 || word(0) != 0 {
            return false;
        }
        storage::set_bank(word(2));
        matches!(word(2), 1 | 2)
    }
    /// The next generation starts from memory.
    fn updated(s: &mut Supervisor) {
        // SAFETY: a catalog is a header of four words, the second its size, and that many bytes;
        // both places have room for the largest.
        unsafe {
            let bytes = 16 + s.new_catalog.cast::<u32>().add(1).read() as usize;
            core::ptr::copy_nonoverlapping(s.new_catalog, s.local_catalog, bytes);
        }
        s.source = 3;
    }
    fn reject(s: &mut Supervisor) {
        // Nobody asks for anything more, then the controller is taken back from Storage.
        for id in 1..TOTAL {
            if s.processes[id].thread != 0 {
                s.processes[id].suspend();
            }
        }
        let busy = || EMMC.get(0x3c) & 3 != 0;
        let from = ticks();
        while busy() && ticks().wrapping_sub(from) < millis(100) {}
        let bank = unsafe {
            if !busy() && package::volume_reject(storage::bank()) { package::volume_load(s.local_catalog) } else { 0 }
        };
        storage::set_bank(bank);
        s.source = if bank != 0 { 3 } else { 0 };
    }

    // ---- Memory and processes ----

    /// From the 128 MiB all share, so the 64 MiB spare one stays whole for the apps' kernel
    /// memory (the kernel's own objects take the top of 0x8c000000-0x8e000000, which leaves no
    /// spare 32 MiB one).
    fn procmgr_cspace(m: &mut Memory) -> Option<Cap> {
        let refused = unsafe { sel4::retype(m.ram, sel4::OBJECT_CNODE, Self::PROCMGR_BITS, first::CNODE, m.next()) };
        (refused == 0).then(|| m.slot())
    }
    fn spare_heap(m: &mut Memory) -> Option<Cap> {
        if let Some(section) = m.spare_section_exact() {
            return Some(section);
        }
        let untyped = m.spare(sel4::OBJECT_UNTYPED, 20, false)?;
        Some(m.section(untyped))
    }
    fn assets(s: &mut Supervisor, id: usize, package: Package) {
        if id != TOUCH || package.abi() != TOUCH_ASSETS_ABI {
            return;
        }
        for (i, data) in touch_assets().chunks(PAGE as usize).enumerate() {
            let frame = s.memory.page();
            s.fill(frame, data);
            let space = s.processes[id].space;
            s.memory.map(frame, space, TOUCH_ASSETS + i as u64 * PAGE, READ, SHARED);
        }
    }
    fn radio_memory(package: Package) -> u64 {
        const ONE: u32 = 3 | ARCH;
        const LARGER: u32 = 4 | ARCH;
        match package.abi() {
            ONE => 0x2_0000,
            LARGER => 0x3_0000,
            _ => 0,
        }
    }
    fn third_argument(s: &Supervisor, id: usize) -> u64 {
        if s.board.watched >> id & 1 != 0 { watch::MAGIC as u64 } else { 0 }
    }

    // ---- Wiring ----

    fn begin(s: &mut Supervisor) {
        s.board.pool = [0; POOL.len()];
        // The loader's mask is not mapped yet: checked when they are given.
        make_pool(s, 0x4400_0000, engine::FRAMEBUFFER, !0);
        make_pool(s, 0xa000_0000, 0xc000_0000, !0);
        s.board.first_scanout = s.device(0, engine::FRAMEBUFFER, 0x0790_0000, 16).first;
        stage(0);
    }
    fn catalogs(s: &mut Supervisor) {
        s.report = Words(core::ptr::addr_of_mut!(handset_report).cast());
        let factory = s.package(USB_DIAG);
        for off in [0, SECTION] {
            s.device(0, INSTALLED_PA + off, INSTALLED + off, 20);
        }
        s.local_catalog = place(INSTALLED) as *mut u8;
        s.board.developer.begin(factory, place(INSTALLED + Self::CATALOG_LIMIT as u64) as *mut u8);
        for i in 0..2 {
            let m = &mut s.memory;
            // An untyped of its size first, so neither the shared one (8 MiB) nor a larger spare
            // one the Open Runtime asks for is cut into.
            let section = m.spare_section_exact().unwrap_or_else(|| {
                let untyped = m.spare(sel4::OBJECT_UNTYPED, 20, true).unwrap_or_else(|| m.allocate(m.ram, sel4::OBJECT_UNTYPED, 20));
                m.section(untyped)
            });
            s.board.next_catalog[i] = section;
            s.memory.map_section(section, first::VSPACE, NEXT_CATALOG + i as u64 * SECTION, ALL_RIGHTS, SHARED, false);
        }
        s.new_catalog = place(NEXT_CATALOG) as *mut u8;
        if s.generation == 0 {
            storage::set_bank(unsafe { Words::at(INSTALLED).get(BANK_WORD) });
        }
        let installed = matches!(storage::bank(), 1 | 2) && s.parse(s.local_catalog, Self::CATALOG_LIMIT, false);
        s.source = if installed { 3 } else { 0 };
        if !installed {
            storage::set_bank(0);
        }
        let untyped = s.memory.allocate(s.memory.ram, sel4::OBJECT_UNTYPED, 20);
        let inbox = s.memory.section(untyped);
        s.memory.map_section(inbox, first::VSPACE, INBOX, ALL_RIGHTS, SHARED, false);
        s.inbox = place(INBOX) as *mut u8;
        s.board.developer.empty();
    }
    fn devices(s: &mut Supervisor) {
        stage(1);
        // Cached, as the supervisor has the same frames while it composes the catalog: Storage
        // once read them uncached, and saw RAM the supervisor's lines had not reached yet; lines
        // written back while it worked changed the data under it, so the bank's checksum did not
        // match and the loader refused the catalog at the next boot.
        for i in 0..2 {
            let (section, space) = (s.board.next_catalog[i], s.processes[STORAGE].space);
            s.memory.map_section(section, space, STORAGE_NEXT_CATALOG + i as u64 * SECTION, READ, SHARED, true);
        }
        Developer::choose(s);
        s.prepare(USB_DIAG);
        diagnostics(s);
        let mut confined = false;
        let mut last = Window::NONE;
        for row in &DEVICES {
            if row.needs != 0 && !s.has(row.needs) {
                continue;
            }
            let rights = if row.pa == LAYERS_PA && confined { ALL_RIGHTS } else { row.rights };
            for i in 0..row.count {
                last = s.device_rights(row.id, row.pa + (i << row.bits), row.va + (i << row.bits), row.bits, rights);
            }
            if row.here != 0 {
                s.memory.map_copy(last.last(), first::VSPACE, row.here, ALL_RIGHTS, 0);
            }
            match row.pa {
                SPM_PA => {
                    // Radio sees its domain, Power which CPU clusters are up.
                    read_view(s, last.first, RADIO, 0x0900_0000);
                    read_view(s, last.first, POWER, 0x0900_4000);
                    s.processes[RADIO].grant(7, s.life, RADIO as u64);
                    // Its own thread, up to 160, for its handshake with the chip (transport.rs, hold_cpu).
                    s.processes[RADIO].own_thread(12, 160);
                    // Power runs above the Open Runtime, Touch (150) and apps (120), below Radio's
                    // held CPU: its governor must get to run while they keep the CPU busy, or the
                    // clock could not rise when it is needed. Its own thread, up to 200, so a
                    // change of the CPU's clock (about 25 us on the crystal) is not preempted
                    // midway (power.rs).
                    s.processes[POWER].may_rise(200);
                    s.processes[POWER].priority(155);
                    s.processes[POWER].give(12, s.processes[POWER].thread, ALL_RIGHTS);
                }
                // Power asks for sleep on the life endpoint.
                WATCHDOG_PA => s.processes[POWER].grant(7, s.life, POWER as u64),
                STORAGE_PA => unsafe {
                    record_boot_stage(4);
                },
                PORT_PA => confined = confine(s),
                LAYERS_PA if cfg!(display_overlay) => engine::mapped(s, confined),
                _ => {}
            }
        }
        s.board.watch_frame = if last.count >= 2 { last.last() - 1 } else { 0 };
        let words = read_view(s, last.last(), 0, HANDOFF_VA);
        read_view(s, words, TOUCH, HANDOFF_VA);
        read_view(s, words, POWER, HANDOFF_VA);
    }
    fn workers_made(_s: &mut Supervisor) {
        stage(2);
    }
    fn touch_ring(s: &mut Supervisor, ring: Words) {
        s.board.heartbeat = Some(ring);
    }
    /// All of it only from a spare untyped, never out of the one the supervisor keeps
    /// allocating from.
    fn kernel_memory(s: &mut Supervisor) {
        s.apps_kernel_memory(false);
    }
    fn open_memory(s: &mut Supervisor) {
        progress(3);
        show_handoff();
        if free(OPEN_FREE) {
            progress(4);
            for off in (0..0x600_0000).step_by(1 << 24) {
                s.device_rights(OPEN_RT, 0xc000_0000 + off, 0x1000_0000 + off, 24, READ);
            }
            s.open_surface(0xc600_0000, 0);
            s.open_surface(0xc680_0000, 1);
            progress(5);
            let free = pool_free();
            make_pool(s, 0xc700_0000, 0xe000_0000, free);
            give_pool(s, 0, free);
            progress(6);
        }
        sockets(s);
        // Bluetooth HCI for open apps (runtime/open/hci.rs): a control page with the command
        // ring and an event ring, which Radio serves (bt.rs) and the Bluetooth service uses. A
        // third page, Radio's alone, holds the frame being received.
        for i in 0..3 {
            let frame = s.share(&[(RADIO, 0x0b04_0000 + i * PAGE, ALL_RIGHTS)]);
            if i < 2 {
                s.map_frame(frame, &[(BT, BT_HCI + i * PAGE, ALL_RIGHTS)]);
            }
        }
        // Installs over USB: a control page and a 64 KiB window, which USB Diagnostics writes
        // and the Open Runtime appends to /apps.
        s.share_window(17, &[(USB_DIAG, 0x0921_0000, ALL_RIGHTS), (OPEN_RT, 0x0950_0000, ALL_RIGHTS)]);
        // USB Diagnostics reads the Open Runtime's log and passes launch requests.
        s.share(&[(OPEN_RT, 0x0900_0000, ALL_RIGHTS), (USB_DIAG, 0x0920_5000, READ)]);
        s.share(&[(USB_DIAG, 0x0920_6000, ALL_RIGHTS), (OPEN_RT, 0x0900_1000, READ)]);
    }
    fn open_done(_s: &mut Supervisor) {
        show(46, unsafe { &[open_setup[0], open_setup[1]] });
    }
    /// Camera has the frame's capability too: it invalidates the lines by it (camera.rs).
    fn camera_frame(s: &mut Supervisor, offset: u64, va: u64) -> Option<Window> {
        if !free(CAMERA_FREE) {
            return None;
        }
        let window = s.device(CAMERA, CAMERA_PA + offset, va, CAMERA_FRAME_BITS);
        if window.count != 1 {
            stop();
        }
        cache(s, window.first, CAMERA, va);
        Some(window)
    }
    fn camera_frame_made(s: &mut Supervisor, offset: u64, frame: Cap) {
        let to = s.processes[CAMERA].slot(CAMERA_FRAME_SLOT + (offset >> CAMERA_FRAME_BITS));
        crate::memory::check(unsafe { sel4::cnode_move(to, own(frame)) });
    }
    fn scanout(s: &mut Supervisor) {
        storage_dma(s);
        // The pool's pieces above Camera's frames, only with the rest of it.
        if s.processes[PROCMGR].exists() && s.board.pool[POOL.len() - 1] != 0 {
            make_pool(s, DMA_PA, 1 << 32, pool_free());
            give_pool(s, DMA_PA, !0);
        }
        let display = s.processes[DISPLAY].space;
        for i in 0..BLOCK / PAGE {
            s.memory.map_copy(s.board.first_scanout + i, display, DISPLAY_SCANOUT + i * PAGE, ALL_RIGHTS, CACHEABLE);
        }
        for off in (BLOCK..720 * 1600 * 4).step_by(BLOCK as usize) {
            s.memory.map_device(display, engine::FRAMEBUFFER + off, DISPLAY_SCANOUT + off, 16, ALL_RIGHTS, CACHEABLE);
        }
    }
    fn wired(s: &mut Supervisor) {
        load_meter::start(s);
    }

    // ---- Running ----

    fn boot(s: &mut Supervisor) {
        s.board.sleep.cores = s.memory.cores();
    }
    fn started(s: &mut Supervisor) {
        s.board.watched = watch::give(s, s.board.watch_frame);
        unsafe {
            record_boot_stage(5);
            show(16, &[handoff(0xff4)]);
            wifi_memory_policy = 0;
        }
        s.board.window_ready = false;
    }
    fn running(_s: &mut Supervisor) {
        stage(3);
    }
    fn out_of_time(s: &mut Supervisor, _badge: u64) -> bool {
        let over = s.board.developer.out_of_time();
        if over {
            developer::failed(developer::TIMEOUT);
        }
        over
    }
    fn tick(s: &mut Supervisor) -> bool {
        let b = &mut s.board;
        // Touch kicks the watchdog while this moves (services/touch/watchdog.rs), and reads 0 as
        // no heartbeat at all.
        if let Some(ring) = b.heartbeat {
            b.beat = b.beat.wrapping_add(1).max(1);
            unsafe { ring.set(HEARTBEAT, b.beat) };
        }
        b.meters.kick();
        if cfg!(display_overlay) {
            b.engine.watch();
        }
        let (health, ready) = (Words::at(LANE_BASE), Words::at(LANE_BASE + 0xf80));
        unsafe {
            show(0, &[s.generation, health.get(FOCUS), s.report.get(4)]);
            // Runtime's words about its own start.
            if ready.get(0) != 0 && DIAGNOSTICS.get(3) == 0 {
                barrier();
                for i in 1..12 {
                    DIAGNOSTICS.set(i + 3, ready.get(i));
                }
                barrier();
                DIAGNOSTICS.set(3, 1);
            }
        }
        false
    }
    /// The slot the loader saw the bootloader start (word 66) is marked successful, as Android's
    /// MarkBootSuccessful does (emmc.rs mark_running_slot). USB Diagnostics shows words 67-80:
    /// Storage's answer (0: done), the attempts, whether it wrote, the slot, the record as read,
    /// and its two slots' halves afterwards.
    fn mark_slot(_s: &mut Supervisor, second: u32) {
        unsafe {
            clear_words();
            set_word(0, MARK_SLOT);
            set_word(2, DIAGNOSTICS.get(66));
            let status = if storage::call(14).words() == 14 { word(0) } else { u32::MAX };
            DIAGNOSTICS.set(68, DIAGNOSTICS.get(68).wrapping_add(1));
            if status == 0 {
                for i in 0..12 {
                    DIAGNOSTICS.set(69 + i, word(2 + i));
                }
            }
            barrier();
            DIAGNOSTICS.set(67, status);
            package::ota_mark_result(status == 0, ticks(), second);
        }
    }
    /// The time the phone slept does not count.
    fn awake_since(s: &Supervisor, since: u32, now: u64) -> u32 {
        s.board.sleep.awake_since(since, now, unsafe { crate::ticks_per_ms })
    }
    fn open_faulted(record: &[u32; 6]) {
        show(40, record);
    }
    fn faulted(_s: &mut Supervisor, record: &[u32; 6]) {
        show(55, record);
    }
    fn component_fault(s: &mut Supervisor, id: usize) -> Next {
        if id == USB_DIAG {
            Developer::faulted(s)
        } else if Developer::trying() {
            developer::failed(developer::OTHER_FAULT)
        } else {
            Next::Pass
        }
    }
    fn early_request(s: &mut Supervisor, r: &Request) -> Next {
        let changes = r.op == EXECUTE;
        if r.words != 14 || !changes && r.op != GET {
            return Next::Pass;
        }
        match (r.badge, r.key) {
            (AUDIO_LIFE_BADGE, AUDIO_PLATFORM) if !changes || r.value <= 15 => surveyed(platform::audio(if changes { r.value } else { 0 })),
            (CAMERA_LIFE_BADGE, CAMERA_PLATFORM) if !changes || r.value <= 0xffff => {
                surveyed(platform::camera(if changes { r.value } else { 0 }))
            }
            (POWER_BADGE, SLEEP_PLATFORM) => surveyed(s.board.sleep.request(&mut Kernel, &SLEEP, r.op, r.value, word(3))),
            (USB_TRANSFER_BADGE, _) if changes => Developer::request(s, r),
            (RADIO_BADGE, NETWORK) if !changes && s.board.developer.join() => {
                reply(14);
                Next::Done
            }
            (RADIO_BADGE, NETWORK_KEY) if !changes => {
                s.board.developer.network_key(r.value);
                reply(14);
                Next::Done
            }
            _ => Next::Pass,
        }
    }
    fn request(s: &mut Supervisor, r: &Request) -> Option<Answered> {
        if r.badge != RADIO_BADGE {
            return None;
        }
        match (r.op, r.key) {
            (GET, NETWORK_TIME) if r.words == 14 => Some((0, s.board.developer.time()?)),
            (GET, RANDOM) if r.words == 14 => {
                let words = random();
                set_words(4, &words?);
                Some((0, 16))
            }
            // The hash of the serial number the loader left, for a Wi-Fi address that is the
            // same at every boot.
            (GET, STATION_ADDRESS) if r.words == 14 => {
                if handoff(0xf50) != 0x534e_0001 {
                    return None;
                }
                set_words(4, &[handoff(0xf54), handoff(0xf58)]);
                Some((0, 8))
            }
            (GET | EXECUTE, WINDOW) if r.words == 14 && r.value <= radio_window::BY_OFFSET => {
                let found = radio_window(s, r.op == EXECUTE, r.value);
                unsafe { wifi_memory_policy = found };
                if r.op == EXECUTE {
                    s.board.window_ready = found == radio_window::READY;
                }
                Some((0, found))
            }
            (EXECUTE, key) if connectivity::is_request(key) => {
                let seen = s.board.domain.request(key, s.board.window_ready);
                set_words(3, &[seen.power, seen.chip, seen.clock, 0]);
                set_words(7, &s.board.domain.found);
                Some((0, seen.result))
            }
            _ => None,
        }
    }
    fn watch(kind: u32, who: u32, detail: u32) {
        watch::note(kind, who, detail);
    }
    fn on_timekeeper(badge: u64) {
        watch::passed(badge);
    }

    // ---- Taking apart ----

    fn leaving(s: &mut Supervisor) {
        s.board.domain.off();
    }
    fn forget(s: &mut Supervisor) {
        watch::forget();
        (s.board.watched, s.board.watch_frame, s.board.heartbeat) = (0, 0, None);
        s.board.meters.stop();
    }
    fn suspended(s: &mut Supervisor) {
        s.board.engine.release();
    }
    fn released(s: &mut Supervisor) {
        let interrupt = s.board.engine.frame_interrupt();
        s.release(interrupt);
    }
}
const POWER_BADGE: u64 = POWER as u64;
const RADIO_BADGE: u64 = RADIO as u64;
/// The supervisor's heartbeat, in Touch's ring.
const HEARTBEAT: usize = 1023;

// ---- Wiring's parts ----

/// A read-only copy of a register page, or of such a copy, in a process (0: here).
fn read_view(s: &mut Supervisor, frame: Cap, id: usize, va: u64) -> Cap {
    let copy = s.memory.copy(frame, READ);
    let space = if id == 0 { first::VSPACE } else { s.processes[id].space };
    s.memory.map(copy, space, va, READ, EXECUTE_NEVER);
    copy
}
/// A frame of device memory in a process, mapped again as cached memory.
fn cache(s: &mut Supervisor, frame: Cap, id: usize, va: u64) {
    crate::memory::check(unsafe { sel4::page_unmap(frame) });
    let space = s.processes[id].space;
    s.memory.map(frame, space, va, ALL_RIGHTS, CACHEABLE | EXECUTE_NEVER);
}

/// What USB Diagnostics reads and asks for: a page of each service's own words, and one of
/// requests for some, so no service serves USB itself.
fn diagnostics(s: &mut Supervisor) {
    const REQUEST: u64 = 0x0920_4000;
    const STATUS: u64 = 0x0920_3000;
    const CAMERA_STATUS: u64 = 0x0920_7000;
    const CAMERA_REQUEST: u64 = 0x0920_8000;
    /// A 64 KiB picture that Camera writes for `moto-package camera-shot`.
    const CAMERA_PICTURE: u64 = 0x0923_0000;
    s.processes[USB_DIAG].grant(7, s.life, USB_TRANSFER_BADGE);
    s.processes[USB_DIAG].grant(6, s.processes[POWER].endpoint, USB_DIAG as u64);
    if s.has(AUDIO) {
        s.share(&[(AUDIO, STATUS, ALL_RIGHTS), (USB_DIAG, STATUS, READ)]);
        s.share(&[(USB_DIAG, REQUEST, ALL_RIGHTS), (AUDIO, REQUEST, READ)]);
        s.processes[AUDIO].grant(7, s.life, AUDIO_LIFE_BADGE);
    }
    if s.has(CAMERA) {
        s.share(&[(CAMERA, STATUS, ALL_RIGHTS), (USB_DIAG, CAMERA_STATUS, READ)]);
        s.share(&[(USB_DIAG, CAMERA_REQUEST, ALL_RIGHTS), (CAMERA, REQUEST, READ)]);
        s.share_window(16, &[(CAMERA, 0x0934_0000, ALL_RIGHTS), (USB_DIAG, CAMERA_PICTURE, READ)]);
        s.processes[CAMERA].grant(7, s.life, CAMERA_LIFE_BADGE);
    } else {
        // USB Diagnostics still reads these addresses, and a fault there would suspend it for
        // the boot: blank pages answer zeros and take requests nobody reads.
        let blank = s.share(&[(USB_DIAG, CAMERA_STATUS, READ)]);
        for i in 0..16 {
            s.map_frame(blank, &[(USB_DIAG, CAMERA_PICTURE + i * PAGE, READ)]);
        }
        s.share(&[(USB_DIAG, CAMERA_REQUEST, ALL_RIGHTS)]);
    }
    s.share(&[(0, DIAGNOSTICS_VA, ALL_RIGHTS), (USB_DIAG, DIAGNOSTICS_VA, READ)]);
    for id in RADIO..=POWER {
        let va = 0x0920_0000 + (id - RADIO) as u64 * PAGE;
        let frame = s.share(&[(id, va, ALL_RIGHTS), (USB_DIAG, va, READ)]);
        if id == POWER {
            // The load meters' counters are at the end of it.
            s.board.meters.page = frame;
        }
    }
}
/// The display engine's status, on a page Display writes, and the supervisor's record of its
/// confinement, on one Display only reads; USB Diagnostics reads both (`moto-package
/// display-status`). Whether the engine is confined.
fn confine(s: &mut Supervisor) -> bool {
    let (status, record) = (s.memory.page(), s.memory.page());
    s.map_frame(status, &[(DISPLAY, 0x0981_1000, ALL_RIGHTS), (USB_DIAG, 0x0920_9000, READ), (0, engine::STATUS_VA, ALL_RIGHTS)]);
    s.map_frame(record, &[(DISPLAY, 0x0981_2000, READ), (USB_DIAG, 0x0920_a000, READ), (0, engine::RECORD_VA, ALL_RIGHTS)]);
    engine::as_found();
    // An image without the overlay (VIOLET_DISPLAY_OVERLAY=0) leaves the engine as it is, and
    // Display copies.
    cfg!(display_overlay) && s.board.engine.confine(&mut s.memory)
}
/// What the loader found, for USB (boot/loader).
fn show_handoff() {
    // Its verdict on the open apps' memory and the image's size, and what it saw of the image.
    // The exception level the bootloader entered it at. Why it could not open the boot history,
    // if it could not. The version verified boot accepted. The slot the bootloader started.
    for (at, offset, count) in [(48, 0xfec, 1), (49, 0xfe8, 1), (50, 0xfe4, 1), (51, 0xfe0, 1), (52, 0xfdc, 1), (53, 0xfd8, 1), (54, 0xfd0, 1), (61, 0xfc0, 4), (65, 0xfbc, 1), (66, 0xfb8, 1)] {
        for i in 0..count {
            show(at + i, &[handoff(offset + 4 * i)]);
        }
    }
    // The other cores' start (loader64.S SMP_NOTES), sixteen blocks of eight words, core n at n:
    // PSCI's answer, "UP" once it reached EL1, how far it got, its first exception. The kernel
    // waited for every core it is built for, so a boot that gets here had them all.
    for i in 0..128 {
        let note = handoff(0xc00 + 4 * i);
        match i {
            0..8 => show(96 + i, &[note]),
            16..40 => show(88 + i, &[note]),
            _ => {}
        }
        show(128 + i, &[note]);
    }
    // The live reservations it saw (loader.c reserved_handoff).
    for i in 0..128 {
        show(256 + i, &[handoff(0x800 + 4 * i)]);
    }
}
/// Open apps' sockets ("NET2", runtime/open/net.rs): a control page, 32 slots' headers and
/// rings, which Radio serves and the network bridge uses. Pages, the Bluetooth ones left out,
/// for the control page is filled here: its word 5 says how much is mapped, so a Radio never
/// serves a slot whose rings a supervisor (an older one says nothing) did not map. They come
/// from spare megabytes, so the 8 MiB shared one is not cut into; from that one only when no
/// spare one is left.
fn sockets(s: &mut Supervisor) {
    const EXTENT: u32 = Board::NET_EXTENT as u32;
    let bridge = s.net_process();
    let (mut spare, mut left): (Option<Cap>, u64) = (Some(0), 0);
    for off in (0..Board::NET_EXTENT).step_by(PAGE as usize) {
        if (NET_BT - NET_PAGES..NET_BT_END - NET_PAGES).contains(&off) {
            continue;
        }
        if left == 0 && spare.is_some() {
            spare = Board::spare_heap(&mut s.memory);
            left = SECTION / PAGE;
        }
        let frame = match &mut spare {
            Some(next) => {
                left -= 1;
                *next += 1;
                *next - 1
            }
            None => s.memory.page(),
        };
        if off == 0 {
            let mut words = [0; 24];
            words[20..].copy_from_slice(&EXTENT.to_le_bytes());
            s.fill(frame, &words);
        }
        s.map_frame(frame, &[(RADIO, 0x0b00_0000 + off, ALL_RIGHTS), (bridge, NET_PAGES + off, ALL_RIGHTS)]);
    }
}
/// Storage's DMA memory, cached: it cleans and invalidates the lines around each transfer. And a
/// page that says whether it is there ("SDMA", its address, its pages; or zeros, and Storage
/// moves the data itself), then the loader's "ISAR" and ID_AA64ISAR0_EL1, which a process cannot
/// read: whether the cipher may use the AES instructions (services/storage/crypt/aes.rs).
fn storage_dma(s: &mut Supervisor) {
    if !s.processes[STORAGE].exists() {
        return;
    }
    let mut words = [0, 0, 0, handoff(0xfa4), handoff(0xfa8)];
    if free(DMA_FREE) {
        for off in (0..DMA_PAGES * PAGE).step_by(PAGE as usize) {
            let frame = s.device(STORAGE, DMA_PA + off, STORAGE_DMA + off, 12).first;
            cache(s, frame, STORAGE, STORAGE_DMA + off);
        }
        words[..3].copy_from_slice(&[DMA_FREE.1, DMA_PA as u32, DMA_PAGES as u32]);
    }
    let frame = s.memory.page();
    let mut bytes = [0; 20];
    for (four, word) in bytes.chunks_exact_mut(4).zip(words) {
        four.copy_from_slice(&word.to_le_bytes());
    }
    s.fill(frame, &bytes);
    s.map_frame(frame, &[(STORAGE, STORAGE_DMA_WORDS, READ)]);
}
