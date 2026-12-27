//! The timekeeper: one thread in the supervisor that owns the user timer and wakes every process
//! that sleeps, so a delay blocks in the kernel instead of spinning on a yield and the CPU
//! reaches the kernel's idle thread when nothing is due. Its decisions are in deadlines.rs; this
//! file gives them the thread, the timer and each process's page and notifications.
//!
//! The thread shares the supervisor's address space but has no IPC buffer: there is one buffer
//! pointer per program, so everything it calls passes its arguments in registers only.
//!
//! The timer is the nonsecure physical timer. It serves the Open Runtime's deadlines too
//! (runtime/open/sel4.rs). If it does not fire at the start the timekeeper stays off: every
//! process is started without LIVE and keeps its yield loop, and the Open Runtime polls.
//!
//! VioletOS's kernels let only a thread with a flag of its own program it
//! (kernel/sel4/aarch64/ellis-timer.patch): the root thread from boot, and this one, which is
//! given it here. An app's access traps, so no app can stop or move the timer.

use crate::deadlines::{self, Deadlines, Page, BADGE, CLIENTS, IRQ_BADGE, KICK_SLOT, PAGE_VA, WAIT_SLOT};
use crate::layout::*;
use crate::memory::{check, own, place, Memory, PAGE, SHARED};
use crate::process::Process;
use crate::sel4::{self, first, Cap, Tag, ALL_RIGHTS, READ, WRITE};
use crate::{board::Board, hooks::Hooks, Supervisor};
use core::ptr::{addr_of, addr_of_mut};

/// The clients' pages in the supervisor, where the lane pages are.
const ROOT_VA: u64 = LANE_BASE + 0x8_0000;
/// Slots left alone for whatever is allocated after start-up.
const RESERVE: u64 = 192;
/// The supervisor's own look at its processes' health.
const ROOT_MS: u32 = 100;
/// Timer-driven work runs this often while suspended to idle,
const FREEZE_MS: u32 = 500;
/// except waits shorter than this: a process polling a device mid-work.
const HOLD_MIN_MS: u32 = 3;
/// The kernel's highest (seL4_MaxPrio).
const PRIORITY: u32 = 255;

