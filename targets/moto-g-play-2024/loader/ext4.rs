//! Files on the phone's ext4 partitions, only read.

/// The most blocks one read may take: 256 KiB, one entry of the controller's list.
pub const RUN: u64 = 64;
/// The disk's blocks. A file system's may be smaller, but a file is only read from one with these.
pub const BLOCK: usize = 4096;

pub trait Disk {
    /// `count` blocks of the partition, up to RUN of them.
    fn blocks(&mut self, first: u64, count: u64) -> Option<&[u8]>;
}

pub fn le16(d: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([d[at], d[at + 1]])
}
pub fn le32(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
}

pub struct Volume<D> {
    pub disk: D,
    /// The bytes of a block, and how many of those there are.
    block: usize,
    blocks: u64,
    inodes: u32,
    in_group: u32,
    inode: usize,
    descriptors: u64,
    descriptor: usize,
}
/// A file or a directory: its inode.
pub struct File([u8; 128]);
/// Blocks of a file that lie together: from which one on, or none for a hole, and how many.
struct Lying {
    at: Option<u64>,
    count: u32,
}

impl File {
    pub fn size(&self) -> u32 {
        le32(&self.0, 4)
    }
    fn flags(&self) -> u32 {
        le32(&self.0, 0x20)
    }
    fn is(&self, kind: u16) -> bool {
        le16(&self.0, 0) & 0xf000 == kind
    }
}

