//! A board's table of pages: each device page or shared page of memory with the one process that
//! has it. The emulator's (targets/qemu64/supervisor.rs) and the Pixel's
//! (targets/pixel-10a/supervisor.rs). In ascending order of physical address, as an untyped of
//! device memory is given out: what is skipped is lost.

use crate::layout::*;
use crate::board::Board;
use crate::hooks::Hooks;
use crate::memory::{check, place, stop, Window, Words, PAGE};
use crate::sel4::{self, first, ALL_RIGHTS, CACHEABLE, EXECUTE_NEVER, READ};
use crate::Supervisor;

/// `count` windows of 2^bits bytes from `pa`, one after the other, at `va` in process `id` (0:
/// here). A 64 KiB window is sixteen pages: AArch64 has no 64 KiB frame.
#[derive(Clone, Copy)]
pub struct Row {
    id: usize,
    pub pa: u64,
    va: u64,
    bits: u32,
    count: u64,
    rights: u32,
}
/// `count` pages.
pub const fn pages(id: usize, pa: u64, va: u64, count: u64) -> Row {
    Row { id, pa, va, bits: 12, count, rights: ALL_RIGHTS }
}
/// `count` windows of 64 KiB.
pub const fn blocks(id: usize, pa: u64, va: u64, count: u64) -> Row {
    Row { id, pa, va, bits: 16, count, rights: ALL_RIGHTS }
}
impl Row {
    /// Read-only in its process, so a bug there cannot overwrite it.
    pub const fn read_only(self) -> Row {
        Row { rights: READ, ..self }
    }
}
/// The device root key blob (tools/root_key.py). Storage's, and the Sentinel's.
pub const ROOT_KEY: u64 = 0x4900_3000;
/// What the Open Runtime's apps write to stdout and stderr.
pub const OPEN_LOG: u64 = 0x4922_0000;
/// Every table's end: the log ring, and the open apps' sockets ("NET2", runtime/open/net.rs),
/// served by the emulator's host relay (tools/net_relay.py): 0xd0000 bytes from 0x49230000, in 64
/// KiB windows except beside the Bluetooth pages. They are the network bridge's when it runs.
const LAST: [Row; 5] = [
    pages(OPEN_RT, OPEN_LOG, 0x0900_0000, 1),
    // The control page, the slot headers and nine slots' rings (tools/test_net_layout.py).
    blocks(OPEN_RT, 0x4923_0000, NET_PAGES, 4),
    // Bluetooth HCI (runtime/open/hci.rs): plain memory, no controller serves it here. The
    // Bluetooth service's alone.
    pages(OPEN_RT, 0x4927_0000, NET_BT, 2),
    // The other 23 slots' rings.
    pages(OPEN_RT, 0x4927_3000, NET_BT_END, 13),
    blocks(OPEN_RT, 0x4928_0000, 0x0945_0000, 8),
];
/// Room for a table's windows.
const MOST: usize = 128;

/// The frames of the table, in its order.
pub struct Table([Window; MOST]);
impl Table {
    pub const NEW: Table = Table([Window::NONE; MOST]);
}
/// Where the supervisor maps them until their process has its spaces: a page each, but for the
/// 64 KiB windows, which wait unmapped.
const WAITING: u64 = 0x0c00_0000;
const WAITING_BLOCK: u64 = 0x0c0f_0000;

