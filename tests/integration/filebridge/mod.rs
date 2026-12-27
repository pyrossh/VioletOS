//! The file bridge (component 29, services/files) and the Open Runtime's
//! side of it (runtime/open/vfs.rs routing paths, datalink.rs asking), both
//! shipped and unchanged, joined by an in-memory link, over the shipped
//! Storage on a test disk (crate::storage). The runtime side here is its
//! file layer alone: `Runtime` below has only what vfs.rs `who` reads.
pub use crate::protocol::Message;

/// The bridge's process (services/files/process.rs's modules).
pub mod bridge;

#[path = "../../../runtime/open/vma.rs"]
pub mod vma;
#[path = "../../../runtime/open/fs.rs"]
pub mod fs;
#[path = "../../../runtime/open/fileops.rs"]
pub mod fileops;
/// runtime/open/mod.rs's `data` on AArch64.
#[path = "../../../runtime/open/datalink.rs"]
pub mod data;
#[path = "../../../runtime/open/mapsync.rs"]
pub mod mapsync;
#[path = "../../../runtime/open/twin.rs"]
pub mod twin;
#[path = "../../../runtime/open/vfs.rs"]
pub mod vfs;
pub use vfs::{Files, Who};
pub mod syscall {
    pub const ENOENT: i32 = -2;
    pub const EEXIST: i32 = -17;
    pub const ENOTDIR: i32 = -20;
    pub const EISDIR: i32 = -21;
    pub const ENOTEMPTY: i32 = -39;
}

/// What vfs.rs `who` reads of an app: its owner, and the manifest it runs
/// under (policy.rs `Profile`: the origin, as common.rs numbers it, and the text).
pub struct App {
    pub owner: String,
    pub origin: u8,
    pub manifest: String,
}
pub struct Profile {
    pub origin: u8,
    text: String,
}
impl Profile {
    pub fn text(&self) -> &str {
        &self.text
    }
}
pub struct Runtime {
    pub fs: Files,
    pub apps: Vec<Option<App>>,
}
impl Runtime {
    pub fn profile(&self, i: usize) -> Profile {
        let a = self.apps[i].as_ref().unwrap();
        Profile { origin: a.origin, text: a.manifest.clone() }
    }
}

use std::cell::RefCell;
use std::rc::Rc;

pub struct Bridge {
    pub server: bridge::server::Server,
    pub window: Vec<u8>,
    /// The next request faults the bridge: as the supervisor and
    /// services/files/process.rs do then, the request gets EIO, the
    /// write-back and the heap start afresh, /data unloaded.
    pub fault_next: bool,
    pub fault_op: Option<u32>,
    /// Requests the bridge was sent, by op.
    pub seen: Vec<u32>,
}
struct Wire(Rc<RefCell<Bridge>>);
impl data::Link for Wire {
    fn call(&mut self, m: Message) -> Message {
        let mut b = self.0.borrow_mut();
        b.seen.push(m.op);
        if std::mem::take(&mut b.fault_next) || b.fault_op == Some(m.op) {
            b.fault_op = None;
            let starts = b.server.starts + 1;
            bridge::data::after_fault();
            b.server = bridge::server::Server::new(starts);
            return bridge::server::after_fault(starts);
        }
        let Bridge { server, window, .. } = &mut *b;
        server.handle(&m, window)
    }
    fn window(&mut self) -> &mut [u8] {
        // One copy at a time, as on the phone.
        let b = unsafe { &mut *self.0.as_ptr() };
        &mut b.window
    }
}

/// Runtime between the bridge and Storage (runtime/router.rs, lanes.rs): it
/// calls Storage for the bridge, which gets a ticket at once and hears BUSY
/// under it until its worker is back: here, the first time it asks, so that
/// what waits for Storage is seen to wait.
pub fn runtime() -> impl FnMut(Message) -> Message {
    use crate::protocol::{APPSTORE, BUSY, DENIED, EXECUTE, POLL};
    let (mut ticket, mut back) = (0, Vec::new());
    move |m| match (m.op, m.key) {
        (EXECUTE, APPSTORE) => {
            ticket += 1;
            back.push((ticket, false, crate::storage::rung(&mut |_, _| {})));
            Message::result(ticket)
        }
        (POLL, _) => match back.iter().position(|b| b.0 == m.value) {
            Some(at) if std::mem::replace(&mut back[at].1, true) => back.remove(at).2,
            Some(_) => Message::error(BUSY),
            None => Message::error(DENIED),
        },
        _ => Message::error(DENIED),
    }
}

