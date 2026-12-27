//! The kernel calls the Open Runtime makes (sys.rs), an object of their own so that the host
//! tests can put a model of the kernel in their place (tests/integration/kernel). Every call
//! answers with the kernel's error, 0 for none, unless noted.
#![cfg_attr(not(sel4_traced), no_std)]
#[path = "../../platform/sel4/sel4.rs"]
mod sel4;
use sel4::{Cap, Slot, Tag};

extern "C" {
    static tk_on: u32;
    fn timekeeper_arm_ticks(ticks: u32);
    fn watch_note(kind: u32, argument: u32, detail: u32);
}
const WATCH_WAIT: u32 = 1;
const WATCH_SERVE: u32 = 2;
const WATCH_POLL: u32 = 5;

fn slot(root: u32, index: u32, depth: u32) -> Slot {
    Slot { root: root as Cap, index: index as u64, depth }
}

#[no_mangle]
unsafe extern "C" fn open_retype(untyped: u32, kind: u32, bits: u32, root: u32, slot: u32) -> i32 {
    sel4::retype(untyped as Cap, kind, bits, root as Cap, slot as u64)
}
/// sys.rs `Object`. There is no 64 KiB frame on AArch64 (6), and no Reply or SchedContext
/// object without MCS (9, 10): asking for one is refused.
#[no_mangle]
extern "C" fn open_object_type(which: u32) -> u32 {
    match which {
        0 => sel4::OBJECT_UNTYPED,
        1 => sel4::OBJECT_TCB,
        2 => sel4::OBJECT_ENDPOINT,
        3 => sel4::OBJECT_CNODE,
        4 => sel4::OBJECT_VSPACE,
        5 => sel4::OBJECT_PAGE_TABLE,
        7 => sel4::OBJECT_SMALL_PAGE,
        8 => sel4::OBJECT_NOTIFICATION,
        _ => !0,
    }
}
/// Map a frame, or change the rights of one already mapped at `va` (the kernel rewrites the
/// entries in place and flushes the address space's TLB).
#[no_mangle]
unsafe extern "C" fn open_page_map(frame: u32, pd: u32, va: usize, writable: i32, cached: i32, exec: i32) -> i32 {
    sel4::map(frame as Cap, pd as Cap, va as u64, writable != 0, cached != 0, exec != 0)
}
#[no_mangle]
unsafe extern "C" fn open_page_unmap(frame: u32) -> i32 {
    sel4::page_unmap(frame as Cap)
}
#[no_mangle]
unsafe extern "C" fn open_page_unify(frame: u32, bytes: u32) -> i32 {
    sel4::page_unify(frame as Cap, 0, bytes as u64)
}
#[no_mangle]
unsafe extern "C" fn open_pt_map(pt: u32, pd: u32, va: usize) -> i32 {
    sel4::page_table_map(pt as Cap, pd as Cap, va as u64)
}
#[no_mangle]
unsafe extern "C" fn open_pt_unmap(pt: u32) -> i32 {
    sel4::page_table_unmap(pt as Cap)
}
#[no_mangle]
unsafe extern "C" fn open_asid_assign(pool: u32, pd: u32) -> i32 {
    sel4::asid_assign(pool as Cap, pd as Cap)
}
#[no_mangle]
unsafe extern "C" fn open_cnode_copy(root: u32, dest: u32, bits: u32, src_root: u32, src: u32, src_bits: u32) -> i32 {
    sel4::cnode_copy(slot(root, dest, bits), slot(src_root, src, src_bits), sel4::ALL_RIGHTS)
}
#[no_mangle]
unsafe extern "C" fn open_cnode_mint(root: u32, dest: u32, bits: u32, src_root: u32, src: u32, src_bits: u32, rights: u32, badge: u32) -> i32 {
    sel4::cnode_mint(slot(root, dest, bits), slot(src_root, src, src_bits), rights & sel4::ALL_RIGHTS, badge as u64)
}
#[no_mangle]
unsafe extern "C" fn open_cnode_delete(root: u32, index: u32, bits: u32) -> i32 {
    sel4::cnode_delete(slot(root, index, bits))
}
#[no_mangle]
unsafe extern "C" fn open_cnode_revoke(root: u32, index: u32, bits: u32) -> i32 {
    sel4::cnode_revoke(slot(root, index, bits))
}
#[no_mangle]
unsafe extern "C" fn open_cnode_move(root: u32, dest: u32, bits: u32, src: u32, src_bits: u32) -> i32 {
    sel4::cnode_move(slot(root, dest, bits), slot(root, src, src_bits))
}
/// Whether the kernel has MCS scheduling contexts and Reply objects: none of ours has.
#[no_mangle]
extern "C" fn open_is_mcs() -> i32 {
    0
}
/// Keep the caller of the last fault, to answer it later.
#[no_mangle]
unsafe extern "C" fn open_save_caller(root: u32, index: u32, bits: u32) -> i32 {
    sel4::cnode_save_caller(slot(root, index, bits))
}
/// A thread's spaces and its fault endpoint, in the thread's own capability space.
#[no_mangle]
unsafe extern "C" fn open_tcb_configure(tcb: u32, fault_ep: u32, cspace: u32, cspace_bits: u32, vspace: u32) -> i32 {
    sel4::tcb_configure(tcb as Cap, fault_ep as Cap, cspace as Cap, sel4::cnode_guard(cspace_bits), vspace as Cap, 0, 0)
}
/// Cores the kernel was built for.
#[no_mangle]
extern "C" fn open_cores() -> u32 {
    sel4::CORES
}
/// A thread's priority and, on a kernel with more than one, its core. The rest is for MCS.
#[no_mangle]
unsafe extern "C" fn open_tcb_schedule(
    tcb: u32, authority: u32, priority: u32, _sc: u32, _fault_ep: u32, _control: u32, _budget_us: u32, _period_us: u32, core: u32,
) -> i32 {
    match sel4::tcb_set_priority(tcb as Cap, authority as Cap, priority) {
        0 => sel4::tcb_set_affinity(tcb as Cap, core),
        error => error,
    }
}
#[no_mangle]
unsafe extern "C" fn open_tcb_priority(tcb: u32, authority: u32, priority: u32) -> i32 {
    sel4::tcb_set_priority(tcb as Cap, authority as Cap, priority)
}
/// All of a thread's registers, as runtime/arch `Context` holds them: pc, sp, spsr, x0 to x8,
/// x16, x17, x18, x29, x30, x9 to x15, x19 to x28, tpidr_el0, tpidrro_el0.
#[no_mangle]
unsafe extern "C" fn open_tcb_write64(tcb: u32, resume: i32, registers: &[u64; sel4::REGISTERS]) -> i32 {
    sel4::tcb_write_registers(tcb as Cap, resume != 0, registers)
}
#[no_mangle]
unsafe extern "C" fn open_tcb_suspend(tcb: u32) -> i32 {
    sel4::tcb_suspend(tcb as Cap)
}
#[no_mangle]
unsafe extern "C" fn open_tcb_resume(tcb: u32) -> i32 {
    sel4::tcb_resume(tcb as Cap)
}
#[no_mangle]
unsafe extern "C" fn open_yield() {
    sel4::yield_now();
}

