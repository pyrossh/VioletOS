//! seL4 invocations (through sel4.rs), the capability layout the supervisor
//! hands the Open Runtime, and its fixed virtual memory map.

extern "C" {
    fn open_retype(untyped: u32, kind: u32, bits: u32, root: u32, slot: u32) -> i32;
    fn open_object_type(which: u32) -> u32;
    fn open_page_map(frame: u32, pd: u32, va: usize, writable: i32, cached: i32, exec: i32) -> i32;
    fn open_page_unmap(frame: u32) -> i32;
    fn open_page_unify(frame: u32, bytes: u32) -> i32;
    fn open_pt_map(pt: u32, pd: u32, va: usize) -> i32;
    fn open_pt_unmap(pt: u32) -> i32;
    fn open_asid_assign(pool: u32, pd: u32) -> i32;
    fn open_cnode_copy(root: u32, dest: u32, bits: u32, src_root: u32, src: u32, src_bits: u32) -> i32;
    fn open_cnode_mint(root: u32, dest: u32, bits: u32, src_root: u32, src: u32, src_bits: u32, rights: u32, badge: u32) -> i32;
    fn open_cnode_delete(root: u32, slot: u32, bits: u32) -> i32;
    fn open_cnode_revoke(root: u32, slot: u32, bits: u32) -> i32;
    fn open_save_caller(root: u32, slot: u32, bits: u32) -> i32;
    fn open_cnode_move(root: u32, dest: u32, bits: u32, src: u32, src_bits: u32) -> i32;
    fn open_is_mcs() -> i32;
    fn open_tcb_schedule(tcb: u32, authority: u32, priority: u32, sc: u32, fault_ep: u32, control: u32, budget_us: u32, period_us: u32, core: u32) -> i32;
    fn open_cores() -> u32;
    fn open_tcb_configure(tcb: u32, fault_ep: u32, cspace: u32, cspace_bits: u32, vspace: u32) -> i32;
    fn open_tcb_priority(tcb: u32, authority: u32, priority: u32) -> i32;
    fn open_tcb_write64(tcb: u32, resume: i32, words: *const u64) -> i32;
    fn open_tcb_suspend(tcb: u32) -> i32;
    fn open_tcb_resume(tcb: u32) -> i32;
    fn open_yield();
    fn open_reply64(words: *const u64, length: u32);
    fn open_send64(cap: u32, words: *const u64, length: u32);
    fn open_receive64(ep: u32, block: i32, badge: *mut u64, words: *mut u64) -> u32;
    fn open_copy(dst: *mut u8, src: *const u8, n: u32);
    fn open_timer_arm(ticks: u32);
    fn open_timer_stop();
    fn open_irq_ack(handler: u32) -> i32;
    fn open_wait(notification: u32) -> u32;
    fn open_poll(notification: u32) -> u32;
}

/// The timer the supervisor wires to a notification bound to this thread
/// (supervisor.c, open_runtime): an IRQ handler and that notification.
pub const SLOT_TIMER: u32 = 10;
pub const SLOT_WAKE: u32 = 11;
const SLOT_PROBE: u32 = 12;
/// The badge a timer expiry arrives with (fault badges are below 0x8000).
pub const TIMER_BADGE: u32 = 1 << 27;
/// The badge Display signals with when Touch has put a report in the ring
/// that may be this process's (handset).
pub const TOUCH_BADGE: u32 = 1 << 26;
/// The badge Touch signals on QEMU VSHM command/bulk doorbells (0xA5).
pub const SHM_BADGE: u32 = 1 << 25;
/// The badge the GPU service signals with when a mesh draw retired or failed (gpu.rs `collect`).
pub const GPU_BADGE: u32 = 1 << 24;
pub const NOTIFY_BADGES: u32 = TIMER_BADGE | TOUCH_BADGE | SHM_BADGE | GPU_BADGE;
/// Above the 100 every process runs at, while the timer works: the Open
/// Runtime then sleeps between events and wakes ahead of polling services.
pub const EVENT_PRIORITY: u32 = 150;

