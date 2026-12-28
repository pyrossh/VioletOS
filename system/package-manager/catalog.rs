//! The supervisor's rules for packages and catalogs: what a package record must be like before
//! anything of it is mapped, which packages a catalog must have, and the next catalog after an
//! install or a removal. The formats are image/packages/package_format.py's.
//!
//! No memory but what the caller gives, and no hardware: verify.rs says who signed a package and
//! which versions are too old, and the supervisor (system/supervisor/supervisor.rs) reads and
//! writes the catalogs.
use super::{record_floor, word, Floors, Trial, TRAILER, VPK2};

/// The component numbers (supervisor.rs has the same).
pub mod id {
    pub const LAUNCHER: u32 = 1;
    pub const RUNTIME: u32 = 3;
    pub const TOUCH: u32 = 4;
    pub const DISPLAY: u32 = 5;
    pub const STORAGE: u32 = 6;
    pub const RADIO: u32 = 7;
    pub const POWER: u32 = 8;
    /// The package manager is part of the boot image alone, never of a catalog.
    pub const PACKAGES: u32 = 9;
    /// Below are the services and the workers' apps, whose first number is `APPS`.
    pub const APPS: u32 = 11;
    pub const COUNT: u32 = 15;
    pub const USB_DIAG: u32 = 21;
    pub const AUDIO: u32 = 22;
    pub const BT: u32 = 23;
    pub const OPEN_RT: u32 = 24;
    pub const CAMERA: u32 = 25;
    pub const SENTINEL: u32 = 26;
    pub const PROCMGR: u32 = 27;
    pub const NET: u32 = 28;
    pub const FILES: u32 = 29;
    pub const FINGERPRINT: u32 = 30;
    pub const GPU: u32 = 31;
}
use id::*;
/// Component numbers are below this.
pub const TOTAL: usize = 32;

const PAGE: u32 = 4096;
const VCT1: u32 = 0x3154_4356;
/// The architecture in a package's ABI word: AArch64. Only exact words are accepted, so a
/// 32-bit package of an older VioletOS is refused.
const ARCH: u32 = 0x6400_0000;
/// Touch's package without its two firmware images, which the boot image has (`Board::touch_assets`).
const TOUCH_ASSET_ABI: u32 = 6 | ARCH;
/// A package's header, `struct package`, and a catalog's, `struct archive`.
pub const HEADER: usize = super::HEADER;
pub const ARCHIVE: usize = 16;

/// Services whose stack is kept out of their image, so that their package may fill 512 KiB.
const OWN_STACK: [u32; 15] = [TOUCH, DISPLAY, STORAGE, RADIO, POWER, USB_DIAG, AUDIO, CAMERA, SENTINEL, PROCMGR, NET, BT, FILES, FINGERPRINT, GPU];

/// The most memory a component's image may fill. Those with a stack below their image's end
/// keep what is under it.
pub fn window(id: u32) -> u32 {
    match id {
        RUNTIME => 0x3_8000,
        OPEN_RT => 0xc_0000,
        _ if OWN_STACK.contains(&id) => 0x8_0000,
        _ => 0x3_e000,
    }
}

/// What differs from board to board.
#[derive(Clone, Copy)]
pub struct Board<'a> {
    /// The Moto G Pure, whose devices are each wired to a process: it needs those services, has
    /// USB Diagnostics, and Radio may have more memory of its own.
    pub moto: bool,
    /// Radio with the loader of the Moto G Play's WLAN firmware.
    pub wlan_loader: bool,
    /// The image has a Bluetooth service (not with `VIOLET_NO_BLUETOOTH=1`).
    pub bluetooth: bool,
    /// The SHA-256 of the touch firmware in the boot image, if it has any.
    pub touch_assets: Option<&'a [u8; 32]>,
}

