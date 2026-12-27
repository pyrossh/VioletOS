//! The supervisor: the first program the kernel starts, and the only one that holds memory
//! nothing was made of, the other processes' threads and their address spaces. It puts the
//! system together from the packages of a catalog (wiring.rs), then waits for faults and for the
//! few requests only it can carry out, looks at every service's health, and takes the system
//! apart and starts again when it must.
//!
//! A board's own part is `board`: targets/<board>/supervisor.rs.
#![no_std]

#[path = "../../platform/sel4/sel4.rs"]
mod sel4;

#[cfg(not(any(moto_g_pure, moto_g_play, pixel)))]
#[path = "../../targets/qemu64/supervisor.rs"]
mod board;
#[cfg(pixel)]
#[path = "../../targets/pixel-10a/supervisor.rs"]
mod board;
#[cfg(moto_g_pure)]
#[path = "../../targets/moto-g-pure/supervisor.rs"]
mod board;
#[cfg(moto_g_play)]
#[path = "../../targets/moto-g-play-2024/supervisor.rs"]
mod board;

mod cores;
mod deadlines;
mod hooks;
mod layout;
mod memory;
mod package;
#[cfg(not(any(moto_g_pure, moto_g_play)))]
mod pages;
mod process;
#[cfg(any(moto_g_pure, moto_g_play))]
mod registers;
mod restart;
mod storage;
mod timekeeper;
mod wiring;

use board::Board;
use hooks::Hooks;
use layout::*;
use memory::{check, stop, Memory, Words};
use package::Floors;
use process::Process;
use restart::Warm;
use sel4::{first, BootInfo, Buffer, Cap, Tag};

/// The kernel calls' page of words, by the name they know it by.
#[no_mangle]
#[allow(non_upper_case_globals)]
static mut __sel4_ipc_buffer: *mut Buffer = core::ptr::null_mut();

pub struct Supervisor {
    memory: Memory,
    /// A slot for a page while it is filled.
    scratch: Cap,
    processes: [Process; TOTAL],
    /// The endpoint faults and lifecycle requests come to.
    life: Cap,
    /// The notification bound to Display's thread.
    display_note: Cap,
    touch_interrupt: Cap,
    /// The process manager's status page is mapped here.
    pm_status: bool,
    time: timekeeper::Timekeeper,
    /// How often the system was put together.
    generation: u32,
    /// The running catalog: 0 the boot image's, 1 staged, 2 previous (both QEMU's), 3 installed.
    source: u32,
    floors: Floors,
    /// Words for the emulator's tests or USB Diagnostics: 2 the generation, 3 the source, 4 the
    /// last component that failed, 5 (theirs) a short health period.
    report: Words,
    /// The package that Install Package or USB offers.
    inbox: *mut u8,
    /// The installed catalog's copy here, and where the next one is made.
    local_catalog: *mut u8,
    new_catalog: *mut u8,
    /// Faults since the last healthy period.
    faults: u32,
    /// Restarts of the components that start again alone.
    warm: [Warm; 5],
    board: board::State,
}
static mut SUPERVISOR: Supervisor = Supervisor {
    memory: Memory::EMPTY,
    scratch: 0,
    processes: [Process::NONE; TOTAL],
    life: 0,
    display_note: 0,
    touch_interrupt: 0,
    pm_status: false,
    time: timekeeper::Timekeeper::NEW,
    generation: 0,
    source: 0,
    floors: Floors::NONE,
    report: Words(core::ptr::null_mut()),
    inbox: core::ptr::null_mut(),
    local_catalog: core::ptr::null_mut(),
    new_catalog: core::ptr::null_mut(),
    faults: 0,
    warm: [Warm::NEW; 5],
    board: board::State::NEW,
};

// ---- Messages ----
// A message's words are in the buffer, the first four too: what a request leaves there and no
// answer replaces goes back with a reply of fourteen words, as it always has.