fn attributes(pa: u64) -> u32 {
    // Memory from 1 GiB, registers below.
    if pa >= 0x4000_0000 { CACHEABLE } else { 0 }
}
/// Every window of the table, by its place in it.
fn each(rows: &'static [Row]) -> impl Iterator<Item = (usize, Row)> {
    let windows = rows.iter().chain(&LAST).flat_map(|row| (0..row.count).map(|i| Row { pa: row.pa + (i << row.bits), va: row.va + (i << row.bits), count: 1, ..*row }));
    windows.enumerate()
}
/// Make them all.
pub fn make(s: &mut Supervisor, rows: &'static [Row]) {
    for (i, row) in each(rows) {
        let waiting = match row {
            Row { bits: 16, .. } => WAITING_BLOCK,
            Row { id: 0, va, .. } => va,
            _ => WAITING + i as u64 * PAGE,
        };
        let window = s.memory.map_device(first::VSPACE, row.pa, waiting, row.bits, ALL_RIGHTS, attributes(row.pa));
        s.board.pages.0[i] = window;
        if row.bits == 16 {
            unmap(window);
        }
    }
}
fn unmap(window: Window) {
    for k in 0..window.count {
        check(unsafe { sel4::page_unmap(window.first + k) });
    }
}
/// Give each to its process, if that runs.
pub fn give(s: &mut Supervisor, rows: &'static [Row]) {
    for (i, row) in each(rows) {
        let id = match row.id {
            OPEN_RT if net_page(row.va) => s.net_process(),
            OPEN_RT if bt_page(row.va) => BT,
            id => id,
        };
        let window = s.board.pages.0[i];
        let Some(space) = s.space(id) else { continue };
        for k in 0..window.count {
            check(unsafe { sel4::page_unmap(window.first + k) });
            s.memory.map(window.first + k, space, row.va + (k << window.bits), row.rights, attributes(row.pa) | EXECUTE_NEVER);
        }
    }
    // The Sentinel derives its sealing key from the device root key (system/sentinel/seal.rs
    // `master`): the same page as Storage's, read-only. Never the Open Runtime's.
    if s.processes[SENTINEL].exists() {
        read(s, rows, ROOT_KEY, SENTINEL, SENTINEL_ROOT_KEY, CACHEABLE);
    }
}
/// A page of the table, read by one more process (0: here).
pub fn read(s: &mut Supervisor, rows: &'static [Row], pa: u64, id: usize, va: u64, attributes: u32) {
    let Some(space) = (if id == 0 { Some(first::VSPACE) } else { s.space(id) }) else { return };
    let Some((i, _)) = each(rows).find(|(_, row)| row.pa == pa) else { stop() };
    let copy = s.memory.copy(s.board.pages.0[i].first, READ);
    s.memory.map(copy, space, va, READ, attributes | EXECUTE_NEVER);
}
/// A window of memory mapped here, cached.
pub fn here(s: &mut Supervisor, pa: u64, va: u64, bits: u32) -> *mut u8 {
    s.memory.map_device(first::VSPACE, pa, va, bits, ALL_RIGHTS, CACHEABLE);
    place(va) as *mut u8
}
/// The same in a process.
pub fn memory(s: &mut Supervisor, id: usize, pa: u64, va: u64, bits: u32, rights: u32) -> Window {
    let space = s.processes[id].space;
    s.memory.map_device(space, pa, va, bits, rights, CACHEABLE)
}

/// The catalogs both boards start from: 2 MiB windows, for one of up to CATALOG_LIMIT.
/// tools/run.py loads the staged and previous catalogs and the inbox at these addresses. The
/// inbox holds one package.
pub fn catalogs(s: &mut Supervisor) {
    s.report = Words(here(s, 0x4930_0000, 0x0910_0000, 12).cast());
    let staged = here(s, 0x4940_0000, 0x0940_0000, 21);
    let previous = here(s, 0x4960_0000, 0x0960_0000, 21);
    s.inbox = here(s, 0x4980_0000, 0x0980_0000, 20);
    s.local_catalog = here(s, 0x49a0_0000, 0x09a0_0000, 21);
    s.new_catalog = here(s, 0x49c0_0000, 0x09c0_0000, 21);
    s.choose_catalog(staged, previous);
}
/// The read-only image of /apps, 96 MiB, where the emulator or the loader puts it.
pub fn apps_image(s: &mut Supervisor) {
    for off in (0..0x0600_0000).step_by(0x0100_0000) {
        memory(s, OPEN_RT, 0x4a00_0000 + off, 0x1000_0000 + off, 24, READ);
    }
}
/// Camera draws its frames itself, into memory the kernel does not manage, after the open apps'
/// pool, so what the kernel has stays for objects.
pub fn camera_frame(s: &mut Supervisor, offset: u64, va: u64) -> Window {
    memory(s, CAMERA, 0x7800_0000 + offset, va, CAMERA_FRAME_BITS, ALL_RIGHTS)
}