impl Board<'_> {
    fn abi(&self, id: u32, abi: u32) -> bool {
        match abi ^ ARCH {
            2 => id == RUNTIME,
            1 => id != RUNTIME,
            // Radio's say how much private memory it has (`radio_memory` of the board's supervisor).
            3 | 4 | 7 => self.moto && id == RADIO,
            5 | 8 => self.wlan_loader && id == RADIO,
            6 => self.moto && id == TOUCH,
            _ => false,
        }
    }

    /// Whether a catalog may have this component.
    fn knows(&self, id: u32) -> bool {
        match id {
            0 | PACKAGES => false,
            USB_DIAG => self.moto,
            _ => id < COUNT || (AUDIO..TOTAL as u32).contains(&id),
        }
    }
}

pub fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |v, &b| (0..8).fold(v ^ u32::from(b), |v, _| v >> 1 ^ (v & 1).wrapping_neg() & 0xedb8_8320))
}

/// A whole package record: header, image and signature trailer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Package<'a>(&'a [u8]);

impl<'a> Package<'a> {
    /// The record at the start of `bytes`, if all of it is there. Nothing else is checked.
    pub fn at(bytes: &'a [u8]) -> Option<Self> {
        let room = bytes.len().checked_sub(HEADER + TRAILER)?;
        let size = word(bytes, 16) as usize;
        (size <= room).then(|| Self(&bytes[..HEADER + size + TRAILER]))
    }

    /// The record a caller has checked before.
    ///
    /// # Safety
    /// `p` is a record that `check` accepted, unchanged since.
    pub unsafe fn known(p: *const u8) -> Self {
        let size = p.add(16).cast::<u32>().read_unaligned() as usize;
        Self(core::slice::from_raw_parts(p, HEADER + size + TRAILER))
    }

    pub fn bytes(&self) -> &'a [u8] {
        self.0
    }
    pub fn id(&self) -> u32 {
        word(self.0, 8)
    }
    fn abi(&self) -> u32 {
        word(self.0, 4)
    }
    fn image(&self) -> &'a [u8] {
        &self.0[HEADER..self.0.len() - TRAILER]
    }
    /// The signed security version.
    pub fn version(&self) -> u32 {
        word(self.0, self.0.len() - TRAILER + 8)
    }

    // The code word (package_format.py `split_code`): the code's size in whole pages, the zeros
    // the package leaves out at the end of the code's last page, and the blank pages mapped
    // after the image.
    fn code_bytes(&self) -> u32 {
        word(self.0, 12) & 0xf_f000
    }
    fn padding(&self) -> u32 {
        word(self.0, 12) >> 20
    }
    fn blank_pages(&self) -> u32 {
        word(self.0, 12) & 0xfff
    }

    /// Its name, for the package manager's list. An app has its own at the end of its image.
    pub fn title(&self) -> [u8; 16] {
        let known: &[u8] = match self.id() {
            LAUNCHER => b"LAUNCHER",
            2 => b"STOPWATCH",
            RUNTIME => b"RUNTIME",
            TOUCH => b"TOUCH",
            DISPLAY => b"DISPLAY",
            STORAGE => b"STORAGE",
            RADIO => b"RADIO",
            POWER => b"POWER",
            10 => b"WI-FI SETUP",
            USB_DIAG => b"USB DIAGNOSTICS",
            AUDIO => b"AUDIO",
            BT => b"BLUETOOTH",
            OPEN_RT => b"OPEN RUNTIME",
            CAMERA => b"CAMERA",
            SENTINEL => b"SENTINEL",
            PROCMGR => b"PROCESS MANAGER",
            NET => b"NETWORK BRIDGE",
            FILES => b"FILE BRIDGE",
            FINGERPRINT => b"FINGERPRINT",
            GPU => b"GPU",
            id if id >= APPS => self.image().last_chunk::<16>().map_or(b"", |name| name),
            _ => b"",
        };
        let mut title = [0; 16];
        title[..known.len()].copy_from_slice(known);
        title
    }

    /// An app of the workers ends in "APP1" and its name: capitals, digits, spaces and dashes,
    /// then zeros.
    fn is_app(&self) -> bool {
        let image = self.image();
        let Some((_, end)) = image.split_last_chunk::<20>() else { return false };
        let name = &end[4..];
        let length = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        self.blank_pages() == 0 && self.padding() == 0
            && image.len() <= 65512
            && image.len() >= self.code_bytes() as usize + end.len()
            && end[..4] == *b"APP1"
            && length > 0
            && name[..length].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b' ' || *c == b'-')
            && name[length..].iter().all(|&c| c == 0)
    }
}