static TIMER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn timer_ready() -> bool {
    TIMER.load(core::sync::atomic::Ordering::Relaxed)
}

/// Whether the supervisor granted a GPU service capability in `SLOT_GPU`.
pub fn gpu_probe() -> bool {
    if copy(SLOT_PROBE, SLOT_GPU).is_err() {
        return false;
    }
    delete(SLOT_PROBE);
    true
}

/// The supervisor's mark that it mapped the hot-swap window (`HOTSWAP`): a
/// read-only copy of its first frame here (supervisor.c `open_runtime`,
/// clear of timekeeper slots 29/30 and reply slot 31, below `SLOT_DYNAMIC = 64`).
pub const SLOT_HOTSWAP: u32 = 32;

/// Whether the hot-swap window is mapped: the window is touched only then,
/// so a runtime on an older supervisor never faults on it.
pub fn hotswap_probe() -> bool {
    if copy(SLOT_PROBE, SLOT_HOTSWAP).is_err() {
        return false;
    }
    delete(SLOT_PROBE);
    true
}

/// Whether the supervisor gave us the timer and it fires: arm it for a
/// millisecond and watch the notification for up to 50.
pub fn timer_selftest() -> bool {
    for slot in [SLOT_TIMER, SLOT_WAKE] {
        // An empty slot fails the copy; invoking it directly would fault.
        if copy(SLOT_PROBE, slot).is_err() {
            return false;
        }
        delete(SLOT_PROBE);
    }
    unsafe {
        open_poll(SLOT_WAKE);
        open_irq_ack(SLOT_TIMER);
    }
    let start = now_ns();
    timer_arm(1_000_000);
    let mut fired = false;
    while now_ns() - start < 50_000_000 {
        if unsafe { open_poll(SLOT_WAKE) } & TIMER_BADGE != 0 {
            fired = true;
            break;
        }
    }
    timer_disarm();
    TIMER.store(fired, core::sync::atomic::Ordering::Relaxed);
    fired
}

/// Fire the timer `ns` from now (at most a second).
pub fn timer_arm(ns: u64) {
    let ticks = (ns.min(1_000_000_000) * counter_hz() / 1_000_000_000).max(1);
    unsafe { open_timer_arm(ticks as u32) }
}

/// Stop the timer and take its interrupt again.
pub fn timer_disarm() {
    unsafe {
        open_timer_stop();
        open_irq_ack(SLOT_TIMER);
    }
}

/// Let lower-priority threads run for a moment (half a millisecond with the
/// timer: only it wakes this wait, app calls stay queued), so a Runtime
/// worker can finish a request. Without the timer, yield.
pub fn pause() {
    if !timer_ready() {
        return yield_now();
    }
    timer_arm(500_000);
    unsafe { open_wait(SLOT_WAKE) };
    timer_disarm();
}

/// Step down to the priority every process has for one turn, so services
/// on this core run (mod.rs `run`, cores.rs `relief_due`).
pub fn relieve() {
    let _lowered = Lowered::new();
    yield_now();
}

/// Long work (starting an app, a USB install) runs at the priority every
/// process has, so it cannot hold up Audio or Radio; restored on drop.
pub struct Lowered(bool);
impl Lowered {
    pub fn new() -> Lowered {
        let raised = timer_ready();
        if raised {
            set_own_priority(PRIORITY);
        }
        Lowered(raised)
    }
}
impl Drop for Lowered {
    fn drop(&mut self) {
        if self.0 {
            set_own_priority(EVENT_PRIORITY);
        }
    }
}

/// Set this thread's priority (EVENT_PRIORITY or PRIORITY).
pub fn set_own_priority(priority: u32) {
    unsafe { open_tcb_priority(SLOT_AUTHORITY, SLOT_AUTHORITY, priority) };
}

/// Copy n bytes between 4-byte aligned addresses (n a multiple of 4), 32
/// bytes per load/store-multiple: several times the size-optimised memcpy.
pub fn copy_words(dst: *mut u8, src: *const u8, n: usize) {
    unsafe { open_copy(dst, src, n as u32) }
}

