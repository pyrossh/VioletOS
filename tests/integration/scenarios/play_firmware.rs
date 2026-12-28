//! What the Moto G Play's loader reads from the phone's own partitions (targets/moto-g-play-2024/
//! loader): their tables, their files, and the firmware it lets run.

#[path = "../../../targets/moto-g-play-2024/loader/ext4.rs"]
pub mod ext4;
#[path = "../../../targets/moto-g-play-2024/loader/firmware.rs"]
mod firmware;
#[path = "../../../targets/moto-g-play-2024/wlan/handoff.rs"]
mod handoff;
#[path = "../../../targets/moto-g-play-2024/loader/ipa.rs"]
mod ipa;
#[path = "../../../services/storage/journal.rs"]
mod journal;
#[path = "../../../targets/moto-g-play-2024/loader/lz4.rs"]
mod lz4;
#[path = "../../../targets/moto-g-play-2024/loader/modem_files.rs"]
mod modem_files;
#[path = "../../../targets/moto-g-play-2024/loader/pages.rs"]
mod pages;
#[path = "../../../targets/moto-g-play-2024/loader/partitions.rs"]
pub mod partitions;
#[path = "../../../services/storage/sha256.rs"]
mod sha256;
#[path = "../../../targets/moto-g-play-2024/word.rs"]
mod word;
use word as shared;

use firmware::{load, Bundle, Fault, Loaded, Processor, Wanted, AUDIO, MODEM};
use partitions::{Disk, Partitions};

