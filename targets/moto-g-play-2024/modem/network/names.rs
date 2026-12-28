//! Names as the modem gives them.
use super::Text;

fn printable(c: u8) -> bool {
    (0x20..0x7f).contains(&c)
}
/// Text up to its first zero, as much as there is room for.
pub fn ascii<const N: usize>(text: &[u8]) -> Text<N> {
    Text::cut(text.iter().take_while(|c| **c != 0).map(|c| if printable(*c) { *c } else { b'?' }))
}

/// An operator's name: plain, in two bytes a letter, or packed as in short messages.
pub fn operator(name: &[u8]) -> Text<31> {
    let end = name.iter().rposition(|c| *c != 0).map_or(0, |last| last + 1);
    if name[..end].iter().all(|c| printable(*c)) {
        return ascii(&name[..end]);
    }
    wide(name).or_else(|| packed(name)).unwrap_or_else(|| ascii(name))
}
/// Two bytes for each letter. Which is first shows from the first letter.
fn wide(name: &[u8]) -> Option<Text<31>> {
    let (pairs, []) = name.as_chunks::<2>() else { return None };
    let high = match pairs.first()? {
        [0, c] if printable(*c) => 0,
        [c, 0] if printable(*c) => 1,
        _ => return None,
    };
    let mut text = Text::EMPTY;
    for pair in pairs.iter().take(31).take_while(|pair| **pair != [0; 2]) {
        if pair[high] != 0 || !printable(pair[1 - high]) {
            return None;
        }
        text.push(pair[1 - high]);
    }
    Some(text)
}
/// The letters of short messages: 7 bits each, one behind the other.
fn packed(name: &[u8]) -> Option<Text<31>> {
    let letters = name.len() * 8 / 7;
    let mut text = Text::<63>::EMPTY;
    let mut escaped = false;
    for i in 0..letters {
        if text.get().len() == 63 {
            break;
        }
        let (byte, bit) = (i * 7 / 8, i * 7 % 8);
        let both = name[byte] as u16 | (name.get(byte + 1).map_or(0, |next| *next) as u16) << 8;
        let letter = (both >> bit) as u8 & 0x7f;
        if !escaped && i + 1 == letters && matches!(letter, 0 | b'\r') {
            break;
        }
        if !escaped && letter == 0x1b {
            escaped = true;
            continue;
        }
        let c = if escaped { extended(letter) } else { basic(letter) };
        escaped = false;
        text.push(c?);
    }
    (!escaped && !text.get().is_empty()).then(|| Text::cut(text.get().iter().copied()))
}
fn basic(letter: u8) -> Option<u8> {
    Some(match letter {
        0 => b'@',
        2 | 0x24 => b'$',
        b'\n' | b'\r' => b' ',
        0x11 => b'_',
        b' '..=b'Z' | b'a'..=b'z' => letter,
        _ => return None,
    })
}
fn extended(letter: u8) -> Option<u8> {
    Some(match letter {
        0x14 => b'^',
        0x28 => b'{',
        0x29 => b'}',
        0x2f => b'\\',
        0x3c => b'[',
        0x3d => b'~',
        0x3e => b']',
        0x40 => b'|',
        0x65 => b'E',
        _ => return None,
    })
}
