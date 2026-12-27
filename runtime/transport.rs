//! What every process has beside its own Rust: its entry, its messages to the others, the clock
//! and its sleep. The processes call these by their C names (runtime/protocol.rs), as the C of
//! Touch and Storage does.
#![cfg_attr(not(sel4_traced), no_std)]
#[path = "../platform/sel4/sel4.rs"]
mod sel4;
use core::ptr::{addr_of, addr_of_mut, null_mut, read_volatile, write_volatile};
use sel4::{Cap, Regs, Tag};

/// A message is 14 words of 32 bits (runtime/protocol.rs), each in a register or buffer word.
const WORDS: usize = 14;
type Words = [u32; WORDS];

/// This process's IPC buffer (system/supervisor/layout.rs IPC_BUFFER), and what else libsel4
/// expects of a program.
const IPC_BUFFER: usize = 0x20_0000;
#[no_mangle]
static mut __sel4_ipc_buffer: *mut sel4::Buffer = null_mut();
#[no_mangle]
static mut __sel4_print_error: u8 = 0;

/// Whether the supervisor's timekeeper serves this process: it says so in the second argument
/// at start (TK_LIVE), and then the page at TK_PAGE and the two capabilities are in place. 0:
/// not served. TK_LIVE: served. TK_LIVE | 1: served, but Radio is holding the CPU (`hold_cpu`)
/// and its delays spin. Never cleared: when the supervisor starts the Open Runtime's thread
/// again after a fault, the memory is as it was.
#[no_mangle]
static mut tk_on: u32 = 0;
#[no_mangle]
static mut ticks_per_ms: u32 = 0;

extern "C" {
    fn component_main(identity: u32);
}

/// Where a process starts: at the first byte of its image.
#[no_mangle]
#[cfg_attr(not(sel4_traced), link_section = ".entry")]
unsafe extern "C" fn process_entry(identity: u32, timekeeper: u32, watch: u32) -> ! {
    __sel4_ipc_buffer = IPC_BUFFER as *mut _;
    if timekeeper != 0 {
        tk_on = timekeeper;
    }
    watch::start(identity, watch);
    clock_init();
    component_main(identity);
    loop {
        sel4::yield_now();
    }
}

// ---- Messages ----

/// The words behind the four that travel in registers go through the buffer.
#[inline(always)]
unsafe fn load(words: &Words) -> (Tag, Regs) {
    let buffer = sel4::buffer();
    for i in 4..WORDS {
        (*buffer).words[i] = words[i] as u64;
    }
    (Tag::new(0, 0, WORDS), [words[0] as u64, words[1] as u64, words[2] as u64, words[3] as u64])
}
/// Words that did not come are 0.
#[inline(always)]
unsafe fn store(words: &mut Words, tag: Tag, regs: Regs) {
    let (buffer, came) = (sel4::buffer(), tag.words());
    for i in 0..WORDS {
        words[i] = if i >= came {
            0
        } else if i < 4 {
            regs[i] as u32
        } else {
            (*buffer).words[i] as u32
        };
    }
}
/// A message in the watch words.
fn detail(words: &Words) -> u32 {
    words[0] << 24 | (words[1] & 0xffff) << 8 | words[2] & 0xff
}

#[no_mangle]
unsafe extern "C" fn ipc_call(endpoint: u32, words: &mut Words) {
    watch::note(watch::CALL, endpoint, detail(words));
    let (tag, regs) = load(words);
    let (tag, regs) = sel4::call(endpoint as Cap, tag, regs);
    store(words, tag, regs);
    watch::note(watch::BACK, endpoint, detail(words));
}
/// Badges are the supervisor's small numbers: 32 bits hold them.
#[no_mangle]
unsafe extern "C" fn ipc_receive(endpoint: u32, words: &mut Words) -> u32 {
    watch::note(watch::WAIT, endpoint, 0);
    let (badge, tag, regs) = sel4::receive(endpoint as Cap);
    store(words, tag, regs);
    watch::note(watch::SERVE, badge as u32, detail(words));
    badge as u32
}
/// 1: there was a whole message.
#[no_mangle]
unsafe extern "C" fn ipc_try_receive(endpoint: u32, words: &mut Words) -> u32 {
    let (badge, tag, regs) = sel4::try_receive(endpoint as Cap);
    if tag.words() != WORDS {
        watch::note(watch::POLL, endpoint, 0);
        return 0;
    }
    store(words, tag, regs);
    watch::note(watch::SERVE, badge as u32, detail(words));
    1
}
#[no_mangle]
unsafe extern "C" fn ipc_reply(words: &mut Words) {
    let (tag, regs) = load(words);
    sel4::reply(tag, regs);
}