/// The package at the start of `bytes`, if it may run on this board: its shape, its checksum and
/// its signature (`verify`). Its version is the caller's to judge.
pub fn check<'a>(bytes: &'a [u8], board: &Board, verify: &mut dyn FnMut(&[u8]) -> bool) -> Option<Package<'a>> {
    let p = Package::at(bytes)?;
    let (id, size, window) = (p.id(), p.image().len() as u32, window(p.id()));
    // In memory: the image with its padding, then the blank pages. `size` is within the window
    // before it is added to.
    let shaped = word(p.0, 0) == VPK2
        && board.knows(id)
        && board.abi(id, p.abi())
        && p.code_bytes() != 0
        && p.padding() % 8 == 0
        && size <= window
        && size + p.padding() >= p.code_bytes()
        && (size + p.padding()).div_ceil(PAGE) + p.blank_pages() <= window / PAGE;
    if !shaped {
        return None;
    }
    if id == TOUCH && p.abi() == TOUCH_ASSET_ABI {
        // The package ends in the digest of the firmware it goes with.
        let digest = p.image().get(p.code_bytes() as usize..).and_then(|data| data.last_chunk::<32>());
        if p.blank_pages() != 0 || p.padding() != 0 || digest.is_none() || digest != board.touch_assets {
            return None;
        }
    }
    if (APPS..COUNT).contains(&id) && !p.is_app() {
        return None;
    }
    (crc32(p.image()) == word(p.0, 20) && verify(p.0)).then_some(p)
}

/// A catalog's packages by component, and the floor record behind them (empty if it has none).
pub struct Catalog<'a> {
    pub packages: [Option<Package<'a>>; TOTAL],
    pub floors: &'a [u8],
}

impl Catalog<'_> {
    /// This catalog starts now: its versions are the least that may be installed over it, until
    /// it has run well and they hold until power-off (`Floors::confirm`).
    pub fn begin(&self, floors: &mut Floors) {
        floors.begin();
        self.packages.iter().flatten().for_each(|p| floors.ran(p.id(), p.version()));
        floors.load(self.floors);
    }
}

/// Whether these packages have every component that the board and the others need.
///
/// The Open Runtime asks the Sentinel for every decision, the process manager for its apps'
/// memory, and the bridges for their sockets, Bluetooth and files. A catalog without one of them
/// is refused whole, so that the boot falls back to the next one (in the end the factory's)
/// instead of starting with no open apps. An image without Bluetooth has none by design: its
/// Open Runtime answers for the service (runtime/open/btremote.rs).
fn complete(packages: &[Option<Package>; TOTAL], board: &Board) -> bool {
    let has = |ids: &[u32]| ids.iter().all(|&id| packages[id as usize].is_some());
    has(&[LAUNCHER, RUNTIME, TOUCH, DISPLAY])
        && (!board.moto || has(&[STORAGE, RADIO, POWER]))
        && (!has(&[OPEN_RT]) || has(&[SENTINEL, PROCMGR, NET, FILES]) && (!board.bluetooth || has(&[BT])))
}

