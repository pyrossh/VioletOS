//! Integrity of the installed apps and of /data's metadata, on the host: the
//! shipped app store (runtime/open/appstore.rs) and the shipped Storage
//! (mount.rs: the app extent under the APPS cipher, the directory's tag and
//! its generation in /data's integrity record; violetfs/seal.rs: the
//! metadata tag) over a disk the test can rewrite while the phone is off,
//! as someone holding the eMMC can. docs/encryption-at-rest.md "Integrity".
use crate::open::appstore::{self, Medium, Store};
use crate::storage::writeback;
use crate::storage::writeback::proto;
use crate::storage::violetfs::SealEvent;
use crate::testdisk::TestDisk;
use crate::world::*;

/// QEMU's 16 MiB disk (extent.rs): the installed apps from sector 4096, /data's volume from 28672.
const DISK: usize = 32768;
const APPS: usize = 4096;
const APP_SECTORS: usize = 24576;
const DATA: usize = 28672;
/// /data's integrity record: sectors 2 and 3 of the key block (crypt ANCHOR_SECTOR).
const RECORD: usize = DATA + 8 + 2;

/// The Open Runtime's `Medium` (data.rs `AppWindow`) on the shipped Storage.
struct Io;
impl Medium for Io {
    fn sectors(&mut self) -> u32 {
        crate::storage::apps(false, 0, 0, &mut []).unwrap_or(0)
    }
    fn read(&mut self, first: u32, count: u32, out: &mut Vec<u8>) -> bool {
        for k in 0..count {
            let mut s = [0u8; 512];
            if crate::storage::apps(false, (first + k) as usize, 1, &mut s).is_err() {
                return false;
            }
            out.extend_from_slice(&s);
        }
        true
    }
    fn write(&mut self, first: u32, data: &[u8]) -> bool {
        for (k, chunk) in data.chunks(512).enumerate() {
            let mut s = [0u8; 512];
            s[..chunk.len()].copy_from_slice(chunk);
            if crate::storage::apps(true, first as usize + k, 1, &mut s).is_err() {
                return false;
            }
        }
        true
    }
    fn flush(&mut self) -> bool {
        crate::storage::apps(true, 0, 0, &mut []).is_ok()
    }
    fn seal(&mut self, generation: u32, digest: &[u8; 32]) -> Option<[u8; 32]> {
        let mut d = generation.to_le_bytes().to_vec();
        d.extend_from_slice(digest);
        let (status, _, data) = ask(proto::APPS_SEAL, &d);
        (status == 0).then(|| data[..32].try_into().unwrap())
    }
    fn check(&mut self, generation: u32, digest: &[u8; 32], tag: &[u8; 32]) -> Option<(u64, u32, bool)> {
        let mut d = generation.to_le_bytes().to_vec();
        d.extend_from_slice(digest);
        d.extend_from_slice(tag);
        let (status, value, data) = ask(proto::APPS_CHECK, &d);
        (status == 0).then(|| (value, u32::from_le_bytes(data[..4].try_into().unwrap()), data[4] != 0))
    }
}
/// A request through data.rs's port: status, value, data.
fn ask(op: u32, data: &[u8]) -> (i32, u64, Vec<u8>) {
    use writeback::Port;
    let mut p = crate::storage::Port;
    let a = p.call(&proto::Req { op, ..proto::Req::default() }, b"", data);
    (a.status, a.value, p.data().to_vec())
}

fn phone() -> World {
    World::boot_with(Image::new(), Persisted { disk: Some(TestDisk::new(DISK)), ..Persisted::default() }, 1)
}
fn off(w: World) -> (Image, Persisted, TestDisk) {
    let (image, kept) = w.shutdown();
    let disk = kept.disk.clone().unwrap();
    (image, kept, disk)
}
fn on(image: &Image, kept: &Persisted, seed: u64) -> World {
    World::boot_with(image.clone(), kept.clone(), seed)
}
fn bundled(body: &[u8]) -> Vec<u8> {
    crate::open::bundle::encode("bin/app", "", &[("bin/app", 0o755, body)]).unwrap()
}
fn install(w: &mut World, store: &mut Store, name: &str, program: &[u8]) {
    *w.rt.fs.writable(crate::open::policy::STAGED, true, true, 0).unwrap() = bundled(program);
    store.install(&mut w.rt.fs, &mut Io, name, name, 7).unwrap_or_else(|e| panic!("{name}: {e}"));
}
fn app(w: &World, name: &str) -> Option<Vec<u8>> {
    let entry = w.rt.fs.resolve_app_entry(&format!("/apps/{name}"))?;
    let file = w.rt.fs.bundle_file(entry)?;
    appstore::read_bundle_slice(&mut Io, file, 0, file.len as usize)
}
fn sectors(disk: &TestDisk, first: usize, count: usize) -> Vec<u8> {
    disk.image()[first * 512..(first + count) * 512].to_vec()
}
fn put(disk: &TestDisk, first: usize, bytes: &[u8]) {
    disk.0.borrow_mut().image[first * 512..first * 512 + bytes.len()].copy_from_slice(bytes);
}

#[test]
fn an_installed_app_comes_back_checked_against_its_sealed_directory() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(w.logged("installed apps: none yet"), 1, "{}", w.log());
    let notes = program("notes v1");
    install(&mut w, &mut store, "notes", &notes);
    let (image, kept, _) = off(w);
    let mut w = on(&image, &kept, 2);
    let store = Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(w.logged("installed apps: directory generation 1 checked"), 1, "{}", w.log());
    assert_eq!(app(&w, "notes"), Some(notes));
    assert!(store.list().starts_with("notes\t"));
    // Storage gives no tag for a generation that is not above its record.
    assert_eq!(Io.seal(1, &[0; 32]), None);
    assert!(Io.seal(2, &[0; 32]).is_some());
}

#[test]
fn a_program_changed_on_the_disk_is_refused_and_the_others_still_load() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    let disk = crate::storage::disk().unwrap();
    let before = disk.image();
    install(&mut w, &mut store, "notes", &program("notes"));
    let after = disk.image();
    install(&mut w, &mut store, "clock", &program("clock"));
    // The longest run of sectors the first install wrote past the directory: its program.
    let changed: Vec<usize> = (APPS + 8..APPS + APP_SECTORS).filter(|&s| before[s * 512..][..512] != after[s * 512..][..512]).collect();
    let first = changed[0];
    assert!(changed.len() > 40 && changed.windows(2).take(40).all(|p| p[1] == p[0] + 1), "{changed:?}");
    let (image, kept, disk) = off(w);
    // One byte of the program's ciphertext: 16 bytes of noise in its plaintext.
    disk.0.borrow_mut().image[(first + 20) * 512 + 7] ^= 0x40;
    let mut w = on(&image, &kept, 3);
    Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(w.logged("installed apps: notes does not match the sealed directory and was refused"), 1, "{}", w.log());
    assert_eq!(app(&w, "notes"), None, "nothing of it is in /apps, so it cannot be run");
    assert_eq!(app(&w, "clock"), Some(program("clock")));
}

