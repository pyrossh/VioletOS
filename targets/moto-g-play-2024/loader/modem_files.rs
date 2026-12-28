//! The files that the modem asks Radio for: what Android's modem services keep for it on `persist`,
//! and the operators' settings from the partitions beside its firmware. They are read here, because
//! Radio does not reach the disk. All of it is good to have, and none is needed. Host tests:
//! tests/integration/scenarios/play_firmware.rs.
use super::ext4::{Volume, BLOCK};
use super::handoff::{Files, FILES};
use super::partitions::{Disk, Name, Partition, Partitions, Within};
use super::word::characters;

// What was found, for USB (memory.h FG_RFS_FLAG_*).
const PERSIST: u32 = 1 << 0;
const PERSIST_FILES: u32 = 1 << 1;
const HOB: u32 = 1 << 2;
const DHOB: u32 = 1 << 3;
const ANY: u32 = 1 << 4;
const FSG: u32 = 1 << 5;
const FSG_FILES: u32 = 1 << 6;
const MODEM: u32 = 1 << 7;
const MODEM_FILES: u32 = 1 << 8;

/// Where a file is from, for USB.
#[derive(Clone, Copy)]
enum Source {
    Persist = 1,
    Hob,
    Dhob,
    Fsg,
    Modem,
}
#[derive(PartialEq)]
enum Put {
    Done,
    Not,
    /// There is no room for it.
    Large,
}

/// A path, of parts.
struct Path([u8; 96], usize);
impl Path {
    fn of(parts: &[&[u8]]) -> Self {
        let mut path = Path([0; 96], 0);
        for part in parts {
            let room = &mut path.0[path.1..];
            let bytes = part.len().min(room.len());
            room[..bytes].copy_from_slice(&part[..bytes]);
            path.1 += bytes;
        }
        path
    }
    fn bytes(&self) -> &[u8] {
        &self.0[..self.1]
    }
    fn text(&self) -> &str {
        core::str::from_utf8(self.bytes()).unwrap_or("")
    }
}

