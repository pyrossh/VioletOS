//! The kernel calls the process manager makes (sys.rs), an object of their own as the Open
//! Runtime's are (runtime/open/sel4.rs). Every call answers with the kernel's error, 0 for none.
#![cfg_attr(not(sel4_traced), no_std)]
#[path = "../../platform/sel4/sel4.rs"]
mod sel4;
use sel4::{Cap, Slot};

fn slot(root: u32, index: u32, depth: u32) -> Slot {
    Slot { root: root as Cap, index: index as u64, depth }
}

#[no_mangle]
unsafe extern "C" fn pm_retype(untyped: u32, kind: u32, bits: u32, root: u32, slot: u32) -> i32 {
    sel4::retype(untyped as Cap, kind, bits, root as Cap, slot as u64)
}
/// sys.rs `Object`. There is no 64 KiB frame on AArch64 (6), and no Reply or SchedContext
/// object without MCS (9, 10): asking for one is refused.
#[no_mangle]
extern "C" fn pm_object_type(which: u32) -> u32 {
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
#[no_mangle]
unsafe extern "C" fn pm_page_map(frame: u32, pd: u32, va: usize, writable: i32, cached: i32, exec: i32) -> i32 {
    sel4::map(frame as Cap, pd as Cap, va as u64, writable != 0, cached != 0, exec != 0)
}
#[no_mangle]
unsafe extern "C" fn pm_page_unmap(frame: u32) -> i32 {
    sel4::page_unmap(frame as Cap)
}
#[no_mangle]
unsafe extern "C" fn pm_page_unify(frame: u32, bytes: u32) -> i32 {
    sel4::page_unify(frame as Cap, 0, bytes as u64)
}
#[no_mangle]
unsafe extern "C" fn pm_pt_map(pt: u32, pd: u32, va: usize) -> i32 {
    sel4::page_table_map(pt as Cap, pd as Cap, va as u64)
}
#[no_mangle]
unsafe extern "C" fn pm_pt_unmap(pt: u32) -> i32 {
    sel4::page_table_unmap(pt as Cap)
}
#[no_mangle]
unsafe extern "C" fn pm_asid_assign(pool: u32, pd: u32) -> i32 {
    sel4::asid_assign(pool as Cap, pd as Cap)
}
#[no_mangle]
unsafe extern "C" fn pm_cnode_copy(root: u32, dest: u32, bits: u32, src_root: u32, src: u32, src_bits: u32) -> i32 {
    sel4::cnode_copy(slot(root, dest, bits), slot(src_root, src, src_bits), sel4::ALL_RIGHTS)
}
#[no_mangle]
unsafe extern "C" fn pm_cnode_mint(root: u32, dest: u32, bits: u32, src_root: u32, src: u32, src_bits: u32, rights: u32, badge: u32) -> i32 {
    sel4::cnode_mint(slot(root, dest, bits), slot(src_root, src, src_bits), rights & sel4::ALL_RIGHTS, badge as u64)
}
#[no_mangle]
unsafe extern "C" fn pm_cnode_delete(root: u32, index: u32, bits: u32) -> i32 {
    sel4::cnode_delete(slot(root, index, bits))
}
#[no_mangle]
unsafe extern "C" fn pm_cnode_revoke(root: u32, index: u32, bits: u32) -> i32 {
    sel4::cnode_revoke(slot(root, index, bits))
}
#[no_mangle]
unsafe extern "C" fn pm_cnode_move(root: u32, dest: u32, bits: u32, src: u32, src_bits: u32) -> i32 {
    sel4::cnode_move(slot(root, dest, bits), slot(root, src, src_bits))
}
#[no_mangle]
extern "C" fn pm_is_mcs() -> i32 {
    0
}
/// An app thread's spaces and its fault endpoint (named in the app's own capability space), at
/// the priority every process runs at.
#[no_mangle]
unsafe extern "C" fn pm_tcb_configure(tcb: u32, fault_ep: u32, cspace: u32, cspace_bits: u32, vspace: u32, authority: u32, priority: u32) -> i32 {
    match sel4::tcb_configure(tcb as Cap, fault_ep as Cap, cspace as Cap, sel4::cnode_guard(cspace_bits), vspace as Cap, 0, 0) {
        0 => sel4::tcb_set_priority(tcb as Cap, authority as Cap, priority),
        error => error,
    }
}
#[no_mangle]
unsafe extern "C" fn pm_yield() {
    sel4::yield_now();
}
/// Signal a notification (an asynchronous job's end).
#[no_mangle]
unsafe extern "C" fn pm_signal(notification: u32) {
    sel4::signal(notification as Cap);
}