// Storage's two saved numbers go to and fro in messages of two words, as they did before there
// was a longer one: the two ends may be of different ages (packages are updated one by one).

/// Runtime: read the number `region`, or save it. False: Storage has none, or did not answer.
#[no_mangle]
unsafe extern "C" fn app_checkpoint(region: u32, save: bool, value: &mut u32) -> bool {
    const STORAGE: Cap = 3;
    let verb = region.wrapping_mul(2).wrapping_add(save as u32);
    let (tag, regs) = sel4::call(STORAGE, Tag::new(0, 0, 2), [verb as u64, *value as u64, 0, 0]);
    let done = tag.words() == 2 && regs[0] as u32 != 0;
    if done {
        *value = regs[1] as u32;
    }
    done
}
/// Storage's answer.
#[no_mangle]
unsafe extern "C" fn storage_reply(ok: bool, value: u32) {
    sel4::reply(Tag::new(0, 0, 2), [ok as u64, value as u64, 0, 0]);
}

// ---- The clock ----

/// The counter's low 32 bits.
#[no_mangle]
extern "C" fn ticks() -> u32 {
    sel4::counter() as u32
}
#[no_mangle]
unsafe extern "C" fn clock_init() {
    ticks_per_ms = (sel4::counter_frequency() / 1000) as u32;
}

/// A call to the firmware (the secure monitor) with the eight registers, and its answer in them.
/// The supervisor gives a capability for each function a process may call, and the kernel refuses
/// any other. 0, or the kernel's error.
#[no_mangle]
unsafe extern "C" fn firmware_call(capability: u32, registers: *mut [u64; 8]) -> i32 {
    core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    let (error, answer) = sel4::smc(capability as Cap, *registers);
    core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    *registers = answer;
    error as i32
}

// ---- The timekeeper, for this process (system/supervisor/deadlines.rs) ----

/// The page it shares with the timekeeper (`struct tk_page`).
#[repr(C)]
struct Page {
    // Written here: a signal so many ticks after the kick (0: none), an end to a suspend, and
    // Power's commands.
    ticks: u32,
    wake: u32,
    command: u32,
    argument: u32,
    // Written by the timekeeper.
    state: u32,
    reason: u32,
}
#[cfg(not(sel4_traced))]
#[inline(always)]
fn page() -> *mut Page {
    0x20_1000 as *mut Page
}
#[cfg(sel4_traced)]
fn page() -> *mut Page {
    extern "C" {
        static mut test_page: Page;
    }
    addr_of_mut!(test_page)
}
const WAIT_SLOT: Cap = 29;
const KICK_SLOT: Cap = 30;
/// "TIK1"
const LIVE: u32 = 0x314b_4954;

