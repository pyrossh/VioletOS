//! Boot.tla against the slot writer (services/storage/slotwrite.rs), the manifest checks
//! (system/package-manager/ota.rs) and the slot records of both kinds of phone.
use crate::journal::{crc32, Sector};
use crate::ota::{self, Refusal};
use crate::slot_health::{self, BootLun, BootSlot, GptBootModel, LunMedia, Marked, Media, PartMagic, SlotAttr};
use crate::slotwrite::sha256::Sha256;
use crate::slotwrite::slot::Control;
use crate::slotwrite::{Approvals, Error, FogonaAbUpdater, FogonaSlotMedium, Geometry, Medium, Updater};
use crate::value::{s, t, Value};
use crate::Row;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

/// A slot has 256 sectors here. An image takes the first 16, of which the model's first cell is
/// the head and its second the rest; the manifest is the last sector, the third cell.
const SLOT: u32 = 256;
const CELLS: [(u32, u32); 3] = [(0, 9), (9, 16), (SLOT - 1, SLOT)];
const IMAGE: usize = 16 * 512;

// ---- The systems of Boot.tla ----

struct System {
    name: &'static str,
    version: u32,
    image: Vec<u8>,
    stamp: [u8; 40],
    /// For QEMU and the Moto G Pure, and for the Moto G Play.
    manifest: [Sector; 2],
}
static SYSTEMS: LazyLock<Vec<System>> = LazyLock::new(|| {
    let mut all: Vec<System> = vec![];
    for (name, version, by) in [
        ("factory", 1, "release"),
        ("next", 2, "release"),
        ("broken", 2, "release"),
        ("mine", 2, "owner"),
        ("theirs", 2, "owner"),
        ("forged", 9, "nobody"),
        ("twin", 9, "nobody"),
    ] {
        let seed = all.len() as u8 + 1;
        let (image, stamp) = if name == "twin" { (all[1].image.clone(), all[1].stamp) } else { image(seed) };
        let manifest = [false, true].map(|play| manifest(seed, version, by, &image, play));
        all.push(System { name, version, image, stamp, manifest });
    }
    all
});
fn system(name: &str) -> &'static System {
    SYSTEMS.iter().find(|m| m.name == name).unwrap_or_else(|| panic!("no system {name}"))
}
pub fn sha(bytes: &[u8]) -> [u8; 32] {
    let mut sha = Sha256::new();
    sha.update(bytes);
    sha.finish()
}
/// An Android boot image v4 with our loader's stamp, as the Moto G Play's slots hold.
fn image(seed: u8) -> (Vec<u8>, [u8; 40]) {
    let mut v: Vec<u8> = (0..IMAGE).map(|i| if i < 4096 { 0 } else { seed.wrapping_mul(16).wrapping_add((i / 512) as u8) }).collect();
    v[..8].copy_from_slice(b"ANDROID!");
    for (at, word) in [(8, IMAGE as u32 - 4096), (20, 1584), (40, 4)] {
        v[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }
    let mut stamp = [seed; 40];
    stamp[..8].copy_from_slice(b"FGIMAGE1");
    v[4096 + 56..4096 + 60].copy_from_slice(b"ARM\x64");
    v[4096 + 64..4096 + 104].copy_from_slice(&stamp);
    (v, stamp)
}
/// Signatures as the model has them: nobody makes one without the key.
pub fn sign(key: &[u8; 65], digest: &[u8; 32]) -> [u8; 64] {
    let half = |n: u8| sha(&[&key[..], &digest[..], &[n]].concat());
    [half(0), half(1)].concat().try_into().unwrap()
}
pub fn p256(key: &[u8; 65], digest: &[u8; 32], signature: &[u8; 64]) -> bool {
    sign(key, digest) == *signature
}
fn key(seed: u8) -> [u8; 65] {
    let mut k = [seed; 65];
    k[0] = 4;
    k
}
const RELEASE: u8 = 0x77;
fn target(play: bool) -> u32 {
    if play { ota::TARGET_FOGONA } else { u32::from_le_bytes(*b"QEMU") }
}
fn manifest(seed: u8, version: u32, by: &str, image: &[u8], play: bool) -> Sector {
    let mut m = [0; 512];
    let owner = by == "owner";
    let layout = if play { ota::LAYOUT_ANDROID_V4 } else { ota::LAYOUT_QEMU };
    let words = [u32::from_le_bytes(*b"VOT1"), if owner { ota::OWNER_KEY_ID } else { 1 }, version, target(play), layout, image.len() as u32];
    for (i, word) in words.into_iter().enumerate() {
        m[4 * i..4 * i + 4].copy_from_slice(&word.to_le_bytes());
    }
    m[32..64].copy_from_slice(&sha(image));
    let key = key(if owner { seed } else { RELEASE });
    if by != "nobody" {
        let signature = sign(&key, &sha(&m[..64]));
        m[64..128].copy_from_slice(&signature);
    }
    if owner {
        m[128..132].copy_from_slice(b"OWN1");
        m[132..197].copy_from_slice(&key);
        m[197..201].copy_from_slice(b"\x03Mac");
    }
    m
}

// ---- What the slots hold ----

/// The two slots' contents by the model's names, and what a power cut may undo of them.
#[derive(Clone)]
struct Slots {
    play: bool,
    cells: [[&'static str; 3]; 2],
    /// What each cell of the slot being written held since the last flush.
    before: [Vec<&'static str>; 3],
    /// The sectors of a cell that is not written to its end yet.
    part: Vec<Sector>,
    /// Everything that changed on the disk, as the model names it.
    log: Vec<Value>,
    /// The power goes once so many changes are made; nothing is written after that.
    stop: usize,
    off: bool,
}
impl Slots {
    fn new(play: bool) -> Slots {
        Slots { play, cells: [["factory"; 3], ["none"; 3]], before: Default::default(), part: vec![], log: vec![], stop: usize::MAX, off: false }
    }
    /// The power is on for one more change. `between`: the last one is complete.
    fn go_on(&mut self, between: bool) -> Result<(), ()> {
        self.off |= between && self.log.len() >= self.stop;
        if self.off { Err(()) } else { Ok(()) }
    }
    fn read(&self, slot: usize, at: u32) -> Sector {
        let Some(k) = CELLS.iter().position(|c| (c.0..c.1).contains(&at)) else { return [0; 512] };
        match self.cells[slot][k] {
            "none" => [0; 512],
            name if k == 2 => system(name).manifest[self.play as usize],
            name => system(name).image[at as usize * 512..][..512].try_into().unwrap(),
        }
    }
    fn write(&mut self, slot: usize, at: u32, sector: &Sector) -> Result<(), ()> {
        let k = CELLS.iter().position(|c| (c.0..c.1).contains(&at)).expect("nothing is written between the image and the manifest");
        self.go_on(self.part.is_empty())?;
        assert_eq!(at, CELLS[k].0 + self.part.len() as u32, "a cell is written in order");
        self.part.push(*sector);
        if at + 1 < CELLS[k].1 {
            return Ok(());
        }
        let bytes = std::mem::take(&mut self.part);
        let of = |m: &&System| {
            if k == 2 { m.manifest[self.play as usize] == bytes[0] } else { m.image[CELLS[k].0 as usize * 512..CELLS[k].1 as usize * 512] == *bytes.as_flattened() }
        };
        let name = SYSTEMS.iter().find(of).expect("what is written is one of the systems").name;
        self.before[k].push(std::mem::replace(&mut self.cells[slot][k], name));
        self.log.push(t([s("sector"), Value::Int(slot as i64), Value::Int(k as i64 + 1), s(name)]));
        Ok(())
    }
    fn flush(&mut self) -> Result<(), ()> {
        self.go_on(true)?;
        self.before = Default::default();
        self.log.push(t([s("flush")]));
        Ok(())
    }
    /// The power is gone: the disk that the model says was left must be one that it can leave.
    fn cut(&mut self, wanted: &[Value], why: &Value) {
        self.part.clear();
        for (slot, cells) in wanted.iter().enumerate() {
            for (k, name) in cells.list().iter().enumerate() {
                let name = if name.str() == "none" { "none" } else { system(name.str()).name };
                let was = &mut self.cells[slot][k];
                assert!(*was == name || self.before[k].contains(&name), "{why:?}: {name} cannot be left in cell {k} of slot {slot}");
                *was = name;
            }
        }
        self.before = Default::default();
    }
    fn names(&self) -> Vec<Value> {
        self.cells.iter().map(|c| t(c.iter().map(|name| s(name)))).collect()
    }
}

/// A slot's record as Boot.tla has it.
fn record(rank: u8, active: bool, tries: u8, ok: bool, bad: bool) -> Value {
    t([rank, active as u8, tries, ok as u8, bad as u8].map(|n| Value::Int(n.into())))
}

// ---- The two kinds of phone ----

trait Kind: Clone + Sync {
    type Writer: Approvals<Self> + Sync;
    const PLAY: bool;
    fn new() -> Self;
    fn slots(&mut self) -> &mut Slots;
    fn records(&self) -> Value;
    /// The bootloader, from power-on to the slot it starts.
    fn start(&mut self) -> Option<usize>;
    /// It chose this boot LUN before the power went (Motorola's code: only our model of it says when).
    fn choose_lun(&mut self, _: i64) {}
    /// Storage starts, in the image that `slot` started with: the slot it takes for its own, and its writer.
    fn open(&mut self, slot: usize) -> (Option<usize>, Self::Writer);
    fn write(&mut self, u: &mut Self::Writer, first: u32, bytes: &[u8]) -> Result<(), Error>;
    fn hash(&mut self, u: &mut Self::Writer, count: u32) -> Result<u32, Error>;
    fn judge(&mut self, u: &mut Self::Writer) -> Result<Sector, Error>;
    fn digest(&self, u: &Self::Writer, sectors: u32) -> Result<[u8; 32], Error>;
    fn switch(&mut self, u: &mut Self::Writer, sectors: u32, digest: &[u8; 32]) -> Result<(), Error>;
    fn go_back(&mut self, u: &mut Self::Writer) -> Result<(), Error>;
    fn healthy(&mut self, u: &mut Self::Writer) -> Result<&'static str, Error>;
}

/// QEMU and the Moto G Pure: Android's one-sector record (slot.rs).
#[derive(Clone)]
struct Pure {
    slots: Slots,
    control: Sector,
    /// The record was just written: the flush that follows belongs to it.
    recorded: bool,
}
const CONTROL: u32 = 4;
const FIRST: [u32; 2] = [1000, 2000];
impl Pure {
    fn put(&mut self, sector: &Sector) {
        let before = self.records();
        self.control = *sector;
        let now = self.records();
        if now != before {
            self.slots.log.push(t([s("meta"), now]));
        }
    }
}
impl Medium for Pure {
    fn read(&mut self, lba: u32) -> Result<Sector, ()> {
        if lba == CONTROL {
            return Ok(self.control);
        }
        let slot = (lba >= FIRST[1]) as usize;
        Ok(self.slots.read(slot, lba - FIRST[slot]))
    }
    fn write(&mut self, lba: u32, sector: &mut Sector) -> Result<(), ()> {
        if lba == CONTROL {
            self.slots.go_on(true)?;
            self.put(sector);
            self.recorded = true;
            return Ok(());
        }
        let slot = (lba >= FIRST[1]) as usize;
        self.slots.write(slot, lba - FIRST[slot], sector)
    }
    fn flush(&mut self) -> Result<(), ()> {
        if std::mem::take(&mut self.recorded) { Ok(()) } else { self.slots.flush() }
    }
}
impl Kind for Pure {
    type Writer = Updater;
    const PLAY: bool = false;
    fn new() -> Pure {
        let mut c = Control::initial(0);
        c.set_unbootable(1).unwrap();
        let mut control = [0; 512];
        control[..32].copy_from_slice(&c.encode());
        Pure { slots: Slots::new(false), control, recorded: false }
    }
    fn slots(&mut self) -> &mut Slots {
        &mut self.slots
    }
    fn records(&self) -> Value {
        let c = Control::decode(&self.control).expect("the record is a good one after every write");
        let [a, b] = [0, 1].map(|i| c.slot(i)).map(|r| record(r.priority, false, r.tries, r.successful, false));
        t([Value::Int(0), a, b])
    }
    fn start(&mut self) -> Option<usize> {
        let mut c = Control::decode(&self.control).unwrap();
        let slot = c.choose();
        let mut sector = self.control;
        sector[..32].copy_from_slice(&c.encode());
        self.put(&sector);
        slot
    }
    fn open(&mut self, _: usize) -> (Option<usize>, Updater) {
        let u = Updater::from_control(Some(Geometry { control: CONTROL, first: FIRST, sectors: SLOT }), self);
        (u.running(), u)
    }
    fn write(&mut self, u: &mut Updater, first: u32, bytes: &[u8]) -> Result<(), Error> {
        let mut sectors: Vec<Sector> = bytes.chunks_exact(512).map(|c| c.try_into().unwrap()).collect();
        u.write(self, first, &mut sectors)
    }
    fn hash(&mut self, u: &mut Updater, count: u32) -> Result<u32, Error> {
        u.hash(self, 0, count)
    }
    fn judge(&mut self, u: &mut Updater) -> Result<Sector, Error> {
        u.judge();
        u.manifest(self)
    }
    fn digest(&self, u: &Updater, sectors: u32) -> Result<[u8; 32], Error> {
        u.digest(sectors)
    }
    fn switch(&mut self, u: &mut Updater, sectors: u32, digest: &[u8; 32]) -> Result<(), Error> {
        u.switch(self, sectors, digest)
    }
    fn go_back(&mut self, u: &mut Updater) -> Result<(), Error> {
        u.go_back(self)
    }
    fn healthy(&mut self, u: &mut Updater) -> Result<&'static str, Error> {
        u.mark_successful(self).map(|changed| if changed { "ok" } else { "already" })
    }
}

/// The Moto G Play 2024: a byte in each slot's own partition table, which has a copy, and the
/// choice of the boot LUN (slot_health.rs). Built as tests/integration/storage/fogona_slot.rs does.
#[derive(Clone)]
struct Play {
    slots: Slots,
    /// The boot LUNs of slot A and slot B, without what the boot partition holds.
    luns: [Arc<BTreeMap<u64, Sector>>; 2],
    boot_lun: u8,
    /// The slot Storage found itself in.
    running: BootSlot,
    /// The digest of the image that started, which its loader hands to Storage.
    stamp: [u8; 40],
}
const BLOCKS: u64 = 128;
const PARTS: u64 = 16; // before boot_a or boot_b, two blocks each
const BOOT: u64 = (4 + 2 * PARTS) * 8;
const COPY: u64 = (BLOCKS - 2) * 8;
static XBL: LazyLock<[BTreeMap<u64, Sector>; 2]> = LazyLock::new(|| [BootSlot::A, BootSlot::B].map(|slot| lun(slot, slot_health::REQUIRED_XBL_PARTS, None)));

/// A LUN: a partition table and its copy, and the first sector of each partition. `boot`: the
/// slot's byte, for the boot partition at the end.
fn lun(slot: BootSlot, parts: &[(&str, PartMagic)], boot: Option<u8>) -> BTreeMap<u64, Sector> {
    let mut out = BTreeMap::new();
    let mut table = [0u8; 4096];
    let boots = boot.map(|_| ("boot", PartMagic::Android));
    for (i, (name, magic)) in parts.iter().copied().chain(boots).enumerate() {
        let (first, blocks) = (4 + 2 * i as u64, if name == "boot" { SLOT as u64 / 8 } else { 2 });
        let e = &mut table[128 * i..][..128];
        // The bootloader finds only the active slot's partitions by their types.
        e[..16].copy_from_slice(&if slot == BootSlot::A || boot.is_none() { [0x10 + i as u8; 16] } else { slot_health::INACTIVE_TYPE_GUID });
        e[16] = 0x80 + i as u8;
        e[32..40].copy_from_slice(&first.to_le_bytes());
        e[40..48].copy_from_slice(&(first + blocks - 1).to_le_bytes());
        for (k, c) in name.bytes().chain(*b"_").chain([b"ab"[slot.index()]]).enumerate() {
            e[56 + 2 * k] = c;
        }
        if name == "boot" {
            e[54] = boot.unwrap();
            continue;
        }
        let mut head = [0; 512];
        let mark: &[u8] = match magic {
            PartMagic::Elf => b"\x7fELF",
            PartMagic::Dtbo => b"\xd7\xb7\xab\x1e",
            PartMagic::VendorBoot => b"VNDRBOOT",
            PartMagic::Android => b"ANDROID!",
            PartMagic::Vbmeta => b"AVB0",
        };
        head[..mark.len()].copy_from_slice(mark);
        out.insert(first * 8, head);
    }
    for (here, copy, entries) in [(1, BLOCKS - 1, 2), (BLOCKS - 1, 1, BLOCKS - 2)] {
        let mut h = [0u8; 512];
        h[..8].copy_from_slice(b"EFI PART");
        for (at, word) in [(8, 0x10000), (12, 92), (80, 32), (84, 128), (88, crc32(&table))] {
            h[at..at + 4].copy_from_slice(&u32::to_le_bytes(word));
        }
        for (at, word) in [(24, here), (32, copy), (40, 3), (48, BLOCKS - 3), (72, entries)] {
            h[at..at + 8].copy_from_slice(&u64::to_le_bytes(word));
        }
        h[56..72].fill(3);
        let crc = crc32(&h[..92]);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
        out.insert(here * 8, h);
        for (i, sector) in table.chunks_exact(512).enumerate() {
            out.insert(entries * 8 + i as u64, sector.try_into().unwrap());
        }
    }
    out
}
/// Reads the tables only.
struct Table<'a>(&'a BTreeMap<u64, Sector>);
impl Media for Table<'_> {
    fn get(&mut self, sector: u64) -> Result<Sector, ()> {
        self.0.get(&sector).copied().ok_or(())
    }
    fn save(&mut self, _: u64, _: &Sector) -> Result<(), ()> {
        Err(())
    }
}
struct Lun<'a>(&'a mut Play, u8);
fn side(lun: u8) -> usize {
    (lun == slot_health::BOOT_B_LUN) as usize
}
impl Media for Lun<'_> {
    fn get(&mut self, sector: u64) -> Result<Sector, ()> {
        match self.1 {
            slot_health::XBL_A_LUN | slot_health::XBL_B_LUN => Table(&XBL[(self.1 == slot_health::XBL_B_LUN) as usize]).get(sector),
            _ if (BOOT..BOOT + u64::from(SLOT)).contains(&sector) => Ok(self.0.slots.read(side(self.1), (sector - BOOT) as u32)),
            _ => Table(&self.0.luns[side(self.1)]).get(sector),
        }
    }
    /// One sector of a table: durable, as slot_health.rs has every one flushed and read back.
    fn save(&mut self, sector: u64, data: &Sector) -> Result<(), ()> {
        let (disk, i) = (&mut *self.0, side(self.1));
        assert!(matches!(self.1, slot_health::BOOT_A_LUN | slot_health::BOOT_B_LUN) && disk.luns[i].contains_key(&sector));
        // A cut inside the change of one record leaves its two copies different: that is swept
        // write by write in tests/integration/storage/fogona_slot.rs. Here it comes after.
        disk.slots.go_on(whole(&disk.luns[i]))?;
        let before = disk.attr(i);
        Arc::make_mut(&mut disk.luns[i]).insert(sector, *data);
        if disk.attr(i) != before {
            let now = disk.records();
            disk.slots.log.push(t([s("meta"), now]));
        }
        Ok(())
    }
}
/// Whether the table and its copy say the same.
fn whole(lun: &BTreeMap<u64, Sector>) -> bool {
    (0..8).all(|i| lun[&(16 + i)] == lun[&(COPY + i)]) && lun[&8][88..92] == lun[&(COPY + 8)][88..92]
}
impl Play {
    /// A slot's record. There must be a good one after every single write.
    fn attr(&self, i: usize) -> SlotAttr {
        let slot = [BootSlot::A, BootSlot::B][i];
        slot_health::read_slot_attr(&mut Table(&self.luns[i]), BLOCKS as u32, slot).expect("one of the two copies is good after every write")
    }
}
impl LunMedia for Play {
    fn with_lun<T>(&mut self, lun: u8, f: impl FnOnce(&mut dyn Media, u32) -> Result<T, ()>) -> Result<T, ()> {
        f(&mut Lun(self, lun), BLOCKS as u32)
    }
}
impl BootLun for Play {
    fn set_boot_lun_en(&mut self, value: u8) -> Result<(), ()> {
        self.slots.go_on(true)?;
        if std::mem::replace(&mut self.boot_lun, value) != value {
            let now = self.records();
            self.slots.log.push(t([s("meta"), now]));
        }
        Ok(())
    }
}
/// As targets/moto-g-play-2024/storage.rs does over the phone's flash.
impl FogonaSlotMedium for Play {
    fn running_proven(&mut self) -> Result<bool, ()> {
        let running = self.running;
        let state = self.with_lun(running.boot_lun(), |d, cap| slot_health::read_slot_state(d, cap, running))?;
        Ok(state.active && state.successful && !state.unbootable)
    }
    fn target_proven(&mut self) -> Result<bool, ()> {
        let target = self.running.other();
        let state = self.with_lun(target.boot_lun(), |d, cap| slot_health::read_slot_state(d, cap, target))?;
        Ok(state.successful && !state.unbootable)
    }
    fn guard_target_unbootable(&mut self) -> Result<(), ()> {
        let target = self.running.other();
        self.with_lun(target.boot_lun(), |d, cap| slot_health::guard_slot_unbootable(d, cap, target).map(|_| ()))
    }
    fn switch_to_target(&mut self, as_try: bool) -> Result<(), ()> {
        let running = self.running;
        if self.boot_lun != running.ufs_boot_lun_en() {
            return Err(());
        }
        slot_health::verify_slot_firmware_luns(self, running.other()).map_err(|_| ())?;
        slot_health::switch_to_target(self, running, as_try)
    }
    fn running_try(&mut self) -> Result<bool, ()> {
        let (running, stamp) = (self.running, self.stamp);
        slot_health::is_try(self, running, &stamp)
    }
    fn keep_running(&mut self) -> Result<(), ()> {
        let (running, stamp) = (self.running, self.stamp);
        slot_health::mark_kept(self, running, &stamp)
    }
    fn write_target_run(&mut self, first: u32, buf: &[u8]) -> Result<(), ()> {
        let target = self.running.other().index();
        buf.chunks_exact(512).enumerate().try_for_each(|(k, sector)| self.slots.write(target, first + k as u32, sector.try_into().unwrap()))
    }
    fn read_target_run(&mut self, first: u32, buf: &mut [u8]) -> Result<(), ()> {
        let target = self.running.other().index();
        for (k, sector) in buf.chunks_exact_mut(512).enumerate() {
            sector.copy_from_slice(&self.slots.read(target, first + k as u32));
        }
        Ok(())
    }
    fn flush_target(&mut self) -> Result<(), ()> {
        self.slots.flush()
    }
    fn validate_head(&self, sector0: &Sector, kernel_head: &Sector) -> Result<(), ()> {
        slot_health::validate_v4_image_head(sector0, kernel_head).map(|_| ())
    }
}
impl Kind for Play {
    type Writer = FogonaAbUpdater;
    const PLAY: bool = true;
    fn new() -> Play {
        let luns = [(BootSlot::A, 0x47), (BootSlot::B, slot_health::UNBOOTABLE_ATTR)].map(|(slot, attr)| Arc::new(lun(slot, slot_health::REQUIRED_BOOT_LUN_PARTS, Some(attr))));
        Play { slots: Slots::new(true), luns, boot_lun: BootSlot::A.ufs_boot_lun_en(), running: BootSlot::A, stamp: [0; 40] }
    }
    fn slots(&mut self) -> &mut Slots {
        &mut self.slots
    }
    fn records(&self) -> Value {
        let [a, b] = [0, 1].map(|i| self.attr(i)).map(|r| record(r.priority(), r.active(), r.tries(), r.successful(), r.unbootable()));
        t([Value::Int(i64::from(self.boot_lun) - 1), a, b])
    }
    fn start(&mut self) -> Option<usize> {
        struct Side<'a, 'b>(&'a RefCell<&'b mut Play>, u8);
        impl Media for Side<'_, '_> {
            fn get(&mut self, sector: u64) -> Result<Sector, ()> {
                Lun(&mut self.0.borrow_mut(), self.1).get(sector)
            }
            fn save(&mut self, sector: u64, data: &Sector) -> Result<(), ()> {
                Lun(&mut self.0.borrow_mut(), self.1).save(sector, data)
            }
        }
        let mut boot_lun = self.boot_lun;
        let disk = RefCell::new(&mut *self);
        let (mut a, mut b) = (Side(&disk, slot_health::BOOT_A_LUN), Side(&disk, slot_health::BOOT_B_LUN));
        let slot = GptBootModel::power_on(&mut a, BLOCKS as u32, &mut b, BLOCKS as u32, &mut boot_lun);
        self.boot_lun = boot_lun;
        slot.ok().flatten().map(BootSlot::index)
    }
    fn choose_lun(&mut self, lun: i64) {
        self.boot_lun = lun as u8 + 1;
    }
    fn open(&mut self, slot: usize) -> (Option<usize>, FogonaAbUpdater) {
        self.stamp = system(self.slots.cells[slot][0]).stamp;
        let stamp = self.stamp;
        let found = slot_health::detect_running_slot_luns(self, &stamp).ok().filter(|f| f.running.slot.ufs_boot_lun_en() == self.boot_lun);
        if let Some(found) = found {
            slot_health::verify_slot_firmware_luns(self, found.target.slot).unwrap();
            self.running = found.running.slot;
        }
        let slot = found.map(|f| f.running.slot.index());
        (slot, FogonaAbUpdater::new(slot.zip(found.map(|f| f.target.sectors))))
    }
    fn write(&mut self, u: &mut FogonaAbUpdater, first: u32, bytes: &[u8]) -> Result<(), Error> {
        u.write_bytes(self, first, bytes)
    }
    fn hash(&mut self, u: &mut FogonaAbUpdater, count: u32) -> Result<u32, Error> {
        u.hash(self, 0, count)
    }
    fn judge(&mut self, u: &mut FogonaAbUpdater) -> Result<Sector, Error> {
        u.judge();
        u.manifest(self)
    }
    fn digest(&self, u: &FogonaAbUpdater, sectors: u32) -> Result<[u8; 32], Error> {
        u.digest(sectors)
    }
    fn switch(&mut self, u: &mut FogonaAbUpdater, sectors: u32, digest: &[u8; 32]) -> Result<(), Error> {
        u.switch(self, sectors, digest)
    }
    fn go_back(&mut self, u: &mut FogonaAbUpdater) -> Result<(), Error> {
        u.go_back(self)
    }
    fn healthy(&mut self, u: &mut FogonaAbUpdater) -> Result<&'static str, Error> {
        let stamp = self.stamp;
        match slot_health::mark_or_hold(self, &stamp) {
            Ok(Marked::Already) => Ok("already"),
            Ok(Marked::Now) => Ok("ok"),
            Ok(Marked::Held) => {
                u.hold();
                Ok("held")
            }
            Err(()) => Err(Error::Io),
        }
    }
}