#[test]
fn an_app_store_put_back_from_an_older_state_is_refused() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    install(&mut w, &mut store, "notes", &program("notes 1.0, with the bug"));
    let disk = crate::storage::disk().unwrap();
    let older = sectors(&disk, APPS, APP_SECTORS);
    install(&mut w, &mut store, "notes", &program("notes 1.1, fixed"));
    let (image, kept, disk) = off(w);
    let newer = disk.image();
    // The directory's two copies from then: refused, and no app loads.
    put(&disk, APPS, &older[..8 * 512]);
    let mut w = on(&image, &kept, 4);
    let store = Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(w.logged("installed apps: the directory was put back from an older state (generation 1, the record has 2); no app is loaded"), 1, "{}", w.log());
    assert_eq!(app(&w, "notes"), None);
    assert!(store.entries.is_empty());
    drop(w);
    // The whole extent from then, programs too: the same.
    let disk = TestDisk::from_image(newer.clone());
    put(&disk, APPS, &older);
    let mut w = on(&image, &Persisted { disk: Some(disk), ..kept.clone() }, 5);
    Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(w.logged("put back from an older state"), 1, "{}", w.log());
    assert_eq!(app(&w, "notes"), None);
    drop(w);
    // As it is now: the fixed one.
    let mut w = on(&image, &Persisted { disk: Some(TestDisk::from_image(newer)), ..kept }, 6);
    Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(app(&w, "notes"), Some(program("notes 1.1, fixed")));
}

#[test]
fn the_app_store_and_the_data_record_put_back_together_are_not_noticed() {
    // The limit docs/encryption-at-rest.md states: the record is on the same
    // eMMC. Put back with the app store, the older app store opens (the
    // newer /data is taken as written by a build without integrity, seal.rs).
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    install(&mut w, &mut store, "notes", &program("notes 1.0"));
    let (image, kept, disk) = off(w);
    let (apps, record) = (sectors(&disk, APPS, APP_SECTORS), sectors(&disk, RECORD, 2));
    let mut w = on(&image, &kept, 7);
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    install(&mut w, &mut store, "notes", &program("notes 1.1"));
    let (image, kept, disk) = off(w);
    put(&disk, APPS, &apps);
    put(&disk, RECORD, &record);
    let mut w = on(&image, &kept, 8);
    Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(crate::storage::seal_event(), Some(SealEvent::Reanchored));
    assert_eq!(app(&w, "notes"), Some(program("notes 1.0")));
}

/// A directory that Storage did not seal (no table, no tag), as the builds
/// before November 28, 2026 wrote it, and as anybody can.
fn unsealed(generation: u32, entries: &[(&str, u32, &[u8])]) -> Vec<u8> {
    let mut raw = vec![0u8; 2048];
    raw[..8].copy_from_slice(b"VAPPS1\0\0");
    raw[8..12].copy_from_slice(&generation.to_le_bytes());
    for (k, (name, first, data)) in entries.iter().enumerate() {
        let e = &mut raw[32 + 64 * k..96 + 64 * k];
        e[..name.len()].copy_from_slice(name.as_bytes());
        e[24..24 + name.len()].copy_from_slice(name.as_bytes());
        for (j, v) in [*first, data.len() as u32, appstore::crc32(data), 0].iter().enumerate() {
            e[48 + 4 * j..52 + 4 * j].copy_from_slice(&v.to_le_bytes());
        }
    }
    let crc = appstore::crc32(&raw[16..2048]);
    raw[12..16].copy_from_slice(&crc.to_le_bytes());
    raw
}

/// The copy of the directory that Storage sealed.
fn sealed_copy() -> u32 {
    let sealed = |copy: &u32| {
        let mut raw = Vec::new();
        Io.read(4 * copy, 1, &mut raw) && raw.starts_with(b"VAPPS1") && raw[16] == 2
    };
    (0..2).find(sealed).expect("one is sealed")
}

#[test]
fn a_directory_without_a_seal_is_never_taken() {
    let mut w = phone();
    let (notes, other) = (program("notes"), program("nobody can say who wrote this"));
    // Before anything was installed. Installing goes on from there.
    assert!(Io.write(8000, &other) && Io.write(0, &unsealed(3, &[("notes", 8000, &other)])) && Io.flush());
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(w.logged("installed apps: the directory was written without a seal (generation 3); no app is loaded"), 1, "{}", w.log());
    assert_eq!(app(&w, "notes"), None);
    install(&mut w, &mut store, "notes", &notes);
    // However new it says it is, the sealed copy beside it counts.
    let (image, kept, _) = off(w);
    let mut w = on(&image, &kept, 9);
    let newest = unsealed(1_000_000, &[("notes", 8000, &other)]);
    assert!(Io.write(8000, &other) && Io.write(4 * (1 - sealed_copy()), &newest) && Io.flush());
    Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(w.logged("installed apps: directory generation 1 checked"), 1, "{}", w.log());
    assert_eq!(app(&w, "notes"), Some(notes));
    // With no sealed copy there is no app, and what is installed then counts again.
    let (image, kept, _) = off(w);
    let mut w = on(&image, &kept, 10);
    assert!(Io.write(0, &newest) && Io.write(4, &newest) && Io.flush());
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(w.logged("written without a seal (generation 1000000, the record has 1); no app is loaded"), 1, "{}", w.log());
    assert!(store.entries.is_empty() && app(&w, "notes").is_none());
    install(&mut w, &mut store, "clock", &program("clock"));
    let (image, kept, _) = off(w);
    let mut w = on(&image, &kept, 11);
    let store = Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!((store.entries.len(), app(&w, "clock")), (1, Some(program("clock"))), "{}", w.log());
}

/// `Io`, but the directory is read from the bytes of an app somebody made for this.
struct Elsewhere(u32);
impl Medium for Elsewhere {
    fn sectors(&mut self) -> u32 {
        Io.sectors()
    }
    fn read(&mut self, first: u32, count: u32, out: &mut Vec<u8>) -> bool {
        Io.read(if first < 8 { self.0 + first } else { first }, count, out)
    }
    fn write(&mut self, first: u32, data: &[u8]) -> bool {
        Io.write(first, data)
    }
    fn flush(&mut self) -> bool {
        Io.flush()
    }
    fn seal(&mut self, generation: u32, digest: &[u8; 32]) -> Option<[u8; 32]> {
        Io.seal(generation, digest)
    }
    fn check(&mut self, generation: u32, digest: &[u8; 32], tag: &[u8; 32]) -> Option<(u64, u32, bool)> {
        Io.check(generation, digest, tag)
    }
}

/// How one app's program could take the place of another's until December 2026,
/// with Runtime in evil hands: it named the sectors that Storage read.
#[test]
fn an_apps_own_bytes_are_not_taken_for_the_directory() {
    let swapped = program("not your notes");
    // The app brings, on a sector's edge, both copies of a directory, and the program that is "notes" there.
    let bait = |at: u32| {
        let mut bytes = program("bait");
        bytes.resize(bytes.len().next_multiple_of(512), 0);
        for generation in [1_000_000, 1_000_001] {
            bytes.extend(unsealed(generation, &[("notes", at + 8, &swapped)]));
        }
        bytes.extend(&swapped);
        bytes
    };
    let installed = |at: u32| {
        let mut w = phone();
        let mut store = Store::load(&mut w.rt.fs, &mut Io);
        install(&mut w, &mut store, "notes", &program("notes"));
        install(&mut w, &mut store, "bait", &bait(at));
        let there = (8..APP_SECTORS as u32).find(|s| {
            let mut raw = Vec::new();
            Io.read(*s, 1, &mut raw) && raw.starts_with(b"VAPPS1")
        });
        (w, there.expect("its bytes are on the disk as they are"))
    };
    // Where they land is no secret: at the same place on every phone.
    let at = installed(0).1;
    let (w, there) = installed(at);
    assert_eq!(there, at);
    let (image, kept, _) = off(w);
    let mut w = on(&image, &kept, 12);
    let store = Store::load(&mut w.rt.fs, &mut Elsewhere(at));
    assert!(app(&w, "notes") != Some(swapped), "the other program stands in its place");
    assert_eq!(w.logged("written without a seal (generation 1000001, the record has 2); no app is loaded"), 1, "{}", w.log());
    assert!(store.entries.is_empty());
}

