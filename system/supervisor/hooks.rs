//! What a board may say or do differently. Every item has the answer that most boards give, so
//! a board's own file (targets/<board>/supervisor.rs) holds only what is its own.

use crate::cores::{Cores, PLAIN};
use crate::layout::{CAMERA_FRAME_BITS, FRAME_BYTES, OPEN_KERNEL_BITS};
use crate::memory::{Memory, Window, Words};
use crate::package::{self, Package, Rules};
use crate::sel4::Cap;
use crate::{storage, ticks, Answered, Next, Request, Supervisor, MARK_SLOT};
use core::ptr::null_mut;

pub trait Hooks {
    // ---- Its numbers ----
    /// The process manager's CSpace: a slot for each 4 KiB page of the pool, and more
    /// (runtime/open/pages.rs).
    const PROCMGR_BITS: u32 = 20;
    /// The first slot of the pool's memory there.
    const PM_SLOT_POOL: u64 = 16;
    /// Where the supervisor sees the process manager's status page.
    const PM_STATUS_VIEW: Option<u64> = Some(0x0e00_0000);
    /// The bytes of the open apps' socket region (runtime/open/net.rs).
    const NET_EXTENT: u64;
    /// The largest installed catalog it starts or composes (catalog_volume.rs). The one in this
    /// image may be larger (image/packages/package_format.py FACTORY_LIMIT).
    const CATALOG_LIMIT: u32;
    const CORES: Cores = PLAIN;
    /// The nonsecure physical timer's interrupt.
    const TIMER_IRQ: u32 = 30;
    /// The touch controller's.
    const TOUCH_IRQ: u32;
    /// What Touch may raise itself to.
    const TOUCH_EVENT_PRIORITY: u32 = 151;
    /// Touch answers Display's samples at Display's priority from its first instruction.
    const TOUCH_STARTS_URGENT: bool = true;
    const TOUCH_RING_VA: u64 = 0x0c0e_0000;
    /// How much of a surface's 8 MiB is mapped.
    const SURFACE_BYTES: u64 = FRAME_BYTES;
    /// Radio's worker joins a network itself, which takes up to a minute.
    const RADIO_JOINS: bool = false;
    /// A staged catalog (source 1) that fails gives way to the previous one (2), and that to the
    /// boot image's (0).
    const STAGES: bool = true;

