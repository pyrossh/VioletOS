//! The device tree the bootloader hands over: read once by the loader, to make sure this is the
//! phone it was built for and that the memory it is about to use is free on it.

use super::device_tree::{self, be32, number, Item, Items};
use super::memory::Span;

/// A device tree larger than this is not one (the arm64 boot protocol's own limit).
pub const MOST: usize = 2 << 20;

/// The size of the tree, from its first eight bytes.
pub fn size(header: &[u8]) -> Option<usize> {
    device_tree::size(header, MOST)
}

fn text(d: &[u8]) -> &str {
    core::str::from_utf8(device_tree::text(d)).unwrap_or("")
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
    device_tree::reservations(d)?.for_each(|(start, bytes)| f.reserved.add(start, bytes));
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
    for item in Items::of(d)? {
        match item {
            Item::Node(name) => {
                depth += 1;
                inside = match (depth, inside) {
                    (1, _) => In::Root,
                    (2, _) if name == b"memory" || name.starts_with(b"memory@") => In::Memory,
                    (2, _) if name == b"chosen" => In::Chosen,
                    (2, _) if name == b"reserved-memory" => In::Reserved,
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
                (In::Root, b"model") => f.model = text(value),
                (In::Root, b"#address-cells") => root.0 = be32(value, 0)?,
                (In::Root, b"#size-cells") => root.1 = be32(value, 0)?,
                (In::Reserved, b"#address-cells") => reserved.0 = be32(value, 0)?,
                (In::Reserved, b"#size-cells") => reserved.1 = be32(value, 0)?,
                (In::Memory, b"reg") => ranges(value, root, &mut f.ram),
                (In::ReservedOne, b"reg") => ranges(value, reserved, &mut f.reserved),
                (In::Chosen, b"bootargs") => f.bootargs = text(value),
                (In::Chosen, b"linux,initrd-start") => start = number(value, 0, value.len() as u32 / 4),
                (In::Chosen, b"linux,initrd-end") => end = number(value, 0, value.len() as u32 / 4),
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