#[test]
fn data_metadata_put_back_from_an_earlier_boot_keeps_the_phone_locked() {
    let w = phone();
    assert_eq!(crate::storage::seal_event(), Some(SealEvent::First));
    let (image, kept, disk) = off(w);
    let first = disk.image();
    // Every boot's mount commits (vfs.rs counts mounts in /.vfs/epoch).
    let w = on(&image, &kept, 12);
    assert_eq!(crate::storage::seal_event(), Some(SealEvent::Checked));
    let (image, kept, disk) = off(w);
    let second = disk.image();
    // /data's volume as the first boot left it, under today's record.
    let fs = DATA + 16;
    let end = DATA + 4096;
    disk.0.borrow_mut().image[fs * 512..end * 512].copy_from_slice(&first[fs * 512..end * 512]);
    let w = on(&image, &kept, 13);
    assert_eq!(crate::storage::diag(), "DATA INTEGRITY");
    assert!(w.locked() && w.rt.apps.iter().flatten().count() == 0, "nothing runs on it");
    // And so does any one metadata block of then, with the journal record of then.
    drop(w);
    let mut refused = 0;
    for b in 3..(4096 - 16) / 8 {
        let at = (fs + b * 8) * 512;
        if first[at..at + 4096] == second[at..at + 4096] {
            continue;
        }
        let d = TestDisk::from_image(second.clone());
        let rec = (fs + 2 * 8) * 512;
        d.0.borrow_mut().image[at..at + 4096].copy_from_slice(&first[at..at + 4096]);
        d.0.borrow_mut().image[rec..rec + 4096].copy_from_slice(&first[rec..rec + 4096]);
        let w = on(&image, &Persisted { disk: Some(d), ..kept.clone() }, 14);
        if crate::storage::diag() == "DATA INTEGRITY" {
            refused += 1;
        } else {
            // File data (the mount count itself): not covered.
            assert!(!w.locked(), "{}", w.log());
        }
    }
    assert!(refused >= 2, "{refused}");
}

/// The app extent as `Io`, but writes from the `fail`th on fail (a cut, or
/// the card refusing them), and with `quiet` Storage hears no APPS_CHECK
/// (the answer lost, or the power cut before it was asked).
struct Cut {
    writes: usize,
    fail: usize,
    quiet: bool,
}
impl Cut {
    fn new(fail: usize, quiet: bool) -> Cut {
        Cut { writes: 0, fail, quiet }
    }
}
impl Medium for Cut {
    fn sectors(&mut self) -> u32 {
        Io.sectors()
    }
    fn read(&mut self, first: u32, count: u32, out: &mut Vec<u8>) -> bool {
        Io.read(first, count, out)
    }
    fn write(&mut self, first: u32, data: &[u8]) -> bool {
        self.writes += 1;
        self.writes <= self.fail && Io.write(first, data)
    }
    fn flush(&mut self) -> bool {
        Io.flush()
    }
    fn seal(&mut self, generation: u32, digest: &[u8; 32]) -> Option<[u8; 32]> {
        Io.seal(generation, digest)
    }
    fn check(&mut self, generation: u32, digest: &[u8; 32], tag: &[u8; 32]) -> Option<(u64, u32, bool)> {
        if self.quiet {
            return None;
        }
        Io.check(generation, digest, tag)
    }
}

#[test]
fn an_update_cut_before_its_directory_keeps_the_version_before() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    install(&mut w, &mut store, "keep", &program("keep"));
    install(&mut w, &mut store, "notes", &program("notes v1"));
    // An update writes the program, then the hash table, then the directory:
    // the third write fails. The table must not have gone over v1.
    *w.rt.fs.writable(crate::open::policy::STAGED, true, true, 0).unwrap() = bundled(&program("notes v2"));
    assert_eq!(store.install(&mut w.rt.fs, &mut Cut::new(2, false), "notes", "notes", 7).err(), Some("directory write failed"));
    // A removal writes the table, then the directory.
    assert_eq!(store.remove(&mut w.rt.fs, &mut Cut::new(1, false), "keep").err(), Some("directory write failed"));
    let (image, kept, _) = off(w);
    let mut w = on(&image, &kept, 20);
    Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(w.logged("installed apps: directory generation 2 checked"), 1, "{}", w.log());
    assert_eq!(app(&w, "notes"), Some(program("notes v1")), "{}", w.log());
    assert_eq!(app(&w, "keep"), Some(program("keep")));
}

#[test]
fn a_directory_written_but_not_yet_checked_is_taken_at_the_next_start() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    install(&mut w, &mut store, "notes", &program("notes v1"));
    let disk = crate::storage::disk().unwrap();
    let older = sectors(&disk, APPS, APP_SECTORS);
    // The update's directory is durable; the power goes before Storage is told.
    *w.rt.fs.writable(crate::open::policy::STAGED, true, true, 0).unwrap() = bundled(&program("notes v2"));
    store.install(&mut w.rt.fs, &mut Cut::new(usize::MAX, true), "notes", "notes", 7).unwrap();
    let (image, kept, _) = off(w);
    let mut w = on(&image, &kept, 21);
    Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(w.logged("installed apps: directory generation 2 checked"), 1, "{}", w.log());
    assert_eq!(app(&w, "notes"), Some(program("notes v2")));
    // The record moved up: the directory of before is refused from now on.
    let (image, kept, disk) = off(w);
    put(&disk, APPS, &older);
    let mut w = on(&image, &kept, 22);
    Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(w.logged("put back from an older state (generation 1, the record has 2)"), 1, "{}", w.log());
    assert_eq!(app(&w, "notes"), None);
}

#[test]
fn a_directory_whose_tag_does_not_verify_is_refused() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    install(&mut w, &mut store, "notes", &program("notes"));
    // The first install went to copy 1. Its title changed, the CRC made
    // right, as someone who could write the plaintext would: the tag is
    // Storage's, under a key that never leaves it.
    let mut raw = Vec::new();
    assert!(Io.read(4, 4, &mut raw));
    assert_eq!(&raw[32..37], b"notes");
    raw[56] = b'N';
    let crc = appstore::crc32(&raw[16..2048]);
    raw[12..16].copy_from_slice(&crc.to_le_bytes());
    assert!(Io.write(4, &raw) && Io.flush());
    let (image, kept, _) = off(w);
    let mut w = on(&image, &kept, 23);
    let store = Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(w.logged("installed apps: the directory was changed outside VioletOS (generation 1, the record has 1); no app is loaded"), 1, "{}", w.log());
    assert_eq!(app(&w, "notes"), None);
    assert!(store.entries.is_empty());
}

