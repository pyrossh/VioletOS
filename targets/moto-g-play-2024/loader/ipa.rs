//! Firmware of the modem's own way to memory (Qualcomm's IPA): packed for a moment, from the
//! modem partition here or into the image by ipa_firmware.py, and then given to the secure
//! firmware, which checks and starts it.
//!
//! "IPAF", the size of the header, how many segments, where they go, how far they reach and the
//! number of the processor, 32 bits each; of every segment its address, its memory, where it is
//! and its size; the header; and the segments.
use super::ext4::{le16, le32, Disk, Volume};

pub const BASE: u32 = 0x5560_0000;
pub const ROOM: u32 = 0x1_0000;
pub const UNIT: u32 = 15;
const MOST: usize = 16;

fn put(d: &mut [u8], at: usize, words: &[u32]) {
    d[at..].chunks_exact_mut(4).zip(words).for_each(|(to, w)| to.copy_from_slice(&w.to_le_bytes()));
}

/// Pack the one on the modem partition into `d`, if it is there and whole: its size.
pub fn pack<D: Disk>(files: &mut Volume<D>, d: &mut [u8]) -> Option<usize> {
    // The header first goes to where it lies if there are as many segments as can be.
    let from = 24 + 16 * MOST;
    let size = files.load("/image/ipa_fws.mdt", d.get_mut(from..)?)?;
    let head = &d[from..from + size];
    if size < 52 || !head.starts_with(b"\x7fELF\x01") || (le16(head, 16), le16(head, 18), le16(head, 42)) != (2, 164, 32) {
        return None;
    }
    let (table, all) = (le32(head, 28) as usize, le16(head, 44) as usize);
    let (mut segments, mut count, mut span) = ([[0u32; 4]; MOST], 0, 0);
    for (file, p) in head.get(table..table.checked_add(32 * all)?)?.chunks_exact(32).enumerate() {
        let (to, bytes, memory) = (le32(p, 12), le32(p, 16), le32(p, 20));
        if le32(p, 0) != 1 || memory == 0 && bytes == 0 {
            continue;
        }
        let at = to.checked_sub(BASE).unwrap_or(to);
        if bytes > memory || at > ROOM || memory > ROOM - at {
            return None;
        }
        *segments.get_mut(count)? = [BASE + at, memory, file as u32, bytes];
        (count, span) = (count + 1, span.max(at + memory));
    }
    if span == 0 {
        return None;
    }
    let mut at = 24 + 16 * count;
    put(d, 0, &[u32::from_le_bytes(*b"IPAF"), size as u32, count as u32, BASE, span.next_multiple_of(4096), UNIT]);
    d.copy_within(from..from + size, at);
    at += size;
    for (i, [to, memory, file, bytes]) in segments[..count].iter().copied().enumerate() {
        put(d, 24 + 16 * i, &[to, memory, at as u32, bytes]);
        if bytes != 0 {
            let mut path = *b"/image/ipa_fws.b00";
            [path[16], path[17]] = [b'0' + (file / 10 % 10) as u8, b'0' + (file % 10) as u8];
            if files.load(core::str::from_utf8(&path).ok()?, d.get_mut(at..)?)? != bytes as usize {
                return None;
            }
            at += bytes as usize;
        }
    }
    Some(at)
}

/// A packed one, checked.
pub struct Packed<'a> {
    d: &'a [u8],
    header: usize,
    count: usize,
    pub span: u32,
}
impl<'a> Packed<'a> {
    pub fn read(d: &'a [u8]) -> Option<Self> {
        if d.len() < 24 || !d.starts_with(b"IPAF") || (le32(d, 12), le32(d, 20)) != (BASE, UNIT) {
            return None;
        }
        let p = Packed { d, header: le32(d, 4) as usize, count: le32(d, 8) as usize, span: le32(d, 16) };
        let head = 24 + p.count.checked_mul(16)?;
        let good = head.checked_add(p.header)? <= d.len() && (1..=ROOM).contains(&p.span);
        (good && p.segments().all(|(to, memory, bytes)| to >= BASE && to - BASE <= ROOM && memory <= ROOM - (to - BASE) && bytes.is_some_and(|b| b.len() <= memory as usize))).then_some(p)
    }
    pub fn header(&self) -> &'a [u8] {
        &self.d[24 + 16 * self.count..][..self.header]
    }
    /// Of each its address, its memory and, if they are there, its bytes.
    pub fn segments(&self) -> impl Iterator<Item = (u32, u32, Option<&'a [u8]>)> + '_ {
        (0..self.count).map(|i| {
            let word = |n: usize| le32(self.d, 24 + 16 * i + 4 * n);
            (word(0), word(1), self.d.get(word(2) as usize..).and_then(|d| d.get(..word(3) as usize)))
        })
    }
}