impl<D: Disk> Volume<D> {
    /// The file system of a partition of `bytes`.
    pub fn open(mut disk: D, bytes: u64) -> Option<Self> {
        let sb = &disk.blocks(0, 1)?[1024..2048];
        let (scale, wide, size) = (le32(sb, 0x18), le32(sb, 0x60) & 0x80 != 0, le16(sb, 0xfe) as usize);
        if bytes < BLOCK as u64 || le16(sb, 0x38) != 0xef53 || scale > 2 {
            return None;
        }
        let block = 1024usize << scale;
        let v = Volume {
            block,
            blocks: le32(sb, 4) as u64 | if wide { (le32(sb, 0x150) as u64) << 32 } else { 0 },
            inodes: le32(sb, 0),
            in_group: le32(sb, 0x28),
            inode: if le32(sb, 0x4c) == 0 { 128 } else { le16(sb, 0x58) as usize },
            descriptors: (le32(sb, 0x14) as u64 + 1) * block as u64,
            descriptor: if wide && (64..=1024).contains(&size) { size } else { 32 },
            disk,
        };
        (v.inodes != 0 && v.in_group != 0 && (128..=block).contains(&v.inode) && (1..=bytes / block as u64).contains(&v.blocks)).then_some(v)
    }
    /// `N` bytes of the partition that lie in one block.
    fn bytes<const N: usize>(&mut self, at: u64) -> Option<[u8; N]> {
        if at + N as u64 > self.blocks * self.block as u64 {
            return None;
        }
        self.disk.blocks(at / BLOCK as u64, 1)?.get(at as usize % BLOCK..)?.get(..N)?.try_into().ok()
    }
    fn block(&mut self, number: u64) -> Option<&[u8]> {
        if number >= self.blocks {
            return None;
        }
        let (at, size) = (number * self.block as u64, self.block);
        self.disk.blocks(at / BLOCK as u64, 1)?.get(at as usize % BLOCK..)?.get(..size)
    }
    fn inode(&mut self, number: u32) -> Option<File> {
        let number = number.checked_sub(1).filter(|&n| n < self.inodes)?;
        let group: [u8; 32] = self.bytes(self.descriptors + (number / self.in_group) as u64 * self.descriptor as u64)?;
        let high = if self.descriptor >= 64 {
            let at = self.descriptors + (number / self.in_group) as u64 * self.descriptor as u64 + 0x28;
            u32::from_le_bytes(self.bytes(at)?)
        } else {
            0
        };
        let table = le32(&group, 8) as u64 | (high as u64) << 32;
        if table >= self.blocks {
            return None;
        }
        self.bytes(table * self.block as u64 + (number % self.in_group) as u64 * self.inode as u64).map(File)
    }
    /// Where the file's block `n` is, and what follows on it.
    fn lying(&mut self, file: &File, n: u32) -> Option<Lying> {
        let one = |at: u32| Lying { at: (at != 0).then_some(at as u64), count: 1 };
        if file.flags() & 0x8_0000 == 0 {
            // The old way: twelve blocks, and then one full of the numbers of more.
            let more = le32(&file.0, 0x28 + 48) as u64;
            let i = n as usize;
            return match i {
                0..12 => Some(one(le32(&file.0, 0x28 + 4 * i))),
                _ if i - 12 >= self.block / 4 => None,
                _ if more == 0 => Some(one(0)),
                _ => Some(one(le32(self.block(more)?, 4 * (i - 12)))),
            };
        }
        // A tree of extents. `end` is where the part of the file that this node is about ends.
        let (mut next, mut end) = (None, u32::MAX);
        for _ in 0..6 {
            let node = match next {
                None => &file.0[0x28..0x28 + 60],
                Some(number) => self.block(number)?,
            };
            let entries = node.get(12..12 + 12 * le16(node, 2) as usize)?.chunks_exact(12);
            if le16(node, 0) != 0xf30a {
                return None;
            }
            let entry = entries.clone().take_while(|e| le32(e, 0) <= n).last();
            end = entries.map(|e| le32(e, 0)).find(|&first| first > n).unwrap_or(end);
            let hole = Lying { at: None, count: end - n };
            let Some(e) = entry else { return Some(hole) };
            let within = |high: usize, low: usize| (le16(e, high) as u64) << 32 | le32(e, low) as u64;
            if le16(node, 6) != 0 {
                next = Some(within(8, 4));
                continue;
            }
            // More than 32768 blocks are that many fewer, not written yet.
            let (into, count) = (n - le32(e, 0), le16(e, 4) as u32);
            let (count, written) = if count > 32768 { (count - 32768, false) } else { (count, true) };
            return Some(match count.checked_sub(into) {
                None | Some(0) => hole,
                Some(count) => Lying { at: written.then_some(within(6, 8) + into as u64), count },
            });
        }
        None
    }
    /// Look through a directory, `most` blocks of it: what `of` first finds in an entry, by its
    /// name, its kind (0: not said, 1: a file) and the number of its inode.
    fn entries<T>(&mut self, directory: u32, most: u32, mut of: impl FnMut(&[u8], u8, u32) -> Option<T>) -> Option<T> {
        let file = self.inode(directory).filter(|f| f.is(0x4000))?;
        for n in 0..file.size().div_ceil(self.block as u32).min(most) {
            let Some(at) = self.lying(&file, n)?.at else { continue };
            let mut rest = self.block(at)?;
            while rest.len() >= 8 {
                let (size, length) = (le16(rest, 4) as usize, rest[6] as usize);
                if size < 8 || size % 4 != 0 || size > rest.len() {
                    break;
                }
                let (entry, after) = rest.split_at(size);
                if let (Some(name), number @ 1..) = (entry.get(8..8 + length), le32(entry, 0)) {
                    if let Some(found) = of(name, entry[7], number) {
                        return Some(found);
                    }
                }
                rest = after;
            }
        }
        None
    }
    /// The number of what the path names, from the root on.
    pub fn find(&mut self, path: &str) -> Option<u32> {
        let mut parts = path.split('/').filter(|p| !p.is_empty());
        parts.try_fold(2, |directory, part| self.entries(directory, 32, |name, _, number| (name == part.as_bytes()).then_some(number)))
    }
    /// The file at the path.
    pub fn file(&mut self, path: &str) -> Option<File> {
        let number = self.find(path)?;
        self.inode(number).filter(|f| f.is(0x8000) && le32(&f.0, 0x6c) == 0)
    }
    /// The names of the files in a directory, one after the other to `each`, until that is false.
    pub fn files(&mut self, path: &str, mut each: impl FnMut(&[u8]) -> bool) -> Option<()> {
        let directory = self.find(path)?;
        self.entries(directory, 8, |name, kind, _| (kind <= 1 && !each(name)).then_some(()))
    }
    /// Give `take` the first `most` bytes of a file, or all of it, in order and in parts.
    pub fn read(&mut self, file: &File, most: u32, mut take: impl FnMut(&[u8])) -> Option<()> {
        static NOTHING: [u8; BLOCK] = [0; BLOCK];
        let (size, mut n, mut done) = (file.size().min(most), 0, 0);
        if file.flags() & 0x1000_0000 != 0 {
            // So short that it is where its blocks would be named.
            take(file.0[0x28..0x28 + 60].get(..size as usize)?);
            return Some(());
        }
        let each = (BLOCK / self.block) as u64;
        while done < size {
            let lying = self.lying(file, n)?;
            if lying.at.is_some_and(|at| at + lying.count as u64 > self.blocks) {
                return None;
            }
            // What one read of the disk gives, if these are blocks of its size; else one of them.
            let count = if each == 1 { lying.count.min(RUN as u32) } else { 1 };
            let bytes = (count as u64 * self.block as u64).min((size - done) as u64) as usize;
            match lying.at {
                None => (0..bytes).step_by(BLOCK).for_each(|i| take(&NOTHING[..BLOCK.min(bytes - i)])),
                Some(at) if each == 1 => take(&self.disk.blocks(at, count as u64)?[..bytes]),
                Some(at) => take(&self.block(at)?[..bytes]),
            }
            n += count;
            done += bytes as u32;
        }
        Some(())
    }
    /// All of it to the start of `into`: how much that is.
    pub fn load(&mut self, path: &str, into: &mut [u8]) -> Option<usize> {
        let file = self.file(path)?;
        let into = into.get_mut(..file.size() as usize)?;
        let mut at = 0;
        self.read(&file, u32::MAX, |part| {
            into[at..at + part.len()].copy_from_slice(part);
            at += part.len();
        })?;
        Some(at)
    }
}