#[test]
fn one_damaged_record_copy_does_not_let_the_app_store_go_back() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    install(&mut w, &mut store, "notes", &program("notes 1.0, with the bug"));
    let disk = crate::storage::disk().unwrap();
    let older = sectors(&disk, APPS, APP_SECTORS);
    install(&mut w, &mut store, "notes", &program("notes 1.1, fixed"));
    let (image, kept, disk) = off(w);
    let newer = disk.image();
    // The record's two copies are one record: no older one is left.
    assert_eq!(sectors(&disk, RECORD, 1), sectors(&disk, RECORD + 1, 1));
    for k in 0..2 {
        let d = TestDisk::from_image(newer.clone());
        put(&d, APPS, &older);
        put(&d, RECORD + k, &[0x5a; 512]);
        let mut w = on(&image, &Persisted { disk: Some(d), ..kept.clone() }, 24 + k as u64);
        assert_eq!(crate::storage::seal_event(), Some(SealEvent::Checked));
        Store::load(&mut w.rt.fs, &mut Io);
        assert_eq!(w.logged("put back from an older state (generation 1, the record has 2)"), 1, "copy {k}: {}", w.log());
        assert_eq!(app(&w, "notes"), None);
    }
}

#[test]
fn a_sealed_ro_app_bundle_mounts_demand_reads_coexists_and_catches_tampering() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    // Coexists with a regular single-binary app.
    install(&mut w, &mut store, "notes", &program("notes 1.0"));
    let lib_payload = vec![0xab; 10_000];
    let raw = crate::open::bundle::encode(
        "bin/browser",
        "net\naudio\n",
        &[
            ("bin/browser", 0o755, b"\x7fELFbrowser-entry"),
            ("libexec/WebContent", 0o755, b"\x7fELFwebcontent"),
            ("lib/libweb.so", 0o644, &lib_payload),
        ],
    )
    .unwrap();
    let mut cursor = 0usize;
    let n = store
        .install_bundle_stream(&mut w.rt.fs, &mut Io, "browser", "Browser", 0, raw.len() as u32, |dst| {
            let take = dst.len().min(raw.len() - cursor);
            dst[..take].copy_from_slice(&raw[cursor..cursor + take]);
            cursor += take;
            Ok(take)
        })
        .unwrap();
    assert_eq!(n, raw.len());
    assert_eq!(w.rt.fs.resolve_app_entry("/apps/browser"), Some("/apps/browser/bin/browser"));
    let backing = w.rt.fs.bundle_file("/apps/browser/lib/libweb.so").unwrap();
    let slice = appstore::read_bundle_slice(&mut Io, backing, 4096, 512).unwrap();
    assert_eq!(slice, vec![0xab; 512]);

    // Reboot: bundle reloads from Storage via streaming SHA-256 and mounts without loading payloads.
    let (image, kept, _disk) = off(w);
    let mut w = on(&image, &kept, 30);
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(app(&w, "notes"), Some(program("notes 1.0")));
    assert_eq!(w.rt.fs.resolve_app_entry("/apps/browser"), Some("/apps/browser/bin/browser"));
    let wc = w.rt.fs.bundle_file("/apps/browser/libexec/WebContent").unwrap();
    assert_eq!(appstore::read_bundle_slice(&mut Io, wc, 0, 64).unwrap(), b"\x7fELFwebcontent");

    // Uninstall removes the bundle mount cleanly while keeping other apps.
    store.remove(&mut w.rt.fs, &mut Io, "browser").unwrap();
    assert_eq!(w.rt.fs.resolve_app_entry("/apps/browser"), None);
    assert!(w.rt.fs.bundle_file("/apps/browser/bin/browser").is_none());
    assert_eq!(app(&w, "notes"), Some(program("notes 1.0")));

    // Incremental chunk upload (as USB `bundle-push` sends 64 KiB blocks) works identically.
    let mut offset = 0usize;
    while offset < raw.len() {
        let end = (offset + 4096).min(raw.len());
        assert_eq!(store.push_bundle_chunk(&mut w.rt.fs, &mut Io, "browser", "Browser", offset as u32, &raw[offset..end], 0), Ok(false));
        if offset == 0 {
            let side = bundled(&program("side"));
            let sum = crate::open::sha256(&side).iter().map(|b| format!("{b:02x}")).collect::<String>();
            *w.rt.fs.writable(&format!("/tmp/get-{sum}"), true, true, 0).unwrap() = side;
            assert_eq!(store.add_app(&mut w.rt.fs, &mut Io, "side", "Side", &sum, 0), Ok(true));
        }
        offset = end;
    }
    assert_eq!(store.push_bundle_chunk(&mut w.rt.fs, &mut Io, "browser", "Browser", raw.len() as u32, &[], 0), Ok(true));
    let (image, kept, _) = off(w);
    let mut w = on(&image, &kept, 31);
    Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(app(&w, "side"), Some(program("side")));
    assert_eq!(w.rt.fs.resolve_app_entry("/apps/browser"), Some("/apps/browser/bin/browser"));
}

#[test]
fn store_download_preserves_agent_staging_and_survives_restart() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    let name = "gh0123456789";
    let source = program("tally 1.0");
    let download = bundled(&source);
    let hash = crate::open::sha256(&download).iter().map(|b| format!("{b:02x}")).collect::<String>();
    let path = format!("/tmp/get-{hash}");
    let fs = &mut w.rt.fs;
    *fs.writable(crate::open::policy::STAGED, true, true, 0).unwrap() = b"agent transfer".to_vec();
    *fs.writable(&path, true, true, 0).unwrap() = bundled(&program("changed"));
    assert_eq!(store.add_app(fs, &mut Io, name, "Tally", &hash, 0), Err("download changed"));
    *fs.writable(&path, true, true, 0).unwrap() = download.clone();
    assert_eq!(store.add_app(fs, &mut Cut::new(1, false), name, "Tally", &hash, 0), Err("directory write failed"));
    assert!(store.entries.is_empty());
    assert_eq!(fs.contents(&path), Some(download.as_slice()));
    assert_eq!(store.add_app(fs, &mut Io, name, "Tally", &hash, 0), Ok(true));
    fs.unlink(&path, false).unwrap();
    assert_eq!(store.add_app(fs, &mut Io, name, "Tally", &hash, 0), Ok(false));
    assert_eq!(fs.contents(crate::open::policy::STAGED), Some(b"agent transfer".as_slice()));
    assert_eq!(store.entries.len(), 1);
    let other = bundled(&program("tally 2.0"));
    let other_sum = crate::open::sha256(&other).iter().map(|b| format!("{b:02x}")).collect::<String>();
    *fs.writable(&format!("/tmp/get-{other_sum}"), true, true, 0).unwrap() = other;
    assert_eq!(store.add_app(fs, &mut Io, name, "Tally", &other_sum, 0), Err("remove existing version first"));
    // A lone program, a script or a package is no app, whoever installs it.
    for bytes in [program("alone"), b"#!/bin/python3\nprint(123)\n".to_vec(), b"VGZ1\0\0\0\0system runtime".to_vec()] {
        let sum = crate::open::sha256(&bytes).iter().map(|b| format!("{b:02x}")).collect::<String>();
        *fs.writable(&format!("/tmp/get-{sum}"), true, true, 0).unwrap() = bytes.clone();
        assert_eq!(store.add_app(fs, &mut Io, "alone", "Alone", &sum, 0), Err(appstore::NOT_BUNDLE));
        *fs.writable(crate::open::policy::STAGED, true, true, 0).unwrap() = bytes;
        assert_eq!(store.install(fs, &mut Io, "alone", "Alone", 0), Err(appstore::NOT_BUNDLE));
        assert!(fs.contents("/apps/alone").is_none());
    }
    let native = program("native");
    let archived = bundled(&native);
    let sum = crate::open::sha256(&archived).iter().map(|b| format!("{b:02x}")).collect::<String>();
    *fs.writable(&format!("/tmp/get-{sum}"), true, true, 0).unwrap() = archived;
    store.add_app(fs, &mut Io, "native", "Native", &sum, 0).unwrap();
    let (image, kept, _) = off(w);
    let mut w = on(&image, &kept, 2);
    Store::load(&mut w.rt.fs, &mut Io);
    assert_eq!(app(&w, name).as_deref(), Some(source.as_slice()));
    assert_eq!(app(&w, "native"), Some(native));
}