/// The files that are there already, one after the other in `memory`, and the list of them.
struct Shelf<'a> {
    list: &'a Files,
    memory: &'a mut [u8],
}
impl Shelf<'_> {
    fn count(&self) -> usize {
        self.list.file_count.get() as usize
    }
    fn flag(&self, flag: u32) {
        self.list.flags.set(self.list.flags.get() | flag);
    }
    fn found(&self, bit: u32) {
        self.list.found_mask.set(self.list.found_mask.get() | 1 << bit);
    }
    fn has(&self, name: &Path) -> bool {
        self.list.files[..self.count()].iter().any(|f| characters(&f.path).eq(name.bytes().iter().copied()))
    }
    /// Whether another may come, of this name.
    fn takes(&self, name: &Path) -> bool {
        self.count() < self.list.files.len() && name.1 < self.list.files[0].path.len() && !self.has(name)
    }
    fn free(&self) -> usize {
        self.list.total_bytes.get().next_multiple_of(4) as usize
    }
    /// What `read` put into the free memory is a file of this name.
    fn add(&mut self, name: &Path, bytes: usize, source: Source) {
        let (from, file) = (self.free(), &self.list.files[self.count()]);
        file.path.iter().zip(name.bytes()).for_each(|(to, &c)| to.set(c));
        file.offset.set(from as u32);
        file.size.set(bytes as u32);
        file.source.set(source as u8);
        self.list.total_bytes.set((from + bytes) as u32);
        self.list.file_count.set(self.count() as u32 + 1);
        self.flag(ANY);
    }
    fn file<D: Disk>(&mut self, files: &mut Volume<Within<'_, D>>, path: &Path, name: &Path, source: Source) -> Put {
        if !self.takes(name) {
            return Put::Not;
        }
        let Some(size) = files.file(path.text()).map(|f| f.size() as usize).filter(|&n| n != 0) else { return Put::Not };
        let from = self.free();
        let Some(into) = self.memory.get_mut(from..).and_then(|m| m.get_mut(..size)) else { return Put::Large };
        if files.load(path.text(), into) != Some(size) {
            return Put::Not;
        }
        self.add(name, size, source);
        Put::Done
    }
    /// From the first of these directories that has it.
    fn first<D: Disk>(&mut self, files: &mut Volume<Within<'_, D>>, directories: [&str; 2], path: &str, name: &Path, source: Source) -> Put {
        let mut put = Put::Not;
        for directory in directories {
            put = self.file(files, &Path::of(&[directory.as_bytes(), b"/", path.as_bytes()]), name, source);
            if put != Put::Not {
                break;
            }
        }
        put
    }
    /// What else is in a directory, but no logs. Six places are left for the operators' settings.
    fn directory<D: Disk>(&mut self, files: &mut Volume<Within<'_, D>>, from: &str, to: &str) {
        let most = self.list.files.len() - 6;
        if self.count() >= most {
            return;
        }
        let (mut names, mut n) = ([([0; 31], 0); 12], 0);
        files.files(from, |name| {
            let log = name.ends_with(b"_report.txt") || name.starts_with(b"modem_efs_log") || name == b"mot_efs_buffered_log.txt";
            if (1..32).contains(&name.len()) && !log && !self.has(&Path::of(&[to.as_bytes(), b"/", name])) {
                names[n].0[..name.len()].copy_from_slice(name);
                names[n].1 = name.len();
                n += 1;
            }
            n < names.len()
        });
        for (name, bytes) in &names[..n] {
            if self.count() < most {
                let [path, name] = [from, to].map(|d| Path::of(&[d.as_bytes(), b"/", &name[..*bytes]]));
                self.file(files, &path, &name, Source::Persist);
            }
        }
    }
    /// The start of a whole partition as a file, if anything was ever written to it.
    fn partition(&mut self, disk: &mut impl Disk, partition: Partition, name: &str, source: Source) -> Option<()> {
        let name = Path::of(&[name.as_bytes()]);
        let from = self.free();
        let blocks = (partition.blocks as usize).min(16).min(self.memory.len().saturating_sub(from) / BLOCK);
        if !self.takes(&name) || blocks == 0 {
            return None;
        }
        let data = disk.blocks(partition.unit, partition.first, blocks as u32)?;
        if matches!(data[0], 0 | 0xff) && data[..BLOCK].iter().all(|&b| b == data[0]) {
            return None;
        }
        self.memory[from..from + data.len()].copy_from_slice(data);
        let bytes = data.len();
        self.add(&name, bytes, source);
        Some(())
    }

    fn from_persist<D: Disk>(&mut self, files: &mut Volume<Within<'_, D>>) {
        const OWN: &str = "/rfs/msm/mpss";
        const WRITTEN: &str = "/rfs/msm/mpss/readwrite";
        for (bit, path) in (16..).zip([OWN, WRITTEN, "/rfs/shared", "/fps"]) {
            if files.find(path).is_some() {
                self.found(bit);
            }
        }
        // What the phone cannot call without comes first.
        const FIRST: [&str; 11] = ["shob.bin", "dhob.bin", "dhob.bin.bak", "ticf.bin", "datablock/id", "datablock/slid", "mot_rfs/imei_sv", "prsrvd/id", "prsrvd/iccid", "efs_file_copy_done", "server_check.txt"];
        for (bit, path) in (0..).zip(FIRST) {
            if self.first(files, [WRITTEN, OWN], path, &Path::of(&[b"/readwrite/", path.as_bytes()]), Source::Persist) == Put::Done {
                self.found(bit);
            }
        }
        self.directory(files, WRITTEN, "/readwrite");
        self.directory(files, OWN, "/readwrite");
        self.directory(files, "/rfs/msm/mpss/datablock", "/readwrite/datablock");
        self.directory(files, "/rfs/msm/mpss/mot_rfs", "/readwrite/mot_rfs");
        self.directory(files, "/rfs/msm/mpss/prsrvd", "/readwrite/prsrvd");
        self.directory(files, "/rfs/shared", "/shared");
    }
    fn settings<D: Disk>(&mut self, files: &mut Volume<Within<'_, D>>, directories: [&str; 2], path: &str, name: &str, bit: u32, source: Source) -> Put {
        let put = self.first(files, directories, path, &Path::of(&[b"/readonly/vendor/fsg/", name.as_bytes()]), source);
        if put == Put::Done {
            self.found(bit);
        }
        put
    }
    fn from_fsg<D: Disk>(&mut self, files: &mut Volume<Within<'_, D>>) {
        const WANTED: [&str; 7] = ["tmo_usa_stock.mbn", "mcfg_hw/mbn_hw.dig", "mcfg_sw/mbn_sw.dig", "mcfg_hw/mbn_hw.txt", "mcfg_sw/mbn_sw.txt", "oem_hw.txt", "oem_sw.txt"];
        for (bit, path) in (20..).zip(WANTED) {
            if self.settings(files, ["", "/vendor/fsg"], path, path, bit, Source::Fsg) == Put::Large && bit == 20 {
                self.found(27);
            }
        }
    }
    /// The same from the modem's firmware, where the other partition had none.
    fn from_modem<D: Disk>(&mut self, files: &mut Volume<Within<'_, D>>) {
        const WANTED: [(&str, &str, u32); 7] = [
            ("mbn_hw.dig", "mcfg_hw/mbn_hw.dig", 21),
            ("mbn_hw.txt", "mcfg_hw/mbn_hw.txt", 23),
            ("mbn_sw.txt", "mcfg_sw/mbn_sw.txt", 24),
            ("oem_hw.txt", "oem_hw.txt", 25),
            ("oem_sw.txt", "oem_sw.txt", 26),
            ("mcfg_hw.mbn", "mcfg_hw/mcfg_hw.mbn", 28),
            ("mcfg_sw.mbn", "mcfg_sw/mcfg_sw.mbn", 29),
        ];
        for (path, name, bit) in WANTED {
            if self.list.found_mask.get() >> bit & 1 == 0 {
                self.settings(files, ["/image", ""], path, name, bit, Source::Modem);
            }
        }
    }
}