const BLOCK: usize = 4096;
fn put(d: &mut [u8], at: usize, words: &[u32]) {
    d[at..].chunks_exact_mut(4).zip(words).for_each(|(to, w)| to.copy_from_slice(&w.to_le_bytes()));
}
fn put16(d: &mut [u8], at: usize, v: u16) {
    d[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
fn digest(parts: &[&[u8]]) -> [u8; 32] {
    let mut sum = sha256::Sha256::new();
    parts.iter().for_each(|p| sum.update(p));
    sum.finish()
}

/// How a file lies on the disk.
#[derive(Clone, Copy, PartialEq)]
pub enum Lies {
    Whole,
    /// In two parts, which a block of its own lists.
    Apart,
    /// Its second block was never written, and the third is not there at all.
    Holes,
}
/// An ext4 file system with these files, and the directories they are in.
pub fn files(part: &mut [u8], files: &[(&str, &[u8], Lies)]) {
    const TABLE: usize = 2; // of 256 inodes, 8 blocks
    part.fill(0);
    let blocks = (part.len() / BLOCK) as u32;
    put(part, 1024, &[256, blocks]);
    put(part, 1024 + 0x18, &[2]);
    put(part, 1024 + 0x20, &[blocks, blocks, 256]);
    put16(part, 1024 + 0x38, 0xef53);
    put(part, 1024 + 0x4c, &[1]);
    put16(part, 1024 + 0x58, 128);
    put(part, 1024 + 0x60, &[0x2c2]);
    put16(part, 1024 + 0xfe, 64);
    put(part, BLOCK + 8, &[TABLE as u32]);
    let (mut next, mut inodes) = (TABLE + 8, 11);
    let inode = |part: &mut [u8], number: usize, mode: u16, size: usize, depth: u16, extents: &[[u32; 3]]| {
        let at = TABLE * BLOCK + 128 * (number - 1);
        put16(part, at, mode);
        put(part, at + 4, &[size as u32]);
        put(part, at + 0x20, &[0x8_0000]);
        put(part, at + 0x28, &[0xf30a | (extents.len() as u32) << 16, 4 | (depth as u32) << 16]);
        extents.iter().enumerate().for_each(|(i, e)| put(part, at + 0x34 + 12 * i, e));
    };
    // Each directory by its path, its inode, and what is in it.
    let mut directories = vec![(String::new(), 2usize, vec![(".", 2usize, 2u8), ("..", 2, 2)])];
    for &(path, data, lies) in files {
        let (directory, name) = path.rsplit_once('/').unwrap();
        let mut at = String::new();
        for part in directory.split('/').filter(|p| !p.is_empty()) {
            let up = directories.iter().position(|d| d.0 == at).unwrap();
            at = format!("{at}/{part}");
            if !directories.iter().any(|d| d.0 == at) {
                inodes += 1;
                directories[up].2.push((part, inodes, 2));
                directories.push((at.clone(), inodes, vec![(".", inodes, 2), ("..", directories[up].1, 2)]));
            }
        }
        inodes += 1;
        directories.iter_mut().find(|d| d.0 == at).unwrap().2.push((name, inodes, 1));
        let (first, count) = (next, data.len().div_ceil(BLOCK));
        part[first * BLOCK..][..data.len()].copy_from_slice(data);
        next += count;
        let extent = |from: usize, count: usize| [from as u32, count as u32, (first + from) as u32];
        match lies {
            Lies::Whole => inode(part, inodes, 0x81a4, data.len(), 0, &[extent(0, count)]),
            Lies::Apart => {
                let half = count / 2;
                put(part, next * BLOCK, &[0xf30a | 2 << 16, 340]);
                put(part, next * BLOCK + 12, &extent(0, half));
                put(part, next * BLOCK + 24, &extent(half, count - half));
                inode(part, inodes, 0x81a4, data.len(), 1, &[[0, next as u32, 0]]);
                next += 1;
            }
            Lies::Holes => inode(part, inodes, 0x81a4, data.len(), 0, &[extent(0, 1), [1, 0x8001, 0], extent(3, count - 3)]),
        }
    }
    for (_, number, entries) in directories {
        let mut at = next * BLOCK;
        for (i, (name, number, kind)) in entries.iter().enumerate() {
            let size = if i + 1 == entries.len() { (next + 1) * BLOCK - at } else { (8 + name.len()).next_multiple_of(4) };
            put(part, at, &[*number as u32, size as u32 | (name.len() as u32) << 16 | (*kind as u32) << 24]);
            part[at + 8..][..name.len()].copy_from_slice(name.as_bytes());
            at += size;
        }
        inode(part, number, 0x41ed, BLOCK, 0, &[[0, 1, next as u32]]);
        next += 1;
    }
    assert!(next * BLOCK <= part.len() && inodes < 256);
}

const STARTS: [u8; 16] = [7; 16];
const NOT_STARTED: [u8; 16] = [0xd4, 0x6c, 0x03, 0x77, 0xd5, 0x03, 0xbb, 0x42, 0x8e, 0xd1, 0x37, 0xe5, 0xa8, 0x8b, 0xaa, 0x34];
/// Write the partition table of a unit: a name, its blocks, its type and its marks.
pub fn table(unit: &mut [u8], entries: &[(&str, std::ops::Range<u64>, [u8; 16], u8)]) {
    let (head, list) = unit[BLOCK..].split_at_mut(BLOCK);
    head.fill(0);
    let list = &mut list[..128 * entries.len()];
    for (e, (name, blocks, kind, marks)) in list.chunks_exact_mut(128).zip(entries) {
        e.fill(0);
        e[..16].copy_from_slice(kind);
        e[32..40].copy_from_slice(&blocks.start.to_le_bytes());
        e[40..48].copy_from_slice(&(blocks.end - 1).to_le_bytes());
        e[54] = *marks;
        name.bytes().enumerate().for_each(|(i, c)| e[56 + 2 * i] = c);
    }
    head[..8].copy_from_slice(b"EFI PART");
    put(head, 8, &[0x1_0000, 92]);
    put(head, 40, &[34, 0, 990, 0]);
    put(head, 72, &[2, 0, entries.len() as u32, 128, journal::crc32(list)]);
    let sum = journal::crc32(&head[..92]);
    put(head, 16, &[sum]);
}

/// A processor's firmware: its header, and the files it is made of.
struct Program {
    of: &'static Processor,
    header: Vec<u8>,
    segments: [Vec<u8>; 2],
    digests: [[u8; 32]; 2],
}
fn program(of: &'static Processor, seed: u8, big: bool) -> Program {
    let fill = |bytes: usize, by: usize| (0..bytes).map(|i| seed.wrapping_add((i * by) as u8)).collect::<Vec<u8>>();
    // The big one takes more than one read of the disk. The first in the file is the last in memory.
    let segments = [fill(if big { 140 * BLOCK + 123 } else { 12345 }, 13), fill(3077, 7)];
    let mut header = fill(of.header, 1);
    header[..256].fill(0);
    header[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    put16(&mut header, 18, 164);
    put(&mut header, 28, &[52]);
    put16(&mut header, 42, 32);
    put16(&mut header, 44, 4);
    let sizes = segments.each_ref().map(|s| s.len() as u32);
    put(&mut header, 52, &[0, 0, 0, 0, 1024]);
    put(&mut header, 84, &[0, 0, 0, 0, of.header as u32 - 1024, 0, 0x0220_0000]);
    put(&mut header, 116, &[1, 0, 0, of.base + 0x20_0000, sizes[0], sizes[0] + 4096, 1 << 27 | 5]);
    put(&mut header, 148, &[1, 0, 0, of.base, sizes[1], 0x1_0000, 1 << 27 | 6]);
    let mut p = Program { of, header, segments, digests: [[0; 32]; 2] };
    p.sum();
    p
}
impl Program {
    /// The digests that a manifest has of it.
    fn sum(&mut self) {
        let sizes = self.segments.each_ref().map(|s| s.len() as u32);
        let (size, base) = (self.of.header as u32, self.of.base);
        let mut head = [0; 48];
        head[..4].copy_from_slice(if base == MODEM.base { b"MPSS" } else { b"ADSP" });
        put(&mut head, 4, &[2, 48, size, base, 0x1_0000, 48 + size, sizes[1], base + 0x20_0000, sizes[0] + 4096, 48 + size + sizes[1], sizes[0]]);
        self.digests = [digest(&[&self.header]), digest(&[&head, &self.header, &self.segments[1], &self.segments[0]])];
    }
    fn files(&self, lies: Lies) -> Vec<(String, &[u8], Lies)> {
        let name = self.of.name;
        [
            ("mdt", &self.header[..], Lies::Whole),
            ("b00", &self.header[..1024], Lies::Whole),
            ("b01", &self.header[1024..], Lies::Whole),
            ("b02", &self.segments[0], lies),
            ("b03", &self.segments[1], Lies::Whole),
        ]
        .map(|(end, data, lies)| (format!("/image/{name}.{end}"), data, lies))
        .into()
    }
    /// It is where the processor runs it.
    fn runs_in(&self, memory: &[u8]) -> bool {
        memory.starts_with(&self.segments[1]) && memory[0x20_0000..].starts_with(&self.segments[0])
    }
}
/// A build of Motorola's: what the partition of a slot has.
struct Release {
    modem: Program,
    audio: Program,
    wifi: Vec<u8>,
}
fn release(seed: u8) -> Release {
    let mut wifi: Vec<u8> = (0..128 * 1024 + 516).map(|i: usize| seed ^ (i * 3) as u8).collect();
    wifi[..8192].fill(0);
    wifi[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    put16(&mut wifi, 18, 164);
    put(&mut wifi, 28, &[52]);
    put16(&mut wifi, 42, 32);
    put16(&mut wifi, 44, 3);
    put(&mut wifi, 84, &[0, 0x1000, 0, 0, 0x200, 0, 0x0220_0000]);
    let size = wifi.len() as u32 - 0x2000;
    put(&mut wifi, 116, &[1, 0x2000, 0, 0, size, 0, 5]);
    Release { modem: program(&MODEM, seed, true), audio: program(&AUDIO, seed ^ 0x55, false), wifi }
}
impl Release {
    fn write(&self, part: &mut [u8], lies: Lies, more: &[(&str, &[u8], Lies)]) {
        let programs: Vec<_> = [&self.modem, &self.audio].iter().flat_map(|p| p.files(if p.of.base == MODEM.base { lies } else { Lies::Whole })).collect();
        let mut all = vec![("/image/wlanmdsp.mbn", &self.wifi[..], if lies == Lies::Apart { lies } else { Lies::Whole })];
        all.extend(programs.iter().map(|(path, data, lies)| (path.as_str(), *data, *lies)));
        all.extend(more);
        files(part, &all);
    }
}
fn manifest(releases: &[(&str, &Release)], any: bool) -> Vec<u8> {
    let mut d = b"FGFW\x01\0\0\0".to_vec();
    d.extend([releases.len() as u32, any as u32].iter().flat_map(|v| v.to_le_bytes()));
    for (name, r) in releases {
        let mut e = [0; 184];
        e[..name.len()].copy_from_slice(name.as_bytes());
        for (i, d) in [r.modem.digests[0], r.modem.digests[1], r.audio.digests[0], r.audio.digests[1], digest(&[&r.wifi])].iter().enumerate() {
            e[16 + 32 * i..][..32].copy_from_slice(d);
        }
        put(&mut e, 176, &[r.wifi.len() as u32]);
        d.extend(e);
    }
    d
}

const A: usize = 3;
const B: usize = 5;
const PART: std::ops::Range<u64> = 40..440;
struct Phone {
    units: Vec<Vec<u8>>,
    unreadable: Option<usize>,
    longest: u32,
    said: Vec<(String, u64)>,
    /// What the secure firmware was asked to check: which processor's, and how it starts.
    asked: Vec<(u32, Vec<u8>)>,
    refuses: Option<u32>,
    manifest: Vec<u8>,
    stamp: Vec<u8>,
    wifi: Vec<u8>,
    modem: Vec<u8>,
    audio: Vec<u8>,
    ipa: Option<Vec<u8>>,
    stage: Vec<u8>,
}
impl Disk for Phone {
    fn blocks(&mut self, unit: u32, first: u32, count: u32) -> Option<&[u8]> {
        assert!((1..=ext4::RUN as u32).contains(&count));
        self.longest = self.longest.max(count);
        self.units.get(unit as usize).filter(|_| self.unreadable != Some(unit as usize))?.get(first as usize * BLOCK..(first + count) as usize * BLOCK)
    }
}
impl firmware::Board for Phone {
    fn log(&mut self, what: &str, value: u64) {
        self.said.push((what.into(), value));
    }
    fn prepare(&mut self, of: &Processor, header: &[u8], span: u32) -> bool {
        assert_eq!((header.len(), span % 4096), (of.header, 0));
        assert!(span > 0x20_0000 && of.base + span <= of.end);
        if self.refuses == Some(of.unit) {
            return false;
        }
        self.asked.push((of.unit, header.to_vec()));
        true
    }
}
/// Two releases, the older one in slot A, from which the phone starts.
fn phone() -> (Phone, [Release; 2]) {
    let releases = [release(0x10), release(0x30)];
    let mut p = Phone {
        units: vec![vec![0; 1024 * BLOCK]; 6],
        unreadable: None,
        longest: 0,
        said: Vec::new(),
        asked: Vec::new(),
        refuses: None,
        manifest: manifest(&[("retus-14", &releases[0]), ("retus-21", &releases[1])], false),
        stamp: Vec::new(),
        wifi: vec![0; 512 << 10],
        modem: vec![0x5a; 4 << 20],
        audio: vec![0x5a; 4 << 20],
        ipa: None,
        stage: vec![0; 8 << 20],
    };
    releases[0].write(p.modem_part(A), Lies::Apart, &[]);
    releases[1].write(p.modem_part(B), Lies::Apart, &[]);
    p.slots((STARTS, 0x7f), (NOT_STARTED, 0x3a));
    (p, releases)
}
impl Phone {
    fn slots(&mut self, a: ([u8; 16], u8), b: ([u8; 16], u8)) {
        table(&mut self.units[A], &[("modem_a", PART, a.0, 0), ("boot_a", 500..532, a.0, a.1)]);
        table(&mut self.units[B], &[("modem_b", PART, b.0, 0), ("boot_b", 500..532, b.0, b.1)]);
    }
    fn start_b(&mut self) {
        self.slots((NOT_STARTED, 0x3a), (STARTS, 0x37));
    }
    fn modem_part(&mut self, slot: usize) -> &mut [u8] {
        &mut self.units[slot][PART.start as usize * BLOCK..PART.end as usize * BLOCK]
    }
    /// Change one bit of the first file that has this in it.
    fn damage(&mut self, slot: usize, what: &[u8]) {
        let part = self.modem_part(slot);
        let at = (0..part.len()).step_by(BLOCK).find(|&at| part[at..].starts_with(&what[..256])).unwrap();
        part[at + 77] ^= 0x80;
    }
    fn load(&mut self) -> (Result<Loaded, Fault>, bool) {
        self.asked.clear();
        self.said.clear();
        let take = |v: &mut Vec<u8>| std::mem::take(v);
        let (manifest, stamp, mut ipa) = (take(&mut self.manifest), take(&mut self.stamp), self.ipa.take());
        let [mut wifi, mut modem, mut audio, mut stage] = [&mut self.wifi, &mut self.modem, &mut self.audio, &mut self.stage].map(take);
        let partitions = Partitions::read(self);
        let result = load(
            self,
            &partitions,
            Wanted {
                manifest: &manifest,
                stamp: if stamp.is_empty() { b"none" } else { &stamp },
                wifi: Some(&mut wifi),
                modem: Some(&mut modem),
                audio: Some(&mut audio),
                ipa: ipa.as_deref_mut(),
                stage: &mut stage,
            },
        );
        assert!(stage.iter().all(|&b| b == 0), "nothing of it stays in the memory where it was checked");
        (self.manifest, self.stamp, self.ipa) = (manifest, stamp, ipa);
        (self.wifi, self.modem, self.audio, self.stage) = (wifi, modem, audio, stage);
        result
    }
    fn runs(&self, r: &Release) -> bool {
        let asked = [(MODEM.unit, r.modem.header.clone()), (AUDIO.unit, r.audio.header.clone())];
        self.asked == asked && self.wifi.starts_with(&r.wifi) && r.modem.runs_in(&self.modem) && r.audio.runs_in(&self.audio)
    }
    fn untouched(&self) -> bool {
        self.asked.is_empty() && self.wifi.iter().all(|&b| b == 0) && self.modem.iter().chain(&self.audio).all(|&b| b == 0x5a)
    }
}

#[test]
fn the_slot_the_phone_starts_from_gives_the_firmware() {
    let (mut p, [old, new]) = phone();
    let r = p.load().0.unwrap();
    assert!(p.runs(&old));
    assert_eq!((r.unit, r.entry, &r.label, r.any, r.other_slot, r.wifi), (3, Some(0), b"retus-14\0\0\0\0\0\0\0\0", false, false, old.wifi.len() as u32));
    assert_eq!((r.audio_segments, r.ipa), (2, 0));
    let start = |d: [u8; 32]| u32::from_be_bytes(d[..4].try_into().unwrap());
    assert_eq!(r.digests, [start(old.modem.digests[0]), start(old.modem.digests[1]), start(digest(&[&old.wifi]))]);
    assert_eq!(p.longest, ext4::RUN as u32);
    // What lies between the parts, and what a part has beyond its file.
    assert!(p.modem[0x1_0000..0x20_0000].iter().all(|&b| b == 0x5a));
    assert!(p.modem[3077..0x1_0000].iter().all(|&b| b == 0));

    p.start_b();
    let r = p.load().0.unwrap();
    assert!(p.runs(&new));
    assert_eq!((r.unit, r.entry, r.other_slot), (5, Some(1), false));

    // One bit of its Wi-Fi program: the other slot, and the secure firmware never saw this one.
    p.damage(B, &new.wifi[0x2000..].to_vec());
    let r = p.load().0.unwrap();
    assert!(p.runs(&old));
    assert_eq!((r.unit, r.entry, r.other_slot), (3, Some(0), true));
}

#[test]
fn only_whole_known_builds_run() {
    let (mut p, [old, new]) = phone();
    // Parts of two builds, each one good.
    let mixed = Release { modem: program(&MODEM, 0x30, true), audio: program(&AUDIO, 0x10 ^ 0x55, false), wifi: old.wifi.clone() };
    mixed.write(p.modem_part(A), Lies::Apart, &[]);
    p.units[B].fill(0);
    assert_eq!(p.load().0.err(), Some(Fault::Unknown));
    assert!(p.untouched());
    assert!(p.said.contains(&("ufs_fw: allow wl_sz ".into(), old.wifi.len() as u64)));
    let start = u64::from_be_bytes(digest(&[&old.wifi])[..8].try_into().unwrap());
    assert!(p.said.contains(&("ufs_fw: wlan_sha  ".into(), start)));

    // One bit of the modem's program.
    old.write(p.modem_part(A), Lies::Whole, &[]);
    p.damage(A, &old.modem.segments[0]);
    p.unreadable = Some(B);
    assert_eq!(p.load().0.err(), Some(Fault::Changed));
    assert!(p.untouched());
    assert!(p.said.iter().any(|s| s.0 == "ufs_fw: hash wl_sz  ") && p.said.iter().any(|s| s.0 == "ufs_fw: modem_sha "));

    // The same in the slot the phone starts from, while the other one is good.
    p.unreadable = None;
    old.write(p.modem_part(A), Lies::Whole, &[]);
    new.write(p.modem_part(B), Lies::Apart, &[]);
    p.damage(B, &new.modem.segments[0]);
    p.start_b();
    let r = p.load().0.unwrap();
    assert!(p.runs(&old) && r.other_slot);

    // The header must be the one that the files with its parts have.
    let mut other = release(0x10);
    other.modem.header[5000] ^= 1;
    let mut parts = other.modem.files(Lies::Whole);
    parts[0].1 = &old.modem.header;
    let all: Vec<_> = parts.iter().map(|(path, data, lies)| (path.as_str(), *data, *lies)).chain([("/image/wlanmdsp.mbn", &old.wifi[..], Lies::Whole)]).collect();
    files(p.modem_part(A), &all);
    p.unreadable = Some(B);
    assert_eq!(p.load().0.err(), Some(Fault::Header));
}

#[test]
fn an_empty_manifest_is_a_mistake_unless_it_says_that_all_may_run() {
    let (mut p, [old, _]) = phone();
    p.manifest = manifest(&[], false);
    assert_eq!(p.load().0.err(), Some(Fault::Manifest));
    p.manifest = manifest(&[], true);
    let r = p.load().0.unwrap();
    assert!(p.runs(&old));
    assert_eq!((r.entry, r.any, &r.label[..10]), (None, true, &b"allow-any\0"[..]));
}

#[test]
fn a_damaged_table_is_as_good_as_none() {
    let (mut p, [old, _]) = phone();
    assert!(Partitions::read(&mut p).sound);
    p.start_b();
    p.units[B][BLOCK + 64] ^= 0xff;
    assert!(!Partitions::read(&mut p).sound);
    let r = p.load().0.unwrap();
    assert!(p.runs(&old) && r.unit == 3 && !r.other_slot);
    p.units[A][2 * BLOCK + 40] ^= 1;
    assert_eq!(p.load().0.err(), Some(Fault::NoPartition));
    // Twice the same: which one is the modem's own memory is anyone's guess.
    let twice = [("modemst1", 600..610, STARTS, 0), ("fsc", 610..611, STARTS, 0)];
    p.units[B].fill(0);
    table(&mut p.units[A], &twice);
    let all = Partitions::read(&mut p);
    assert!(all.sound && all.get(partitions::Name::Modem1).is_some_and(|p| (p.unit, p.first, p.blocks) == (3, 600, 10)));
    table(&mut p.units[B], &twice[..1]);
    assert!(!Partitions::read(&mut p).sound);
}

#[test]
fn what_a_file_never_wrote_reads_as_zeros() {
    let (mut p, [mut old, _]) = phone();
    old.modem.segments[0][BLOCK..3 * BLOCK].fill(0);
    old.modem.sum();
    old.write(p.modem_part(A), Lies::Holes, &[]);
    p.manifest = manifest(&[("holes", &old)], false);
    let r = p.load().0.unwrap();
    assert!(p.runs(&old) && r.unit == 3);
}

#[test]
fn a_slot_is_on_trial_until_it_is_marked_good() {
    let (mut p, _) = phone();
    let stamp = |byte: u8| [&b"FGIMAGE1"[..], &[byte; 32]].concat();
    let (this, other) = (stamp(0x5b), stamp(0xa5));
    p.units[B][501 * BLOCK + 64..][..40].copy_from_slice(&this);
    p.units[A][501 * BLOCK + 64..][..40].copy_from_slice(&other);
    for (stamp, a, b, trial, why) in [
        (&this, 0x7a, 0x37, true, "as Storage leaves an update"),
        (&this, 0x7a, 0x07, true, "this start took its last try"),
        (&this, 0x7a, 0x77, false, "marked good"),
        (&other, 0x7a, 0x37, false, "started over USB, or the other slot's image"),
        (&this, 0x7f, 0x37, false, "two slots say that they are the one"),
        (&this, 0x7a, 0xb7, false, "it does not start"),
        (&other, 0x37, 0x7a, true, "slot A on trial"),
    ] {
        p.slots((STARTS, a), (STARTS, b));
        p.stamp = stamp.clone();
        let (loaded, on_trial) = p.load();
        assert!(loaded.is_ok());
        assert_eq!((on_trial, p.said[0].1), (trial, trial as u64), "{why}");
    }
    // Known even if the firmware is refused, but not if the slot cannot be read.
    p.start_b();
    p.stamp = this;
    let wifi = std::mem::replace(&mut p.wifi, vec![0]);
    let (loaded, on_trial) = p.load();
    assert!(loaded.is_err() && on_trial);
    p.wifi = wifi;
    p.unreadable = Some(B);
    let (loaded, on_trial) = p.load();
    assert!(loaded.is_ok() && !on_trial);
}

#[test]
fn the_secure_firmware_is_asked_only_once() {
    let (mut p, [old, _]) = phone();
    p.refuses = Some(AUDIO.unit);
    p.modem.fill(0);
    p.audio.fill(0);
    assert_eq!(p.load().0.err(), Some(Fault::Refused));
    assert_eq!(p.asked, [(MODEM.unit, old.modem.header)]);
    assert_eq!(p.said.iter().filter(|s| s.0 == "ufs_fw: trying lun ").count(), 1);
    assert!(p.wifi.iter().chain(&p.modem).all(|&b| b == 0));
}

#[test]
fn a_header_names_memory_of_its_own_processor_only() {
    let changes: [(&str, usize, u32); 7] = [
        ("may not lie elsewhere", 116 + 24, 5),
        ("two in one place", 116 + 12, MODEM.base + 0x1000),
        ("over the end", 116 + 12, MODEM.end - 0x100),
        ("from before the end to after it", 116 + 20, MODEM.end - MODEM.base),
        ("not at the start", 148 + 12, MODEM.base + 0x1000),
        ("more in the file than in memory", 148 + 16, 0x1_0001),
        ("none at all", 28, 9000),
    ];
    for (why, at, value) in changes {
        let (mut p, [mut old, _]) = phone();
        put(&mut old.modem.header, at, &[value]);
        old.modem.sum();
        old.write(p.modem_part(A), Lies::Whole, &[]);
        p.manifest = manifest(&[("bad", &old)], true);
        p.unreadable = Some(B);
        assert_eq!(p.load().0.err(), Some(Fault::Header), "{why}");
        assert!(p.asked.is_empty());
    }
}

#[test]
fn the_data_paths_firmware_is_packed_for_the_loader() {
    let (mut p, [old, _]) = phone();
    p.ipa = Some(vec![0; 0x1_0000]);
    assert_eq!(p.load().0.unwrap().ipa, 0, "a phone without it still starts");
    assert!(p.said.contains(&("ufs_fw: ipa_skip  ".into(), 0)));

    let mut head = [0; 256];
    head[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    put(&mut head, 16, &[2 | 164 << 16]);
    put(&mut head, 28, &[52]);
    put(&mut head, 40, &[32 << 16, 4]);
    put(&mut head, 52 + 64, &[1, 0, 0, 0, 64, 0x4000]);
    put(&mut head, 52 + 96, &[1, 0, 0, 0x4000, 32, 0x80]);
    let parts = [[0x40; 64].as_slice(), &[0xa0; 32]];
    old.write(p.modem_part(A), Lies::Apart, &[("/image/ipa_fws.mdt", &head, Lies::Whole), ("/image/ipa_fws.b02", parts[0], Lies::Whole), ("/image/ipa_fws.b03", parts[1], Lies::Whole)]);
    let size = p.load().0.unwrap().ipa;
    let packed = &p.ipa.as_ref().unwrap()[..size];
    let mut expected = b"IPAF".to_vec();
    expected.extend([256, 2, 0x5560_0000, 0x5000, 15, 0x5560_0000, 0x4000, 56 + 256, 64, 0x5560_4000, 0x80, 56 + 256 + 64, 32u32].iter().flat_map(|v| v.to_le_bytes()));
    expected.extend([&head[..], parts[0], parts[1]].concat());
    assert!(packed == expected);
    let read = ipa::Packed::read(packed).unwrap();
    assert!(read.header() == head && read.span == 0x5000);
    assert!(read.segments().eq([(0x5560_0000, 0x4000, Some(parts[0])), (0x5560_4000, 0x80, Some(parts[1]))]));
    assert!(ipa::Packed::read(&packed[..size - 1]).is_none());
    // It goes to its own 64 KiB and nowhere else.
    for (at, value) in [(0, 0), (8, 9999), (12, 0x4000_0000), (16, 0x1_0001), (24, 0x5550_0000), (24, 0x5560_ff00), (28, 32)] {
        let mut bad = packed.to_vec();
        put(&mut bad, at, &[value]);
        assert!(ipa::Packed::read(&bad).is_none(), "{value:#x} at {at}");
    }
}

#[test]
fn packed_firmware_unpacks_to_exactly_its_size() {
    let unpack = |from: &[u8], size: usize| {
        let mut to = vec![0; size];
        lz4::block(from, &mut to).map(|()| to)
    };
    let text = [5 << 4 | 2, b'A', b'B', b'C', b'D', b'E', 4, 0, 3 << 4, b'X', b'Y', b'Z'];
    assert_eq!(unpack(&text, 14).as_deref(), Some(&b"ABCDEBCDEBCXYZ"[..]));
    // It repeats what it is itself writing.
    let run = [1 << 4 | 15, b'R', 1, 0, 1];
    assert_eq!(unpack(&run, 21), Some(vec![b'R'; 21]));
    for (bad, size) in [(&run[..], 10), (&run, 22), (&run[..4], 21), (&[1 << 4, b'A', 0, 0], 5), (&[1 << 4, b'A', 5, 0], 5), (&[2 << 4, b'A'], 2)] {
        assert_eq!(unpack(bad, size), None);
    }
    let mut all = b"FGZ4".to_vec();
    all.extend([26, 21, 0, run.len() as u32].iter().flat_map(|v| v.to_le_bytes()));
    all.extend(run);
    all.extend(5u32.to_le_bytes());
    all.extend(b"HELLO");
    let mut to = [0; 30];
    assert_eq!((lz4::size(&all), lz4::unpack(&all, &mut to)), (Some(26), Some(26)));
    assert_eq!(&to[20..27], b"RHELLO\0");
    assert_eq!(lz4::unpack(&all, &mut to[..25]), None);
    assert_eq!(lz4::unpack(&all[..all.len() - 1], &mut to), None);
    all.push(0);
    assert_eq!(lz4::unpack(&all, &mut to), None);
}

#[test]
fn the_loaders_own_tables_map_what_they_are_told_and_nothing_else() {
    use pages::{Tables, CODE, DATA, DEVICE, UNCACHED};
    let mut t = Box::new(Tables::new());
    t.clear();
    // The loader, a ramdisk that ends right below the hypervisor, and where that is copied to.
    assert!(t.map(0x4000_0000, 0x4027_5000, CODE) && t.map(0x43da_f000, 0x456f_f800, DATA) && t.map(0xd000_0000, 0xd105_1000, DATA));
    for (at, kind) in [
        (0x4000_0000, Some(CODE)),
        (0x4027_4000, Some(CODE)),
        (0x4027_5000, None),
        (0x43da_e000, None),
        (0x43da_f000, Some(DATA)),
        (0x43e0_0000, Some(DATA)),
        (0x456f_f000, Some(DATA)),
        (0x4570_0000, None),
        (0xd105_0fff, Some(DATA)),
        (0xd105_1000, None),
        (0, None),
        (0x0480_4000, None),
        (0xaf00_0000, None),
        (0xf200_0000, None),
    ] {
        assert_eq!(t.at(at), kind, "{at:#x}");
    }
    // A part of what is mapped already becomes something else.
    t.clear();
    assert_eq!(t.at(0x4000_0000), None);
    assert!(t.map(0x4ab0_0000, 0x5140_0000, DATA) && t.map(0xc600_0000, 0xc680_0000, DATA) && t.map(0xc660_0000, 0xc661_0000, UNCACHED));
    for (at, kind) in [(0x4aaf_f000, None), (0x4ab0_0000, Some(DATA)), (0xc65f_f000, Some(DATA)), (0xc660_0000, Some(UNCACHED)), (0xc661_0000, Some(DATA))] {
        assert_eq!(t.at(at), kind, "{at:#x}");
    }
    assert!(t.map(0x5000, 0x5000, DEVICE) && !t.map(512 << 30, (512 << 30) + 4096, DEVICE));
}

#[test]
fn firmware_in_the_image_is_checked_before_it_is_placed() {
    let p = release(0x21).audio;
    let mut d = b"ADSP".to_vec();
    let sizes = p.segments.each_ref().map(|s| s.len() as u32);
    let (all, base) = ((p.of.header + 48) as u32, p.of.base);
    d.extend([2, 48, p.of.header as u32, base, 0x1_0000, all, sizes[1], base + 0x20_0000, sizes[0] + 4096, all + sizes[1], sizes[0]].iter().flat_map(|v| v.to_le_bytes()));
    d.extend([&p.header[..], &p.segments[1], &p.segments[0]].concat());
    let bundle = Bundle::read(&AUDIO, &d).unwrap();
    assert!(bundle.header == p.header && bundle.segments() == 2);
    let mut memory = vec![0x5a; bundle.span() as usize];
    bundle.place(&mut memory);
    assert!(p.runs_in(&memory) && memory[sizes[1] as usize..0x1_0000].iter().all(|&b| b == 0));
    for (at, value) in [(0, 0), (4, 3), (8, 52), (16, base + 4096), (24, all + 4), (28, sizes[1] + 1), (36, 0xffff_ffff)] {
        let mut bad = d.clone();
        put(&mut bad, at, &[value]);
        assert!(Bundle::read(&AUDIO, &bad).is_none(), "{value:#x} at {at}");
    }
    d.push(0);
    assert!(Bundle::read(&AUDIO, &d).is_none() && Bundle::read(&AUDIO, &d[..d.len() - 2]).is_none() && Bundle::read(&AUDIO, &d[..40]).is_none());
}

#[test]
fn long_runs_of_zeros_are_only_counted() {
    let mut d = b"FPTZ".to_vec();
    let word = |d: &mut Vec<u8>, v: u32| d.extend(v.to_le_bytes());
    [10_005, 5].into_iter().for_each(|v| word(&mut d, v));
    d.extend(b"start\0\0\0");
    word(&mut d, 1 << 31 | 9_997);
    word(&mut d, 3);
    d.extend(b"end\0");
    let mut to = vec![0x5a; 10_006];
    assert_eq!(lz4::zeros(&d, &mut to), 10_005);
    assert!(to.starts_with(b"start\0") && to[5..10_002].iter().all(|&b| b == 0) && to.ends_with(b"\0endZ"));
    // It does not fit, it ends early, or it makes more than it says.
    assert_eq!(lz4::zeros(&d, &mut to[..10_004]), 0);
    assert_eq!((lz4::zeros(&d[..d.len() - 1], &mut to), lz4::zeros(&d[..8], &mut to), lz4::zeros(b"FPTZ", &mut to)), (10_002, 0, 0));
    put(&mut d, 4, &[10_004]);
    assert_eq!(lz4::zeros(&d, &mut to), 10_002);
}

/// The phone with what the modem keeps, on two units.
fn with_modem(changes: impl FnOnce(&mut Vec<(&'static str, std::ops::Range<u64>, [u8; 16], u8)>)) -> Phone {
    let mut p = phone().0;
    let mut entries = vec![
        ("modemst1", 40..60, STARTS, 0),
        ("modemst2", 60..80, STARTS, 0),
        ("fsc", 80..82, STARTS, 0),
        ("persist", 100..260, STARTS, 0),
        ("hob", 300..320, STARTS, 0),
        ("dhob", 320..326, STARTS, 0),
        ("fsg_a", 400..500, STARTS, 0),
    ];
    changes(&mut entries);
    table(&mut p.units[0], &entries);
    for (first, byte) in [(40, 1), (60, 2), (80, 3)] {
        p.units[0][first * BLOCK..(first + 20) * BLOCK].fill(byte);
    }
    p
}

#[test]
fn the_modems_own_memory_is_read_whole_or_not_at_all() {
    let read = |p: &mut Phone, room: usize| {
        let mut own = [vec![0; room], vec![0; room], vec![0; room]];
        let partitions = Partitions::read(p);
        let sizes = modem_files::own_memory(p, &partitions, own.each_mut().map(|v| &mut v[..]), |_, _| {});
        (sizes, own)
    };
    let mut p = with_modem(|_| {});
    let (sizes, own) = read(&mut p, 24 * BLOCK);
    assert_eq!(sizes, Some([20, 20, 2].map(|n| n * BLOCK as u32)));
    for (i, (own, blocks)) in own.iter().zip([20, 20, 2]).enumerate() {
        assert!(own[..blocks * BLOCK].iter().all(|&b| b == i as u8 + 1) && own[blocks * BLOCK..].iter().all(|&b| b == 0));
    }
    assert_eq!(read(&mut p, 19 * BLOCK).0, None, "larger than there is room for");
    assert_eq!(read(&mut with_modem(|e| drop(e.remove(2))), 24 * BLOCK).0, None, "one of them is missing");
    assert_eq!(read(&mut with_modem(|e| e.push(("modemst1", 600..620, STARTS, 0))), 24 * BLOCK).0, None, "one is there twice");
    p.units[0][2 * BLOCK + 40] ^= 1;
    assert_eq!(read(&mut p, 24 * BLOCK).0, None, "a table is damaged");
}

/// What is there for the modem: name, where from, and what is in it. The flags, and what was found.
fn gather(p: &mut Phone, room: usize) -> (Vec<(String, u8, Vec<u8>)>, u32, u32, i32) {
    // SAFETY: numbers and characters only.
    let list: Box<handoff::Files> = unsafe { Box::new(std::mem::zeroed()) };
    let mut memory = vec![0; room];
    let partitions = Partitions::read(p);
    modem_files::gather(p, &partitions, &list, &mut memory);
    assert_eq!(list.magic.get(), handoff::FILES);
    let files = list.files[..list.file_count.get() as usize].iter().map(|f| {
        let from = f.offset.get() as usize;
        assert!(from % 4 == 0 && from + f.size.get() as usize <= list.total_bytes.get() as usize);
        (String::from_utf8(word::characters(&f.path).collect()).unwrap(), f.source.get(), memory[from..from + f.size.get() as usize].to_vec())
    });
    (files.collect(), list.flags.get(), list.found_mask.get(), list.persist_err.get() as i32)
}

#[test]
fn the_modem_gets_the_files_android_keeps_for_it() {
    let mut p = with_modem(|_| {});
    let large = vec![7; 9 * BLOCK + 5];
    files(
        &mut p.units[0][100 * BLOCK..260 * BLOCK],
        &[
            ("/rfs/msm/mpss/readwrite/shob.bin", b"own calibration", Lies::Whole),
            ("/rfs/msm/mpss/shob.bin", b"an older one", Lies::Whole),
            ("/rfs/msm/mpss/datablock/id", b"id", Lies::Whole),
            ("/rfs/msm/mpss/server_check.txt", b"ok", Lies::Whole),
            ("/rfs/msm/mpss/readwrite/more.bin", &large, Lies::Apart),
            ("/rfs/msm/mpss/readwrite/crash_report.txt", b"a log", Lies::Whole),
            ("/rfs/msm/mpss/readwrite/modem_efs_log7", b"a log", Lies::Whole),
            ("/rfs/shared/both.txt", b"both", Lies::Whole),
        ],
    );
    p.units[0][320 * BLOCK..326 * BLOCK].fill(9);
    files(
        &mut p.units[0][400 * BLOCK..500 * BLOCK],
        &[("/vendor/fsg/mcfg_hw/mbn_hw.dig", b"from its own", Lies::Whole), ("/oem_hw.txt", b"hw", Lies::Whole)],
    );
    let old = release(0x10);
    old.write(p.modem_part(A), Lies::Whole, &[("/image/mbn_hw.dig", b"from the firmware", Lies::Whole), ("/image/mcfg_sw.mbn", b"sw", Lies::Whole)]);

    let (list, flags, found, error) = gather(&mut p, 1 << 20);
    let names: Vec<_> = list.iter().map(|f| (f.0.as_str(), f.1)).collect();
    let expected = [
        ("/readwrite/shob.bin", 1),
        ("/readwrite/datablock/id", 1),
        ("/readwrite/server_check.txt", 1),
        ("/readwrite/more.bin", 1),
        ("/shared/both.txt", 1),
        ("/readonly/vendor/fsg/mcfg_hw/mbn_hw.dig", 4),
        ("/readonly/vendor/fsg/oem_hw.txt", 4),
        ("/readonly/vendor/fsg/mcfg_sw/mcfg_sw.mbn", 5),
        ("/readwrite/dhob.bin", 3),
    ];
    assert_eq!(names, expected);
    assert!(list[0].2 == b"own calibration" && list[3].2 == large && list[5].2 == b"from its own" && list[8].2 == [9; 6 * BLOCK]);
    assert_eq!((flags, error), (0x1ff, 0));
    assert_eq!(found, 1 << 0 | 1 << 4 | 1 << 10 | 7 << 16 | 1 << 21 | 1 << 25 | 1 << 29);

    // Without room for the long one, the rest still comes.
    let (list, ..) = gather(&mut p, 9 * BLOCK);
    assert_eq!(list.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), [&expected[..3], &expected[4..]].concat().iter().map(|f| f.0).collect::<Vec<_>>());
}

#[test]
fn the_modem_starts_without_files_too() {
    let (list, flags, found, error) = gather(&mut with_modem(|e| e.retain(|e| e.0 != "persist")), 1 << 20);
    assert_eq!((list.len(), flags, found, error), (0, 0x1ac, 0, -200));
    // Nothing was ever written to it: no file system, and no calibration.
    let (list, flags, _, error) = gather(&mut with_modem(|_| {}), 1 << 20);
    assert_eq!((list.len(), flags, error), (0, 0x1ad, -1));
    let mut p = with_modem(|_| {});
    p.unreadable = Some(0);
    assert_eq!(gather(&mut p, 1 << 20).0.len(), 0);
}
