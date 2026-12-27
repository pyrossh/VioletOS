//! Packages as the supervisor uses them, and its calls to the other programs linked into the
//! root task. What a package and a catalog must be like, who may sign one and which versions
//! are too old is decided in system/package-manager (catalog.rs, verify.rs, ota.rs). There is
//! no other way to a package: nothing here reads one that `Rules::accepts` or `parse` has not
//! accepted.

use crate::board::Board;
use crate::hooks::Hooks;
use crate::layout::{in_catalog, TOTAL};
use crate::memory::PAGE;
use core::ptr::{null, NonNull};

/// A VPK2 record that was accepted: a header, the image, then an 80-byte signature trailer
/// (image/packages/sign.py). It stays where the catalog or the inbox has it.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq)]
pub struct Package(NonNull<u8>);
pub const HEADER: u32 = 24;
pub const SIGNATURE: u32 = 80;
/// 0x64, AArch64, in the top byte of a package's signed ABI word (catalog.rs ARCH).
#[allow(dead_code)]
pub const ARCH: u32 = 0x6400_0000;

impl Package {
    /// SAFETY: `at` is where a record that was accepted is, or will be.
    pub const unsafe fn at(at: *const u8) -> Package {
        Package(NonNull::new_unchecked(at as *mut u8))
    }
    pub fn record(self) -> *const u8 {
        self.0.as_ptr()
    }
    fn word(self, i: usize) -> u32 {
        // SAFETY: a record has a header. The inbox's may be written again, by this thread.
        unsafe { self.0.as_ptr().cast::<u32>().add(i).read_volatile() }
    }
    #[allow(dead_code)]
    pub fn abi(self) -> u32 {
        self.word(1)
    }
    pub fn id(self) -> u32 {
        self.word(2)
    }
    /// The size of the image as the package has it.
    pub fn size(self) -> u32 {
        self.word(4)
    }
    #[allow(dead_code)]
    pub fn crc(self) -> u32 {
        self.word(5)
    }
    // The header's code word (image/packages/package_format.py split_code).
    /// The code's size, in whole pages.
    pub fn code_bytes(self) -> u32 {
        self.word(3) & 0xff000
    }
    /// The zero bytes the package leaves out at the end of the code's last page.
    pub fn code_padding(self) -> u32 {
        self.word(3) >> 20
    }
    /// The blank pages mapped after the image.
    pub fn blank_pages(self) -> u32 {
        self.word(3) & 0xfff
    }
    /// The image's size in memory, before its blank pages.
    pub fn image_bytes(self) -> u32 {
        self.size() + self.code_padding()
    }
    /// `n` bytes of the image from `at`.
    pub fn bytes(self, at: u32, n: u32) -> &'static [u8] {
        // SAFETY: inside the record, by its accepted header.
        unsafe { core::slice::from_raw_parts(self.0.as_ptr().add((HEADER + at) as usize), n as usize) }
    }
    /// The page of the image at `offset`: whether it is code, and what the package has of it.
    pub fn page(self, offset: u32) -> (bool, &'static [u8]) {
        let code = offset < self.code_bytes();
        // The code up to its padding, then the data, which follows it in the package.
        let (from, end) = if code { (offset, self.code_bytes() - self.code_padding()) } else { (offset - self.code_padding(), self.size()) };
        (code, self.bytes(from, (end - from).min(PAGE as u32)))
    }
    /// Its app's name, as four message words.
    pub fn title(self) -> [u32; 4] {
        let mut words = [0u32; 4];
        unsafe { catalog_title(self.record(), words.as_mut_ptr().cast()) };
        words
    }
    /// May it replace what is installed? Not when a newer version has already run.
    #[allow(dead_code)]
    pub fn installs(self) -> bool {
        unsafe { catalog_installs(self.record()) }
    }
}
/// The packages of a catalog, by component.
pub type Packages = [Option<Package>; TOTAL];

