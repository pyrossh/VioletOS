//! The calls VioletOS makes to the seL4 kernel, in Rust: what libsel4's C stubs do, for the
//! kernels it is built on (AArch64, no MCS scheduling contexts).
//!
//! A call's number, and the numbers of the objects' operations and types, depend on how a
//! board's kernel was configured. sel4_numbers.py takes them from that kernel's own headers
//! (VIOLET_SEL4_RS). test_sel4.py compares every call here with the one libsel4 makes, register
//! by register.
//!
//! Every function is unsafe: a wrong capability number or address is the caller's to answer for.
#![allow(dead_code)]

include!(env!("VIOLET_SEL4_RS"));

/// A place in the calling thread's capability space.
pub type Cap = u64;
/// The bits of a capability address: all of a word.
pub const WORD_BITS: u32 = 64;
/// 0, or the kernel's reason to refuse (seL4_Error).
pub type Error = i32;

/// What a capability copied from another may do (seL4_CapRights_t).
pub const WRITE: u32 = 1;
pub const READ: u32 = 2;
pub const GRANT: u32 = 4;
pub const GRANT_REPLY: u32 = 8;
pub const ALL_RIGHTS: u32 = 15;

/// How a page is mapped (seL4_ARM_VMAttributes).
pub const CACHED: u32 = 3;
pub const EXECUTE_NEVER: u32 = 4;

/// The most words a message has (seL4_MsgMaxLength).
pub const MOST_WORDS: usize = 120;
/// The thread's page of words that a call does not pass in registers (seL4_IPCBuffer).
#[repr(C)]
pub struct Buffer {
    tag: u64,
    pub words: [u64; MOST_WORDS],
    user_data: u64,
    caps: [Cap; 3],
    receive: [u64; 3],
}
extern "C" {
    /// This thread's, by libsel4's name: C that is linked beside this uses it as well.
    #[allow(non_upper_case_globals)]
    pub static mut __sel4_ipc_buffer: *mut Buffer;
}
#[inline(always)]
pub unsafe fn buffer() -> *mut Buffer {
    __sel4_ipc_buffer
}

/// What a message says about itself (seL4_MessageInfo_t).
#[derive(Clone, Copy)]
pub struct Tag(u64);
impl Tag {
    #[inline(always)]
    pub const fn new(label: u64, caps: usize, words: usize) -> Self {
        Tag(label << 12 | (caps as u64) << 7 | words as u64)
    }
    #[inline(always)]
    pub fn label(self) -> u64 {
        self.0 >> 12
    }
    /// How many words it has.
    #[inline(always)]
    pub fn words(self) -> usize {
        (self.0 & 0x7f) as usize
    }
}
/// The first words of a message travel in registers. The others are in the `Buffer`.
pub type Regs = [u64; 4];

/// Into the kernel and back: call number, x0 (a capability; the badge on return), the tag and
/// the message registers.
#[cfg(not(sel4_traced))]
#[inline(always)]
unsafe fn trap(call: i64, mut x0: u64, mut tag: Tag, mut regs: Regs) -> (u64, Tag, Regs) {
    core::arch::asm!(
        "svc #0",
        inlateout("x0") x0, inlateout("x1") tag.0,
        inlateout("x2") regs[0], inlateout("x3") regs[1], inlateout("x4") regs[2], inlateout("x5") regs[3],
        in("x7") call, options(nostack),
    );
    (x0, tag, regs)
}
/// The tests' kernel.
#[cfg(sel4_traced)]
unsafe fn trap(call: i64, mut x0: u64, mut tag: Tag, mut regs: Regs) -> (u64, Tag, Regs) {
    extern "C" {
        fn sel4_traced(call: i64, x0: *mut u64, tag: *mut u64, regs: *mut Regs, buffer: *mut Buffer);
    }
    sel4_traced(call, &mut x0, &mut tag.0, &mut regs, buffer());
    (x0, tag, regs)
}

// ---- Messages ----

