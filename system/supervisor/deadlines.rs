//! The timekeeper's decisions: whose deadline has come, and when to look again. No kernel
//! calls, so the host tests it; timekeeper.rs gives it a thread, the timer and the pages.
//!
//! Each process shares one page with the timekeeper (`PAGE_VA` in the process) and holds two
//! capabilities: its own notification to wait on (`WAIT_SLOT`) and a send-only one, badged with
//! the process's own bit, that makes the timekeeper take up its request (`KICK_SLOT`). To sleep,
//! a process writes how many counter ticks from now it wants its signal, kicks and waits
//! (runtime/transport.rs `delay_ms`). The timekeeper keeps the deadline itself (a process cannot
//! change it except by kicking again, and cancels it by writing zero) and signals it once, so an
//! early or stale wake only costs the sleeper another pass of its loop (it compares the clock
//! itself), and a request that was made is always answered.
//!
//! Suspend to idle: Power (and only Power, by its page) may freeze the timekeeper. Frozen, it
//! holds every other process's deadlines and releases them together once per `period`, so
//! timer-driven work runs in one batch and the CPU idles in between. A request shorter than
//! `hold_min` is not held: that is a process waiting on a device in the middle of work (a
//! millisecond between polls), which must not take five hundred times as long, where the idle
//! loops ask for longer. A process named in the wake mask ends the freeze by writing `wake`;
//! Power ends it with a command.

/// The shared page, in every process.
pub const PAGE_VA: u64 = 0x0020_1000;
/// The process's own notification.
pub const WAIT_SLOT: u64 = 29;
/// "Take up my request", to the timekeeper.
pub const KICK_SLOT: u64 = 30;
/// "TIK1": passed to a process the timekeeper serves.
pub const LIVE: u32 = 0x314b_4954;
/// A deadline's signal, where it is bound to a thread and arrives as a receive's badge.
pub const BADGE: u64 = 1 << 27;
/// One kick bit each in the timekeeper's notification, below its interrupt's.
pub const CLIENTS: usize = 27;
pub const IRQ_BADGE: u64 = 1 << 27;
/// A command's low byte; its argument is the wake mask (one bit per client).
pub const SUSPEND: u32 = 1;
/// Its argument is the reason.
pub const RESUME: u32 = 2;
/// Bit 0 of the page's state.
pub const FROZEN: u32 = 1;

/// What a process and the timekeeper share.
#[repr(C)]
pub struct Page {
    // Written by the process.
    /// A signal this many counter ticks after the kick; 0: none.
    pub ticks: u32,
    /// Nonzero: end a freeze, with this reason.
    pub wake: u32,
    /// Power only: a count in the high bits, SUSPEND or RESUME in the low byte.
    pub command: u32,
    pub argument: u32,
    // Written by the timekeeper.
    pub state: u32,
    /// Why the last freeze ended.
    pub reason: u32,
    pub freezes: u32,
    /// Deadlines held back by freezes so far.
    pub held: u32,
}
macro_rules! get {
    ($page:expr, $field:ident) => {
        core::ptr::addr_of!((*$page).$field).read_volatile()
    };
}
macro_rules! put {
    ($page:expr, $field:ident, $value:expr) => {
        core::ptr::addr_of_mut!((*$page).$field).write_volatile($value)
    };
}