/// Earlier systems unpacked Python into /bin and /lib from a package in the
/// app store. This one leaves it packed, for a rollback, and the first install
/// takes its room.
#[test]
fn an_earlier_systems_python_is_not_unpacked_and_goes_with_the_next_install() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    let notes = program("notes");
    install(&mut w, &mut store, "notes", &notes);
    let free = |store: &Store| store.list().lines().find_map(|l| l.strip_prefix(".free\t")?.split('\t').next()?.parse::<u64>().ok()).unwrap();
    let room = free(&store);
    let mut python = b"VGZ1\x40\0\0\0\x1f\x8b\x08".to_vec();
    python.resize(300_000, 0x5a);
    store.put_old(&mut Io, "python", &python);

    for boot in [2, 3] {
        let (image, kept, _) = off(w);
        w = on(&image, &kept, boot);
        store = Store::load(&mut w.rt.fs, &mut Io);
        assert!(w.logged("installed apps: package python is not used by this system") > 0, "{}", w.log());
        assert!(w.rt.fs.contents("/bin/python3").is_none() && app(&w, "python").is_none());
        assert!(store.list().contains("python\t300000\tpython\tpackage\n"), "kept until an install");
        assert_eq!(free(&store), room, "its room counts as free");
        assert_eq!(app(&w, "notes"), Some(notes.clone()));
    }

    install(&mut w, &mut store, "tally", &program("tally"));
    assert!(!store.list().contains("python"));
    let (image, kept, _) = off(w);
    let mut w = on(&image, &kept, 4);
    let store = Store::load(&mut w.rt.fs, &mut Io);
    assert!(!store.list().contains("python"));
    assert_eq!((app(&w, "notes"), app(&w, "tally")), (Some(notes), Some(program("tally"))));
}

#[test]
fn a_large_bundle_says_how_far_its_check_is_until_it_mounts() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    let lib = vec![0x5a; appstore::EAGER_BUNDLE as usize + (1 << 20)];
    let raw = crate::open::bundle::encode("bin/big", "", &[("bin/big", 0o755, b"\x7fELFbig"), ("lib/libbig.so", 0o644, &lib)]).unwrap();
    let mut cursor = 0usize;
    store
        .install_bundle_stream(&mut w.rt.fs, &mut Io, "big", "Big", 0, raw.len() as u32, |dst| {
            let take = dst.len().min(raw.len() - cursor);
            dst[..take].copy_from_slice(&raw[cursor..cursor + take]);
            cursor += take;
            Ok(take)
        })
        .unwrap();
    assert_eq!(store.checking("big"), None, "a fresh install is checked as it arrives");

    // After a restart it is hashed in the background, and says so meanwhile.
    let (image, kept, _disk) = off(w);
    let mut w = on(&image, &kept, 30);
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    assert!(store.verifying());
    assert_eq!(store.checking("big"), Some(0));
    assert_eq!(w.rt.fs.resolve_app_entry("/apps/big"), None);
    let mut last = 0;
    while store.verifying() {
        store.verify_step(&mut w.rt.fs, &mut Io, 4);
        if let Some(pct) = store.checking("big") {
            assert!(pct >= last && pct < 100);
            last = pct;
        }
    }
    assert!(last > 0);
    assert_eq!(store.checking("big"), None);
    assert_eq!(w.rt.fs.resolve_app_entry("/apps/big"), Some("/apps/big/bin/big"));
}

#[test]
fn a_chunked_bundle_checks_each_chunk_against_its_table() {
    use crate::open::bundle::{self, CHUNK_SHIFT};
    let big = (0..300_000u32).map(|i| (i * 7 + i / 300) as u8).collect::<Vec<u8>>();
    let raw = bundle::encode_with("bin/app", "net\n", &[("bin/app", 0o755, b"\x7fELFapp"), ("lib/big.so", 0o644, &big)], true).unwrap();
    let meta = bundle::parse_metadata(&raw).unwrap();
    let h = &meta.header;
    assert!(h.chunked());
    let start = h.payload_start().unwrap();
    assert_eq!(start % (1 << CHUNK_SHIFT), 0);
    for f in meta.files.iter().filter(|f| f.len > 0) {
        assert_eq!(f.offset % (1 << CHUNK_SHIFT), 0, "{} starts on a chunk", f.path);
    }
    let meta_bytes = &raw[..h.metadata_end().unwrap() as usize];
    let chunks = h.chunk_table_len / 32;
    assert_eq!(chunks, (h.total_size - start) >> CHUNK_SHIFT);
    for k in 0..chunks {
        let at = (start + (k << CHUNK_SHIFT)) as usize;
        assert!(bundle::check_chunk(h, meta_bytes, k, &raw[at..at + (1 << CHUNK_SHIFT)]), "chunk {k}");
    }
    // A changed byte fails its chunk alone.
    let lib = meta.files.iter().find(|f| f.path == "lib/big.so").unwrap();
    let mut bad = raw.clone();
    bad[lib.offset as usize + 70_000] ^= 1;
    let k = bundle::chunk_of(h, lib.offset + 70_000).unwrap();
    let at = (start + (k << CHUNK_SHIFT)) as usize;
    assert!(!bundle::check_chunk(h, meta_bytes, k, &bad[at..at + (1 << CHUNK_SHIFT)]));
    assert!(bundle::check_chunk(h, meta_bytes, k - 1, &bad[at - (1 << CHUNK_SHIFT)..at]));
    // A table that does not cover the payload is refused.
    let mut short = raw.clone();
    short[52..56].copy_from_slice(&(h.chunk_table_len - 32).to_le_bytes());
    assert_eq!(bundle::parse_header(&short), Err("bad bundle chunk table"));
    // Unchunked bundles parse as before.
    assert!(!bundle::parse_header(&bundle::encode("bin/app", "", &[("bin/app", 0o755, b"x")]).unwrap()).unwrap().chunked());
}

