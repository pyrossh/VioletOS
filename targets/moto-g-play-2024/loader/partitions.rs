//! The partitions the loader reads, by the tables at the start of the phone's six disk units. The
//! loader never writes any.
use super::ext4;
use super::ext4::{le16, le32, BLOCK};
use super::journal::crc_update;

const UNITS: u32 = 6;

pub trait Disk {
    /// `count` blocks of a unit, up to ext4::RUN of them.
    fn blocks(&mut self, unit: u32, first: u32, count: u32) -> Option<&[u8]>;
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Partition {
    pub unit: u32,
    pub first: u32,
    pub blocks: u32,
    /// Byte 54 of its entry: of a slot, the bits below.
    marks: u8,
    /// Its type says that its slot is not the one that starts (slot_health.rs).
    inactive: bool,
}
const PRIORITY: u8 = 3;
const ACTIVE: u8 = 4;
const SUCCESSFUL: u8 = 0x40;
const UNBOOTABLE: u8 = 0x80;
const INACTIVE: [u8; 16] = [0xd4, 0x6c, 0x03, 0x77, 0xd5, 0x03, 0xbb, 0x42, 0x8e, 0xd1, 0x37, 0xe5, 0xa8, 0x8b, 0xaa, 0x34];

#[derive(Clone, Copy)]
pub enum Name {
    /// The modem's own memory, twice, and what both have in common.
    Modem1,
    Modem2,
    ModemCommon,
    BootA,
    BootB,
    ModemA,
    ModemB,
    Modem,
    FsgA,
    FsgB,
    Fsg,
    Persist,
    Hob,
    Dhob,
}
const NAMES: [&str; 14] = ["modemst1", "modemst2", "fsc", "boot_a", "boot_b", "modem_a", "modem_b", "modem", "fsg_a", "fsg_b", "fsg", "persist", "hob", "dhob"];

pub struct Partitions {
    found: [Option<Partition>; NAMES.len()],
    /// Every unit's table is whole, and the modem's own three are there no more than once. What it
    /// keeps there cannot be had again, so nothing is read of it when this is in doubt.
    pub sound: bool,
}

fn le64(d: &[u8], at: usize) -> u64 {
    le32(d, at) as u64 | (le32(d, at + 4) as u64) << 32
}
fn named(entry: &[u8], name: &str) -> bool {
    let mut written = entry[56..128].chunks_exact(2).map(|c| le16(c, 0));
    name.bytes().all(|c| written.next() == Some(c as u16)) && written.next() == Some(0)
}

impl Partitions {
    pub fn read(disk: &mut impl Disk) -> Self {
        let mut all = Partitions { found: [None; NAMES.len()], sound: true };
        for unit in 0..UNITS {
            // A unit without a table has none of these.
            if disk.blocks(unit, 1, 1).is_some_and(|h| h.starts_with(b"EFI PART")) && all.unit(disk, unit).is_none() {
                all.sound = false;
            }
        }
        all
    }
    fn unit(&mut self, disk: &mut impl Disk, unit: u32) -> Option<()> {
        let head = disk.blocks(unit, 1, 1)?;
        let bytes = le32(head, 12) as usize;
        if !(92..=BLOCK).contains(&bytes) || !crc_update(crc_update(crc_update(!0, &head[..16]), &[0; 4]), &head[20..bytes]) != le32(head, 16) {
            return None;
        }
        let (usable, last_usable, table) = (le64(head, 40), le64(head, 48), le64(head, 72));
        let (count, size, sum) = (le32(head, 80), le32(head, 84), le32(head, 88));
        let blocks = (count as usize * 128).div_ceil(BLOCK) as u64;
        if table < 2 || count > 128 || size != 128 || last_usable > u32::MAX as u64 || last_usable < usable || usable < table + blocks {
            return None;
        }
        if count == 0 {
            return Some(());
        }
        let entries = &disk.blocks(unit, table as u32, blocks as u32)?[..count as usize * 128];
        if !crc_update(!0, entries) != sum {
            return None;
        }
        for e in entries.chunks_exact(128) {
            let Some(i) = NAMES.iter().position(|n| named(e, n)) else { continue };
            let (first, last) = (le64(e, 32), le64(e, 40));
            let whole = (usable..=last_usable).contains(&first) && (first..=last_usable).contains(&last);
            if whole && self.found[i].is_none() {
                self.found[i] = Some(Partition { unit, first: first as u32, blocks: (last - first + 1) as u32, marks: e[54], inactive: e[..16] == INACTIVE });
            } else if i <= Name::ModemCommon as usize {
                return None;
            }
        }
        Some(())
    }
    pub fn get(&self, name: Name) -> Option<Partition> {
        self.found[name as usize]
    }
    /// The phone started from slot B, or would.
    fn prefers_b(&self) -> bool {
        let rank = |p: Partition| {
            let boots = p.marks & UNBOOTABLE == 0;
            (!p.inactive, boots && p.marks & ACTIVE != 0, if boots { p.marks & PRIORITY } else { 0 })
        };
        self.get(Name::BootB).map(rank) > self.get(Name::BootA).map(rank)
    }
    /// Those of a slot, the one the phone starts from first, and then the one without.
    pub fn in_order(&self, a: Name, b: Name, one: Name) -> impl Iterator<Item = Partition> {
        let [a, b, one] = [a, b, one].map(|n| self.get(n));
        if self.prefers_b() { [b, a, one] } else { [a, b, one] }.into_iter().flatten()
    }
    /// This image runs from the one active slot, which nobody has marked good yet (as
    /// slot_health.rs decides it). False whenever that is in doubt.
    pub fn on_trial(&self, disk: &mut impl Disk, stamp: &[u8]) -> bool {
        let active = |name| self.get(name).filter(|p| p.marks & (UNBOOTABLE | ACTIVE) == ACTIVE);
        let ((Some(slot), None) | (None, Some(slot))) = (active(Name::BootA), active(Name::BootB)) else { return false };
        // The boot image's header is one block; the stamp is 64 bytes into the kernel.
        slot.marks & SUCCESSFUL == 0 && slot.blocks >= 2 && disk.blocks(slot.unit, slot.first + 1, 1).is_some_and(|b| b[64..].starts_with(stamp))
    }
}

/// One partition as a disk of its own.
pub struct Within<'a, D> {
    pub disk: &'a mut D,
    pub partition: Partition,
}
impl<D: Disk> ext4::Disk for Within<'_, D> {
    fn blocks(&mut self, first: u64, count: u64) -> Option<&[u8]> {
        if first.checked_add(count)? > self.partition.blocks as u64 {
            return None;
        }
        self.disk.blocks(self.partition.unit, self.partition.first + first as u32, count as u32)
    }
}
impl<'a, D: Disk> Within<'a, D> {
    /// The file system on it.
    pub fn volume(self) -> Option<ext4::Volume<Self>> {
        let bytes = self.partition.blocks as u64 * BLOCK as u64;
        ext4::Volume::open(self, bytes)
    }
}
