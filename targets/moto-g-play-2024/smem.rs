//! The memory that the phone's processors share (SMEM): one table of heaps, each for two of them or
//! for all, and in each heap items by their numbers. Nothing here trusts what is in it.
use super::machine::{barrier, get, put, until};

pub const MEMORY: usize = 0x4600_0000;
const TABLE: usize = 0x1f_f000;
/// Who writes into it holds this first (the fourth of Qualcomm's mutexes).
const LOCK: usize = 0x0034_3000;
const THIS: u32 = 1;
/// Whose the heap for all of them is.
pub const EVERYONE: u32 = 0xfffe_fffe;

/// The numbers go into the log.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fault {
    Table = 2,
    /// No such heap.
    Missing = 3,
    Broken = 4,
    /// The item is there, but too small.
    Size = 5,
    Full = 6,
    Locked = 7,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Item {
    pub at: usize,
    pub bytes: u32,
}

/// Do `work` while no other processor changes it. None if one of them keeps it.
pub fn locked<T>(work: impl FnOnce() -> T) -> Option<T> {
    let held = until(100_000, || {
        put(LOCK, THIS);
        get(LOCK) == THIS
    });
    held.then(|| {
        let result = work();
        barrier();
        put(LOCK, 0);
        barrier();
        result
    })
}

pub struct Heap {
    at: usize,
    bytes: u32,
}
impl Heap {
    /// Where the table says something of a heap that is theirs: `of` knows the two by their
    /// numbers, 16 bits each.
    fn entries(of: impl Fn(u32) -> bool) -> Result<impl Iterator<Item = usize>, Fault> {
        let table = MEMORY + TABLE;
        let count = get(table + 8);
        if get(table) != u32::from_le_bytes(*b"$TOC") || get(table + 4) != 1 || count > 84 {
            return Err(Fault::Table);
        }
        Ok((0..count as usize).map(move |i| table + 32 + 48 * i).filter(move |e| of(get(e + 12))))
    }
    pub fn open(of: impl Fn(u32) -> bool) -> Result<Self, Fault> {
        Self::at(Self::entries(of)?.next().ok_or(Fault::Missing)?)
    }
    fn at(entry: usize) -> Result<Self, Fault> {
        let [from, bytes, hosts] = [0, 4, 12].map(|at| get(entry + at));
        let end = TABLE as u32;
        if from == 0 || from % 4096 != 0 || bytes < 32 || bytes % 8 != 0 || from >= end || bytes > end - from {
            return Err(Fault::Table);
        }
        let at = MEMORY + from as usize;
        if [0, 4, 8].map(|i| get(at + i)) != [u32::from_le_bytes(*b"$PRT"), hosts, bytes] {
            return Err(Fault::Broken);
        }
        Ok(Heap { at, bytes })
    }
    /// Where the items end, and where others begin that grow towards them.
    fn ends(&self) -> Result<(u32, u32), Fault> {
        let (end, others) = (get(self.at + 12), get(self.at + 16));
        let good = (end | others) % 4 == 0 && 32 <= end && end <= others && others <= self.bytes;
        good.then_some((end, others)).ok_or(Fault::Broken)
    }
    pub fn find(&self, number: u32) -> Result<Option<Item>, Fault> {
        let (end, _) = self.ends()?;
        let mut from = 32;
        while from < end {
            let left = (end - from).checked_sub(16).ok_or(Fault::Broken)?;
            let at = self.at + from as usize;
            let [mark, bytes, padding] = [0, 4, 8].map(|i| get(at + i));
            let (before, behind) = (padding >> 16, padding & 0xffff);
            if mark & 0xffff != 0xa5a5 || (bytes | before) % 4 != 0 || behind > bytes || before > left || bytes > left - before {
                return Err(Fault::Broken);
            }
            if mark >> 16 == number {
                return Ok(Some(Item { at: at + 16 + before as usize, bytes: bytes - behind }));
            }
            from += 16 + before + bytes;
        }
        Ok(None)
    }
    /// One that its writer keeps in its cache: these begin at the heap's end, each with its mark
    /// behind it, and the marks are on lines of the cache of their own.
    fn find_cached(&self, number: u32, line: u32) -> Option<Item> {
        let (_, others) = self.ends().ok()?;
        let line = if (16..=256).contains(&line) && line.is_power_of_two() { line } else { 32 };
        let mark = 16u32.next_multiple_of(line);
        let mut from = self.bytes.checked_sub(mark).filter(|_| others < self.bytes)?;
        while from >= others.max(32) {
            let at = self.at + from as usize;
            let [name, bytes, padding] = [0, 4, 8].map(|i| get(at + i));
            let behind = padding & 0xffff;
            if name & 0xffff != 0xa5a5 || bytes % 4 != 0 || behind > bytes || bytes > from - 32 || from - bytes < others {
                return None;
            }
            if name >> 16 == number && bytes > behind {
                return Some(Item { at: at - bytes as usize, bytes: bytes - behind });
            }
            from = from.checked_sub(bytes + mark)?;
        }
        None
    }
    /// Something the modem left for everybody who looks, in whichever heap, and whether it is one
    /// that the modem keeps in its cache.
    #[allow(dead_code)]
    pub fn search(number: u32) -> Option<(Item, bool)> {
        let modem = |of: u32| matches!(of, EVERYONE | 1 | 0x1_0000);
        for entry in Self::entries(modem).into_iter().flatten() {
            let Ok(heap) = Self::at(entry) else { continue };
            if let Some(item) = heap.find(number).ok().flatten().filter(|item| item.bytes > 0) {
                return Some((item, false));
            }
            if let Some(item) = heap.find_cached(number, get(entry + 16)) {
                return Some((item, true));
            }
        }
        // The oldest place for it: a list of all items, before there were heaps.
        let entry = MEMORY + 208 + 16 * number as usize;
        let [there, from, bytes, base] = [0, 4, 8, 12].map(|i| get(entry + i));
        let good = number < 512 && there == 1 && base < 4 && from % 4 == 0 && from < TABLE as u32;
        let fits = good && (4..=TABLE as u32 - from).contains(&bytes);
        fits.then_some((Item { at: MEMORY + from as usize, bytes }, false))
    }
    /// A new one. It is empty until `fill`, which gets its address, and nobody sees it before.
    pub fn add(&self, number: u32, bytes: u32, fill: impl FnOnce(usize)) -> Result<Item, Fault> {
        let (end, others) = self.ends()?;
        let room = bytes.next_multiple_of(8);
        if end % 8 != 0 || others - end < 16 || room > others - end - 16 {
            return Err(Fault::Full);
        }
        let entry = self.at + end as usize;
        let item = Item { at: entry + 16, bytes };
        (0..room as usize).step_by(4).for_each(|i| put(item.at + i, 0));
        fill(item.at);
        [(4, room), (8, room - bytes), (12, 0), (0, number << 16 | 0xa5a5)].into_iter().for_each(|(at, v)| put(entry + at, v));
        barrier();
        put(self.at + 12, end + 16 + room);
        Ok(item)
    }
    /// The one of exactly this size, new if there is none.
    pub fn own(&self, number: u32, bytes: u32) -> Option<Item> {
        match self.find(number) {
            Ok(Some(item)) if item.bytes == bytes => Some(item),
            Ok(None) => self.add(number, bytes, |_| {}).ok(),
            _ => None,
        }
    }
}
