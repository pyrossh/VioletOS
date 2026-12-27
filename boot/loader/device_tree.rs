//! The device tree a bootloader hands over, in its flattened form: what the loaders read of it.
//! Nobody has checked it before them, so nothing here trusts a length or an offset it holds.

const MAGIC: u32 = 0xd00d_feed;

pub fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at.checked_add(4)?)?.try_into().ok()?))
}
/// `cells` 32-bit words of `value` from byte `at` on, as one number.
pub fn number(value: &[u8], at: usize, cells: u32) -> Option<u64> {
    let mut v = 0u64;
    for i in 0..cells as usize {
        v = v << 32 | be32(value, at + 4 * i)? as u64;
    }
    Some(v)
}
/// The size of the tree, from its first eight bytes.
pub fn size(header: &[u8], most: usize) -> Option<usize> {
    let n = be32(header, 4)? as usize;
    (be32(header, 0)? == MAGIC && (40..=most).contains(&n)).then_some(n)
}
/// A string that ends with a zero, without it.
pub fn text(d: &[u8]) -> &[u8] {
    &d[..d.iter().position(|&b| b == 0).unwrap_or(d.len())]
}
/// The one that starts at byte `at`: it must end.
fn name(d: &[u8], at: usize) -> Option<&[u8]> {
    let d = d.get(at..)?;
    let name = text(d);
    (name.len() < d.len()).then_some(name)
}

pub enum Item<'a> {
    Node(&'a [u8]),
    End,
    Prop(&'a [u8], &'a [u8]),
}

/// The tree's nodes and properties, one after the other from byte `at` on.
#[derive(Clone)]
pub struct Items<'a> {
    d: &'a [u8],
    at: usize,
    strings: usize,
}
impl<'a> Items<'a> {
    pub fn of(d: &'a [u8]) -> Option<Self> {
        Some(Items { d, at: be32(d, 8)? as usize, strings: be32(d, 12)? as usize })
    }
}
impl<'a> Iterator for Items<'a> {
    type Item = Item<'a>;
    fn next(&mut self) -> Option<Item<'a>> {
        loop {
            let token = be32(self.d, self.at)?;
            self.at += 4;
            match token {
                1 => {
                    let name = name(self.d, self.at)?;
                    self.at = (self.at + name.len() + 1 + 3) & !3;
                    return Some(Item::Node(name));
                }
                2 => return Some(Item::End),
                3 => {
                    let n = be32(self.d, self.at)? as usize;
                    let name = name(self.d, self.strings.checked_add(be32(self.d, self.at + 4)? as usize)?)?;
                    let from = self.at + 8;
                    let value = self.d.get(from..from.checked_add(n)?)?;
                    self.at = (from + n + 3) & !3;
                    return Some(Item::Prop(name, value));
                }
                4 => {} // nothing
                _ => {
                    self.at -= 4;
                    return None;
                }
            }
        }
    }
}

/// The ranges the bootloader reserves in front of the tree itself: (start, bytes), up to one of no
/// bytes. None for a list that does not end.
pub fn reservations(d: &[u8]) -> Option<impl Iterator<Item = (u64, u64)> + '_> {
    let first = be32(d, 16)? as usize;
    let entry = move |i: usize| {
        let at = first.checked_add(16 * i)?;
        Some((number(d, at, 2)?, number(d, at + 8, 2)?))
    };
    let n = (0..).map(entry).take_while(|e| e.is_some_and(|(_, bytes)| bytes != 0)).count();
    entry(n)?;
    Some((0..n).filter_map(entry))
}

/// A whole tree that was read through once: every node ends, and nothing reaches outside.
pub struct Tree<'a>(Items<'a>);
/// A node of one: its name and where its properties start.
#[derive(Clone)]
pub struct Node<'a> {
    pub name: &'a [u8],
    inside: Items<'a>,
}
impl<'a> Tree<'a> {
    pub fn read(d: &'a [u8]) -> Option<Self> {
        let _ = reservations(d)?;
        let all = Items::of(d)?;
        let (mut items, mut depth) = (all.clone(), 0usize);
        for item in items.by_ref() {
            match item {
                // The root, which there is one of, has no name.
                Item::Node(name) if depth == 0 && !name.is_empty() => return None,
                Item::Node(_) => depth += 1,
                Item::End => depth = depth.checked_sub(1)?,
                Item::Prop(..) if depth == 0 => return None,
                Item::Prop(..) => {}
            }
        }
        (depth == 0 && be32(d, items.at)? == 9).then_some(Tree(all))
    }
    /// Every node, parents first, with its depth: 1 for the root.
    pub fn nodes(&self) -> impl Iterator<Item = (usize, Node<'a>)> {
        let (mut items, mut depth) = (self.0.clone(), 0);
        core::iter::from_fn(move || loop {
            match items.next()? {
                Item::Node(name) => {
                    depth += 1;
                    return Some((depth, Node { name, inside: items.clone() }));
                }
                Item::End => depth -= 1,
                Item::Prop(..) => {}
            }
        })
    }
    /// The root's child of this name; what follows an `@` in its own does not count.
    pub fn top(&self, name: &[u8]) -> Option<Node<'a>> {
        self.nodes().next()?.1.children().find(|n| n.name.split(|&b| b == b'@').next() == Some(name))
    }
}
impl<'a> Node<'a> {
    pub fn property(&self, name: &[u8]) -> Option<&'a [u8]> {
        self.inside.clone().map_while(|item| if let Item::Prop(n, value) = item { Some((n, value)) } else { None }).find(|p| p.0 == name).map(|p| p.1)
    }
    pub fn children(&self) -> impl Iterator<Item = Node<'a>> {
        let (mut items, mut depth) = (self.inside.clone(), 1);
        core::iter::from_fn(move || loop {
            match items.next()? {
                Item::Node(name) => {
                    depth += 1;
                    if depth == 2 {
                        return Some(Node { name, inside: items.clone() });
                    }
                }
                Item::End => {
                    depth -= 1;
                    if depth == 0 {
                        return None;
                    }
                }
                Item::Prop(..) => {}
            }
        })
    }
}