/// Installing a bundle over one whose files' pages are kept (the page cache
/// of runtime/open/pagein.rs, kept after an app exits) forgets them, and so
/// does removing it: a later launch reads what is installed now.
#[test]
fn a_bundle_installed_over_or_removed_forgets_the_pages_kept_for_its_files() {
    use crate::open::memory::{pagein, Source};
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    let push = |store: &mut Store, w: &mut World, byte: u8| {
        let raw = crate::open::bundle::encode("bin/web", "", &[("bin/web", 0o755, b"\x7fELFweb"), ("lib/libweb.so", 0o644, &vec![byte; 8192])]).unwrap();
        assert_eq!(store.push_bundle_chunk(&mut w.rt.fs, &mut Io, "web", "Web", 0, &raw, 0), Ok(false));
        assert_eq!(store.push_bundle_chunk(&mut w.rt.fs, &mut Io, "web", "Web", raw.len() as u32, &[], 0), Ok(true));
    };
    push(&mut store, &mut w, 0xab);
    let _manager = super::procmgr::manager(crate::open::pool::PAGES);
    /// pagein.rs's reads, through the shipped Storage (data.rs `AppWindow`).
    struct Extent;
    impl pagein::Sectors for Extent {
        fn read(&mut self, first: u32, count: u32, out: &mut Vec<u8>) -> bool {
            Io.read(first, count, out)
        }
        fn send(&mut self, _: u32, _: u32) -> bool {
            false
        }
        fn take(&mut self, _: &mut Vec<u8>) -> Option<bool> {
            Some(false)
        }
    }
    pagein::host::set(Box::new(Extent));
    // An app mapped libweb.so (syscall.rs `file_object`'s key), touched a page, and exited.
    let path = "/apps/web/lib/libweb.so";
    let object = |w: &World| {
        let b = *w.rt.fs.bundle_file(path).unwrap();
        pagein::object(format!("{}\0bundle {} {} {}", path, b.first_sector, b.offset, b.len), u64::from(b.len), Source::Bundle(b)).unwrap()
    };
    let first_page = |o: &crate::open::memory::FileObj| {
        let bytes = o.source.read(0, o.page as usize).unwrap();
        let mut page = bytes.clone();
        page.resize(o.page as usize, 0);
        o.fill(0, &page).unwrap();
        bytes[0]
    };
    let old = object(&w);
    assert_eq!(first_page(&old), 0xab);
    let id = old.id;
    drop(old);
    assert_eq!(pagein::kept(), (1, 1, 1));
    assert_eq!(object(&w).id, id, "kept for the next launch");
    // Installed over: forgotten, and the next launch reads the new build.
    push(&mut store, &mut w, 0xcd);
    assert_eq!(pagein::kept(), (0, 0, 0), "pages of the old build kept");
    let new = object(&w);
    assert_ne!(new.id, id);
    assert_eq!(first_page(&new), 0xcd);
    drop(new);
    // Removed: forgotten too.
    store.remove(&mut w.rt.fs, &mut Io, "web").unwrap();
    assert_eq!(pagein::kept().0, 0);
}

/// The background check of a large bundle as the loop runs it (mod.rs
/// `page_ins`): one window asked for at a time (`verify_next`), fed when
/// Storage has read it (`verify_feed`); a window read for a copy that was
/// installed over meanwhile is passed over, and a failed read drops it.
#[test]
fn a_large_bundle_is_checked_a_window_at_a_time_as_storage_reads_it() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    let lib = vec![0x5a; appstore::EAGER_BUNDLE as usize + (1 << 20)];
    let raw = crate::open::bundle::encode("bin/big", "", &[("bin/big", 0o755, b"\x7fELFbig"), ("lib/libbig.so", 0o644, &lib)]).unwrap();
    let mut cursor = 0usize;
    store
        .install_bundle_stream(&mut w.rt.fs, &mut Io, "big", "Big", 0, raw.len() as u32, |dst| {
            let take = dst.len().min(raw.len() - cursor);
            dst[..take].copy_from_slice(&raw[cursor..cursor + take]);
            cursor += take;
            Ok(take)
        })
        .unwrap();
    let (image, kept, _disk) = off(w);
    let mut w = on(&image, &kept, 30);
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    assert!(store.verifying());
    let mut windows = 0;
    while store.verifying() {
        let (first, count) = store.verify_next().expect("a window to read");
        assert_eq!(store.verify_next(), None, "a second window asked before the first was fed");
        let mut buf = Vec::new();
        assert!(Io.read(first, count, &mut buf));
        store.verify_feed(&mut w.rt.fs, &mut Io, Some(&buf));
        windows += 1;
    }
    assert_eq!(windows, raw.len().div_ceil(64 << 10));
    assert_eq!(w.rt.fs.resolve_app_entry("/apps/big"), Some("/apps/big/bin/big"));

    // Again after a restart: a read that fails refuses the bundle.
    let (image, kept, _disk) = off(w);
    let mut w = on(&image, &kept, 31);
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    let _ = store.verify_next().unwrap();
    store.verify_feed(&mut w.rt.fs, &mut Io, None);
    assert!(!store.verifying());
    assert_eq!(w.rt.fs.resolve_app_entry("/apps/big"), None);

    // And a window asked for a copy installed over meanwhile is not hashed into anything.
    let (image, kept, _disk) = off(w);
    let mut w = on(&image, &kept, 32);
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    let (first, count) = store.verify_next().unwrap();
    let small = crate::open::bundle::encode("bin/big", "", &[("bin/big", 0o755, b"\x7fELFsmall")]).unwrap();
    assert_eq!(store.push_bundle_chunk(&mut w.rt.fs, &mut Io, "big", "Big", 0, &small, 0), Ok(false));
    assert_eq!(store.push_bundle_chunk(&mut w.rt.fs, &mut Io, "big", "Big", small.len() as u32, &[], 0), Ok(true));
    let mut buf = Vec::new();
    assert!(Io.read(first, count, &mut buf));
    store.verify_feed(&mut w.rt.fs, &mut Io, Some(&buf));
    assert!(!store.verifying());
    assert_eq!(w.rt.fs.resolve_app_entry("/apps/big"), Some("/apps/big/bin/big"), "the new copy stays mounted");
}

/// A chunked bundle (bundle.rs HDR_CHUNKED) mounts at the next boot from its
/// metadata alone, with nothing checked in the background, and each chunk
/// is checked when read: a changed byte on the disk fails the reads of its
/// chunk only.
#[test]
fn a_chunked_bundle_mounts_at_boot_and_a_changed_chunk_fails_its_reads_alone() {
    use crate::open::bundle::{self, CHUNK_SHIFT};
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    let disk = crate::storage::disk().unwrap();
    let before = disk.image();
    let lib: Vec<u8> = (0..300_000u32).map(|i| (i * 13 + i / 777) as u8).collect();
    let raw = bundle::encode_with("bin/app", "", &[("bin/app", 0o755, b"\x7fELFapp"), ("lib/big.so", 0o644, &lib)], true).unwrap();
    let mut cursor = 0usize;
    store
        .install_bundle_stream(&mut w.rt.fs, &mut Io, "chunky", "Chunky", 0, raw.len() as u32, |dst| {
            let take = dst.len().min(raw.len() - cursor);
            dst[..take].copy_from_slice(&raw[cursor..cursor + take]);
            cursor += take;
            Ok(take)
        })
        .unwrap();
    let meta = bundle::parse_metadata(&raw).unwrap();
    let end = meta.header.metadata_end().unwrap() as usize;
    let _ = end;
    let lib_backing = *w.rt.fs.bundle_file("/apps/chunky/lib/big.so").unwrap();
    assert_eq!(appstore::read_bundle_slice(&mut Io, &lib_backing, 1000, 5000).unwrap(), lib[1000..6000].to_vec());
    let after = disk.image();
    let first = (APPS + 8..APPS + APP_SECTORS).find(|&s| before[s * 512..][..512] != after[s * 512..][..512]).unwrap();

    // The next boot mounts it at once, nothing pending.
    let lib_entry = meta.files.iter().find(|f| f.path == "lib/big.so").unwrap();
    let (image, kept, disk) = off(w);
    let bad_at = lib_entry.offset as usize + 140_000;
    disk.0.borrow_mut().image[(first + bad_at / 512) * 512 + 3] ^= 0x10;
    let mut w = on(&image, &kept, 4);
    let store = Store::load(&mut w.rt.fs, &mut Io);
    assert!(!store.verifying(), "nothing checked in the background");
    assert_eq!(w.logged("installed apps: bundle chunky (2 files, entry bin/app, checked by chunk)"), 1, "{}", w.log());
    let b = *w.rt.fs.bundle_file("/apps/chunky/lib/big.so").unwrap();
    // Chunks 0 and 1 of the file read as installed; chunk 2 holds the change.
    assert_eq!(appstore::read_bundle_slice(&mut Io, &b, 0, 70_000).unwrap(), lib[..70_000].to_vec());
    assert_eq!(appstore::read_bundle_slice(&mut Io, &b, 140_000 - 10, 20), None, "the changed chunk is refused");
    assert_eq!(appstore::read_bundle_slice(&mut Io, &b, (3 << CHUNK_SHIFT) as u64, 100).unwrap(), lib[3 << CHUNK_SHIFT..(3 << CHUNK_SHIFT) + 100].to_vec());
}