/// A Runtime in evil hands: whatever it is asked, it calls Storage as often as
/// it likes, now or for something later, and answers what it likes. `did` gets
/// what Storage did: the words, and the window as it was then.
pub fn liar(seed: u64, did: Rc<RefCell<Vec<([u32; 3], Vec<u8>)>>>) -> impl FnMut(Message) -> Message {
    use crate::protocol::{BUSY, DENIED, OFFLINE};
    let mut rng = Rng::new(seed);
    move |_| {
        for _ in 0..rng.below(3) {
            crate::storage::rung(&mut |words, win| did.borrow_mut().push((words, win.to_vec())));
        }
        match rng.below(8) {
            0..3 => Message::error(BUSY),
            3 => Message::error(DENIED),
            4 => Message::error(OFFLINE),
            _ => Message::result(rng.below(1 << 30) as u32),
        }
    }
}
/// Numbers that look random and are the same on every run (splitmix64).
pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }
    pub fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
}

/// A phone's Storage (a fresh test disk, the volume opened with the root
/// key) and a file bridge with /data read in, for this thread's runtime side.
pub fn phone(apps: Vec<Option<App>>) -> (Runtime, Rc<RefCell<Bridge>>) {
    phone_with(crate::storage::SECTORS, apps)
}
/// The same on a disk of `sectors` (512 bytes each).
pub fn phone_with(sectors: usize, apps: Vec<Option<App>>) -> (Runtime, Rc<RefCell<Bridge>>) {
    crate::storage::start(crate::testdisk::TestDisk::new(sectors), crate::storage::mount::Root::Given(crate::storage::root_key()));
    let entropy: Vec<u8> = (0..bridge::data::writeback::proto::ENTROPY).map(|i| (i as u8).wrapping_mul(37) ^ 0xa5).collect();
    let b = Rc::new(RefCell::new(Bridge { server: bridge::server::Server::new(1), window: vec![0; bridge::proto::WINDOW], fault_next: false, fault_op: None, seen: Vec::new() }));
    crate::kernel::ipc::serve(bridge::sys::SLOT_RUNTIME, runtime());
    data::host::set(Box::new(Wire(b.clone())));
    // The Open Runtime's volume key request at boot (volume.rs `unlock`),
    // relayed by the bridge to Storage.
    let (info, _) = data::writeback::key_call(&mut data::Storage(0), data::writeback::proto::UNLOCK, &entropy).expect("the volume opens");
    assert_eq!(info.state, data::writeback::proto::OPEN);
    let mut rt = Runtime { fs: Files::new(&[]), apps };
    assert!(data::load(&mut rt.fs), "/data is read whole");
    (rt, b)
}

/// The bridge, as a phone after a clean restart finds it: a new one, /data
/// read in again from the same Storage.
pub fn restart(b: &Rc<RefCell<Bridge>>, rt: &mut Runtime) {
    assert!(data::sync(&mut rt.fs), "everything is on the volume before the restart");
    bridge::data::after_fault();
    b.borrow_mut().server = bridge::server::Server::new(1);
    data::host::set(Box::new(Wire(b.clone())));
    assert!(data::load(&mut rt.fs));
}

/// The power goes off now and the phone starts again: a new Storage on the
/// disk as it was (what no commit covered is gone, and no file is open), a
/// new bridge, /data read in.
pub fn power_cut(b: &Rc<RefCell<Bridge>>, rt: &mut Runtime) {
    let image = crate::storage::disk().expect("a disk").image();
    crate::storage::start(crate::testdisk::TestDisk::from_image(image), crate::storage::mount::Root::Given(crate::storage::root_key()));
    bridge::data::after_fault();
    b.borrow_mut().server = bridge::server::Server::new(1);
    data::host::set(Box::new(Wire(b.clone())));
    let entropy: Vec<u8> = (0..bridge::data::writeback::proto::ENTROPY).map(|i| (i as u8).wrapping_mul(37) ^ 0xa5).collect();
    let (info, _) = data::writeback::key_call(&mut data::Storage(0), data::writeback::proto::UNLOCK, &entropy).expect("the volume opens");
    assert_eq!(info.state, data::writeback::proto::OPEN);
    assert!(data::load(&mut rt.fs));
}

/// A raw request, as an Open Runtime that ignores datalink.rs could send it.
pub fn ask(op: u32, value: u32, w: &[u32], paths: &bridge::proto::Paths, bytes: &[u8]) -> Message {
    data::host::with(|l| {
        let n = bridge::proto::put(l.window(), paths, bytes).expect("fits");
        l.call(bridge::proto::request(op, value, n as u32, w))
    })
}
