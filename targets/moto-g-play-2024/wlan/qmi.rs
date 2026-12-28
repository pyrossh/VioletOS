//! QMI: how the phone's other processors are asked things. A message is a header and values with
//! a number each.
#![allow(dead_code)]

pub const REQUEST: u8 = 0;
pub const RESPONSE: u8 = 2;
pub const INDICATION: u8 = 4;
/// Kind, transaction, message, and how many bytes of values follow.
pub const HEADER: usize = 7;

pub fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    bytes.get(at..)?.first_chunk().map(|b| u16::from_le_bytes(*b))
}
pub fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..)?.first_chunk().map(|b| u32::from_le_bytes(*b))
}
pub fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    bytes.get(at..)?.first_chunk().map(|b| u64::from_le_bytes(*b))
}

#[derive(Clone, Copy, Debug)]
pub struct Message<'a> {
    pub kind: u8,
    pub transaction: u16,
    pub id: u16,
    pub values: Values<'a>,
}
impl<'a> Message<'a> {
    /// A message at the beginning of `packet`.
    pub fn read(packet: &'a [u8]) -> Option<Self> {
        let bytes = u16_at(packet, 5)? as usize;
        Some(Message {
            kind: packet[0],
            transaction: u16_at(packet, 1)?,
            id: u16_at(packet, 3)?,
            values: Values::new(packet.get(HEADER..HEADER + bytes)?),
        })
    }
    /// A packet that is one message and nothing else.
    pub fn exactly(packet: &'a [u8]) -> Option<Self> {
        Self::read(packet).filter(|m| HEADER + m.values.rest.len() == packet.len())
    }
}

/// The values of a message, in order. It ends at one that claims more bytes than there are.
#[derive(Clone, Copy, Debug)]
pub struct Values<'a> {
    rest: &'a [u8],
    /// The last value claimed more than the message has.
    pub cut: bool,
}
impl<'a> Values<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Values { rest: bytes, cut: false }
    }
    /// The values with numbers below `N`, by their number. None if one of them comes twice, or if
    /// the message ends within a value.
    pub fn numbered<const N: usize>(mut self) -> Option<[Option<&'a [u8]>; N]> {
        let mut found = [None; N];
        for (number, value) in &mut self {
            if let Some(place) = found.get_mut(number as usize) {
                place.is_none().then(|| *place = Some(value))?;
            }
        }
        (!self.cut && self.rest.is_empty()).then_some(found)
    }
}
impl<'a> Iterator for Values<'a> {
    type Item = (u8, &'a [u8]);
    fn next(&mut self) -> Option<Self::Item> {
        let bytes = u16_at(self.rest, 1)? as usize;
        let Some(value) = self.rest.get(3..3 + bytes) else {
            self.cut = true;
            self.rest = &[];
            return None;
        };
        let number = self.rest[0];
        self.rest = &self.rest[3 + bytes..];
        Some((number, value))
    }
}

/// Writes one message. A value that does not fit spoils it: `finish` then has none.
pub struct Writer<'a> {
    out: &'a mut [u8],
    at: usize,
    fits: bool,
}
impl<'a> Writer<'a> {
    pub fn new(out: &'a mut [u8], kind: u8, transaction: u16, id: u16) -> Self {
        let mut writer = Writer { out, at: 0, fits: true };
        writer.put(&[kind]);
        writer.put(&transaction.to_le_bytes());
        writer.put(&id.to_le_bytes());
        writer.put(&[0; 2]);
        writer
    }
    fn put(&mut self, bytes: &[u8]) {
        match self.out.get_mut(self.at..self.at + bytes.len()) {
            Some(place) => {
                place.copy_from_slice(bytes);
                self.at += bytes.len();
            }
            None => self.fits = false,
        }
    }
    /// One value, given in pieces.
    pub fn pieces(mut self, number: u8, pieces: &[&[u8]]) -> Self {
        let bytes: usize = pieces.iter().map(|p| p.len()).sum();
        self.fits &= bytes <= u16::MAX as usize;
        self.put(&[number]);
        self.put(&(bytes as u16).to_le_bytes());
        pieces.iter().for_each(|piece| self.put(piece));
        self
    }
    pub fn value(self, number: u8, value: &[u8]) -> Self {
        self.pieces(number, &[value])
    }
    /// The whole message's length.
    pub fn finish(self) -> Option<usize> {
        let values = u16::try_from(self.at.checked_sub(HEADER)?).ok()?;
        self.out.get_mut(5..7)?.copy_from_slice(&values.to_le_bytes());
        self.fits.then_some(self.at)
    }
}