/// Capability slots the supervisor fills (see open_runtime() in supervisor.c).
pub const SLOT_RUNTIME: u32 = 2;
pub const SLOT_CNODE: u32 = 3;
pub const SLOT_PD: u32 = 4;
pub const SLOT_ASID: u32 = 5;
pub const SLOT_KERNEL: u32 = 6;
pub const SLOT_AUTHORITY: u32 = 7;
pub const SLOT_POOL: u32 = 16;
/// Display's endpoint (system/compositor/server.rs): presents, touches and
/// the trusted UI (trusted_ui.rs).
pub const SLOT_DISPLAY: u32 = 14;
/// Optional isolated GPU service endpoint (services/gpu, component 30).
pub const SLOT_GPU: u32 = 28;
/// Slots this process fills itself.
pub const SLOT_FAULT_EP: u32 = 8;
// The CSpace's size (CNODE_BITS, SLOTS: one capability for every pool
// page, one for every page an app has mapped, and the apps' kernel objects:
// 2^18 slots for the emulator's 384 MiB pool, 2^17 for the handset's 256 MiB),
// the pool untypeds (POOL_BITS), the page size (PAGE_BITS, PAGE_OBJECT) and
// SLOT_DYNAMIC, the first slot handed out dynamically: pages.rs.
#[path = "pages.rs"]
mod pages;
pub use pages::*;

/// Virtual memory map of the Open Runtime itself. FRAMEBUFFER and
/// FRAMEBUFFER1 are its two screen surfaces (720 x 1600, then a page, each;
/// flip.rs): ordinary memory Display reads, copying it into scanout or
/// showing it as the display engine's layer. This process does not map
/// scanout.
pub const FRAMEBUFFER: usize = 0x0800_0000;
/// The Moto G Play 2024 has three, in the same 16 MiB (supervisor.c `open_surface`).
pub const FRAMEBUFFER1: usize = if cfg!(fogona_board) { 0x0860_0000 } else { 0x0880_0000 };
pub const FRAMEBUFFER2: usize = 0x08b0_0000;
/// Where a surface begins in its first page (services/display/process.rs `OPEN_SURFACE`).
pub const SURFACE_START: usize = if cfg!(fogona_board) { 1536 } else { 0 };
pub const LOG_PAGE: usize = 0x0900_0000;
/// The 64 KiB window shared with the file bridge (services/files;
/// datalink.rs). Storage's own is the bridge's, not this process's.
pub const FILES_WINDOW: usize = 0x091b_0000;
pub const GPU_WINDOW: usize = 0x091d_0000;
pub const INITFS: usize = 0x1000_0000;
pub const INITFS_BYTES: usize = 0x0600_0000;
/// The emulator's hot-swap window (hotswap.rs, supervisor.c `open_runtime`):
/// 16 MiB of guest RAM the Mac writes, cached and never executable. Mapped
/// on the AArch64 emulator only.
pub const HOTSWAP: usize = 0x1800_0000;
pub const HOTSWAP_BYTES: usize = 0x0100_0000;
pub const POOL_VA: usize = 0x2000_0000;

/// Where the pool is mapped in this process (pool.rs `page_va`).
#[inline(always)]
pub fn pool_base() -> usize {
    POOL_VA
}

pub const PRIORITY: u32 = 100;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Object {
    Untyped,
    Tcb,
    Endpoint,
    CNode,
    PageDirectory,
    PageTable,
    LargePage,
    SmallPage,
    Notification,
    /// MCS only: a pending reply, and a thread's share of the CPU.
    Reply,
    SchedContext,
}
pub fn object_type(o: Object) -> u32 {
    unsafe { open_object_type(o as u32) }
}