pub fn word(i: usize) -> u32 {
    // SAFETY: this thread's buffer, set before anything else.
    unsafe { (*sel4::buffer()).words[i] as u32 }
}
pub fn set_word(i: usize, value: u32) {
    unsafe { (*sel4::buffer()).words[i] = value as u64 }
}
pub fn set_words(at: usize, values: &[u32]) {
    for (i, value) in values.iter().enumerate() {
        set_word(at + i, *value);
    }
}
pub fn clear_words() {
    set_words(0, &[0; 14]);
}
fn first_words() -> [u64; 4] {
    unsafe { core::array::from_fn(|i| (*sel4::buffer()).words[i]) }
}
fn keep_words(regs: [u64; 4]) {
    for (i, value) in regs.into_iter().enumerate() {
        unsafe { (*sel4::buffer()).words[i] = value };
    }
}
fn call(endpoint: Cap, tag: Tag) -> Tag {
    let (tag, regs) = unsafe { sel4::call(endpoint, tag, first_words()) };
    keep_words(regs);
    tag
}
pub fn reply(words: usize) {
    unsafe { sel4::reply(Tag::new(0, 0, words), first_words()) }
}

/// The watch words' notes (targets/moto-g-pure/watch.rs), which only that board keeps.
pub const WATCH_WAIT: u32 = 1;
pub const WATCH_SERVE: u32 = 2;
pub const WATCH_CALL: u32 = 3;
pub const WATCH_BACK: u32 = 4;

/// The counter's low word, which every process times by. By this name the disk drivers in this
/// program know it too (services/storage/block.rs, targets/moto-g-pure/emmc.rs),
#[no_mangle]
pub extern "C" fn ticks() -> u32 {
    sel4::counter() as u32
}
/// and how much it goes on in a millisecond by this one. `root_main` sets it first.
#[no_mangle]
#[allow(non_upper_case_globals)]
static mut ticks_per_ms: u32 = 0;

/// The first fault of the Open Runtime ("FALT", its label and first four words), and the last
/// fault of any other: who, the label and four words (a VM fault's are pc, address, prefetch,
/// status). For a debugger, a test or USB reading this memory.
#[no_mangle]
#[allow(non_upper_case_globals)]
pub static mut open_fault: [u32; 6] = [0; 6];
#[no_mangle]
#[allow(non_upper_case_globals)]
pub static mut last_fault: [u32; 6] = [0; 6];
const FAULT_NOTED: u32 = 0x544c_4146;

/// What Runtime and the package manager ask for: a message's operation and key.
const GET: u32 = 2;
const EXECUTE: u32 = 3;
const OPEN: u32 = 4;
const QUIT: u32 = 10;
const INVENTORY: u32 = 11;
// Full-system updates (system/package-manager/ota.rs). "OTA1" checks the manifest alone (before
// the image is sent), "OTA2" checks everything and switches. A system the phone's owner built
// (key ID 3) needs, besides, the approval the person gave it on Display, which Storage keeps and
// the asker cannot. "OTA4" starts the proven system in the other slot again, as it is: Storage
// does it only once the person has approved that too.
const OTA_CHECK: u32 = 0x3141_544f;
const OTA_APPLY: u32 = 0x3241_544f;
const OTA_BACK: u32 = 0x3441_544f;
/// Storage: mark the running boot slot successful.
#[allow(dead_code)]
pub const MARK_SLOT: u32 = 0x4f54_414b;

/// A request to the supervisor.
#[derive(Clone, Copy)]
pub struct Request {
    pub badge: u64,
    /// Its number of words.
    pub words: usize,
    pub op: u32,
    pub key: u32,
    pub value: u32,
}
/// What came of a request, or of a fault.
pub enum Next {
    /// Not the board's: the supervisor goes on with it.
    Pass,
    /// Dealt with (and answered): wait for the next.
    Done,
    /// Take the system apart and start again.
    Rebuild,
}
/// 0, or why not; and a value.
pub type Answered = (u32, u32);