/// The catalog at the start of `bytes`, if the phone can start from it. `factory`: it is the boot
/// image's own, which sets the versions that any other catalog must meet.
pub fn parse<'a>(bytes: &'a [u8], factory: bool, board: &Board, floors: &mut Floors, verify: &mut dyn FnMut(&[u8]) -> bool) -> Option<Catalog<'a>> {
    let room = bytes.len().checked_sub(ARCHIVE)?;
    let (size, count) = (word(bytes, 4) as usize, word(bytes, 8) as usize);
    if word(bytes, 0) != VCT1 || size > room || count >= TOTAL {
        return None;
    }
    let mut rest = &bytes[ARCHIVE..ARCHIVE + size];
    if crc32(rest) != word(bytes, 12) {
        return None;
    }
    let mut packages = [None; TOTAL];
    for _ in 0..count {
        let p = check(rest, board, verify)?;
        let place = &mut packages[p.id() as usize];
        if place.is_some() {
            return None;
        }
        if factory {
            floors.factory(p.id(), p.version());
        } else if !floors.boots(p.id(), p.version()) {
            return None;
        }
        *place = Some(p);
        rest = rest.get(p.0.len().next_multiple_of(4)..)?;
    }
    // Only a well-formed floor record may follow the packages, never in the boot image's own
    // catalog, and no package may be below its own catalog's floor.
    if !rest.is_empty() {
        if factory || record_floor(rest, 0).is_none() {
            return None;
        }
        for p in packages.iter().flatten() {
            if record_floor(rest, p.id()).is_none_or(|floor| p.version() < floor) {
                return None;
            }
        }
    }
    complete(&packages, board).then_some(Catalog { packages, floors: rest })
}

/// Install the package at the start of `new` as component `id`, or remove that component (None):
/// `commit` stores the next catalog, made in `out`. It then runs on trial.
///
/// Not while a catalog is on trial: the other bank then holds the last one known to run, and a
/// second faulty one over it would leave none (tests/tla/Packages.tla).
#[allow(clippy::too_many_arguments)]
pub fn update(
    now: &[Option<Package>; TOTAL], id: u32, new: Option<&[u8]>, board: &Board, floors: &Floors, trial: &mut Trial,
    verify: &mut dyn FnMut(&[u8]) -> bool, out: &mut [u8], commit: &mut dyn FnMut(&[u8]) -> bool,
) -> bool {
    if trial.on() {
        return false;
    }
    let new = match new {
        // USB Diagnostics is replaced, never removed; the package manager is not the catalog's.
        None if id != USB_DIAG && id != PACKAGES && now.get(id as usize).is_some_and(|p| p.is_some()) => None,
        None => return false,
        // Nothing older than the version running, one that ran healthy since power-on, or one the
        // running catalog's floor record remembers.
        Some(bytes) => match check(bytes, board, verify) {
            Some(p) if p.id() == id && floors.installs(id, p.version()) => Some(p),
            _ => return false,
        },
    };
    // A catalog that could not start is not stored: it would take the place of one that can.
    let mut next = *now;
    next[id as usize] = new;
    next[PACKAGES as usize] = None;
    let done = complete(&next, board)
        && compose(&next, id, new.map_or(0, |p| p.version()), floors, out).is_some_and(|length| commit(&out[..length]));
    if done {
        trial.installed();
    }
    done
}