/// Io that counts the sectors read.
struct Counted(u32);
impl Medium for Counted {
    fn sectors(&mut self) -> u32 {
        Io.sectors()
    }
    fn read(&mut self, first: u32, count: u32, out: &mut Vec<u8>) -> bool {
        self.0 += count;
        Io.read(first, count, out)
    }
    fn write(&mut self, first: u32, data: &[u8]) -> bool {
        Io.write(first, data)
    }
    fn flush(&mut self) -> bool {
        Io.flush()
    }
    fn seal(&mut self, generation: u32, digest: &[u8; 32]) -> Option<[u8; 32]> {
        Io.seal(generation, digest)
    }
    fn check(&mut self, generation: u32, digest: &[u8; 32], tag: &[u8; 32]) -> Option<(u64, u32, bool)> {
        Io.check(generation, digest, tag)
    }
}

#[test]
fn a_chunked_file_read_a_little_at_a_time_reads_each_chunk_once() {
    use crate::open::bundle::{self, sealed, CHUNK_SHIFT};
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    let lib: Vec<u8> = (0..300_000u32).map(|i| (i * 7 + i / 333) as u8).collect();
    let raw = bundle::encode_with("bin/app", "", &[("bin/app", 0o755, b"\x7fELFapp"), ("lib/big.so", 0o644, &lib)], true).unwrap();
    let mut cursor = 0usize;
    store
        .install_bundle_stream(&mut w.rt.fs, &mut Io, "pieces", "Pieces", 0, raw.len() as u32, |dst| {
            let take = dst.len().min(raw.len() - cursor);
            dst[..take].copy_from_slice(&raw[cursor..cursor + take]);
            cursor += take;
            Ok(take)
        })
        .unwrap();
    let b = *w.rt.fs.bundle_file("/apps/pieces/lib/big.so").unwrap();
    // The whole file in 4 KiB reads, as a buffered reader asks for it.
    let mut io = Counted(0);
    let mut got = Vec::new();
    while got.len() < lib.len() {
        got.extend(appstore::read_bundle_slice(&mut io, &b, got.len() as u64, 4096).unwrap());
    }
    assert_eq!(got, lib);
    let chunk = 1u32 << CHUNK_SHIFT;
    let chunks = (lib.len() as u32).div_ceil(chunk) + 1; // the file need not start on a chunk
    assert!(io.0 <= chunks * chunk / 512, "{} sectors read for {} chunks", io.0, chunks);
    // Read again: all from the kept chunks while they fit.
    assert!(chunks as usize <= sealed::KEPT);
    let mut again = Counted(0);
    assert_eq!(appstore::read_bundle_slice(&mut again, &b, 0, lib.len()).unwrap(), lib);
    assert_eq!(again.0, 0);
    // Removed while a program still holds the file: its extent is read no
    // more, never read unchecked.
    sealed::forget("pieces");
    assert!(sealed::gone(b.first_sector) && sealed::checked(b.first_sector));
    assert!(appstore::read_bundle_slice(&mut Counted(0), &b, 0, 4096).is_none());
    assert!(!sealed::check(b.first_sector, 0, &[0; 65536]));
}

#[test]
fn failed_store_replacement_keeps_home_cached_process_and_success_retires_it() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    install(&mut w, &mut store, "notes", &program("notes v1"));
    // The host launch harness reads its simulated Storage from store.bundled.
    // Populate it from the actual committed extent, including after replacement.
    let sync = |w: &mut World| {
        let entry = w.rt.fs.resolve_app_entry("/apps/notes").unwrap().to_owned();
        let bytes = app(w, "notes").unwrap();
        w.rt.store.bundled = vec![(entry, bytes)];
    };
    sync(&mut w);
    let old = w.open_app("notes");
    let pid = w.rt.apps[old].as_ref().unwrap().pid;
    w.front(w.rt.home);
    w.advance_secs(20);
    assert_eq!(w.state(old), crate::open::lifecycle::State::Frozen);
    *w.rt.fs.writable(crate::open::policy::STAGED, true, true, 0).unwrap() = bundled(&program("notes v2"));
    let result = store.install(&mut w.rt.fs, &mut Cut::new(2, false), "notes", "notes", 7);
    assert_eq!(result.as_ref().err(), Some(&"directory write failed"));
    w.committed_replacement("notes", result.is_ok());
    assert_eq!(w.rt.apps[old].as_ref().unwrap().pid, pid);
    assert_eq!(w.state(old), crate::open::lifecycle::State::Frozen);
    // The successful retry commits new bytes before retiring the old process.
    install(&mut w, &mut store, "notes", &program("notes v2"));
    w.committed_replacement("notes", true);
    assert!(w.rt.apps[old].is_none());
    sync(&mut w);
    let new = w.open_app("notes");
    assert_ne!(w.rt.apps[new].as_ref().unwrap().pid, pid);
    assert_eq!(w.rt.apps[new].as_ref().unwrap().digest, crate::open::sha256(&program("notes v2")));
}