#[no_mangle]
unsafe extern "C" fn root_main(boot: *const BootInfo) -> ! {
    // SAFETY: called once. Nothing else uses it: the callbacks have statics of their own (storage.rs).
    let s = &mut *core::ptr::addr_of_mut!(SUPERVISOR);
    ticks_per_ms = sel4::counter_frequency() as u32 / 1000;
    s.memory.boot = boot;
    __sel4_ipc_buffer = (*boot).buffer;
    Board::boot(s);
    loop {
        s.wire();
        Board::started(s);
        #[cfg(test_isolation)]
        s.probe();
        s.run();
        Board::leaving(s);
        s.dismantle();
    }
}

impl Supervisor {
    pub fn report(&self, i: usize, value: u32) {
        unsafe { self.report.set(i, value) }
    }
    /// A message or, without waiting (`poll`), nothing: its badge and tag, and its words in the buffer.
    fn receive(&self, poll: bool) -> (u64, Tag) {
        let (badge, tag, regs) = unsafe { if poll { sel4::try_receive(self.life) } else { sel4::receive(self.life) } };
        keep_words(regs);
        (badge, tag)
    }

    /// The system runs, until it must be built again.
    fn run(&mut self) {
        for id in RUNTIME..=PACKAGES {
            if self.has(id) && !Board::skips(id) {
                self.start(id);
            }
        }
        for id in FIRST_WORKER..TOTAL {
            if self.has(id) && !Board::skips(id) {
                self.start(id);
            }
        }
        self.start(LAUNCHER);
        Board::running(self);
        let health = Words::at(LANE_BASE);
        let healthy_since = ticks();
        let mut settled = false;
        // Home and every app are gone: not a slot to keep.
        let mut open_stopped = false;
        unsafe {
            package::ota_mark_restart();
            health.set(RUNTIME_ALIVE, healthy_since);
        }
        let second = sel4::counter_frequency() as u32;
        let limit = second.wrapping_mul(if unsafe { self.report.get(5) } == 1 { 2 } else { 20 });
        check(unsafe { sel4::tcb_set_priority(first::TCB, first::TCB, PRIORITY) });
        loop {
            // Blocks until a message or the next health check when the timekeeper runs.
            Board::watch(WATCH_WAIT, 0, 0);
            let (mut badge, tag) = self.wait();
            // A fault message, not the stall check below.
            let open_faulted = badge == FAULT + OPEN_RT as u64;
            let detail = if badge != 0 { word(0) << 24 | (word(1) & 0xffff) << 8 | word(2) & 0xff } else { 0 };
            Board::watch(WATCH_SERVE, badge as u32, detail);
            if Board::out_of_time(self, badge) {
                return;
            }
            if badge == 0 {
                if Board::tick(self) {
                    return;
                }
                let stuck = self.stalled(limit);
                if stuck == 0 {
                    if ticks().wrapping_sub(healthy_since) > limit {
                        self.faults = 0;
                        // A healthy period ends the catalog's trial and keeps its floors.
                        if !settled {
                            settled = true;
                            Board::settled(self);
                            unsafe { package::package_trial_healthy() };
                        }
                        // And the boot slot: the bootloader stops spending its tries on it
                        // (Storage writes nothing if it is already marked). A request Storage
                        // could not carry out is sent again a little later. Not before Storage
                        // serves: its start can take minutes, and this loop must not wait in it.
                        if self.has(STORAGE) && storage::serving() && unsafe { package::ota_mark_due(settled && !open_stopped, ticks()) } {
                            Board::mark_slot(self, second);
                        }
                    }
                    unsafe { sel4::yield_now() };
                    continue;
                }
                badge = FAULT + stuck as u64;
            }
            // An Open Runtime fault stops open apps only: record it and suspend. A just-staged
            // catalog still rolls back, as for any other component.
            if badge == FAULT + OPEN_RT as u64 && self.source != 1 {
                if !self.open_fault(tag, open_faulted) {
                    open_stopped = true;
                }
                continue;
            }
            let next = if badge >= FAULT { self.fault((badge - FAULT) as usize, tag) } else { self.request(badge, tag) };
            if let Next::Rebuild = next {
                return;
            }
        }
    }