pub fn retype(untyped: u32, o: Object, bits: u32, slot: u32) -> Result<(), i32> {
    check(unsafe { open_retype(untyped, object_type(o), bits, SLOT_CNODE, slot) })
}
/// seL4_FailedLookup: a mapping found no page table at some level.
pub const FAILED_LOOKUP: i32 = 6;
fn check(e: i32) -> Result<(), i32> {
    if e == 0 { Ok(()) } else { Err(e) }
}
/// Map a page of memory, or change the rights of one mapped at `va` already.
/// It is read-only unless `writable` and Execute-Never unless `exec`; asking
/// for both gives a writable page that cannot be executed.
pub fn page_map(frame: u32, pd: u32, va: u64, writable: bool, exec: bool) -> Result<(), i32> {
    check(unsafe { open_page_map(frame, pd, word(va)?, writable as i32, 1, exec as i32) })
}
pub fn device_map(frame: u32, pd: u32, va: u64) -> Result<(), i32> {
    check(unsafe { open_page_map(frame, pd, word(va)?, 1, 0, 0) })
}
/// seL4_RangeError.
pub const RANGE_ERROR: i32 = 4;
/// An app address as the kernel's word (refused, never cut).
fn word(va: u64) -> Result<usize, i32> {
    usize::try_from(va).map_err(|_| RANGE_ERROR)
}
pub fn page_unmap(frame: u32) {
    unsafe { open_page_unmap(frame) };
}
/// Make instructions written through another mapping visible to execution.
pub fn page_unify(frame: u32) {
    unsafe { open_page_unify(frame, PAGE as u32) };
}
pub fn pt_map(pt: u32, pd: u32, va: u64) -> Result<(), i32> {
    check(unsafe { open_pt_map(pt, pd, word(va)?) })
}
pub fn pt_unmap(pt: u32) -> Result<(), i32> {
    check(unsafe { open_pt_unmap(pt) })
}
pub fn asid_assign(pd: u32) -> Result<(), i32> {
    check(unsafe { open_asid_assign(SLOT_ASID, pd) })
}
pub fn copy(dest: u32, src: u32) -> Result<(), i32> {
    check(unsafe { open_cnode_copy(SLOT_CNODE, dest, CNODE_BITS, SLOT_CNODE, src, CNODE_BITS) })
}
/// Copy into another CNode (an app's), at `slot` of `bits` depth.
pub fn mint_into(cnode: u32, slot: u32, bits: u32, src: u32, badge: u32, rights: u32) -> Result<(), i32> {
    check(unsafe { open_cnode_mint(cnode, slot, bits, SLOT_CNODE, src, CNODE_BITS, rights, badge) })
}
pub fn delete(slot: u32) {
    unsafe { open_cnode_delete(SLOT_CNODE, slot, CNODE_BITS) };
}
pub fn revoke(slot: u32) {
    unsafe { open_cnode_revoke(SLOT_CNODE, slot, CNODE_BITS) };
}
pub fn save_caller(slot: u32) -> Result<(), i32> {
    check(unsafe { open_save_caller(SLOT_CNODE, slot, CNODE_BITS) })
}
pub fn tcb_configure(tcb: u32, fault_ep: u32, cspace: u32, cspace_bits: u32, vspace: u32) -> Result<(), i32> {
    check(unsafe { open_tcb_configure(tcb, fault_ep, cspace, cspace_bits, vspace) })?;
    if mcs() {
        return Ok(()); // priority comes with the scheduling context (tcb_schedule)
    }
    check(unsafe { open_tcb_priority(tcb, SLOT_AUTHORITY, PRIORITY) })
}

/// The kernel has MCS scheduling contexts (no kernel VioletOS builds does).
pub fn mcs() -> bool {
    unsafe { open_is_mcs() != 0 }
}

/// The supervisor's SchedControl capability (MCS).
pub const SLOT_SCHED_CONTROL: u32 = 13;
/// Size of a scheduling context object (bits; seL4's minimum is 7).
pub const SCHED_CONTEXT_BITS: u32 = 8;