/// The most words of a message the runtime reads.
const MOST: usize = 16;
/// Receive the next fault or message: answers label << 16 | length, and fills in the badge and
/// up to 16 words, whole (they carry 64-bit addresses and registers). `open_reply64` answers it;
/// `open_send64` answers a thread whose reply was kept with `open_save_caller`.
#[no_mangle]
unsafe extern "C" fn open_receive64(endpoint: u32, block: i32, badge: &mut u64, words: &mut [u64; MOST]) -> u32 {
    let (from, tag, regs) = if block != 0 {
        watch_note(WATCH_WAIT, endpoint, 0);
        sel4::receive(endpoint as Cap)
    } else {
        sel4::try_receive(endpoint as Cap)
    };
    let (label, length) = (tag.label() as u32, tag.words());
    // The watch words: a fault's label, or a message's first word.
    let kind = if length != 0 || label != 0 || block != 0 { WATCH_SERVE } else { WATCH_POLL };
    watch_note(kind, from as u32, label << 24 | if length != 0 { regs[0] as u32 & 0xff_ffff } else { 0 });
    let buffer = sel4::buffer();
    for i in 0..length.min(MOST) {
        words[i] = if i < 4 { regs[i] } else { (*buffer).words[i] };
    }
    *badge = from;
    label << 16 | length as u32
}
unsafe fn load(words: *const u64, length: u32) -> (Tag, [u64; 4]) {
    // No more than the buffer holds. (Raw pointers: this object has no core library to panic with.)
    let length = (length as usize).min(sel4::MOST_WORDS);
    let buffer = core::ptr::addr_of_mut!((*sel4::buffer()).words).cast::<u64>();
    let mut regs = [0; 4];
    for i in 0..length {
        if i < 4 {
            regs[i] = *words.add(i);
        } else {
            *buffer.add(i) = *words.add(i);
        }
    }
    (Tag::new(0, 0, length), regs)
}
#[no_mangle]
unsafe extern "C" fn open_reply64(words: *const u64, length: u32) {
    let (tag, regs) = load(words, length);
    sel4::reply(tag, regs);
}
#[no_mangle]
unsafe extern "C" fn open_send64(cap: u32, words: *const u64, length: u32) {
    let (tag, regs) = load(words, length);
    sel4::send(cap as Cap, tag, regs);
}