    // ---- Health ----

    /// The component that has not moved for `timeout` ticks; 0: all do.
    fn stalled(&self, timeout: u32) -> usize {
        let now = sel4::counter();
        // How long ago, as a signed number: a clock read later on another core is no stall.
        let past = |since: u32, limit: u32| (now as u32).wrapping_sub(Board::awake_since(self, since, now)) as i32 > limit as i32;
        for lane in TOUCH..=PACKAGES {
            if !self.has(lane) {
                continue;
            }
            // A Storage that has not started serving (on a first boot after --take-userdata it
            // copies the installed apps for about two minutes first) is not stalled: Runtime's
            // call to it waits, and a restart would only start that copy again.
            if lane == STORAGE && !storage::serving() {
                continue;
            }
            let since = unsafe { Words::at(LANE_BASE + (lane - TOUCH) as u64 * memory::PAGE).get(LANE_BUSY_SINCE) };
            let mut deadline = timeout;
            if lane == RADIO && Board::RADIO_JOINS {
                // Firmware start, scan, WPA2 and DHCP run on one worker with individual
                // deadlines: 60 s, or as much of it as the signed comparison holds. At QEMU's
                // 62.5 MHz it does not hold 60 s: they came out negative, and a Radio at work
                // during this check was taken for one that hangs.
                deadline = unsafe { ticks_per_ms }.min(0x7000_0000 / 60_000 + 1).saturating_mul(60_000).min(0x7000_0000);
            }
            if since != 0 && past(since, deadline) {
                return lane;
            }
        }
        let health = Words::at(LANE_BASE);
        unsafe {
            if past(health.get(RUNTIME_ALIVE), timeout) {
                return RUNTIME;
            }
            let focus = health.get(FOCUS);
            if focus != 0 && past(health.get(FOCUS_SINCE), timeout) {
                return if focus as u64 == OPEN_RUNTIME_BADGE { OPEN_RT } else { focus as usize };
            }
        }
        0
    }

    // ---- Faults ----

