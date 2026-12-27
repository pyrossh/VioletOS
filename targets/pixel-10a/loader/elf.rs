//! The kernel's file: 64-bit, little-endian, AArch64; its pieces go to their physical addresses.

fn number(d: &[u8], at: usize, bytes: usize) -> Option<u64> {
    let d = d.get(at..at + bytes)?;
    Some(d.iter().rev().fold(0, |v, &b| v << 8 | b as u64))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub offset: usize,
    pub va: u64,
    pub pa: u64,
    pub file: u64,
    pub memory: u64,
}

pub struct Elf<'a> {
    d: &'a [u8],
    pub entry: u64,
    table: usize,
    size: usize,
    count: usize,
}

impl<'a> Elf<'a> {
    pub fn new(d: &'a [u8]) -> Option<Self> {
        let ours = d.get(..6)? == b"\x7fELF\x02\x01" && number(d, 18, 2)? == 183;
        let e = Elf {
            d,
            entry: number(d, 24, 8)?,
            table: number(d, 32, 8)? as usize,
            size: number(d, 54, 2)? as usize,
            count: number(d, 56, 2)? as usize,
        };
        (ours && e.size >= 56 && e.table.checked_add(e.size * e.count)? <= d.len()).then_some(e)
    }
    /// The pieces to load, each checked against the file's length.
    pub fn pieces(&self) -> impl Iterator<Item = Piece> + '_ {
        (0..self.count).filter_map(|i| {
            let at = self.table + i * self.size;
            let field = |o: usize| number(self.d, at + o, 8);
            let p = Piece { offset: field(8)? as usize, va: field(16)?, pa: field(24)?, file: field(32)?, memory: field(40)? };
            let whole = p.offset.checked_add(p.file as usize)? <= self.d.len() && p.file <= p.memory;
            (number(self.d, at, 4)? == 1 && whole).then_some(p)
        })
    }
    pub fn bytes(&self, p: &Piece) -> &'a [u8] {
        &self.d[p.offset..p.offset + p.file as usize]
    }
}