/// Copy `n` bytes (a multiple of 4, both pointers aligned to 4): 32 at a time, prefetching
/// ahead. The Open Runtime is built for size, and its memcpy moved about 350 MB/s on the
/// handset, 13 ms per full frame.
#[no_mangle]
unsafe extern "C" fn open_copy(mut to: *mut u32, mut from: *const u32, n: u32) {
    let blocks = n / 32;
    if blocks != 0 {
        core::arch::asm!(
            "2:",
            "prfm pldl1keep, [{from}, #256]",
            "ldp x9, x10, [{from}], #16",
            "ldp x11, x12, [{from}], #16",
            "stp x9, x10, [{to}], #16",
            "stp x11, x12, [{to}], #16",
            "subs {blocks:w}, {blocks:w}, #1",
            "b.ne 2b",
            to = inout(reg) to, from = inout(reg) from, blocks = inout(reg) blocks => _,
            out("x9") _, out("x10") _, out("x11") _, out("x12") _, options(nostack),
        );
    }
    for _ in 0..n % 32 / 4 {
        to.write(from.read());
        to = to.add(1);
        from = from.add(1);
    }
}

/// The Open Runtime's timer (sys.rs). With the supervisor's timekeeper (runtime/transport.rs) a
/// deadline is written to the shared page and signalled on the same notification with the same
/// badge, and there is no interrupt to acknowledge (the timer's slot then holds the kick).
/// Without it: the nonsecure physical timer, which counts down so many ticks of the counter and
/// needs a kernel that exports it to user level (KernelArmExportPTMRUser).
#[no_mangle]
unsafe extern "C" fn open_timer_arm(ticks: u32) {
    if tk_on != 0 {
        return timekeeper_arm_ticks(ticks);
    }
    #[cfg(not(sel4_traced))]
    core::arch::asm!("msr cntp_tval_el0, {}", "msr cntp_ctl_el0, {}", "isb", in(reg) ticks as u64, in(reg) 1u64, options(nostack));
}
#[no_mangle]
unsafe extern "C" fn open_timer_stop() {
    if tk_on != 0 {
        return timekeeper_arm_ticks(0);
    }
    #[cfg(not(sel4_traced))]
    core::arch::asm!("msr cntp_ctl_el0, xzr", "isb", options(nostack));
}
#[no_mangle]
unsafe extern "C" fn open_irq_ack(handler: u32) -> i32 {
    if tk_on != 0 { 0 } else { sel4::irq_ack(handler as Cap) }
}
/// Wait on the notification alone (app faults stay queued on the endpoint).
#[no_mangle]
unsafe extern "C" fn open_wait(notification: u32) -> u32 {
    sel4::receive(notification as Cap).0 as u32
}
#[no_mangle]
unsafe extern "C" fn open_poll(notification: u32) -> u32 {
    sel4::try_receive(notification as Cap).0 as u32
}