/// A share of the CPU for an app thread (MCS): `budget` of every `period`
/// microseconds at `priority`. Equal budget and period is round robin.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Tier {
    pub priority: u32,
    pub budget_us: u32,
    pub period_us: u32,
    /// The core it runs on (docs/8ms-frame-pipeline-rfc.md): 0 holds the
    /// services and this process, 1 the app in front, the rest as cores.rs
    /// places them.
    pub core: u32,
}
/// Apps in the background: round robin at 100, 10 ms slices, spread over the
/// cores from 2 up (cores.rs).
pub fn tier_background(app: usize) -> Tier {
    Tier { priority: PRIORITY, budget_us: 10_000, period_us: 10_000, core: super::cores::background(app, cores()) }
}
/// The app in front's other processes: as the background, but on core 1
/// with it (cores.rs `family`).
pub fn tier_family(app: usize) -> Tier {
    Tier { core: super::cores::family(app, cores()), ..tier_background(app) }
}
/// The app in front, on its own core (cores.rs `front`). With MCS also above the services, but
/// at most 6 ms of every 8, so a busy app cannot starve Audio, Radio or Touch
/// when cores are short (the RFC's MCS budget). Without MCS budgets nothing
/// bounds it, so it keeps the services' priority and relies on its own core.
pub fn tier_foreground() -> Tier {
    let priority = if mcs() { 120 } else { PRIORITY };
    Tier { priority, budget_us: 6_000, period_us: 8_000, core: super::cores::front(cores()) }
}
/// (10 Dec: Home's Edit mode drew a frame every 25 ms on its one core while the two big cores beside
/// it stood idle) thread `slot` of an app in `tier`: the app in front's first thread on its core, its
/// other threads on the big cores of its family (cores.rs `family`), so work it splits runs side by side.
pub fn tier_thread(tier: Tier, slot: usize) -> Tier {
    let front = super::cores::front(cores());
    if slot == 0 || tier.core != front || cores() < 8 {
        return tier;
    }
    Tier { core: super::cores::family(slot - 1, cores()), ..tier }
}
/// SchedControl capabilities for cores 1-7 (supervisor.c): slots 20 to 26.
const SLOT_SCHED_CORES: u32 = 20;

static CORES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Cores apps can run on, 1 to cores::MAX (8): under MCS those the supervisor gave
/// SchedControl capabilities for, otherwise those the kernel was built for.
pub fn cores() -> u32 {
    let known = CORES.load(core::sync::atomic::Ordering::Relaxed);
    if known != 0 {
        return known;
    }
    if !mcs() {
        let n = unsafe { open_cores() }.clamp(1, super::cores::MAX);
        CORES.store(n, core::sync::atomic::Ordering::Relaxed);
        return n;
    }
    let mut n = 1;
    while n < super::cores::MAX && copy(SLOT_PROBE, SLOT_SCHED_CORES + n - 1).is_ok() {
        delete(SLOT_PROBE);
        n += 1;
    }
    CORES.store(n, core::sync::atomic::Ordering::Relaxed);
    n
}

/// Where the next receive's Reply object lives (MCS; see sel4.c).
pub const SLOT_REPLY: u32 = 31;

/// Put `tcb` on scheduling context `sc` in `tier`; with `fault_ep` (a
/// capability in this CSpace) the first time, 0 to change tier later. A
/// tier's core that does not exist folds onto the ones that do.
pub fn tcb_schedule(tcb: u32, sc: u32, fault_ep: u32, tier: Tier) -> Result<(), i32> {
    let core = tier.core % cores();
    let control = if core == 0 { SLOT_SCHED_CONTROL } else { SLOT_SCHED_CORES + core - 1 };
    check(unsafe { open_tcb_schedule(tcb, SLOT_AUTHORITY, tier.priority, sc, fault_ep, control, tier.budget_us, tier.period_us, core) })
}

/// Move a capability within this CSpace.
pub fn move_cap(dest: u32, src: u32) -> Result<(), i32> {
    check(unsafe { open_cnode_move(SLOT_CNODE, dest, CNODE_BITS, src, CNODE_BITS) })
}
pub fn tcb_suspend(tcb: u32) {
    unsafe { open_tcb_suspend(tcb) };
}
pub fn tcb_resume(tcb: u32) {
    unsafe { open_tcb_resume(tcb) };
}