/// What a board asks of packages (verify.rs `Rules`).
#[repr(C)]
pub struct Rules {
    /// 1: the Moto G Pure; 2: a Radio with a WLAN loader; 4: Bluetooth.
    pub kind: u32,
    /// The SHA-256 of the touch firmware in this image, or null.
    pub touch_digest: *const [u8; 32],
}
// SAFETY: nothing changes what they point to once it is set.
unsafe impl Sync for Rules {}
impl Rules {
    #[allow(dead_code)]
    pub const fn plain(kind: u32) -> Rules {
        Rules { kind, touch_digest: null() }
    }
}
/// The package at `at`, of at most `limit` bytes, if this phone may run it.
pub fn accepted(at: *const u8, limit: u32) -> bool {
    unsafe { catalog_package(at, limit, Board::rules()) }
}
/// The floor record of a catalog: what its installed versions may not fall below.
#[derive(Clone, Copy)]
pub struct Floors(*const u8, u32);
impl Floors {
    pub const NONE: Floors = Floors(null(), 0);
}
/// Read a catalog of at most `limit` bytes. Nothing if the phone cannot start from it. The boot
/// image's own (`factory`) sets the versions that any other must meet.
pub fn parse(archive: *const u8, limit: u32, factory: bool) -> Option<(Packages, Floors)> {
    let (mut found, mut floors) = ([None; TOTAL], Floors::NONE);
    unsafe { catalog_parse(archive, limit, factory, Board::rules(), &mut found, &mut floors.0, &mut floors.1) }.then_some((found, floors))
}
/// The catalog that starts now: its packages, and its floor record if it is an installed one.
pub fn begin(running: &Packages, floors: Floors, installed: bool) {
    unsafe { catalog_begin(running, floors.0, if installed { floors.1 } else { 0 }) }
}
/// Make the next catalog in `out`: `running` with the package at `new` (of at most `limit`
/// bytes) as component `id`, or without that component (null); `commit` stores it.
pub fn update(running: &Packages, id: u32, new: *const u8, limit: u32, out: *mut u8, commit: Commit) -> bool {
    unsafe { catalog_update(running, id, new, limit, Board::rules(), out, Board::CATALOG_LIMIT, commit) }
}
pub type Commit = unsafe extern "C" fn(*const u8, u32) -> bool;

// ---- system/package-manager ----
extern "C" {
    // catalog.rs, by verify.rs.
    fn catalog_package(package: *const u8, limit: u32, rules: &Rules) -> bool;
    fn catalog_parse(
        archive: *const u8, limit: u32, factory: bool, rules: &Rules, found: &mut Packages, floors: &mut *const u8, floor_bytes: &mut u32,
    ) -> bool;
    fn catalog_begin(running: &Packages, floors: *const u8, floor_bytes: u32);
    fn catalog_update(
        running: &Packages, id: u32, new: *const u8, limit: u32, rules: &Rules, out: *mut u8, room: u32, commit: Commit,
    ) -> bool;
    fn catalog_installs(package: *const u8) -> bool;
    fn catalog_title(package: *const u8, title: *mut u8);
    #[allow(dead_code)]
    pub fn catalog_crc32(data: *const u8, bytes: u32) -> u32;

    // A fault rejects an installed catalog only during its trial: from its commit until it has
    // run healthy for the health period (verify.rs, Trial).
    pub fn package_trial_healthy();
    pub fn package_trial_fault_rejects() -> bool;

    // Full-system updates (ota.rs): whether the system that waits in the inactive slot may
    // start next, and the way back. Both ask Storage, through `Ask`.
    pub fn ota_request(apply: bool, ask: Ask, answer: &mut Answer);
    pub fn ota_back(ask: Ask, answer: &mut Answer);
    pub fn ota_system_version() -> u32;
    // When to ask Storage to mark the running slot successful (ota.rs, Mark): only after a
    // healthy period since the last (re)start, retried until it works.
    pub fn ota_mark_restart();
    pub fn ota_mark_due(healthy: bool, now: u32) -> bool;
    pub fn ota_mark_result(ok: bool, now: u32, second: u32);
    #[allow(dead_code)]
    pub fn ota_mark_hold();

    // The board's bank of installed catalogs (volume.rs and the boards' own).
    pub fn volume_load(to: *mut u8) -> u32;
    #[allow(dead_code)]
    pub fn volume_commit(catalog: *const u8, bytes: u32, active: u32) -> bool;
    pub fn volume_reject(active: u32) -> bool;

    /// The catalog in this image (stack.py catalog.S).
    static builtin_catalog: [u8; 0];
    static builtin_catalog_end: [u8; 0];
    static recovery_manager: [u8; 0];
}
#[repr(C)]
#[derive(Default)]
pub struct Answer {
    pub version: u32,
    pub why: u32,
    pub sectors: u32,
    pub key: u32,
}
pub type Ask = unsafe extern "C" fn(op: u32, value: u32, data: *const [u32; 8], answer: *mut [u32; 12]) -> bool;

/// The boot image's own catalog, and its size.
pub fn factory() -> (*const u8, u32) {
    // SAFETY: two labels, one after the other.
    unsafe { (builtin_catalog.as_ptr(), builtin_catalog_end.as_ptr().offset_from(builtin_catalog.as_ptr()) as u32) }
}
/// The package manager is always the boot image's.
pub fn manager() -> Package {
    // SAFETY: the build made and signed it.
    unsafe { Package::at(recovery_manager.as_ptr()) }
}

/// The packages that run, by component, as a catalog has them: not the workers'.
pub fn running(package: impl Fn(usize) -> Option<Package>) -> Packages {
    core::array::from_fn(|id| if in_catalog(id) { package(id) } else { None })
}
