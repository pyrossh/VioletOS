//! Android's boot configuration: settings as text, which the bootloader appends to the ramdisk, and
//! puts into the device tree too.

/// The ramdisk without it, and it. Behind it are its size, its sum, a mark and up to three zeros.
pub fn split(all: &[u8]) -> Option<(&[u8], &[u8])> {
    for pad in 0..4 {
        let (all, zeros) = all.split_at_checked(all.len().checked_sub(pad)?)?;
        if zeros.iter().any(|&b| b != 0) {
            return None;
        }
        let (rest, tail) = all.split_last_chunk::<20>()?;
        if tail[8..] != *b"#BOOTCONFIG\n" {
            continue;
        }
        let word = |at: usize| u32::from_le_bytes([tail[at], tail[at + 1], tail[at + 2], tail[at + 3]]);
        let (rest, text) = rest.split_at_checked(rest.len().checked_sub(word(0) as usize)?)?;
        let good = text.len() <= 64 << 10 && text.iter().fold(0u32, |sum, &b| sum.wrapping_add(b as u32)) == word(4);
        return good.then_some((rest, text));
    }
    None
}

/// The name of a setting. `block { name = value }` is another way to say `block.name = value`.
pub struct Name<'a> {
    block: &'a [u8],
    name: &'a [u8],
}
impl Name<'_> {
    pub fn is(&self, name: &str) -> bool {
        let name = name.as_bytes();
        let within = if self.block.is_empty() { Some(name) } else { name.strip_prefix(self.block).and_then(|n| n.strip_prefix(b".")) };
        within == Some(self.name)
    }
}

/// Every setting in the text, which may also be a kernel's command line.
pub fn settings<'a>(text: &'a [u8], mut each: impl FnMut(Name<'a>, &'a [u8])) {
    let text = super::device_tree::text(text);
    let space = |c: u8| matches!(c, b' ' | b'\t' | b'\r' | b'\n');
    let blank = |c: u8| matches!(c, b' ' | b'\t');
    let ends = |from: usize, at: &dyn Fn(u8) -> bool| text[from..].iter().position(|&c| at(c)).map_or(text.len(), |n| from + n);
    let (mut block, mut depth, mut i): (&[u8], u32, usize) = (&[], 0, 0);
    while let Some(&c) = text.get(i) {
        match c {
            b'#' => i = ends(i, &|c| c == b'\n'),
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    block = &[];
                }
                i += 1;
            }
            _ if space(c) || c == b';' => i += 1,
            _ => {
                let end = ends(i, &|c| space(c) || matches!(c, b'=' | b';' | b'#' | b'{' | b'}'));
                let name = &text[i..end];
                let next = ends(end, &|c| !blank(c));
                match text.get(next) {
                    Some(b'{') => {
                        if depth == 0 {
                            block = name;
                        }
                        depth += 1;
                        i = next + 1;
                        continue;
                    }
                    Some(b'=') => {}
                    _ => {
                        i = end.max(i + 1);
                        continue;
                    }
                }
                // With a space before "=" the value goes to the end of the line; without, it is a word.
                let spaced = next > end;
                let from = if spaced { ends(next + 1, &|c| !blank(c)) } else { next + 1 };
                let Some(&first) = text.get(from) else { return };
                let value = if matches!(first, b'"' | b'\'') {
                    let to = ends(from + 1, &|c| c == first || c == b'\n');
                    i = to + (text.get(to) == Some(&first)) as usize;
                    &text[from + 1..to]
                } else {
                    i = match spaced {
                        true => ends(from, &|c| matches!(c, b'\r' | b'\n' | b';' | b'#' | b'}')),
                        false if first == b'}' => from,
                        false => ends(from, &|c| space(c) || matches!(c, b';' | b'#')),
                    };
                    text[from..i].trim_ascii_end()
                };
                if !name.is_empty() && depth <= 1 {
                    each(Name { block, name }, value);
                }
            }
        }
    }
}