#[no_mangle]
unsafe extern "C" fn timekeeper_live() -> u32 {
    tk_on
}
/// Ask for a signal so many ticks from now. It arrives on the process's notification: WAIT_SLOT,
/// or bound to its thread (Power, the Open Runtime), where a receive returns it as a badge.
#[inline(always)]
unsafe fn arm(ticks: u32) {
    write_volatile(addr_of_mut!((*page()).ticks), ticks);
    sel4::signal(KICK_SLOT);
}
#[no_mangle]
unsafe extern "C" fn timekeeper_arm_ms(ms: u32) {
    if tk_on != 0 {
        // At least one tick, and at most what a request holds: the sleeper asks again.
        arm((ms as u64 * ticks_per_ms as u64).clamp(1, u32::MAX as u64) as u32);
    }
}
/// The Open Runtime's timer (runtime/open/sel4.rs), which has checked `tk_on`: a signal so many
/// ticks from now, or (0) none.
#[no_mangle]
unsafe extern "C" fn timekeeper_arm_ticks(ticks: u32) {
    write_volatile(addr_of_mut!((*page()).ticks), ticks);
    if ticks != 0 {
        sel4::signal(KICK_SLOT);
    }
}
/// Power only: TK_OP_SUSPEND with the wake mask, TK_OP_RESUME with the reason.
#[no_mangle]
unsafe extern "C" fn timekeeper_command(operation: u32, argument: u32) {
    if tk_on == 0 {
        return;
    }
    let page = page();
    write_volatile(addr_of_mut!((*page).argument), argument);
    // A count above the low byte says that this is a new one.
    let last = read_volatile(addr_of!((*page).command));
    write_volatile(addr_of_mut!((*page).command), (last & !0xff).wrapping_add(0x100) | operation & 0xff);
    sel4::signal(KICK_SLOT);
}
/// TK_FROZEN while the system is suspended to idle; and why it last woke.
#[no_mangle]
unsafe extern "C" fn timekeeper_state() -> u32 {
    if tk_on == 0 { 0 } else { read_volatile(addr_of!((*page()).state)) }
}
#[no_mangle]
unsafe extern "C" fn timekeeper_reason() -> u32 {
    if tk_on == 0 { 0 } else { read_volatile(addr_of!((*page()).reason)) }
}
/// A wake source saw its event (a touch, a packet): end a suspend to idle. Counts only from a
/// process that Power named when it suspended.
#[no_mangle]
unsafe extern "C" fn system_wake(reason: u32) {
    if tk_on != 0 && reason != 0 {
        write_volatile(addr_of_mut!((*page()).wake), reason);
        sel4::signal(KICK_SLOT);
    }
}
/// With the timekeeper the process blocks until the time has passed, so the CPU can idle: it
/// asks for a signal after what is left and waits for it. A signal left from an earlier sleep
/// only costs a pass of the loop. Without the timekeeper (a timer that does not fire), and while
/// Radio holds the CPU, it yields.
#[no_mangle]
unsafe extern "C" fn delay_ms(ms: u32) {
    let (start, span) = (ticks(), ms.wrapping_mul(ticks_per_ms));
    loop {
        let gone = ticks().wrapping_sub(start);
        if gone >= span {
            return;
        }
        if tk_on == LIVE {
            arm(span - gone);
            sel4::receive(WAIT_SLOT);
        } else {
            sel4::yield_now();
        }
    }
}

// ---- This process's thread, and what its workers wait on ----

/// Radio's and Power's own TCB (supervisor.rs); no other process has one.
const SELF_TCB_SLOT: Cap = 12;

/// Radio's WMT handshake polls the connectivity chip's UART, which has a small FIFO and no flow
/// control: a thread that preempts Radio mid-exchange (the Open Runtime and Touch wake at
/// priority 150) makes it lose bytes. Radio holds the CPU above them while the exchange runs,
/// then returns to 100.
#[no_mangle]
unsafe extern "C" fn hold_cpu(on: u32) {
    watch::note(watch::HOLD, on, 0);
    if tk_on != 0 {
        tk_on = LIVE | (on != 0) as u32;
    }
    sel4::tcb_set_priority(SELF_TCB_SLOT, SELF_TCB_SLOT, if on != 0 { 160 } else { 100 });
}
/// Power holds the CPU while a CPU clock changes (targets/moto-g-pure/power.rs). Nonzero: refused.
#[no_mangle]
unsafe extern "C" fn set_own_priority(priority: u32) -> i32 {
    watch::note(watch::PRIORITY, priority, 0);
    sel4::tcb_set_priority(SELF_TCB_SLOT, SELF_TCB_SLOT, priority)
}
/// Touch runs above the services once interrupts drive it (services/touch/events.rs), by the
/// capability of its own thread.
#[no_mangle]
unsafe extern "C" fn set_priority(thread: u32, priority: u32) -> i32 {
    sel4::tcb_set_priority(thread as Cap, thread as Cap, priority)
}
#[no_mangle]
unsafe extern "C" fn worker_signal(notification: u32) {
    sel4::signal(notification as Cap);
}
/// Waiting on a notification keeps the reply capability of the caller being served.
#[no_mangle]
unsafe extern "C" fn worker_wait(notification: u32) {
    sel4::receive(notification as Cap);
}
#[no_mangle]
unsafe extern "C" fn worker_wait_badge(notification: u32) -> u32 {
    sel4::receive(notification as Cap).0 as u32
}
/// The Bluetooth service's seed (services/bluetooth/process.rs): timer jitter across yields.
#[no_mangle]
unsafe extern "C" fn yield_cpu() {
    sel4::yield_now();
}
/// Display: let an interrupt it was signalled for come again (the kernel masks it until then).
#[no_mangle]
unsafe extern "C" fn irq_ack(handler: u32) -> i32 {
    sel4::irq_ack(handler as Cap)
}
/// Drop a mapped frame's cached lines in [start, end) after a device wrote it.
#[no_mangle]
unsafe extern "C" fn page_invalidate(frame: u32, start: u32, end: u32) -> i32 {
    sel4::page_invalidate(frame as Cap, start as u64, end as u64)
}