/// Send to `endpoint` and wait for the answer.
#[inline(always)]
pub unsafe fn call(endpoint: Cap, tag: Tag, regs: Regs) -> (Tag, Regs) {
    let (_, tag, regs) = trap(SYS_CALL, endpoint, tag, regs);
    (tag, regs)
}
/// Wait for a message, a fault or a signal; its sender's badge comes with it.
#[inline(always)]
pub unsafe fn receive(from: Cap) -> (u64, Tag, Regs) {
    trap(SYS_RECV, from, Tag(0), [0; 4])
}
/// The same without waiting. Badge 0 and no words: there is nothing.
#[inline(always)]
pub unsafe fn try_receive(from: Cap) -> (u64, Tag, Regs) {
    trap(SYS_NBRECV, from, Tag(0), [0; 4])
}
/// Answer the thread whose call was received last.
#[inline(always)]
pub unsafe fn reply(tag: Tag, regs: Regs) {
    trap(SYS_REPLY, 0, tag, regs);
}
/// Send, waiting only until the receiver takes it (a saved caller's reply capability never waits).
#[inline(always)]
pub unsafe fn send(to: Cap, tag: Tag, regs: Regs) {
    trap(SYS_SEND, to, tag, regs);
}
#[inline(always)]
pub unsafe fn signal(notification: Cap) {
    trap(SYS_SEND, notification, Tag(0), [0; 4]);
}
/// Let another thread of this priority run.
#[inline(always)]
pub unsafe fn yield_now() {
    trap(SYS_YIELD, 0, Tag(0), [0; 4]);
}

// ---- Operations on kernel objects ----

/// Operation `label` of the object `on`, with other objects and words.
#[inline(always)]
unsafe fn operate<const C: usize, const W: usize>(on: Cap, label: u64, caps: [Cap; C], words: [u64; W]) -> (Error, Regs) {
    let b = buffer();
    for i in 0..C {
        (*b).caps[i] = caps[i];
    }
    let mut regs = [0; 4];
    for i in 0..W {
        if i < 4 {
            regs[i] = words[i];
        } else {
            (*b).words[i] = words[i];
        }
    }
    let (tag, regs) = call(on, Tag::new(label, C, W), regs);
    (tag.label() as Error, regs)
}
/// A capability's place: the CNode, the index in it, and how many bits of the index count.
#[derive(Clone, Copy)]
pub struct Slot {
    pub root: Cap,
    pub index: u64,
    pub depth: u32,
}

/// Make one object of 2^bits (where the type has a choice) in an empty slot of `root`.
pub unsafe fn retype(untyped: Cap, object: u32, bits: u32, root: Cap, slot: u64) -> Error {
    operate(untyped, UNTYPED_RETYPE, [root], [object as u64, bits as u64, 0, 0, slot, 1]).0
}
pub unsafe fn cnode_copy(to: Slot, from: Slot, rights: u32) -> Error {
    operate(to.root, CNODE_COPY, [from.root], [to.index, to.depth as u64, from.index, from.depth as u64, rights as u64]).0
}
pub unsafe fn cnode_mint(to: Slot, from: Slot, rights: u32, badge: u64) -> Error {
    operate(to.root, CNODE_MINT, [from.root], [to.index, to.depth as u64, from.index, from.depth as u64, rights as u64, badge]).0
}
pub unsafe fn cnode_move(to: Slot, from: Slot) -> Error {
    operate(to.root, CNODE_MOVE, [from.root], [to.index, to.depth as u64, from.index, from.depth as u64]).0
}
pub unsafe fn cnode_delete(slot: Slot) -> Error {
    operate(slot.root, CNODE_DELETE, [], [slot.index, slot.depth as u64]).0
}
/// Delete everything made or copied from the capability there.
pub unsafe fn cnode_revoke(slot: Slot) -> Error {
    operate(slot.root, CNODE_REVOKE, [], [slot.index, slot.depth as u64]).0
}
/// Keep the way to answer the last caller, for later.
pub unsafe fn cnode_save_caller(slot: Slot) -> Error {
    operate(slot.root, CNODE_SAVE_CALLER, [], [slot.index, slot.depth as u64]).0
}
/// The word that says how a CNode of 2^bits slots takes whole-word addresses.
pub const fn cnode_guard(bits: u32) -> u64 {
    (WORD_BITS - bits) as u64
}

pub unsafe fn page_map(frame: Cap, vspace: Cap, va: u64, rights: u32, attributes: u32) -> Error {
    operate(frame, PAGE_MAP, [vspace], [va, rights as u64, attributes as u64]).0
}
pub unsafe fn page_unmap(frame: Cap) -> Error {
    operate(frame, PAGE_UNMAP, [], []).0
}
/// Forget the cached lines of these bytes of the frame, which a device wrote.
pub unsafe fn page_invalidate(frame: Cap, start: u64, end: u64) -> Error {
    operate(frame, PAGE_INVALIDATE, [], [start, end]).0
}
pub unsafe fn page_clean_invalidate(frame: Cap, start: u64, end: u64) -> Error {
    operate(frame, PAGE_CLEAN_INVALIDATE, [], [start, end]).0
}
/// Let these bytes of the frame, just written, run as code.
pub unsafe fn page_unify(frame: Cap, start: u64, end: u64) -> Error {
    operate(frame, PAGE_UNIFY, [], [start, end]).0
}
/// The frame's physical address.
pub unsafe fn page_address(frame: Cap) -> Result<u64, Error> {
    match operate(frame, PAGE_ADDRESS, [], []) {
        (0, regs) => Ok(regs[0]),
        (error, _) => Err(error),
    }
}
pub unsafe fn page_table_map(table: Cap, vspace: Cap, va: u64) -> Error {
    operate(table, PAGE_TABLE_MAP, [vspace], [va, CACHED as u64]).0
}
pub unsafe fn page_table_unmap(table: Cap) -> Error {
    operate(table, PAGE_TABLE_UNMAP, [], []).0
}
pub unsafe fn asid_assign(pool: Cap, vspace: Cap) -> Error {
    operate(pool, ASID_POOL_ASSIGN, [vspace], []).0
}

