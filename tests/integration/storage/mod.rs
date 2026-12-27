//! Storage's sources, unchanged: the boot slot writer with its SHA-256 and
//! the slot metadata codec (targets/moto-g-pure/slot.rs), and the data
//! volume with its key: mount.rs, volume.rs, crypt/, VioletFS and the
//! filesystem server, over Storage's own stand-in disk driver
//! (services/storage/tests/block.rs) on a disk that can lose power.
#[path = "../../../services/storage/slotwrite.rs"]
pub mod slotwrite;
/// The Open Runtime's write-back to Storage: `key` is what a restart keeps
/// of /data (World::shutdown asks it), `key_call` its volume key requests.
#[path = "../../../services/storage/writeback.rs"]
pub mod writeback;
#[path = "../../../services/storage/crypt/mod.rs"]
pub mod crypt;
#[path = "../../../services/storage/violetfs/mod.rs"]
pub mod violetfs;
#[path = "../../../services/storage/vfsproto.rs"]
pub mod vfsproto;
#[path = "../../../services/storage/volume.rs"]
pub mod volume;
#[path = "../../../services/storage/legacy.rs"]
pub mod legacy;
#[path = "../../../services/storage/vfs.rs"]
pub mod vfs;
#[path = "../../../services/storage/mount.rs"]
pub mod mount;
#[path = "../../../services/storage/turn.rs"]
pub mod turn;

use crate::kernel::clock;
use crate::protocol::Message;
use crate::testdisk::TestDisk;
use std::cell::RefCell;

/// Storage's disk on this phone: its first megabyte, where the handset and
/// a small QEMU disk keep /data (extent.rs `small`) and the handset its
/// root key (mount.rs ROOT_SECTOR).
pub const SECTORS: usize = 2048;
/// QEMU's provisioning blob's key for these phones (tools/root_key.py's).
pub fn root_key() -> crypt::RootKey {
    crypt::RootKey::new(&core::array::from_fn(|i| 0x51 ^ i as u8))
}

/// Storage as one phone has it: the shipped mount.rs over the disk, and the
/// window it shares with the Open Runtime.
pub struct Storage {
    pub disk: TestDisk,
    mount: Box<mount::Mount>,
    d: crate::block::Disk,
    win: Vec<u8>,
    len: usize,
}
thread_local!(static STORAGE: RefCell<Option<Storage>> = const { RefCell::new(None) });

/// Storage starts on `disk` (storage.rs `storage_task`): the volume placed,
/// waiting for the runtime's UNLOCK. `root`: where the root key comes from.
pub fn start(disk: TestDisk, root: mount::Root) {
    // What Storage shares with the file bridge comes zeroed.
    unsafe { shared().write_bytes(0, vfsproto::WINDOW + 4096) };
    let mut d = crate::block::Disk::new(disk.clone());
    let mut m = Box::new(mount::Mount::new());
    m.set_root(root);
    let why = String::from_utf8_lossy(m.open(&mut d)).into_owned();
    if !why.is_empty() {
        crate::log!("storage: {}", why);
    }
    STORAGE.with(|s| *s.borrow_mut() = Some(Storage { disk, mount: m, d, win: vec![0; vfsproto::WINDOW], len: 0 }));
}
/// No disk is found (storage.rs answers OFFLINE).
pub fn stop() {
    STORAGE.with(|s| *s.borrow_mut() = None);
}
/// The disk as the power went off (`None`: no Storage this boot).
pub fn disk() -> Option<TestDisk> {
    STORAGE.with(|s| s.borrow().as_ref().map(|s| s.disk.clone()))
}
/// Storage's diagnostic (storage.rs STORAGE_DIAGNOSTIC).
pub fn diag() -> String {
    STORAGE.with(|s| s.borrow().as_ref().map(|s| String::from_utf8_lossy(s.mount.diag()).into_owned()).unwrap_or_default())
}

/// data.rs's `Storage` port: the request through the window, served by
/// mount.rs (no disk at all: OFFLINE, which data.rs makes ENXIO).
pub struct Port;
impl writeback::Port for Port {
    fn call(&mut self, r: &writeback::proto::Req, path: &[u8], data: &[u8]) -> writeback::Reply {
        self.call_full(r, path, b"", b"", data)
    }
    fn call_full(&mut self, r: &writeback::proto::Req, path: &[u8], path2: &[u8], who: &[u8], data: &[u8]) -> writeback::Reply {
        STORAGE.with(|s| {
            let mut s = s.borrow_mut();
            let Some(st) = s.as_mut() else { return writeback::Reply { status: writeback::ENXIO, epoch: 0, value: 0, more: false } };
            let Some(n) = writeback::proto::encode(&mut st.win, r, path, path2, who, data) else { return writeback::Reply { status: -36, epoch: 0, value: 0, more: false } };
            let now = clock::now_ns() / 1_000_000_000;
            // storage.rs: the Open Runtime's requests come with Runtime's
            // badge, and mount.rs refuses it the passcode's (DENIED).
            if !st.mount.serve(&mut st.d, &mut st.win, n, now, mount::Caller::Runtime) {
                st.len = 0;
                return writeback::Reply { status: vfsproto::EACCES, epoch: 0, value: 0, more: false };
            }
            let a = writeback::proto::answer(&st.win);
            st.len = a.len;
            writeback::Reply { status: a.status, epoch: a.epoch, value: a.value, more: a.more }
        })
    }
    fn data(&self) -> &[u8] {
        // The window outlives the call in the thread-local Storage.
        STORAGE.with(|s| {
            let s = s.borrow();
            let st = s.as_ref().unwrap();
            unsafe { core::slice::from_raw_parts(st.win.as_ptr().add(writeback::proto::REPLY), st.len) }
        })
    }
}