/// The watch words (targets/moto-g-pure/watch.rs): what this process was last doing, kept
/// across a reset of the phone. Only the Moto G Pure has the page (cfg watch_words); elsewhere
/// the notes do nothing.
mod watch {
    pub const WAIT: u32 = 1;
    pub const SERVE: u32 = 2;
    pub const CALL: u32 = 3;
    pub const BACK: u32 = 4;
    pub const POLL: u32 = 5;
    pub const PRIORITY: u32 = 6;
    pub const HOLD: u32 = 7;

    #[cfg(not(watch_words))]
    mod place {
        pub fn start(_identity: u32, _magic: u32) {}
        #[inline(always)]
        pub fn note(_kind: u32, _argument: u32, _detail: u32) {}
        #[no_mangle]
        extern "C" fn watch_note(_kind: u32, _argument: u32, _detail: u32) {}
        #[no_mangle]
        extern "C" fn watch_slot(_slot: u32, _kind: u32, _argument: u32, _detail: u32) {}
    }

    #[cfg(watch_words)]
    mod place {
        use super::super::sel4;
        /// "WTCH": the supervisor's third argument when it mapped the page.
        const MAGIC: u32 = 0x4843_5457;
        static mut IDENTITY: u32 = 0;
        /// MAGIC once the page is there (runtime/protocol.rs `watch_mapped`). A restart after a
        /// fault passes 0 and keeps it, as `tk_on`.
        #[no_mangle]
        static mut watch_on: u32 = 0;
        const SLOTS: usize = 32;
        /// The memory loses a few bits across the reset, so each note is written twice.
        const MIRROR: usize = 0x400 / 4;
        #[cfg(not(sel4_traced))]
        fn page() -> *mut u32 {
            0x3f_f000 as *mut u32
        }
        #[cfg(sel4_traced)]
        fn page() -> *mut u32 {
            extern "C" {
                static mut test_watch: [u32; 1024];
            }
            core::ptr::addr_of_mut!(test_watch).cast()
        }
        pub unsafe fn start(identity: u32, magic: u32) {
            IDENTITY = identity;
            if magic == MAGIC {
                watch_on = magic;
            }
        }
        #[no_mangle]
        unsafe extern "C" fn watch_slot(slot: u32, kind: u32, argument: u32, detail: u32) {
            if watch_on != MAGIC {
                return;
            }
            let per_ms = sel4::counter_frequency() / 1000;
            let ms = if per_ms == 0 { 0 } else { (sel4::counter() / per_ms) as u32 };
            let first = page().add(4 * (slot as usize % SLOTS));
            let count = first.read_volatile().wrapping_add(1);
            let words = [count, kind << 24 | argument & 0xff_ffff, ms, detail];
            for copy in [first, first.add(MIRROR)] {
                for (i, word) in words.iter().enumerate() {
                    copy.add(i).write_volatile(*word);
                }
            }
        }
        #[no_mangle]
        unsafe extern "C" fn watch_note(kind: u32, argument: u32, detail: u32) {
            watch_slot(IDENTITY, kind, argument, detail);
        }
        pub unsafe fn note(kind: u32, argument: u32, detail: u32) {
            watch_note(kind, argument, detail);
        }
    }
    #[allow(unused_unsafe)]
    pub unsafe fn note(kind: u32, argument: u32, detail: u32) {
        unsafe { place::note(kind, argument, detail) }
    }
    #[allow(unused_unsafe)]
    pub unsafe fn start(identity: u32, magic: u32) {
        unsafe { place::start(identity, magic) }
    }
}
