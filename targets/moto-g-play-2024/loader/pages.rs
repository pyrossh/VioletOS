//! The page tables the loader makes for itself: each address is its own, and only what is named is
//! there at all, so that no guess of the processor's can touch what belongs to the secure firmware.

const TABLE: u64 = 3;
const BLOCK: u64 = 1;
const PAGE: u64 = 3;
const ACCESSED: u64 = 1 << 10;
const SHARED: u64 = 3 << 8;
const NEVER_RUN: u64 = 3 << 53;
/// MAIR_EL1, as seL4 sets it: what the number of a kind of memory means.
pub const KINDS: u64 = 0x0000_bbff_440c_0400;

pub const fn kind(number: u64) -> u64 {
    number << 2 | ACCESSED
}
/// The loader itself: cached, and it runs.
pub const CODE: u64 = kind(4) | SHARED;
pub const DATA: u64 = CODE | NEVER_RUN;
pub const UNCACHED: u64 = kind(3) | SHARED | NEVER_RUN;
pub const DEVICE: u64 = kind(0) | NEVER_RUN;

const GIGA: u64 = 1 << 30;
const MEGA: u64 = 2 << 20;
const LAST: u64 = 512 * GIGA;

type Entries = [u64; 512];
#[repr(C, align(4096))]
pub struct Tables {
    top: Entries,
    giga: Entries,
    mega: [Entries; 4],
    page: [Entries; 12],
    megas: usize,
    pages: usize,
}

/// The table that `entry` names or, in its place, a new one that says the same of each 512th of it.
fn below(entry: &mut u64, tables: &mut [Entries], used: &mut usize, shift: u32, leaf: u64) -> Option<usize> {
    let first = tables.as_ptr() as u64;
    if *entry & 3 == TABLE {
        return Some((((*entry & !4095) - first) / 4096) as usize);
    }
    let table = tables.get_mut(*used)?;
    let whole = *entry;
    table.iter_mut().enumerate().for_each(|(i, e)| *e = if whole & 3 == BLOCK { whole & !3 | (i as u64) << shift | leaf } else { 0 });
    *entry = table.as_ptr() as u64 | TABLE;
    *used += 1;
    Some(*used - 1)
}

impl Tables {
    pub const fn new() -> Self {
        Tables { top: [0; 512], giga: [0; 512], mega: [[0; 512]; 4], page: [[0; 512]; 12], megas: 0, pages: 0 }
    }
    /// Nothing is mapped.
    pub fn clear(&mut self) {
        self.top.fill(0);
        self.giga.fill(0);
        (self.megas, self.pages) = (0, 0);
        self.top[0] = self.giga.as_ptr() as u64 | TABLE;
    }
    /// What TTBR0_EL1 takes.
    pub fn root(&self) -> u64 {
        self.top.as_ptr() as u64
    }
    /// The first 512 GiB, a gigabyte at a time.
    pub fn gigabytes(&mut self, of: impl Fn(u64) -> u64) {
        self.giga.iter_mut().zip((0..).step_by(GIGA as usize)).for_each(|(e, at)| *e = at | of(at) | BLOCK);
    }
    /// Map the pages that `from..to` touches. False if that takes more tables than there are.
    pub fn map(&mut self, from: u64, to: u64, kind: u64) -> bool {
        if to <= from {
            return true;
        }
        if to > LAST - 4095 {
            return false;
        }
        let (mut at, end) = (from & !4095, to.next_multiple_of(4096));
        while at < end {
            let whole = |size: u64, entry: u64| at % size == 0 && end - at >= size && entry & 3 != TABLE;
            let giga = &mut self.giga[(at >> 30) as usize];
            if whole(GIGA, *giga) {
                *giga = at | kind | BLOCK;
                at += GIGA;
                continue;
            }
            let Some(i) = below(giga, &mut self.mega, &mut self.megas, 21, BLOCK) else { return false };
            let mega = &mut self.mega[i][(at >> 21) as usize % 512];
            if whole(MEGA, *mega) {
                *mega = at | kind | BLOCK;
                at += MEGA;
                continue;
            }
            let Some(i) = below(mega, &mut self.page, &mut self.pages, 12, PAGE) else { return false };
            let stop = end.min((at & !(MEGA - 1)) + MEGA);
            for at in (at..stop).step_by(4096) {
                self.page[i][(at >> 12) as usize % 512] = at | kind | PAGE;
            }
            at = stop;
        }
        true
    }
    /// What an address is mapped as, without where to.
    #[cfg(test)]
    pub fn at(&self, address: u64) -> Option<u64> {
        const WHERE: u64 = 0x0000_ffff_ffff_f000;
        let table = |tables: &[Entries], entry: u64| ((entry & WHERE) - tables.as_ptr() as u64) as usize / 4096;
        assert_eq!(self.top[0], self.giga.as_ptr() as u64 | TABLE);
        let mut entry = (self.giga[(address >> 30) as usize], GIGA);
        if entry.0 & 3 == TABLE {
            entry = (self.mega[table(&self.mega, entry.0)][(address >> 21) as usize % 512], MEGA);
        }
        if entry.0 & 3 == TABLE && entry.1 == MEGA {
            entry = (self.page[table(&self.page, entry.0)][(address >> 12) as usize % 512], 4096);
        }
        (entry.0 & 1 != 0).then(|| {
            assert_eq!(entry.0 & WHERE, address & !(entry.1 - 1), "{address:#x} is not where it says");
            entry.0 & !WHERE & !3
        })
    }
}