/// A thread's spaces and its fault endpoint, which is named in its own capability space.
pub unsafe fn tcb_configure(tcb: Cap, fault_endpoint: Cap, cspace: Cap, guard: u64, vspace: Cap, buffer: u64, buffer_frame: Cap) -> Error {
    operate(tcb, TCB_CONFIGURE, [cspace, vspace, buffer_frame], [fault_endpoint, guard, 0, buffer]).0
}
/// Everything a stopped thread goes on with (`REGISTERS` words), and whether it does.
pub unsafe fn tcb_write_registers(tcb: Cap, resume: bool, registers: &[u64; REGISTERS]) -> Error {
    let b = buffer();
    for i in 2..REGISTERS {
        (*b).words[i + 2] = registers[i];
    }
    let (tag, _) = call(tcb, Tag::new(TCB_WRITE_REGISTERS, 0, REGISTERS + 2), [resume as u64, REGISTERS as u64, registers[0], registers[1]]);
    tag.label() as Error
}
/// The words of a thread's registers, seL4_UserContext.
pub const REGISTERS: usize = 36;
pub unsafe fn tcb_set_priority(tcb: Cap, authority: Cap, priority: u32) -> Error {
    operate(tcb, TCB_SET_PRIORITY, [authority], [priority as u64]).0
}
/// The highest priority it may give a thread.
pub unsafe fn tcb_set_max_priority(tcb: Cap, authority: Cap, priority: u32) -> Error {
    operate(tcb, TCB_SET_MC_PRIORITY, [authority], [priority as u64]).0
}
pub unsafe fn tcb_set_affinity(tcb: Cap, core: u32) -> Error {
    match TCB_SET_AFFINITY {
        // A kernel for one core does not know the operation.
        0 => 0,
        label => operate(tcb, label, [], [core as u64]).0,
    }
}
pub unsafe fn tcb_bind_notification(tcb: Cap, notification: Cap) -> Error {
    operate(tcb, TCB_BIND_NOTIFICATION, [notification], []).0
}
pub unsafe fn tcb_unbind_notification(tcb: Cap) -> Error {
    operate(tcb, TCB_UNBIND_NOTIFICATION, [], []).0
}
pub unsafe fn tcb_suspend(tcb: Cap) -> Error {
    operate(tcb, TCB_SUSPEND, [], []).0
}
pub unsafe fn tcb_resume(tcb: Cap) -> Error {
    operate(tcb, TCB_RESUME, [], []).0
}

/// Let the interrupt come again: the kernel holds it back after each one.
pub unsafe fn irq_ack(handler: Cap) -> Error {
    operate(handler, IRQ_ACK, [], []).0
}
pub unsafe fn irq_set_notification(handler: Cap, notification: Cap) -> Error {
    operate(handler, IRQ_SET_NOTIFICATION, [notification], []).0
}

/// Map a page for a process. Read-only unless `writable`; executable only with `exec` and never
/// together with `writable`, whatever is asked (W^X, runtime/open/tests/test_page_rights.py).
pub unsafe fn map(frame: Cap, vspace: Cap, va: u64, writable: bool, cached: bool, exec: bool) -> Error {
    let attributes = if cached { CACHED } else { 0 } | if exec && !writable { 0 } else { EXECUTE_NEVER };
    page_map(frame, vspace, va, if writable { ALL_RIGHTS } else { READ }, attributes)
}

// ---- The generic timer ----

/// The virtual counter, which every core and process reads alike.
#[inline(always)]
pub fn counter() -> u64 {
    let count: u64;
    // SAFETY: the kernel lets user level read it (KernelArmExportVCNTUser).
    unsafe { core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) count, options(nomem, nostack, preserves_flags)) };
    count
}
/// Its steps in a second.
#[inline(always)]
pub fn counter_frequency() -> u64 {
    let hz: u64;
    // SAFETY: as above.
    unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) hz, options(nomem, nostack, preserves_flags)) };
    hz
}
