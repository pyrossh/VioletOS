//! What the image carries packed, in two ways. Firmware (fw_manifest.py `fgz4_compress`): "FGZ4",
//! its size, the size of a piece and a zero, then each piece behind its packed size, as LZ4 or, at
//! full size, as it is. And programs that are mostly zeros (`zeros`).

const MOST: usize = 128 << 20;

fn word(from: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(from.get(at..at + 4)?.try_into().ok()?) as usize)
}
fn head(from: &[u8]) -> Option<(usize, usize)> {
    let (size, piece) = (word(from, 4)?, word(from, 8)?);
    (from.starts_with(b"FGZ4") && (1..=MOST).contains(&size) && (1..=0x40_0000).contains(&piece) && word(from, 12)? == 0).then_some((size, piece))
}
/// The size of it all, unpacked.
pub fn size(from: &[u8]) -> Option<usize> {
    head(from).map(|h| h.0)
}

/// One LZ4 block, which must fill `into`.
pub fn block(mut from: &[u8], into: &mut [u8]) -> Option<()> {
    let mut at = 0;
    let byte = |from: &mut &[u8]| {
        let (&first, rest) = from.split_first()?;
        *from = rest;
        Some(first as usize)
    };
    let length = |from: &mut &[u8], mut n: usize| {
        if n == 15 {
            while {
                let more = byte(from)?;
                n += more;
                more == 255
            } {}
        }
        Some(n)
    };
    while let Some((&token, rest)) = from.split_first() {
        from = rest;
        let n = length(&mut from, (token >> 4) as usize)?;
        into.get_mut(at..at + n)?.copy_from_slice(from.get(..n)?);
        (from, at) = (&from[n..], at + n);
        if from.is_empty() {
            break;
        }
        let back = u16::from_le_bytes(from.get(..2)?.try_into().ok()?) as usize;
        from = &from[2..];
        let n = length(&mut from, (token & 15) as usize)? + 4;
        if back == 0 || back > at || n > into.len() - at {
            return None;
        }
        if back >= n {
            into.copy_within(at - back..at - back + n, at);
        } else {
            // It repeats what it is itself writing.
            (at..at + n).for_each(|i| into[i] = into[i - back]);
        }
        at += n;
    }
    (at == into.len()).then_some(())
}

/// Unpack all of it to the start of `into`, and say how much that was.
pub fn unpack(from: &[u8], into: &mut [u8]) -> Option<usize> {
    let (size, piece) = head(from)?;
    let mut at = 16;
    for into in into.get_mut(..size)?.chunks_mut(piece) {
        let n = word(from, at)?;
        let packed = from.get(at + 4..(at + 4).checked_add(n)?)?;
        if n == into.len() {
            into.copy_from_slice(packed);
        } else if n > into.len() {
            return None;
        } else {
            block(packed, into)?;
        }
        at += 4 + n;
    }
    (at == from.len()).then_some(size)
}

/// Unpack what build.py's `pack_fptz` made to the start of `into`: "FPTZ", its size, and then
/// numbers, each of which is that many zeros, with the highest bit, or that many bytes, which
/// follow it up to a multiple of four. How far that came, which is all of it if nothing is wrong.
pub fn zeros(from: &[u8], into: &mut [u8]) -> usize {
    let mut at = 0;
    let Some(into) = word(from, 4).and_then(|size| into.get_mut(..size)) else { return 0 };
    let mut from = &from[8..];
    while let Some((head, rest)) = from.split_first_chunk() {
        let head = u32::from_le_bytes(*head);
        let n = (head & !(1 << 31)) as usize;
        let Some(to) = into[at..].get_mut(..n) else { break };
        if head >> 31 != 0 {
            to.fill(0);
            from = rest;
        } else {
            let Some((bytes, rest)) = rest.split_at_checked(n.next_multiple_of(4)) else { break };
            to.copy_from_slice(&bytes[..n]);
            from = rest;
        }
        at += n;
    }
    at
}