    /// Whether a component may start again alone after this fault (restart.rs).
    fn may_restart(&mut self, which: usize) -> bool {
        self.warm[which].allowed(sel4::counter(), restart::QUIET_MS * unsafe { ticks_per_ms } as u64)
    }
    /// A fault in the Open Runtime (runtime/open/contain.rs), or a stall. A fault (a panic, a bad
    /// pointer) starts its thread again at the package entry on a fresh stack, with its memory as
    /// the fault left it: the runtime sees it has run before, closes the app it was serving and
    /// carries on for the rest. Only a real fault message does this, never a stall, and only as
    /// often as restart.rs allows; otherwise the thread is suspended. Whether it goes on.
    fn open_fault(&mut self, tag: Tag, faulted: bool) -> bool {
        // SAFETY: only this thread writes it.
        let record = unsafe { &mut *core::ptr::addr_of_mut!(open_fault) };
        // The first fault's label and words are kept: the runtime's own stop after a fault it
        // cannot contain (label 0) would hide them.
        if record[0] == 0 || tag.label() != 0 {
            *record = [FAULT_NOTED, tag.label() as u32, word(0), word(1), word(2), word(3)];
        }
        record[0] = FAULT_NOTED;
        Board::open_faulted(record);
        if faulted && self.may_restart(0) && self.processes[OPEN_RT].restart(OPEN_RT) {
            return true;
        }
        self.processes[OPEN_RT].suspend();
        false
    }
    fn fault(&mut self, id: usize, tag: Tag) -> Next {
        // SAFETY: only this thread writes it.
        let record = unsafe { &mut *core::ptr::addr_of_mut!(last_fault) };
        *record = [id as u32, tag.label() as u32, word(0), word(1), word(2), word(3)];
        // A process manager panic: in place of the handler's pc and stack, the return addresses
        // it found on its stack, two to a word ((address - 0x100000) / 4, low half first; README
        // "Faults").
        if let (PROCMGR, true, Some(va)) = (id, self.pm_status, Board::PM_STATUS_VIEW) {
            let status = Words::at(va);
            unsafe {
                if status.get(PM_PANIC) == PM_PANIC_MAGIC {
                    for i in 0..4 {
                        record[2 + i] = status.get(PM_PANIC + 1 + i);
                    }
                }
            }
        }
        Board::faulted(self, record);
        // Some services start again alone, and nothing else is touched. Each answers the request
        // it was serving with EIO, for the Open Runtime is waiting in that call. The network
        // bridge starts its heap and resolver afresh and keeps its slot table, so open sockets go
        // on. The Bluetooth service starts its heap afresh, resets the controller before anything
        // else is sent and asks the Open Runtime for the bond store again; open Bluetooth devices
        // end. The file bridge starts with /data unloaded, and the Open Runtime reads /data into
        // it again (runtime/open/datalink.rs): what was not written back when it faulted is lost,
        // what fsync said was stored is not. The GPU service halts what the GPU does, resets and
        // proves it, wipes its tables and answers OFFLINE. Past the limits a fault in one is
        // handled as any component's.
        if let Some(which) = [NET, BT, FILES, GPU].iter().position(|service| *service == id) {
            if self.processes[id].thread != 0 && self.may_restart(1 + which) && self.processes[id].restart(id) {
                return Next::Done;
            }
        }
        #[cfg(test_isolation)]
        self.probed(tag);
        match Board::component_fault(self, id) {
            Next::Pass => {}
            next => return next,
        }
        // Only an installed catalog still on trial is thrown away. One that has run healthy, or
        // was found at power-on, restarts as it is: a crash must not bring back the older
        // packages of the other bank or the factory.
        if self.source == 3 && unsafe { package::package_trial_fault_rejects() } {
            Board::reject(self);
        }
        self.faults += 1;
        if self.faults >= 5 {
            stop();
        }
        self.report(4, if (FIRST_WORKER..USB_DIAG).contains(&id) { RUNTIME } else { id } as u32);
        // A staged catalog gives way to the previous one, and that to the boot image's.
        if Board::STAGES {
            self.source = match self.source {
                1 => 2,
                2 => 0,
                source => source,
            };
        }
        Next::Rebuild
    }

    // ---- Requests ----