    // ---- Packages ----
    fn rules() -> &'static Rules {
        static RULES: Rules = Rules::plain(if cfg!(no_bluetooth) { 0 } else { 4 });
        &RULES
    }
    /// How much of the inbox may be a package.
    fn inbox_bytes(_s: &Supervisor) -> u32 {
        1 << 20
    }
    fn may_update(_s: &Supervisor, _id: u32) -> bool {
        true
    }
    /// Store the next catalog, of this many bytes, in the bank that does not run.
    ///
    /// SAFETY: the package manager calls it, with a catalog it made.
    unsafe extern "C" fn store(catalog: *const u8, bytes: u32) -> bool {
        package::volume_commit(catalog, bytes, storage::bank())
    }
    fn updated(_s: &mut Supervisor) {}
    /// An installed catalog on trial failed: it must not start again.
    fn reject(_s: &mut Supervisor) {
        if !unsafe { package::volume_reject(storage::bank()) } {
            crate::memory::stop();
        }
    }

    // ---- Memory and processes ----
    /// The address the kernel knows a page of the board's memory by.
    fn physical(pa: u64) -> u64 {
        pa
    }
    /// Memory for the process manager's CSpace, if it has a place of its own.
    fn procmgr_cspace(_m: &mut Memory) -> Option<Cap> {
        None
    }
    /// 256 pages for a service's heap, if they have a place of their own.
    fn spare_heap(_m: &mut Memory) -> Option<Cap> {
        None
    }
    /// Files of the image in a process, after its package.
    fn assets(_s: &mut Supervisor, _id: usize, _package: Package) {}
    /// How much private memory a Radio package has.
    fn radio_memory(_package: Package) -> u64 {
        0
    }
    /// A process's third argument.
    fn third_argument(_s: &Supervisor, _id: usize) -> u64 {
        0
    }

    // ---- Wiring, in this order ----
    /// Before anything is made.
    fn begin(_s: &mut Supervisor) {}
    /// Its devices' first pages, the inbox, and the catalog that starts now (`source`).
    fn catalogs(s: &mut Supervisor);
    /// A service of the Open Runtime's was made.
    fn service(_s: &mut Supervisor, _id: usize) {}
    fn fingerprint(_s: &mut Supervisor, _state: Cap, _command: Cap) {}
    /// Every process's device pages.
    fn devices(s: &mut Supervisor);
    fn workers_made(_s: &mut Supervisor) {}
    /// The Open Runtime's notification exists. Whether Display was given it.
    fn open_wake(_s: &mut Supervisor, _wake: Cap) -> bool {
        false
    }
    fn touch_ring(_s: &mut Supervisor, _ring: Words) {}
    fn touch_signals(_s: &mut Supervisor, _wake: Cap, _notification: Cap) {}
    fn kernel_memory(s: &mut Supervisor) {
        s.apps_kernel_memory(true);
    }
    /// The /apps image, the surfaces, the pool, the shared pages.
    fn open_memory(s: &mut Supervisor);
    fn surface_frame(_s: &mut Supervisor, _frame: Cap, _surface: u64, _offset: u64) {}
    fn open_done(_s: &mut Supervisor) {}
    /// 2^CAMERA_FRAME_BITS bytes of frame memory, mapped at `va` in Camera; none if there is none.
    fn camera_frame(s: &mut Supervisor, offset: u64, va: u64) -> Option<Window>;
    fn camera_frame_made(_s: &mut Supervisor, _offset: u64, _frame: Cap) {}
    fn scanout(s: &mut Supervisor);
    /// The GPU service's notification for its deadlines.
    fn gpu_timer(_s: &mut Supervisor) -> Option<Cap> {
        None
    }
    fn wired(_s: &mut Supervisor) {}

    // ---- Running ----
    /// Once, before the first time.
    fn boot(_s: &mut Supervisor) {}
    /// Wired, nothing started yet.
    fn started(_s: &mut Supervisor) {}
    /// Leave this process out (a test image).
    fn skips(_id: usize) -> bool {
        false
    }
    fn running(_s: &mut Supervisor) {}
    /// Whether the time of what is on trial is over: the system is built again.
    fn out_of_time(_s: &mut Supervisor, _badge: u64) -> bool {
        false
    }
    /// Nobody asked for anything. Whether to build the system again.
    fn tick(_s: &mut Supervisor) -> bool {
        false
    }
    /// The first healthy period is over.
    fn settled(_s: &mut Supervisor) {}
    fn mark_slot(_s: &mut Supervisor, second: u32) {
        unsafe {
            let ok = storage::ask(MARK_SLOT, 0, null_mut(), null_mut());
            package::ota_mark_result(ok, ticks(), second);
        }
    }
    /// A time a lane or Runtime wrote, moved on by what the phone slept since.
    fn awake_since(_s: &Supervisor, since: u32, _now: u64) -> u32 {
        since
    }
    /// The records of faults, for whoever reads them on this board.
    fn open_faulted(_record: &[u32; 6]) {}
    fn faulted(_s: &mut Supervisor, _record: &[u32; 6]) {}
    /// A component's fault that is handled differently here.
    fn component_fault(_s: &mut Supervisor, _id: usize) -> Next {
        Next::Pass
    }
    /// A request that is answered before the message is cleared.
    fn early_request(_s: &mut Supervisor, _r: &Request) -> Next {
        Next::Pass
    }
    /// The board's own requests; none: it is none of them.
    fn request(_s: &mut Supervisor, _r: &Request) -> Option<Answered> {
        None
    }
    /// What the supervisor does now, for a watchdog's record.
    fn watch(_kind: u32, _who: u32, _detail: u32) {}
    /// The timekeeper's thread woke. It runs above everything: no kernel call that needs the
    /// buffer, and nothing of the Supervisor.
    fn on_timekeeper(_badge: u64) {}
    /// What it writes to the timer.
    fn timer_value(asked: u32) -> u32 {
        asked
    }
    /// Which client of the timekeeper's a process is.
    fn timer_client(id: usize) -> Option<usize> {
        Some(id)
    }

    // ---- Taking apart, in this order ----
    /// The loop ended: what must be off before the processes stop.
    fn leaving(_s: &mut Supervisor) {}
    fn stopping(_s: &mut Supervisor) {}
    /// The board's views of pages that go with the revoke.
    fn forget(_s: &mut Supervisor) {}
    /// Every process is stopped, and its pages are still there.
    fn suspended(_s: &mut Supervisor) {}
    /// Everything was revoked: what is left are capabilities the revoke does not take back.
    fn released(_s: &mut Supervisor) {}
    /// The supervisor cannot go on.
    fn on_stop() {}
}
const _: () = assert!(CAMERA_FRAME_BITS == 21 && OPEN_KERNEL_BITS == 26);