/// What /data's metadata check found when the volume was opened
/// (violetfs/seal.rs), while it is open.
pub fn seal_event() -> Option<violetfs::SealEvent> {
    STORAGE.with(|s| s.borrow_mut().as_mut().filter(|st| st.mount.is_open()).map(|st| st.mount.vfs.fs().seal.event))
}

/// storage.rs `publish_bluetooth_key`: the Bluetooth service's sealing key
/// (mount.rs `derived`), once the volume is open.
pub fn bluetooth_key() -> Option<[u8; 32]> {
    STORAGE.with(|s| s.borrow().as_ref().and_then(|st| st.mount.derived(mount::BLUETOOTH_SEAL)))
}

/// storage.rs `apps`: `count` sectors of the installed apps' extent at
/// `first` through the window (mount.rs `apps`, under the APPS cipher); a
/// count of 0 asks the size (read) or flushes (write).
pub fn apps(write: bool, first: usize, count: usize, buf: &mut [u8]) -> Result<u32, mount::AppsError> {
    STORAGE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(st) = s.as_mut() else { return Err(mount::AppsError::Offline) };
        let n = count * 512;
        if write {
            st.win[..n].copy_from_slice(&buf[..n]);
        }
        let r = st.mount.apps(&mut st.d, write, first, count, &mut st.win);
        if !write && r.is_ok() {
            buf[..n].copy_from_slice(&st.win[..n]);
        }
        r
    })
}

/// The memory Storage shares with the file bridge (supervisor.rs): the window
/// and, after it, the page that says whose turn it is (turn.rs).
pub fn shared() -> *mut u8 {
    thread_local!(static SHARED: std::cell::UnsafeCell<Box<[u64]>> = std::cell::UnsafeCell::new(vec![0; (vfsproto::WINDOW + 4096) / 8].into()));
    SHARED.with(|s| unsafe { (*s.get()).as_mut_ptr() as *mut u8 })
}
type SlotHandler = Box<dyn FnMut(bool, u32, u32, &mut [u8]) -> Message>;
thread_local!(static SLOT_HANDLER: RefCell<Option<SlotHandler>> = const { RefCell::new(None) });
/// What stands for storage.rs `ota::serve` (requests with SLOT); None: nothing.
pub fn set_slot_handler(handler: Option<SlotHandler>) {
    SLOT_HANDLER.with(|h| *h.borrow_mut() = handler);
}
/// storage.rs's loop, when Runtime's worker calls: Storage does what the file
/// bridge asks, if it asks for something. `did` hears what.
pub fn rung(did: &mut dyn FnMut(turn::Words, &[u8])) -> Message {
    use crate::protocol::{DENIED, EXECUTE, OFFLINE};
    const SLOT: u32 = crate::filebridge::bridge::proto::SLOT;
    let win = unsafe { core::slice::from_raw_parts_mut(shared(), vfsproto::WINDOW) };
    let turn = unsafe { &*(shared().add(vfsproto::WINDOW) as *const turn::Turn) };
    let asked = turn.serve(|words| {
        did(words, win);
        let [op, value, arg] = words;
        let slot = (value & SLOT != 0).then(|| SLOT_HANDLER.with(|h| h.borrow_mut().as_mut().map(|f| f(op == EXECUTE, value & !SLOT, arg, win)))).flatten();
        let r = slot.unwrap_or_else(|| {
            STORAGE.with(|s| match s.borrow_mut().as_mut() {
                Some(st) => st.mount.asked(&mut st.d, win, words, clock::now_ns() / 1_000_000_000),
                None => Message::error(OFFLINE),
            })
        });
        [r.op, r.value, r.arg]
    });
    if asked { Message::result(0) } else { Message::error(DENIED) }
}

/// Display's requests to the key block (storage.rs, Display's badge): the
/// request in the first `len` bytes of Display's own page, served by mount.rs
/// in that page if `may` lets Display send it (Mount::serve judges it). The answer's code, as the
/// phone's Message carries it.
pub fn serve_display(win: &mut [u8], len: usize) -> u32 {
    use crate::protocol::{DENIED, OFFLINE, OK};
    STORAGE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(st) = s.as_mut() else { return OFFLINE };
        let now = clock::now_ns() / 1_000_000_000;
        if st.mount.serve(&mut st.d, win, len, now, mount::Caller::Display) { OK } else { DENIED }
    })
}
/// storage.rs `ota::display`: what a component asks about a system that waits
/// for the person's approval, by its badge, served over the slots a scenario
/// has (scenarios/ota.rs); OFFLINE on a phone without them.
pub type OwnerOs = Box<dyn FnMut(u32, crate::protocol::Message) -> crate::protocol::Message>;
thread_local!(static OWNER_OS: RefCell<Option<OwnerOs>> = const { RefCell::new(None) });
pub fn set_owner_os(serve: Option<OwnerOs>) {
    OWNER_OS.with(|s| *s.borrow_mut() = serve);
}
pub fn serve_owner_os(badge: u32, m: crate::protocol::Message) -> crate::protocol::Message {
    OWNER_OS.with(|s| s.borrow_mut().as_mut().map_or(crate::protocol::Message::error(crate::protocol::OFFLINE), |serve| serve(badge, m)))
}
mod fogona;
pub mod fogona_slot;