// ---- A phone, and the requests ----

/// The system that runs: from which slot, and from which it does as Storage found; Storage's
/// writer; and the manifest the supervisor has passed, with the digest it then took.
struct Running<K: Kind> {
    slot: usize,
    found: Option<usize>,
    writer: K::Writer,
    passed: Option<(Sector, ota::Manifest, [u8; 32])>,
}
struct Phone<K: Kind> {
    disk: K,
    running: Option<Running<K>>,
}
impl<K: Kind> Phone<K> {
    fn copy(&self) -> Phone<K> {
        const { assert!(!std::mem::needs_drop::<K::Writer>()) };
        // SAFETY: plain data (nothing to drop), and the copy is a phone of its own.
        let running = self.running.as_ref().map(|r| Running { slot: r.slot, found: r.found, writer: unsafe { std::ptr::read(&r.writer) }, passed: r.passed });
        let mut disk = self.disk.clone();
        disk.slots().log.clear();
        Phone { disk, running }
    }
    fn state(&mut self) -> Vec<Value> {
        let mut state = vec![self.disk.records()];
        state.extend(self.disk.slots().names());
        for slot in [self.running.as_ref().map(|r| r.slot), self.running.as_ref().and_then(|r| r.found)] {
            state.push(Value::Int(slot.map_or(2, |n| n as i64)));
        }
        state
    }
    /// The components start in the system of `slot`.
    fn run(&mut self, slot: usize) {
        let (found, writer) = self.disk.open(slot);
        self.running = Some(Running { slot, found, writer, passed: None });
    }
}