/// Fill `memory` with them, and `list` with what they are. Both are empty.
pub fn gather<D: Disk>(disk: &mut D, partitions: &Partitions, list: &Files, memory: &mut [u8]) {
    list.magic.set(FILES);
    let mut shelf = Shelf { list, memory };
    match partitions.get(Name::Persist) {
        None => list.persist_err.set(-200i32 as u32),
        Some(partition) => {
            shelf.flag(PERSIST);
            match (Within { disk: &mut *disk, partition }).volume() {
                None => list.persist_err.set(-1i32 as u32),
                Some(mut files) => {
                    shelf.flag(PERSIST_FILES);
                    shelf.from_persist(&mut files);
                }
            }
        }
    }
    for partition in partitions.in_order(Name::FsgA, Name::FsgB, Name::Fsg) {
        shelf.flag(FSG);
        if let Some(mut files) = (Within { disk: &mut *disk, partition }).volume() {
            shelf.flag(FSG_FILES);
            shelf.from_fsg(&mut files);
            break;
        }
    }
    for partition in partitions.in_order(Name::ModemA, Name::ModemB, Name::Modem) {
        shelf.flag(MODEM);
        if let Some(mut files) = (Within { disk: &mut *disk, partition }).volume() {
            shelf.flag(MODEM_FILES);
            shelf.from_modem(&mut files);
            break;
        }
    }
    for (name, flag, bytes, path, source) in [
        (Name::Hob, HOB, &list.hob_part_bytes, "/readwrite/shob.bin", Source::Hob),
        (Name::Dhob, DHOB, &list.dhob_part_bytes, "/readwrite/dhob.bin", Source::Dhob),
    ] {
        if let Some(partition) = partitions.get(name) {
            shelf.flag(flag);
            bytes.set(partition.blocks.saturating_mul(BLOCK as u32));
            shelf.partition(disk, partition, path, source);
        }
    }
}

/// The modem's own memory, as it left it on the disk: Radio hands it a copy, and never writes it
/// back. Without all three, whole and there once, the modem must not start: it would make new ones,
/// and lose what makes it this phone.
pub fn own_memory<D: Disk>(disk: &mut D, partitions: &Partitions, into: [&mut [u8]; 3], mut log: impl FnMut(&str, u64)) -> Option<[u32; 3]> {
    log("modem: UFS inventory validity ", partitions.sound as u64);
    if !partitions.sound {
        return None;
    }
    let mut sizes = [0; 3];
    for (i, (into, name)) in into.into_iter().zip([Name::Modem1, Name::Modem2, Name::ModemCommon]).enumerate() {
        let partition = partitions.get(name)?;
        let bytes = partition.blocks as usize * BLOCK;
        let value = (i as u64 + 1) << 32 | bytes as u64;
        let into = into.get_mut(..bytes)?;
        log("modem: UFS reading EFS id/bytes ", value);
        for (part, first) in into.chunks_mut(super::ext4::RUN as usize * BLOCK).zip((partition.first..).step_by(super::ext4::RUN as usize)) {
            part.copy_from_slice(disk.blocks(partition.unit, first, (part.len() / BLOCK) as u32)?);
        }
        sizes[i] = bytes as u32;
        log("modem: stock EFS mirror id/bytes ", value);
    }
    Some(sizes)
}