/// Write a catalog of these packages, in which component `id` became `version` (0: it was
/// removed), into `out`, and answer its size. None: there is no room.
///
/// The floor record behind it keeps every version seen, the one that goes here too: neither a
/// removal nor a restart lets an older one back in.
fn compose(packages: &[Option<Package>; TOTAL], id: u32, version: u32, floors: &Floors, out: &mut [u8]) -> Option<usize> {
    let (header, body) = out.split_at_mut_checked(ARCHIVE)?;
    let (mut length, mut count) = (0, 0u32);
    for p in packages.iter().flatten() {
        let place = body.get_mut(length..length + p.0.len().next_multiple_of(4))?;
        let (record, gap) = place.split_at_mut(p.0.len());
        record.copy_from_slice(p.0);
        gap.fill(0);
        length += place.len();
        count += 1;
    }
    let mut record = [0; Floors::RECORD];
    let floor_bytes = floors.record(&mut record, id, version);
    body.get_mut(length..length + floor_bytes)?.copy_from_slice(record.get(..floor_bytes)?);
    length += floor_bytes;
    for (at, value) in [VCT1, length as u32, count, crc32(&body[..length])].into_iter().enumerate() {
        header[at * 4..at * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
    Some(ARCHIVE + length)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAY: Board = Board { moto: false, wlan_loader: true, bluetooth: true, touch_assets: None };
    const DIGEST: [u8; 32] = [7; 32];
    const PURE: Board = Board { moto: true, wlan_loader: false, bluetooth: true, touch_assets: Some(&DIGEST) };

    /// A record with this header; `signed` stands for its signature.
    fn record(id: u32, abi: u32, code: u32, image: &[u8], version: u32) -> Vec<u8> {
        let mut p: Vec<u8> = [VPK2, abi | ARCH, id, code, image.len() as u32, crc32(image)].iter().flat_map(|w| w.to_le_bytes()).collect();
        p.extend(image);
        p.extend([0, 1, version, 0].iter().flat_map(|w: &u32| w.to_le_bytes()));
        p.extend([9; 64]);
        p
    }
    fn simple(id: u32, version: u32) -> Vec<u8> {
        record(id, if id == RUNTIME { 2 } else { 1 }, 0x1000, &vec![id as u8; 4099], version)
    }
    fn signed(p: &[u8]) -> bool {
        p[p.len() - 64..] == [9; 64]
    }
    fn good(p: &[u8], board: &Board) -> bool {
        check(p, board, &mut signed).is_some()
    }
    fn archive(packages: &[Vec<u8>], floors: &[u8]) -> Vec<u8> {
        let mut body: Vec<u8> = vec![];
        for p in packages {
            body.extend(p);
            body.resize(body.len().next_multiple_of(4), 0);
        }
        body.extend(floors);
        let mut c: Vec<u8> = [VCT1, body.len() as u32, packages.len() as u32, crc32(&body)].iter().flat_map(|w| w.to_le_bytes()).collect();
        c.extend(body);
        c
    }
    const LEAST: [u32; 4] = [LAUNCHER, RUNTIME, TOUCH, DISPLAY];
    fn starts(ids: &[u32], board: &Board) -> bool {
        let all: Vec<_> = ids.iter().map(|&id| simple(id, 1)).collect();
        parse(&archive(&all, &[]), true, board, &mut Floors::new(), &mut signed).is_some()
    }

    #[test]
    fn a_package_must_have_the_shape_of_its_component() {
        assert!(good(&simple(AUDIO, 1), &PLAY));
        // The whole record, and no more of it than there is.
        for cut in [0, 23, 24, 103, simple(AUDIO, 1).len() - 1] {
            assert!(!good(&simple(AUDIO, 1)[..cut], &PLAY), "{cut} bytes");
        }
        let mut long = simple(AUDIO, 1);
        long.extend([1, 2, 3]);
        assert_eq!(check(&long, &PLAY, &mut signed).unwrap().bytes().len(), long.len() - 3);
        // Every byte of the image, the signature and the header counts; but for the padding (14, 15),
        // of which other amounts are good too. The signature covers that.
        for at in (0..14).chain([16, 17, 18, 19, 20, 21, 22, 23, 24, 4122, 4139]) {
            let mut p = simple(AUDIO, 1);
            p[at] ^= 0x80;
            assert!(!good(&p, &PLAY), "byte {at}");
        }
        for (id, known) in [(0, false), (PACKAGES, false), (16, false), (USB_DIAG, false), (GPU, true), (32, false), (u32::MAX, false)] {
            assert_eq!(good(&simple(id, 1), &PLAY), known, "{id}");
        }
        assert!(good(&simple(USB_DIAG, 1), &PURE));
        for (id, abi, on_play, on_pure) in [(RUNTIME, 1, false, false), (AUDIO, 2, false, false), (AUDIO, 0, false, false), (RADIO, 3, false, true), (RADIO, 4, false, true), (RADIO, 5, true, false), (RADIO, 7, false, true), (RADIO, 8, true, false), (AUDIO, 5, false, false), (AUDIO, 7, false, false)] {
            let p = record(id, abi, 0x1000, &[1; 5000], 1);
            assert_eq!((good(&p, &PLAY), good(&p, &PURE)), (on_play, on_pure), "component {id}, ABI {abi}");
        }
        // 32-bit packages had no architecture in their ABI word.
        let mut old = simple(AUDIO, 1);
        old[7] = 0;
        assert!(!good(&old, &PLAY));
    }

    #[test]
    fn a_package_must_fit_its_window() {
        let sized = |id, bytes: usize, padding: u32, blank: u32| record(id, 1, 0x1000 | padding << 20 | blank, &vec![1; bytes], 1);
        for (id, bytes) in [(LAUNCHER, 0x3e000), (OPEN_RT, 0xc0000), (GPU, 0x80000), (STORAGE, 0x80000)] {
            assert_eq!(window(id) as usize, bytes);
            assert!(good(&sized(id, bytes, 0, 0), &PLAY));
            assert!(!good(&sized(id, bytes + 1, 0, 0), &PLAY));
            assert!(!good(&sized(id, bytes, 8, 0), &PLAY), "the padding counts");
            assert!(!good(&sized(id, bytes, 0, 1), &PLAY), "blank pages count");
            assert!(good(&sized(id, bytes - 4096, 0, 1), &PLAY));
        }
        assert_eq!(window(RUNTIME), 0x38000);
        // The packager (package_format.py `package_window`) lets them fill as much.
        let packager = std::fs::read(std::env::var("VPK_FIXTURES").expect("VPK_FIXTURES") + "/windows.bin").unwrap();
        for id in 1..TOTAL as u32 {
            assert_eq!(window(id), word(&packager, id as usize * 4), "component {id}");
        }
        // Its code is whole pages, and the zeros left out come in eights.
        assert!(good(&sized(GPU, 4096 - 64, 64, 0), &PLAY));
        assert!(!good(&sized(GPU, 4096 - 64, 56, 0), &PLAY));
        assert!(!good(&sized(GPU, 4096 - 4, 4, 0), &PLAY));
        assert!(!good(&record(GPU, 1, 0, &[1; 4096], 1), &PLAY));
        // Sizes from the header alone never overflow.
        for size in [u32::MAX, u32::MAX - 103, 1 << 31] {
            let mut p = simple(GPU, 1);
            p[16..20].copy_from_slice(&size.to_le_bytes());
            assert!(!good(&p, &PLAY));
        }
    }

    #[test]
    fn a_workers_app_ends_in_its_name() {
        let app = |name: &[u8; 16]| {
            let mut image = vec![3; 4096];
            image.extend(b"APP1");
            image.extend(name);
            record(12, 1, 0x1000, &image, 1)
        };
        let p = app(b"MOON-LANDER 2\0\0\0");
        assert_eq!(&check(&p, &PLAY, &mut signed).unwrap().title(), b"MOON-LANDER 2\0\0\0");
        assert!(good(&app(b"SIXTEEN LETTERS1"), &PLAY));
        for bad in [b"\0OON\0\0\0\0\0\0\0\0\0\0\0\0", b"MOON\0X\0\0\0\0\0\0\0\0\0\0", b"moon\0\0\0\0\0\0\0\0\0\0\0\0", b"MO/ON\0\0\0\0\0\0\0\0\0\0\0"] {
            assert!(!good(&app(bad), &PLAY));
        }
        assert!(!good(&simple(12, 1), &PLAY), "no name at all");
        let system = simple(PROCMGR, 1);
        assert_eq!(&check(&system, &PLAY, &mut signed).unwrap().title(), b"PROCESS MANAGER\0");
    }

    #[test]
    fn touch_goes_with_the_firmware_of_the_boot_image() {
        let with = |digest: [u8; 32], code| {
            let mut image = vec![1; 4096];
            image.extend(digest);
            record(TOUCH, 6, code, &image, 1)
        };
        assert!(good(&with(DIGEST, 0x1000), &PURE));
        assert!(!good(&with([8; 32], 0x1000), &PURE));
        assert!(!good(&with(DIGEST, 0x1001), &PURE));
        assert!(!good(&with(DIGEST, 0x1000), &Board { touch_assets: None, ..PURE }));
        assert!(!good(&with(DIGEST, 0x1000), &PLAY));
        // Its digest is not part of its code.
        let mut code = vec![7; 4096];
        code[0] = 1;
        assert!(!good(&record(TOUCH, 6, 0x1000, &code, 1), &PURE));
        assert!(!good(&record(TOUCH, 6, 0x1000 | 4064 << 20, &[7; 32], 1), &PURE));
    }

    #[test]
    fn a_catalog_has_every_component_that_others_need() {
        assert!(starts(&LEAST, &PLAY));
        for missing in LEAST {
            assert!(!starts(&LEAST.into_iter().filter(|&id| id != missing).collect::<Vec<_>>(), &PLAY));
        }
        assert!(!starts(&LEAST, &PURE));
        assert!(starts(&[&LEAST[..], &[STORAGE, RADIO, POWER]].concat(), &PURE));
        let open = [&LEAST[..], &[OPEN_RT, SENTINEL, PROCMGR, NET, BT, FILES]].concat();
        assert!(starts(&open, &PLAY));
        for missing in &open[5..] {
            let rest: Vec<u32> = open.iter().copied().filter(|id| id != missing).collect();
            assert!(!starts(&rest, &PLAY), "without {missing}");
            assert_eq!(starts(&rest, &Board { bluetooth: false, ..PLAY }), *missing == BT);
        }
        assert!(!starts(&[&LEAST[..], &[DISPLAY]].concat(), &PLAY), "one of each");
    }

    #[test]
    fn a_damaged_catalog_is_refused_whole() {
        let all: Vec<_> = LEAST.iter().map(|&id| simple(id, 1)).collect();
        let whole = archive(&all, &[]);
        let takes = |c: &[u8]| parse(c, true, &PLAY, &mut Floors::new(), &mut signed).is_some();
        assert!(takes(&whole));
        for cut in (0..20).chain([whole.len() - 1]) {
            assert!(!takes(&whole[..cut]), "{cut} bytes");
        }
        for at in (0..16).chain([16, 5000, whole.len() - 1]) {
            let mut c = whole.clone();
            c[at] ^= 1;
            assert!(!takes(&c), "byte {at}");
        }
        // A count that says more or fewer than there are, with a good checksum.
        for count in [3u32, 5, 32, u32::MAX] {
            let mut c = whole.clone();
            c[8..12].copy_from_slice(&count.to_le_bytes());
            assert!(!takes(&c), "{count} packages");
        }
    }

    #[test]
    fn no_catalog_brings_an_older_version_back() {
        let of = |version| -> Vec<_> { LEAST.iter().map(|&id| simple(id, if id == DISPLAY { version } else { 1 })).collect() };
        let mut floors = Floors::new();
        assert!(parse(&archive(&of(5), &[]), true, &PLAY, &mut floors, &mut signed).is_some());
        for (version, boots) in [(4, false), (5, true), (6, true)] {
            assert_eq!(parse(&archive(&of(version), &[]), false, &PLAY, &mut floors, &mut signed).is_some(), boots, "{version}");
        }
        // Its own floor record holds for it too, and only an installed one may have one.
        let record = |version: u32| [u32::from_le_bytes(*b"VFL1"), 1, DISPLAY, version].iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
        for (floor, boots) in [(6, true), (7, false)] {
            assert_eq!(parse(&archive(&of(6), &record(floor)), false, &PLAY, &mut floors, &mut signed).is_some(), boots, "{floor}");
        }
        assert!(parse(&archive(&of(6), &record(6)), true, &PLAY, &mut Floors::new(), &mut signed).is_none());
        assert!(parse(&archive(&of(6), &[1, 2, 3, 4]), false, &PLAY, &mut floors, &mut signed).is_none());
    }

    /// What `update` stored, run as the supervisor runs it.
    struct Phone {
        catalog: Vec<u8>,
        floors: Floors,
        trial: Trial,
        room: usize,
    }
    impl Phone {
        fn new(ids: &[u32]) -> Self {
            let catalog = archive(&ids.iter().map(|&id| simple(id, 2)).collect::<Vec<_>>(), &[]);
            let mut floors = Floors::new();
            assert!(parse(&catalog, true, &PLAY, &mut floors, &mut signed).is_some());
            Phone { catalog, floors, trial: Trial::new(), room: 1 << 20 }
        }
        fn update(&mut self, id: u32, new: Option<&[u8]>, stores: bool) -> bool {
            let now = parse(&self.catalog, false, &PLAY, &mut self.floors, &mut signed).unwrap();
            let (mut out, mut stored) = (vec![0xee; self.room], None);
            let done = update(&now.packages, id, new, &PLAY, &self.floors, &mut self.trial, &mut signed, &mut out, &mut |c| {
                stored = stores.then(|| c.to_vec());
                stores
            });
            assert_eq!(done, self.trial.on() && stored.is_some());
            if let Some(c) = stored {
                self.catalog = c;
                let next = parse(&self.catalog, false, &PLAY, &mut self.floors, &mut signed).expect("a catalog that starts");
                next.begin(&mut self.floors);
            }
            done
        }
        fn runs(&mut self, id: u32) -> u32 {
            parse(&self.catalog, false, &PLAY, &mut self.floors, &mut signed).unwrap().packages[id as usize].map_or(0, |p| p.version())
        }
        fn healthy(&mut self) {
            self.trial.healthy();
            self.floors.confirm();
        }
    }

    #[test]
    fn a_package_is_installed_replaced_and_removed() {
        let mut phone = Phone::new(&LEAST);
        assert!(phone.update(AUDIO, Some(&simple(AUDIO, 3)), true));
        assert_eq!((phone.runs(AUDIO), phone.runs(DISPLAY)), (3, 2));
        // Nothing more until it has proven itself.
        assert!(!phone.update(GPU, Some(&simple(GPU, 1)), true));
        assert!(!phone.update(AUDIO, None, true));
        phone.healthy();
        // Never an older one, not even after it is gone.
        assert!(!phone.update(AUDIO, Some(&simple(AUDIO, 2)), true));
        assert!(phone.update(AUDIO, None, true));
        assert_eq!(phone.runs(AUDIO), 0);
        phone.healthy();
        assert!(!phone.update(AUDIO, None, true), "it is gone");
        assert!(!phone.update(AUDIO, Some(&simple(AUDIO, 2)), true));
        phone.floors = Floors::new();
        assert!(phone.update(AUDIO, Some(&simple(AUDIO, 3)), true));
    }

    #[test]
    fn an_update_that_cannot_be_leaves_everything_as_it_is() {
        let mut phone = Phone::new(&[&LEAST[..], &[OPEN_RT, SENTINEL, PROCMGR, NET, BT, FILES, AUDIO]].concat());
        let before = phone.catalog.clone();
        for id in LEAST.into_iter().chain([SENTINEL, PROCMGR, NET, BT, FILES, GPU, PACKAGES, USB_DIAG, 0, 32, u32::MAX]) {
            assert!(!phone.update(id, None, true), "{id} is removed");
        }
        assert!(!phone.update(AUDIO, Some(&simple(GPU, 3)), true), "another component's package");
        assert!(!Phone::new(&LEAST).update(OPEN_RT, Some(&simple(OPEN_RT, 3)), true), "an Open Runtime without a Sentinel");
        assert!(!phone.update(AUDIO, Some(&[]), true), "nothing in the inbox");
        let mut unsigned = simple(AUDIO, 3);
        *unsigned.last_mut().unwrap() = 0;
        assert!(!phone.update(AUDIO, Some(&unsigned), true));
        assert!(!phone.update(AUDIO, Some(&simple(AUDIO, 3)), false), "the disk refused");
        // The same catalog with a floor record behind it does not fit into its own size.
        for room in [0, 15, 16, 4000, before.len(), before.len() + 15] {
            phone.room = room;
            assert!(!phone.update(AUDIO, Some(&simple(AUDIO, 3)), true), "{room} bytes");
        }
        assert!(!phone.trial.on() && phone.catalog == before);
        phone.room = before.len() + 16;
        assert!(phone.update(AUDIO, Some(&simple(AUDIO, 3)), true));
    }
}
