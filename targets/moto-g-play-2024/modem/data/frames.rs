//! How packets travel to the modem and from it (QMAP): each has four bytes before it that say how
//! long it is and which connection it belongs to, and zeros behind it up to a whole word.

pub const HEADER: usize = 4;
const COMMAND: u8 = 0x80;
const MORE: u8 = 0x40;
const PADDING: u8 = 0x3f;

fn number(bytes: &[u8], at: usize) -> usize {
    u16::from_be_bytes([bytes[at], bytes[at + 1]]) as usize
}
/// Is it an IPv4 or IPv6 packet that is there to its end?
pub fn whole(packet: &[u8]) -> bool {
    match packet.first().map(|first| first >> 4) {
        Some(4) if packet.len() >= 20 => {
            let (header, all) = ((packet[0] & 15) as usize * 4, number(packet, 2));
            header >= 20 && header <= all && all <= packet.len()
        }
        Some(6) if packet.len() >= 40 => 40 + number(packet, 4) <= packet.len(),
        _ => false,
    }
}
/// The frame for a packet, and its length. None if there is no room for it.
pub fn write(connection: u8, packet: &[u8], out: &mut [u8]) -> Option<usize> {
    let padding = packet.len().wrapping_neg() & 3;
    let bytes = packet.len() + padding;
    let (header, rest) = out.get_mut(..HEADER + bytes)?.split_at_mut(HEADER);
    header.copy_from_slice(&[padding as u8, connection, (bytes >> 8) as u8, bytes as u8]);
    let (place, zeros) = rest.split_at_mut(packet.len());
    place.copy_from_slice(packet);
    zeros.fill(0);
    Some(HEADER + bytes)
}

#[derive(Debug, PartialEq)]
pub struct Frame<'a> {
    pub connection: u8,
    /// Not a packet: the modem wants something of this side.
    pub command: bool,
    /// Another header stands before the packet, of a kind that was not agreed on.
    pub strange: bool,
    pub packet: &'a [u8],
}
/// The frames that arrived in one piece. None for one that is broken or one too many, and nothing
/// after it. If only one was agreed on it has to fill the piece.
pub fn read(mut piece: &[u8], agreed: usize) -> impl Iterator<Item = Option<Frame<'_>>> {
    let mut left = agreed;
    core::iter::from_fn(move || {
        let bytes = core::mem::take(&mut piece);
        if bytes.is_empty() {
            return None;
        }
        let frame = one(bytes).filter(|(_, rest)| left > 0 && (agreed > 1 || rest.is_empty()));
        left -= frame.is_some() as usize;
        Some(frame.map(|(frame, rest)| {
            piece = rest;
            frame
        }))
    })
}
fn one(bytes: &[u8]) -> Option<(Frame<'_>, &[u8])> {
    let (header, rest) = bytes.split_first_chunk::<HEADER>()?;
    let (body, rest) = rest.split_at_checked(number(header, 2)).filter(|(body, _)| !body.is_empty())?;
    let packet = &body[..body.len().checked_sub((header[0] & PADDING) as usize)?];
    let command = header[0] & COMMAND != 0;
    (command || whole(packet)).then_some((Frame { connection: header[1], command, strange: header[0] & MORE != 0, packet }, rest))
}

/// The modem has no room for more, or has some again.
#[derive(Debug, PartialEq)]
pub struct Flow {
    /// None: it is an answer, or something else is asked.
    pub stop: Option<bool>,
    /// What it wants to hear back.
    pub answer: Option<[u8; 20]>,
}
impl Flow {
    pub fn read(frame: &Frame) -> Option<Flow> {
        let mut body = *frame.packet.first_chunk::<16>()?;
        if body[1] & 3 != 0 {
            return Some(Flow { stop: None, answer: None });
        }
        let stop = match body[0] {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        };
        (body[1], body[2], body[3], body[8], body[9]) = (1, 0, 0, body[8] & 3, 0);
        let mut answer = [0; 20];
        answer[..4].copy_from_slice(&[COMMAND, frame.connection, 0, 16]);
        answer[4..].copy_from_slice(&body);
        Some(Flow { stop, answer: Some(answer) })
    }
}