/// The supervisor's check of a manifest (supervisor.c `ota_checked`): `digest` once Storage has read the image back.
fn checked<K: Kind>(m: &Sector, floor: u32, digest: Option<&[u8; 32]>, u: &mut K::Writer) -> Result<ota::Manifest, Refusal> {
    let owners = m[4..8] == ota::OWNER_KEY_ID.to_le_bytes();
    let manifest = if owners {
        ota::check_owner(m, target(K::PLAY), floor, SLOT, sha, p256)?
    } else {
        ota::check(m, target(K::PLAY), &[(1, key(RELEASE))], floor, SLOT, sha, p256)?
    };
    if let Some(digest) = digest {
        ota::matches(&manifest, digest)?;
    }
    if owners {
        ota::approved(m, u.staged().approved().as_ref(), sha)?;
    }
    Ok(manifest)
}
fn refused(why: Refusal) -> &'static str {
    match why {
        // A sector that is no manifest at all is nobody's either.
        Refusal::Signature | Refusal::Format => "signature",
        Refusal::Version => "version",
        Refusal::Approval => "approval",
        Refusal::Digest => "digest",
        other => panic!("{other:?}"),
    }
}
fn answer(r: Result<&'static str, Error>) -> &'static str {
    match r {
        Ok(answer) => answer,
        Err(Error::Approval) => "approval",
        Err(Error::Trial) => "trial",
        Err(Error::Order) => "order",
        Err(Error::Digest) => "digest",
        Err(Error::NoPrevious) => "noprevious",
        Err(Error::NoTry) => "notry",
        Err(Error::NothingToKeep) => "nothing",
        Err(Error::Io) => "io",
        // (Without a slot there are no sectors to hash either.)
        Err(Error::Unavailable | Error::Bounds) => "unavailable",
        Err(other) => panic!("{other:?}"),
    }
}

fn ask<K: Kind>(p: &mut Phone<K>, request: &Value) -> &'static str {
    let (disk, r) = (&mut p.disk, p.running.as_mut().expect("a system runs"));
    let floor = system(disk.slots().cells[r.slot][0]).version;
    let u = &mut r.writer;
    let done = match request.at(0).str() {
        "Put" => disk.write(u, SLOT - 1, &system(request.at(1).str()).manifest[K::PLAY as usize]).map(|()| "ok"),
        "Write" => {
            let image = &system(request.at(1).str()).image;
            CELLS[..2].iter().try_for_each(|&(from, to)| disk.write(u, from, &image[from as usize * 512..to as usize * 512])).map(|()| "ok")
        }
        "Hash" => disk.hash(u, CELLS[1].1).map(|_| "ok"),
        "SayYes" => u.approve(&sha(&system(request.at(1).str()).manifest[K::PLAY as usize][..ota::OWNER_BLOCK]), request.at(2).str() == "try").map(|()| "ok"),
        "Judge" => disk.judge(u).map(|m| {
            let verdict = checked::<K>(&m, floor, None, u);
            r.passed = verdict.ok().map(|manifest| (m, manifest, [0; 32]));
            verdict.map_or_else(refused, |_| "ok")
        }),
        "Compare" => {
            let (m, manifest, _) = r.passed.take().expect("the supervisor passed one");
            disk.digest(u, manifest.sectors()).map(|digest| match checked::<K>(&m, floor, Some(&digest), u) {
                Err(why) => refused(why),
                Ok(_) => {
                    r.passed = Some((m, manifest, digest));
                    "ok"
                }
            })
        }
        "Switch" => {
            let (_, manifest, digest) = r.passed.take().expect("the supervisor compared the digest");
            disk.switch(u, manifest.sectors(), &digest).map(|()| "ok")
        }
        "SayBack" => u.approve_back(disk).map(|()| "ok"),
        "GoBack" => disk.go_back(u).map(|()| "ok"),
        "Healthy" => disk.healthy(u),
        "Keep" => u.keep(disk).map(|()| "ok"),
        other => panic!("what is {other}?"),
    };
    answer(done)
}