#[derive(Clone, Copy)]
pub struct Client {
    /// Null: no such client.
    pub page: *mut Page,
    /// The command last carried out.
    command: u32,
    /// This deadline was counted as held.
    counted: bool,
    /// Asked for less than `hold_min`: not held by a freeze.
    urgent: bool,
    /// When to signal, in counter ticks; 0: nothing asked.
    deadline: u64,
}
pub struct Deadlines {
    pub clients: [Client; CLIENTS],
    /// The client whose commands are obeyed and who is never held; 0: none.
    pub power: usize,
    frozen: bool,
    wake_mask: u32,
    reason: u32,
    freezes: u32,
    held: u32,
    /// When the held deadlines are next released.
    thaw: u64,
    /// Ticks between releases while frozen.
    pub period: u64,
    /// Requests shorter than this are served on time while frozen.
    pub hold_min: u32,
    /// Deadlines of devices, which the supervisor exempts from a freeze: one bit per client.
    pub urgent_mask: u32,
}
impl Deadlines {
    pub const NEW: Deadlines = Deadlines {
        clients: [Client { page: core::ptr::null_mut(), command: 0, counted: false, urgent: false, deadline: 0 }; CLIENTS],
        power: 0,
        frozen: false,
        wake_mask: 0,
        reason: 0,
        freezes: 0,
        held: 0,
        thaw: 0,
        period: 0,
        hold_min: 0,
        urgent_mask: 0,
    };
    /// Look at every page at time `now`; `kicked` has a bit for each client that kicked since
    /// the last look. The clients to signal, one bit each, and when to look again (0: nothing waits).
    ///
    /// SAFETY: every client's page is mapped.
    pub unsafe fn scan(&mut self, now: u64, kicked: u32) -> (u32, u64) {
        // Power's command first, so a wake written just after a suspend still counts.
        if self.power != 0 && self.power < CLIENTS && !self.clients[self.power].page.is_null() {
            let c = &mut self.clients[self.power];
            let command = get!(c.page, command);
            if command != c.command {
                c.command = command;
                if command & 0xff == SUSPEND && !self.frozen {
                    self.frozen = true;
                    self.wake_mask = get!(c.page, argument);
                    self.thaw = now.wrapping_add(self.period);
                    self.freezes = self.freezes.wrapping_add(1);
                } else if command & 0xff == RESUME && self.frozen {
                    self.frozen = false;
                    self.reason = get!(c.page, argument);
                }
            }
        }
        // A wake request is used up whether or not it counts: one made while awake, or by a
        // process the mask does not name, does not linger.
        for (i, c) in self.clients.iter().enumerate() {
            if c.page.is_null() {
                continue;
            }
            let wake = get!(c.page, wake);
            if wake == 0 {
                continue;
            }
            put!(c.page, wake, 0);
            if self.frozen && self.wake_mask >> i & 1 != 0 {
                self.frozen = false;
                self.reason = wake;
            }
        }
        let mut release = !self.frozen;
        if self.frozen && now >= self.thaw {
            release = true;
            self.thaw = now.wrapping_add(self.period.max(1));
        }
        let (mut fire, mut soonest) = (0, 0);
        for (i, c) in self.clients.iter_mut().enumerate() {
            if c.page.is_null() {
                continue;
            }
            put!(c.page, state, if self.frozen { FROZEN } else { 0 });
            put!(c.page, reason, self.reason);
            put!(c.page, freezes, self.freezes);
            put!(c.page, held, self.held);
            // A kick replaces the deadline with what the page asks for now, counted from now.
            // Zero in the page cancels, with or without a kick.
            let ticks = get!(c.page, ticks);
            if kicked >> i & 1 != 0 {
                c.deadline = now.wrapping_add(ticks as u64);
                c.counted = false;
                c.urgent = ticks < self.hold_min || self.urgent_mask >> i & 1 != 0;
            }
            if ticks == 0 {
                c.deadline = 0;
            }
            if c.deadline == 0 {
                continue;
            }
            let exempt = i == self.power || c.urgent;
            if c.deadline <= now && (release || exempt) {
                fire |= 1 << i;
                c.deadline = 0;
                continue;
            }
            let mut at = c.deadline;
            if self.frozen && !exempt && at < self.thaw {
                at = self.thaw;
                if !c.counted {
                    c.counted = true;
                    self.held = self.held.wrapping_add(1);
                }
            }
            if soonest == 0 || at < soonest {
                soonest = at;
            }
        }
        (fire, soonest)
    }
    /// The earliest deadline any client but those in `skip` (one bit each) has asked for, as the
    /// last look took it up, and whose. Suspend to RAM on the Moto G Pure ends an automatic
    /// sleep by it (targets/moto-g-pure/sleep.rs).
    #[allow(dead_code)]
    pub fn earliest(&self, skip: u32) -> Option<(u64, usize)> {
        let asked = |(i, c): (usize, &Client)| (!c.page.is_null() && skip >> i & 1 == 0 && c.deadline != 0).then_some((c.deadline, i));
        self.clients.iter().enumerate().filter_map(asked).min_by_key(|(at, _)| *at)
    }
}

/// What to write to the timer for a look at `next`: 0 stops it, otherwise the ticks from now (at
/// least one, and within the 31 bits a down-counter takes).
pub fn timer_value(now: u64, next: u64) -> u32 {
    match next {
        0 => 0,
        _ if next <= now => 1,
        _ => (next - now).min(0x7fff_ffff) as u32,
    }
}
/// Ask for a signal `ticks` from now (0: none). The caller kicks afterwards.
///
/// SAFETY: the page is mapped.
pub unsafe fn arm(page: *mut Page, ticks: u32) {
    put!(page, ticks, ticks);
}