    pub fn inbox_valid(&self) -> bool {
        package::accepted(self.inbox, Board::inbox_bytes(self))
    }
    fn inbox_package(&self) -> package::Package {
        // SAFETY: only for one just accepted.
        unsafe { package::Package::at(self.inbox) }
    }
    /// Install the package in the inbox as component `id`, or remove that component.
    pub fn update_catalog(&mut self, id: u32, remove: bool) -> bool {
        if !Board::may_update(self, id) {
            return false;
        }
        let running = self.running_packages();
        let new = if remove { core::ptr::null() } else { self.inbox.cast_const() };
        if !package::update(&running, id, new, Board::inbox_bytes(self), self.new_catalog, Board::store) {
            return false;
        }
        Board::updated(self);
        true
    }
    fn request(&mut self, badge: u64, tag: Tag) -> Next {
        let r = Request { badge, words: tag.words(), op: word(0), key: word(1), value: word(2) };
        match Board::early_request(self, &r) {
            Next::Pass => {}
            next => return next,
        }
        clear_words();
        let (error, result) = match Board::request(self, &r) {
            Some(answered) => answered,
            None => {
                if r.badge == PACKAGES as u64 && r.op == EXECUTE && matches!(r.key, 17 | 18) && !is_ota(&r) {
                    if r.value != USB_DIAG as u32 && self.update_catalog(r.value, r.key == 18) {
                        return Next::Rebuild;
                    }
                    (2, 0)
                } else if r.badge == PACKAGES as u64 {
                    self.packages_request(&r)
                } else if r.badge == RUNTIME as u64 && r.words == 14 {
                    self.runtime_request(&r)
                } else {
                    (2, 0)
                }
            }
        };
        set_word(0, error);
        set_word(2, result);
        reply(14);
        Next::Done
    }
    fn packages_request(&mut self, r: &Request) -> Answered {
        match (r.op, r.key) {
            // A full-system update: the version, or the refusal in its place; then this system's
            // version, the image's sectors and the key ID.
            (EXECUTE, 17) if is_ota(r) => {
                let mut update = package::Answer::default();
                let version = unsafe {
                    if r.value == OTA_BACK {
                        package::ota_back(storage::ask, &mut update);
                    } else {
                        package::ota_request(r.value == OTA_APPLY, storage::ask, &mut update);
                    }
                    clear_words();
                    package::ota_system_version()
                };
                set_words(3, &[version, update.sectors, update.key]);
                if update.version != 0 { (0, update.version) } else { (2, update.why) }
            }
            // What the inbox offers.
            (GET, 16) => {
                if !self.inbox_valid() {
                    return (0, 0);
                }
                let offered = self.inbox_package();
                let id = offered.id();
                set_words(4, &offered.title());
                (0, id)
            }
            (GET, INVENTORY) => {
                let mut there = 0;
                for id in (1..COUNT).filter(|id| *id != PACKAGES).chain([AUDIO, OPEN_RT, CAMERA, SENTINEL, PROCMGR, FINGERPRINT]) {
                    there |= (self.has(id) as u32) << id;
                }
                // Runtime serves Storage's lane to the bridge, not the Open Runtime, when it runs.
                (0, there | (self.files_run() as u32) << FILES)
            }
            (GET, 9) if (r.value as usize) < COUNT => {
                let id = r.value as usize;
                let Some(package) = self.processes[id].package.filter(|_| id != PACKAGES) else { return (0, 0) };
                set_words(4, &package.title());
                (0, r.value)
            }
            _ => (2, 0),
        }
    }
    fn runtime_request(&mut self, r: &Request) -> Answered {
        let id = r.value as usize;
        let app = is_app(id) && self.has(id);
        match (r.op, r.key) {
            (EXECUTE, OPEN) if id == LAUNCHER || app => self.start(id),
            (EXECUTE, QUIT) if app => self.quit(id),
            _ => return (2, 0),
        }
        (0, 0)
    }
}
fn is_ota(r: &Request) -> bool {
    r.key == 17 && matches!(r.value, OTA_CHECK | OTA_APPLY | OTA_BACK)
}

/// `make test-isolation`: instead of the system, one load in the launcher's real spaces, at an
/// address the test names (report word 0). Its fault endpoint is the one used for supervision.
#[cfg(test_isolation)]
impl Supervisor {
    fn probe(&mut self) -> ! {
        // ldr x1, [x0]; b .
        const PROBE: [u8; 8] = [0x01, 0x00, 0x40, 0xf9, 0x00, 0x00, 0x00, 0x14];
        let address = unsafe { self.report.get(0) } as u64;
        self.processes[LAUNCHER].probe(LAUNCHER, &mut self.memory, self.scratch, &PROBE, address);
        loop {
            let (badge, tag) = self.receive(false);
            if badge >= FAULT {
                self.fault((badge - FAULT) as usize, tag);
            }
        }
    }
    fn probed(&mut self, tag: Tag) -> ! {
        let asked = unsafe { self.report.get(0) };
        if tag.label() == sel4::FAULT_VM && word(1) == asked {
            self.report(1, asked);
        }
        stop()
    }
}