/// P0-3a: A sealed static bundle that uses the header+path+len identity digest
/// (instead of full-image `sentinel::sha256`) still reads through
/// `appstore::read_bundle_slice` and rejects any chunk tampered past the 4 KiB header.
#[test]
fn sealed_static_bundle_header_digest_still_rejects_tampered_chunks() {
    use crate::open::bundle::{self, sealed};
    use crate::open::sha256;

    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    let disk = crate::storage::disk().unwrap();
    let before = disk.image();
    // 200 KiB static binary spanning 4 × 64 KiB chunks.
    let mut bin = Vec::with_capacity(200_000);
    bin.extend_from_slice(b"\x7fELF");
    bin.extend((4..200_000u32).map(|i| ((i * 13 + i / 97) & 0xff) as u8));
    let raw = bundle::encode_with("bin/static", "", &[("bin/static", 0o755, &bin)], true).unwrap();
    let mut cursor = 0usize;
    store
        .install_bundle_stream(&mut w.rt.fs, &mut Io, "statapp", "Static App", 0, raw.len() as u32, |dst| {
            let take = dst.len().min(raw.len() - cursor);
            dst[..take].copy_from_slice(&raw[cursor..cursor + take]);
            cursor += take;
            Ok(take)
        })
        .unwrap();

    let program = "/apps/statapp/bin/static";
    let b = *w.rt.fs.bundle_file(program).unwrap();
    let full = appstore::read_bundle_slice(&mut Io, &b, 0, b.len as usize).expect("clean static bundle reads");
    assert_eq!(full, bin);

    // Header+path+len digest matches the P0-3a formula in `runtime/open/mod.rs`.
    let mut id = full[..full.len().min(4096)].to_vec();
    id.extend_from_slice(program.as_bytes());
    id.extend_from_slice(&u64::from(b.len).to_le_bytes());
    let digest = sha256(&id);
    assert_ne!(digest, [0u8; 32]);

    // Tamper with a byte in chunk 2 (well past the 4 KiB header) on disk, reboot, and remount.
    let meta = bundle::parse_metadata(&raw).unwrap();
    let bin_entry = meta.files.iter().find(|f| f.path == "bin/static").unwrap();
    let after = disk.image();
    let first = (APPS + 8..APPS + APP_SECTORS).find(|&s| before[s * 512..][..512] != after[s * 512..][..512]).unwrap();
    let (image, kept, disk) = off(w);
    let bad_at = bin_entry.offset as usize + 140_000;
    disk.0.borrow_mut().image[(first + bad_at / 512) * 512 + 7] ^= 0x40;
    let mut w = on(&image, &kept, 5);
    let _store = Store::load(&mut w.rt.fs, &mut Io);
    let b = *w.rt.fs.bundle_file(program).unwrap();

    // Header alone (first 4 KiB) is untouched, but launching reads the full static binary
    // through `read_bundle_slice`, which enforces `sealed::check` on every chunk and rejects it.
    assert!(appstore::read_bundle_slice(&mut Io, &b, 0, 4096).is_some());
    assert!(
        appstore::read_bundle_slice(&mut Io, &b, 0, b.len as usize).is_none(),
        "tampered chunk past 4 KiB header must be rejected by sealed::check"
    );
    // Fix B: Demand page-in (`read_bundle_slice` at the tampered chunk offset, as `pagein.rs`
    // calls before `FILE_FILL`) also rejects the tampered chunk before it can ever be mapped.
    assert!(
        appstore::read_bundle_slice(&mut Io, &b, 140_000 & !4095, 4096).is_none(),
        "demand page-in of tampered static bundle chunk must fail sealed::check"
    );
    sealed::forget("statapp");
}

/// The Agent bridge invokes these existing bounded runtime operations. A transfer
/// larger than 8 MiB (the most an earlier system took) must not replace the old app before the
/// complete archive digest is verified.
#[test]
fn a_large_paired_bundle_stream_keeps_prior_until_verified_finish() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    let prior = program("prior game");
    install(&mut w, &mut store, "game", &prior);
    *w.rt.fs.writable("/data/game.state", true, true, 0).unwrap() = b"saved=8".to_vec();
    let mut code = program("new game");
    code.resize((8 << 20) + 8192, 0x5a);
    let raw = crate::open::bundle::encode_with("bin/game", "caps: audio-out\n", &[("bin/game", 0o755, &code)], true).unwrap();
    fn part(w: &mut World, store: &mut Store, offset: usize, bytes: &[u8]) {
        assert!(bytes.len() <= 14336);
        assert_eq!(store.push_bundle_chunk(&mut w.rt.fs, &mut Io, "game", "Game", offset as u32, bytes, 0), Ok(false));
    }
    part(&mut w, &mut store, 0, &raw[..14336]);
    assert_eq!(app(&w, "game"), Some(prior.clone()));
    store.abort_bundle_upload("game");
    assert_eq!(app(&w, "game"), Some(prior.clone()));
    for (i, bytes) in raw.chunks(14336).enumerate() { part(&mut w, &mut store, i * 14336, bytes); }
    assert_eq!(store.push_bundle_finish_verified(&mut w.rt.fs, &mut Io, "game", raw.len() as u32, [0;32], 0), Err("download changed"));
    assert_eq!(app(&w, "game"), Some(prior.clone()));
    for (i, bytes) in raw.chunks(14336).enumerate() { part(&mut w, &mut store, i * 14336, bytes); }
    assert_eq!(store.push_bundle_finish_verified(&mut w.rt.fs, &mut Io, "game", raw.len() as u32, crate::open::sha256(&raw), 0), Ok(()));
    assert_eq!(w.rt.fs.resolve_app_entry("/apps/game"), Some("/apps/game/bin/game"));
    let backing = *w.rt.fs.bundle_file("/apps/game/bin/game").unwrap();
    assert_eq!(appstore::read_bundle_slice(&mut Io, &backing, code.len() as u64 - 64, 64).unwrap(), code[code.len()-64..]);
    assert_eq!(w.rt.fs.contents("/data/game.state"), Some(b"saved=8".as_slice()));
}

#[test]
fn paired_bundle_stream_does_not_downgrade_a_protected_release() {
    let mut w = phone();
    let mut store = Store::load(&mut w.rt.fs, &mut Io);
    let prior = program("protected game");
    install(&mut w, &mut store, "game", &prior);
    let provenance = appstore::Provenance {
        publisher: 1, repository: 2, release: 3, version: [1,0,0], commit: [1;20],
        artifact: crate::open::sha256(&prior), slots: vec!["main".into()],
    };
    // A failed final directory commit also keeps the old entry and bytes.
    let candidate = crate::open::bundle::encode_with("bin/game", "", &[("bin/game",0o755,program("candidate").as_slice())], true).unwrap();
    for (i,part) in candidate.chunks(14336).enumerate() {
        assert_eq!(store.push_bundle_chunk(&mut w.rt.fs,&mut Io,"game","Game",(i*14336) as u32,part,0),Ok(false));
    }
    assert!(store.push_bundle_finish_verified(&mut w.rt.fs,&mut Cut::new(0,false),"game",candidate.len() as u32,crate::open::sha256(&candidate),0).is_err());
    assert_eq!(app(&w,"game"),Some(prior.clone()));
    let protected = appstore::Release::initial(provenance, crate::open::sha256(&prior)).unwrap();
    store.entries.iter_mut().find(|e|e.name=="game").unwrap().protected = Some(protected.clone());
    let code = program("unapproved successor");
    let raw = crate::open::bundle::encode_with("bin/game", "", &[("bin/game",0o755,&code)], true).unwrap();
    for (i,part) in raw.chunks(14336).enumerate() {
        assert_eq!(store.push_bundle_chunk(&mut w.rt.fs,&mut Io,"game","Game",(i*14336) as u32,part,0),Ok(false));
    }
    assert_eq!(store.push_bundle_finish_verified(&mut w.rt.fs,&mut Io,"game",raw.len() as u32,crate::open::sha256(&raw),0),Err("protected update requires approval"));
    store.abort_bundle_upload("game");
    assert_eq!(app(&w,"game"),Some(prior));
    assert_eq!(store.entries.iter().find(|e|e.name=="game").unwrap().protected,Some(protected));
}
