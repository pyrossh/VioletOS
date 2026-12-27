//! The device tree the bootloader hands over: read once by the loader, to make sure this is the
//! phone it was built for and that the memory it is about to use is free on it.

use super::memory::Span;

const MAGIC: u32 = 0xd00d_feed;
/// A device tree larger than this is not one (the arm64 boot protocol's own limit).
pub const MOST: usize = 2 << 20;

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// The size of the tree, from its first eight bytes.
pub fn size(header: &[u8]) -> Option<usize> {
    let n = be32(header, 4)? as usize;
    (be32(header, 0)? == MAGIC && (40..=MOST).contains(&n)).then_some(n)
}

fn text(d: &[u8]) -> &str {
    let end = d.iter().position(|&b| b == 0).unwrap_or(d.len());
    core::str::from_utf8(&d[..end]).unwrap_or("")
}

enum Item<'a> {
    Node(&'a str),
    End,
    Prop(&'a str, &'a [u8]),
}

struct Items<'a> {
    d: &'a [u8],
    at: usize,
    strings: usize,
}

impl<'a> Iterator for Items<'a> {
    type Item = Item<'a>;
    fn next(&mut self) -> Option<Item<'a>> {
        loop {
            let token = be32(self.d, self.at)?;
            self.at += 4;
            match token {
                1 => {
                    let name = text(self.d.get(self.at..)?);
                    self.at = (self.at + name.len() + 1 + 3) & !3;
                    return Some(Item::Node(name));
                }
                2 => return Some(Item::End),
                3 => {
                    let n = be32(self.d, self.at)? as usize;
                    let name = text(self.d.get(self.strings.checked_add(be32(self.d, self.at + 4)? as usize)?..)?);
                    let from = self.at + 8;
                    let value = self.d.get(from..from.checked_add(n)?)?;
                    self.at = (from + n + 3) & !3;
                    return Some(Item::Prop(name, value));
                }
                4 => {} // nothing
                _ => return None,
            }
        }
    }
}

/// A short list of ranges; `full` once one did not fit.
#[derive(Clone, Copy)]
pub struct Spans<const N: usize> {
    list: [Span; N],
    n: usize,
    pub full: bool,
}

impl<const N: usize> Spans<N> {
    pub const fn new() -> Self {
        Spans { list: [Span { start: 0, end: 0 }; N], n: 0, full: false }
    }
    pub fn add(&mut self, start: u64, bytes: u64) {
        if bytes == 0 {
            return;
        }
        if self.n == N {
            self.full = true;
            return;
        }
        self.list[self.n] = Span { start, end: start.saturating_add(bytes) };
        self.n += 1;
    }
    pub fn all(&self) -> &[Span] {
        &self.list[..self.n]
    }
}

/// What the loader wants to know.
pub struct Facts<'a> {
    pub model: &'a str,
    pub bootargs: &'a str,
    pub ram: Spans<64>,
    /// Memory the tree says is somebody else's.
    pub reserved: Spans<128>,
    pub initrd: Option<Span>,
}

/// `cells` 32-bit words of `value` from byte `at` on, as one number.
fn number(value: &[u8], at: usize, cells: u32) -> Option<u64> {
    let mut v = 0u64;
    for i in 0..cells as usize {
        v = v << 32 | be32(value, at + 4 * i)? as u64;
    }
    Some(v)
}

fn ranges<const N: usize>(value: &[u8], cells: (u32, u32), into: &mut Spans<N>) {
    let step = 4 * (cells.0 + cells.1) as usize;
    if step == 0 || cells.0 > 2 || cells.1 > 2 {
        into.full = true;
        return;
    }
    for at in (0..value.len() / step).map(|i| i * step) {
        if let (Some(a), Some(n)) = (number(value, at, cells.0), number(value, at + 4 * cells.0 as usize, cells.1)) {
            into.add(a, n);
        }
    }
}

/// Read the tree; None if it is not one.
pub fn facts(d: &[u8]) -> Option<Facts<'_>> {
    let d = d.get(..size(d)?)?;
    let mut f = Facts { model: "", bootargs: "", ram: Spans::new(), reserved: Spans::new(), initrd: None };
    // The list of reserved ranges before the tree itself: pairs of 64-bit numbers up to a pair of zeros.
    let mut at = be32(d, 16)? as usize;
    loop {
        let (start, bytes) = (number(d, at, 2)?, number(d, at + 8, 2)?);
        if start == 0 && bytes == 0 {
            break;
        }
        f.reserved.add(start, bytes);
        at += 16;
    }
    #[derive(Clone, Copy, PartialEq)]
    enum In {
        Root,
        Memory,
        Chosen,
        Reserved,
        ReservedOne,
        Other,
    }
    let mut depth = 0usize;
    let mut inside = In::Other;
    // (address, size) cells of the root and of /reserved-memory: properties stand before a node's children.
    let (mut root, mut reserved) = ((2, 1), (2, 1));
    let (mut start, mut end) = (None, None);
    for item in (Items { d, at: be32(d, 8)? as usize, strings: be32(d, 12)? as usize }) {
        match item {
            Item::Node(name) => {
                depth += 1;
                inside = match (depth, inside) {
                    (1, _) => In::Root,
                    (2, _) if name == "memory" || name.starts_with("memory@") => In::Memory,
                    (2, _) if name == "chosen" => In::Chosen,
                    (2, _) if name == "reserved-memory" => In::Reserved,
                    (3, In::Reserved) => In::ReservedOne,
                    _ => In::Other,
                };
            }
            Item::End => {
                depth = depth.checked_sub(1)?;
                inside = match (depth, inside) {
                    (0, _) => break,
                    (1, _) => In::Root,
                    (2, In::ReservedOne) => In::Reserved,
                    // Back in a node of the second level that is not one of those: `Other` until it ends.
                    _ => In::Other,
                };
            }
            Item::Prop(name, value) => match (inside, name) {
                (In::Root, "model") => f.model = text(value),
                (In::Root, "#address-cells") => root.0 = be32(value, 0)?,
                (In::Root, "#size-cells") => root.1 = be32(value, 0)?,
                (In::Reserved, "#address-cells") => reserved.0 = be32(value, 0)?,
                (In::Reserved, "#size-cells") => reserved.1 = be32(value, 0)?,
                (In::Memory, "reg") => ranges(value, root, &mut f.ram),
                (In::ReservedOne, "reg") => ranges(value, reserved, &mut f.reserved),
                (In::Chosen, "bootargs") => f.bootargs = text(value),
                (In::Chosen, "linux,initrd-start") => start = number(value, 0, value.len() as u32 / 4),
                (In::Chosen, "linux,initrd-end") => end = number(value, 0, value.len() as u32 / 4),
                _ => {}
            },
        }
    }
    if let (Some(start), Some(end)) = (start, end) {
        if start < end {
            f.initrd = Some(Span { start, end });
        }
    }
    Some(f)
}

/// The value of `key=` in the command line (the last one, as Linux takes it).
pub fn argument<'a>(bootargs: &'a str, key: &str) -> Option<&'a str> {
    bootargs.split_ascii_whitespace().filter_map(|w| w.strip_prefix(key)?.strip_prefix('=')).last()
}