/// The changes of the slots' records alone, from `before` on. Of the bootloader's own steps those
/// that only choose the boot LUN are not seen one by one (Motorola's code; our model of it says
/// where it ends).
fn records_only(before: &Value, changes: &[Value]) -> Vec<Value> {
    let mut seen = vec![t([before.at(1).clone(), before.at(2).clone()])];
    for c in changes {
        let now = t([c.at(1).at(1).clone(), c.at(1).at(2).clone()]);
        if seen.last() != Some(&now) {
            seen.push(now);
        }
    }
    seen.split_off(1)
}

/// The phone in the row's state, reached from the row before as the model did.
fn reach<K: Kind>(row: &Row, before: &Phone<K>, does: &[Value], step: &Value) -> Phone<K> {
    let mut p = before.copy();
    let was = p.disk.records();
    match step.at(0).str() {
        "power on" => {
            let slot = p.disk.start().expect("a slot starts");
            p.run(slot);
        }
        "components start again" => p.run(p.running.as_ref().unwrap().slot),
        "its loader refuses the image" => {
            p.disk.start();
        }
        "power cut in the bootloader after" => {
            let steps = &does[0].at(1).list()[..step.at(1).int() as usize];
            p.disk.slots().stop = records_only(&was, steps).len();
            p.disk.start();
            p.disk.choose_lun(row.state[0].at(0).int());
        }
        "power cut" => {
            p.running = None;
            p.disk.slots().cut(&row.state[1..3], step);
        }
        "power cut in" => {
            p.disk.slots().stop = step.at(3).int() as usize;
            ask(&mut p, step.at(1));
            p.running = None;
            p.disk.slots().cut(&row.state[1..3], step);
        }
        _ => {
            ask(&mut p, step);
        }
    }
    let slots = p.disk.slots();
    (slots.stop, slots.off) = (usize::MAX, false);
    p
}
fn check<K: Kind>(row: &Row, phone: &Phone<K>) {
    for does in &row.does {
        let [request, fx, out] = does.list() else { panic!("{does:?}") };
        let mut p = phone.copy();
        if request.at(0).str() == "Start" {
            let was = p.disk.records();
            let slot = p.disk.start();
            let real = records_only(&was, &p.disk.slots().log);
            assert_eq!((slot.map_or(2, |n| n as i64), real), (out.int(), records_only(&was, fx.list())), "power on after {:?}", row.from);
            let end = fx.list().last().map_or(was, |c| c.at(1).clone());
            assert_eq!(p.disk.records(), end, "power on after {:?}", row.from);
            continue;
        }
        let answer = ask(&mut p, request);
        assert_eq!((answer, &p.disk.slots().log[..]), (out.str(), fx.list()), "{request:?} after {:?}", row.from);
    }
}

fn play_kind<K: Kind>(rows: &[Row]) -> usize {
    let mut phones: Vec<Phone<K>> = Vec::with_capacity(rows.len());
    for row in rows {
        let mut phone = match &row.from {
            None => Phone { disk: K::new(), running: None },
            Some((before, step)) => reach(row, &phones[*before], &rows[*before].does, step),
        };
        assert_eq!(phone.state(), row.state, "after {:?}", row.from);
        phones.push(phone);
    }
    let some = rows.len().div_ceil(4);
    std::thread::scope(|scope| {
        for (rows, phones) in rows.chunks(some).zip(phones.chunks(some)) {
            scope.spawn(move || rows.iter().zip(phones).for_each(|(row, phone)| check(row, phone)));
        }
    });
    rows.iter().map(|row| row.does.len()).sum()
}
pub fn play(rows: &[Row], moto_g_play: bool) -> usize {
    if moto_g_play { play_kind::<Play>(rows) } else { play_kind::<Pure>(rows) }
}