#[repr(align(16))]
struct Stack(#[allow(dead_code)] [u8; 4096]);
static mut STACK: Stack = Stack([0; 4096]);
/// What the thread works with. The root thread changes it only while that thread does not run
/// or, for one word at a time, while it waits: it runs above the root thread, on the same core.
struct Shared {
    deadlines: Deadlines,
    /// The capability to signal each client's deadline on; 0: none.
    notify: [Cap; CLIENTS],
    notification: Cap,
    interrupt: Cap,
    ready: bool,
}
static mut TK: Shared =
    Shared { deadlines: Deadlines::NEW, notify: [0; CLIENTS], notification: 0, interrupt: 0, ready: false };
/// The supervisor is client 0.
static mut ROOT_PAGE: Page = Page { ticks: 0, wake: 0, command: 0, argument: 0, state: 0, reason: 0, freezes: 0, held: 0 };

/// What only the root thread uses.
pub struct Timekeeper {
    thread: Cap,
    root_notification: Cap,
    root_kick: Cap,
    /// The supervisor's next look at its processes.
    due: u64,
}
impl Timekeeper {
    pub const NEW: Timekeeper = Timekeeper { thread: 0, root_notification: 0, root_kick: 0, due: 0 };
}

fn ticks_per_ms() -> u32 {
    sel4::counter_frequency() as u32 / 1000
}
/// The timer `ticks` from now, or stop it with 0.
#[cfg(not(sel4_traced))]
fn program(ticks: u32) {
    // SAFETY: only this module's two threads may, and do.
    unsafe {
        if ticks != 0 {
            core::arch::asm!("msr cntp_tval_el0, {}", in(reg) ticks as u64, options(nostack, preserves_flags));
        }
        core::arch::asm!("msr cntp_ctl_el0, {}", "isb", in(reg) (ticks != 0) as u64, options(nostack, preserves_flags));
    }
}
/// A host's program may not.
#[cfg(sel4_traced)]
fn program(_ticks: u32) {}
/// The thread.
extern "C" fn keep_time() -> ! {
    loop {
        // SAFETY: Shared above says who else has it.
        unsafe {
            let (badge, _, _) = sel4::receive(TK.notification);
            Board::on_timekeeper(badge);
            let tk = &mut *addr_of_mut!(TK);
            let now = sel4::counter();
            let (mut fire, next) = tk.deadlines.scan(now, badge as u32 & ((1 << CLIENTS) - 1));
            let mut i = 0;
            while fire != 0 {
                // Not a plain signal: a capability deleted under it (a rebuild) is no fault.
                if fire & 1 != 0 && tk.notify[i] != 0 {
                    sel4::try_signal(tk.notify[i]);
                }
                (i, fire) = (i + 1, fire >> 1);
            }
            // The timer is level-triggered: move it on before taking the interrupt again.
            program(Board::timer_value(deadlines::timer_value(now, next)));
            if badge & IRQ_BADGE != 0 {
                sel4::irq_ack(tk.interrupt);
            }
        }
    }
}

// The timekeeper is an extra, and never stops a boot that is short of memory or slots.
pub fn make(m: &mut Memory, object: u32) -> Option<Cap> {
    m.try_create(object, RESERVE)
}
fn mint(m: &mut Memory, source: Cap, badge: u64) -> Option<Cap> {
    if m.slots_left() <= RESERVE || unsafe { sel4::cnode_mint(own(m.next()), own(source), ALL_RIGHTS, badge) } != 0 {
        return None;
    }
    Some(m.slot())
}
/// A badged copy for a client's deadlines whose notification is not its own (the GPU service's).
#[allow(dead_code)]
pub fn mint_notification(m: &mut Memory, notification: Cap, badge: u64) -> Option<Cap> {
    mint(m, notification, badge)
}

/// Whether it runs, for the threads of a board's own that it wakes.
#[allow(dead_code)]
pub fn ready() -> bool {
    // SAFETY: one byte.
    unsafe { addr_of!(TK.ready).read_volatile() }
}
/// What a process is started with in its second argument: LIVE if it may sleep on the timekeeper.
pub fn token(id: usize) -> u32 {
    // SAFETY: as Shared says.
    unsafe {
        match Board::timer_client(id) {
            Some(client) if TK.ready && client < CLIENTS && !(*addr_of!(TK.deadlines.clients[client])).page.is_null() => deadlines::LIVE,
            _ => 0,
        }
    }
}
/// The earliest deadline any client but the supervisor and Power has asked for, and whose.
#[allow(dead_code)]
pub fn earliest() -> Option<(u64, usize)> {
    // SAFETY: as Shared says; the thread waits.
    unsafe {
        let tk = &*addr_of!(TK);
        let power = if tk.deadlines.power != 0 && tk.deadlines.power < CLIENTS { 1 << tk.deadlines.power } else { 0 };
        if tk.ready { tk.deadlines.earliest(1 | power) } else { None }
    }
}

impl Supervisor {
    fn arm_root(&self, ticks: u32) {
        // SAFETY: its own page.
        unsafe {
            deadlines::arm(addr_of_mut!(ROOT_PAGE), ticks);
            sel4::signal(self.time.root_kick);
        }
    }

    /// Give a process its page, its notification and the kick. `notify`: the capability to
    /// signal its deadlines on, or none for a notification of its own at WAIT_SLOT. All or
    /// nothing: a process is told LIVE only if this returned true.
    fn attach(&mut self, id: usize, client: usize, notify: Option<Cap>) -> bool {
        // SAFETY: as Shared says.
        let tk = addr_of_mut!(TK);
        let p = self.processes[id];
        unsafe {
            if !(*tk).ready || client >= CLIENTS || !p.exists() || p.caps == 0 || !(*tk).deadlines.clients[client].page.is_null() {
                return false;
            }
        }
        let va = ROOT_VA + client as u64 * PAGE;
        let Some(notify) = self.attach_page(id, &p, va, client, notify) else { return false };
        unsafe {
            (*tk).notify[client] = notify;
            (*tk).deadlines.clients[client].page = place(va) as *mut Page;
            if id == POWER {
                (*tk).deadlines.power = client;
            }
        }
        true
    }
    fn attach_page(&mut self, id: usize, p: &Process, va: u64, client: usize, notify: Option<Cap>) -> Option<Cap> {
        let display_note = self.display_note;
        let m = &mut self.memory;
        let frame = make(m, sel4::OBJECT_SMALL_PAGE)?;
        if m.slots_left() <= RESERVE || unsafe { sel4::cnode_copy(own(m.next()), own(frame), ALL_RIGHTS) } != 0 {
            return None;
        }
        let copy = m.slot();
        // The process's IPC buffer is near it, so its page table exists.
        if m.try_map(frame, p.space, PAGE_VA, ALL_RIGHTS, SHARED) != 0 || m.try_map(copy, first::VSPACE, va, ALL_RIGHTS, SHARED) != 0 {
            return None;
        }
        let notify = match notify {
            Some(notify) => notify,
            None => {
                // Display's is the one bound to its thread already.
                let own_note = if id == DISPLAY && display_note != 0 { display_note } else { make(m, sel4::OBJECT_NOTIFICATION)? };
                let badged = mint(m, own_note, BADGE)?;
                if unsafe { sel4::cnode_mint(p.slot(WAIT_SLOT), own(own_note), READ, 0) } != 0 {
                    return None;
                }
                // Power's deadlines arrive between its requests (services/power/process.rs).
                if id == POWER && unsafe { sel4::tcb_bind_notification(p.thread, own_note) } != 0 {
                    return None;
                }
                badged
            }
        };
        let kick = unsafe { sel4::cnode_mint(p.slot(KICK_SLOT), own(TK.notification), WRITE, 1 << client) };
        (kick == 0).then_some(notify)
    }

    /// Before the Open Runtime is wired: the thread, the timer and a check that it fires.
    pub fn timekeeper_start(&mut self) {
        // SAFETY: the thread does not run.
        let tk = unsafe { &mut *addr_of_mut!(TK) };
        *tk = Shared { deadlines: Deadlines::NEW, notify: [0; CLIENTS], notification: 0, interrupt: 0, ready: false };
        unsafe { ROOT_PAGE = Page { ticks: 0, wake: 0, command: 0, argument: 0, state: 0, reason: 0, freezes: 0, held: 0 } };
        self.time = Timekeeper { due: self.time.due, ..Timekeeper::NEW };
        // Without the grant the kernel traps `program`: the timekeeper stays off.
        if sel4::FLAG_TIMER == 0 || cfg!(test_isolation) {
            return;
        }
        let per_ms = ticks_per_ms();
        tk.deadlines.period = FREEZE_MS as u64 * per_ms as u64;
        tk.deadlines.hold_min = HOLD_MIN_MS * per_ms;
        let m = &mut self.memory;
        let notification = make(m, sel4::OBJECT_NOTIFICATION);
        let root_notification = make(m, sel4::OBJECT_NOTIFICATION);
        let thread = make(m, sel4::OBJECT_TCB);
        let interrupt_note = notification.and_then(|n| mint(m, n, IRQ_BADGE));
        let root_badged = root_notification.and_then(|n| mint(m, n, BADGE));
        let root_kick = notification.and_then(|n| mint(m, n, 1 << 0));
        tk.notification = notification.unwrap_or(0);
        self.time.root_notification = root_notification.unwrap_or(0);
        self.time.root_kick = root_kick.unwrap_or(0);
        let (Some(thread), Some(interrupt_note), Some(root_badged), Some(_)) = (thread, interrupt_note, root_badged, root_kick) else { return };
        if m.slots_left() <= RESERVE {
            return;
        }
        let handler = m.slot();
        // Stopped before its interrupt is unmasked: what the loader left cannot fire.
        program(0);
        if unsafe { sel4::irq_handler(first::IRQ_CONTROL, Board::TIMER_IRQ, own(handler)) } != 0 {
            return;
        }
        tk.interrupt = handler;
        let mut registers = [0; sel4::REGISTERS];
        registers[0] = keep_time as extern "C" fn() -> ! as usize as u64;
        registers[1] = addr_of!(STACK) as u64 + size_of::<Stack>() as u64;
        // SAFETY: the thread's entry and its own stack.
        let mut ok = unsafe {
            let configured = sel4::irq_set_notification(handler, interrupt_note) == 0
                && sel4::tcb_configure(thread, 0, first::CNODE, 0, first::VSPACE, 0, 0) == 0
                && sel4::tcb_set_priority(thread, first::TCB, PRIORITY) == 0
                && sel4::tcb_set_flags(thread, 0, sel4::FLAG_TIMER).is_ok_and(|flags| flags & sel4::FLAG_TIMER != 0);
            tk.deadlines.clients[0].page = addr_of_mut!(ROOT_PAGE);
            tk.notify[0] = root_badged;
            configured && sel4::tcb_write_registers(thread, true, &registers) == 0
        };
        if ok {
            self.time.thread = thread;
            // A millisecond's deadline must be signalled within fifty.
            let (start, limit) = (sel4::counter(), 50 * per_ms as u64);
            self.arm_root(per_ms);
            ok = false;
            while !ok && sel4::counter() - start < limit {
                ok = unsafe { sel4::try_receive(self.time.root_notification) }.0 != 0;
                if !ok {
                    // At start-up the supervisor runs at the timekeeper's own priority.
                    unsafe { sel4::yield_now() };
                }
            }
        }
        unsafe {
            if !ok {
                // Off: stop the thread and free the interrupt.
                sel4::tcb_suspend(thread);
                program(0);
                sel4::cnode_delete(own(handler));
                self.time.thread = 0;
                TK.interrupt = 0;
                TK.deadlines.clients[0].page = core::ptr::null_mut();
                return;
            }
            // A deadline wakes the supervisor's receive on its lifecycle endpoint.
            sel4::tcb_unbind_notification(first::TCB);
            if sel4::tcb_bind_notification(first::TCB, self.time.root_notification) != 0 {
                self.time.root_notification = 0;
            }
            TK.ready = true;
        }
    }

    /// The Open Runtime as a client: its deadlines are signalled on its own wake notification
    /// with the timer's badge (`badged`), and the kick is also where it expects its timer, so
    /// its start-up check finds both. Without the timekeeper it polls.
    pub fn timekeeper_open(&mut self, wake: Cap, badged: Cap) {
        if !unsafe { TK.ready } {
            return;
        }
        if self.processes[OPEN_RT].cap_bits != OPEN_BITS || !self.attach(OPEN_RT, OPEN_RT, Some(badged)) {
            // All or nothing, before anyone else is attached: every process keeps its yield loop.
            self.timekeeper_stop();
            return;
        }
        let open = self.processes[OPEN_RT];
        open.give_badged(OPEN_SLOT_TIMER, unsafe { TK.notification }, WRITE, 1 << OPEN_RT);
        open.give(OPEN_SLOT_WAKE, wake, ALL_RIGHTS);
        open.give(WAIT_SLOT, wake, ALL_RIGHTS);
        check(unsafe { sel4::tcb_bind_notification(open.thread, wake) });
    }
    /// After everything else is wired: every other process that sleeps. Not the Sentinel or the
    /// process manager, which never do and are meant to hold one endpoint and its windows only.
    pub fn timekeeper_attach_all(&mut self) {
        for id in 1..CLIENTS {
            if ![OPEN_RT, SENTINEL, PROCMGR].contains(&id) && unsafe { TK.ready } {
                self.attach(id, id, None);
            }
        }
        // The GPU service's identity is past the kick bits: it comes as the Sentinel's, which is
        // free. Only the supervisor exempts a deadline from a freeze: a client cannot.
        if let Some(note) = Board::gpu_timer(self) {
            const { assert!(SENTINEL == 26 && GPU >= CLIENTS, "review the GPU service's timer client") };
            if self.attach(GPU, SENTINEL, Some(note)) {
                unsafe { TK.deadlines.urgent_mask |= 1 << SENTINEL };
            }
        }
    }
    /// Before the system is taken apart: the thread stops and the interrupt is free.
    pub fn timekeeper_stop(&mut self) {
        unsafe {
            if self.time.thread != 0 {
                sel4::tcb_suspend(self.time.thread);
            }
            TK.ready = false;
            if TK.interrupt != 0 {
                program(0);
                sel4::cnode_delete(own(TK.interrupt));
            }
            sel4::tcb_unbind_notification(first::TCB);
            TK.interrupt = 0;
            self.time.thread = 0;
        }
    }

    /// The supervisor's wait for a fault or a lifecycle request. With the timekeeper it blocks,
    /// and a deadline every ROOT_MS returns with badge 0 so the health checks still run; without,
    /// it polls.
    pub fn wait(&mut self) -> (u64, Tag) {
        if !unsafe { TK.ready } || self.time.root_notification == 0 {
            return self.receive(true);
        }
        // The deadline is not pushed back by a message that arrives before it.
        let (now, period) = (sel4::counter(), ROOT_MS * ticks_per_ms());
        if now >= self.time.due || self.time.due - now > period as u64 {
            self.time.due = now + period as u64;
            self.arm_root(period);
        }
        let (badge, tag) = self.receive(false);
        (if badge & BADGE != 0 { 0 } else { badge }, tag)
    }
}