pub const FAULT_CAPABILITY: u32 = 1;
pub const FAULT_UNKNOWN_SYSCALL: u32 = 2;
pub const FAULT_USER_EXCEPTION: u32 = 3;
pub const FAULT_VM: u32 = 5;
/// MCS: a thread ran out of budget with a timeout handler (none are set).
pub const FAULT_TIMEOUT: u32 = 0x105;
/// Where the message of an unknown-syscall fault (a `svc #0`) has its address.
pub const MR_FAULT_IP: usize = 8;

/// A fault or message: its words whole, as the thread's registers have them.
pub struct Received {
    pub label: u32,
    pub length: u32,
    pub badge: u32,
    pub mrs: [u64; 16],
}

/// What a thread that called or faulted gets back (../arch/native_ops.rs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The call's result.
    Result(u64),
    /// Nothing was done: the thread makes the call again.
    Again,
    /// To a fault: the access again.
    Resume,
}
impl Answer {
    pub fn result(r: i32) -> Answer {
        Answer::Result(i64::from(r) as u64)
    }
    pub fn words(self) -> ([u64; 2], usize) {
        match self {
            Answer::Result(v) => ([v, 0], 2),
            Answer::Again => ([0, 1], 2),
            Answer::Resume => ([0, 0], 0),
        }
    }
}
/// Answer the thread whose call or fault was received last.
pub fn reply(answer: Answer) {
    let (w, n) = answer.words();
    unsafe { open_reply64(w.as_ptr(), n as u32) }
}
/// Answer the thread waiting on the saved reply `cap`.
pub fn send(cap: u32, answer: Answer) {
    let (w, n) = answer.words();
    unsafe { open_send64(cap, w.as_ptr(), n as u32) }
}
pub fn receive(block: bool) -> Received {
    let (mut badge, mut mrs) = (0u64, [0u64; 16]);
    let info = unsafe { open_receive64(SLOT_FAULT_EP, block as i32, &mut badge, mrs.as_mut_ptr()) };
    let mut label = info >> 16;
    // MCS adds a timeout fault before the VM fault, which moves its label.
    if badge != 0 && mcs() {
        label = match label {
            6 => FAULT_VM,
            5 => FAULT_TIMEOUT,
            l => l,
        };
    }
    Received { label, length: info & 0xffff, badge: badge as u32, mrs }
}
/// A thread's registers, whole (runtime/arch `Context`; sel4.c).
pub fn tcb_write_context(tcb: u32, resume: bool, c: &super::arch::Context) -> Result<(), i32> {
    check(unsafe { open_tcb_write64(tcb, resume as i32, c.words.as_ptr()) })
}
pub fn yield_now() {
    unsafe { open_yield() }
}

/// The generic timer, which user mode may read directly.
pub fn counter() -> u64 {
    super::arch::clock::counter()
}
pub fn counter_hz() -> u64 {
    super::arch::clock::frequency().max(1)
}
/// Seed the runtime's generator from timer jitter: the counter read after
/// each yield to the other processes (how long a round of them takes varies
/// with their work, interrupts, caches and the other cores). False, with a
/// log line, if the jitter found is not enough; then no app starts and
/// RANDOM fails. Starting an app tries again.
pub fn entropy_collect(drbg: &mut super::entropy::Drbg) -> bool {
    let (samples, bits) = super::entropy::gather(drbg, &mut || {
        yield_now();
        counter() as u32
    });
    // "entropy: seeded from timer jitter" (no hardware source reaches this
    // process), or "entropy: too little timer jitter": no app will start.
    let how = if drbg.seeded() { "seeded from" } else { "too little" };
    crate::log!("entropy: {} timer jitter ({} bits credited to {} samples)", how, bits, samples);
    drbg.seeded()
}

/// The runtime's generator, seeded if `entropy_collect` could.
pub fn entropy_boot() -> super::entropy::Drbg {
    let mut drbg = super::entropy::Drbg::new(super::sentinel::sha256);
    entropy_collect(&mut drbg);
    drbg
}

/// Nanoseconds since the counter started. Apps compute the same from the same
/// counter and frequency (arch/clock.rs `ns`), without a call.
pub fn now_ns() -> u64 {
    super::arch::clock::ns(counter(), counter_hz())
}
