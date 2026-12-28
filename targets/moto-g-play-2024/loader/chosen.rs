//! What the bootloader says about this phone and this start: `/chosen` in its device tree. Nobody
//! has checked the tree before.
use super::bootconfig::split;
use super::console::{line, quote, say};
use super::device_tree::{number, size, text, Item, Items};
use super::machine::{memory, MEMORY};
use core::ops::Range;

/// Half of the tree's names are longer than one shows.
fn cut(d: &[u8], most: usize) -> &[u8] {
    &d[..d.len().min(most)]
}

/// The tree at `at`, if there can be one: not in the loader itself.
pub fn tree(at: u64, image: &Range<u64>) -> Option<&'static mut [u8]> {
    if !MEMORY.contains(&at) || at % 4 != 0 || image.contains(&at) {
        return None;
    }
    // SAFETY: the bootloader left it there, and nothing else uses it.
    let bytes = size(unsafe { memory(at, 8) }, 4 << 20)?;
    Some(unsafe { memory(at, bytes) })
}

#[derive(Clone)]
pub struct Chosen<'a>(Items<'a>);
impl<'a> Chosen<'a> {
    pub fn of(tree: &'a [u8]) -> Option<Self> {
        let (mut items, mut depth) = (Items::of(tree)?, 0);
        while let Some(item) = items.next() {
            match item {
                Item::Node(name) => {
                    depth += 1;
                    if depth == 2 && name == b"chosen" {
                        return Some(Chosen(items));
                    }
                }
                Item::End if depth == 0 => return None,
                Item::End => depth -= 1,
                Item::Prop(..) => {}
            }
        }
        None
    }
    /// Its properties, and the names of the nodes in it, with no value.
    fn items(&self) -> impl Iterator<Item = (&'a [u8], Option<&'a [u8]>)> {
        let (mut items, mut depth) = (self.0.clone(), 0);
        core::iter::from_fn(move || loop {
            match items.next()? {
                Item::Node(name) => {
                    depth += 1;
                    if depth == 1 {
                        return Some((name, None));
                    }
                }
                Item::End if depth == 0 => return None,
                Item::End => depth -= 1,
                Item::Prop(name, value) if depth == 0 => return Some((name, Some(value))),
                Item::Prop(..) => {}
            }
        })
    }
    pub fn property(&self, name: &str) -> Option<&'a [u8]> {
        self.items().find(|i| i.0 == name.as_bytes() && i.1.is_some())?.1
    }
    /// A number of 32 or 64 bits.
    pub fn number(&self, name: &str) -> Option<u64> {
        self.property(name).filter(|v| v.len() == 4 || v.len() == 8).and_then(|v| number(v, 0, v.len() as u32 / 4))
    }
    pub fn log_panel(&self) {
        if let Some(name) = self.property("mmi,panel_name").filter(|n| !n.is_empty()) {
            say("mdss: panel_name  ");
            quote(cut(text(name), 96));
            say("\n");
        }
        if let Some(id) = self.property("mmi,panel_id").and_then(|v| number(v, 0, if v.len() >= 8 { 2 } else { 1 })) {
            line("mdss: panel_id    ", id);
        }
    }
    /// The memory the bootloader read the ramdisk to.
    pub fn ramdisk(&self, image: &Range<u64>) -> Option<Range<u64>> {
        let r = self.number("linux,initrd-start")?..self.number("linux,initrd-end")?;
        let good = !r.is_empty() && MEMORY.start <= r.start && r.end <= MEMORY.end && r.end - r.start <= 96 << 20;
        (good && (r.end <= image.start || image.end <= r.start)).then_some(r)
    }
    /// All that is in it goes into the log, for who looks at a phone of another build.
    pub fn log(&self) {
        for (name, value) in self.items().take(40) {
            let named = |what: &str, v: u64| {
                say(what);
                quote(cut(name, 80));
                line(" ", v);
            };
            let Some(value) = value else {
                named("chosen: node ", 3);
                continue;
            };
            if name == b"rng-seed" {
                named("chosen: prop ", value.len() as u64);
                continue;
            }
            let short = value.len() == 4 || value.len() == 8;
            if let Some(v) = number(value, 0, value.len() as u32 / 4).filter(|_| short) {
                named("chosen: int ", v);
            }
            let end = value.iter().rposition(|&c| c != 0).map_or(0, |i| i + 1);
            if end != 0 && value[..end].iter().all(|c| matches!(c, 0 | b'\n' | b'\r' | b'\t' | b' '..=b'~')) {
                pieces("str ", name, &value[..end], 4);
            } else if !short {
                named("chosen: bin ", value.len() as u64);
            }
        }
    }
    /// The boot configuration behind the ramdisk, which goes into the log too.
    pub fn configuration(&self, image: &Range<u64>) -> Option<&'static [u8]> {
        let r = self.ramdisk(image)?;
        line("chosen: initrd_sz ", r.end - r.start);
        // SAFETY: the bootloader's ramdisk, only read.
        let all: &[u8] = unsafe { memory(r.start, (r.end - r.start) as usize) };
        let Some((_, text)) = split(all) else {
            line("chosen: rdtail    ", all.last_chunk::<8>().map_or(0, |t| u64::from_be_bytes(*t)));
            return None;
        };
        line("chosen: bootcfg   ", text.len() as u64);
        pieces("bc ", b"cfg", text, 8);
        Some(text)
    }
}
/// Text in lines of 64, each with where it starts.
pub fn pieces(what: &str, name: &[u8], value: &[u8], most: usize) {
    for (i, part) in value.chunks(64).take(most).enumerate() {
        say(what);
        quote(cut(name, 24));
        say("=");
        quote(part);
        line(" @", 64 * i as u64);
    }
}

/// The bootloader's 64 random bytes. The tree has them no longer: they are Radio's alone.
pub fn take_seed(tree: &mut [u8]) -> Option<[u8; 64]> {
    let found = Chosen::of(tree)?.property("rng-seed")?.as_ptr_range();
    let at = found.start as usize - tree.as_ptr() as usize;
    let value = &mut tree[at..at + (found.end as usize - found.start as usize)];
    let seed = *value.first_chunk::<64>()?;
    if seed.iter().all(|&b| b == seed[0]) {
        return None;
    }
    // Nobody reads it again, so it must be said that this is done.
    value.iter_mut().for_each(|b| unsafe { (b as *mut u8).write_volatile(0) });
    Some(seed)
}
