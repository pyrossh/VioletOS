//! Reads ASN.1 in its one exact form, DER, as certificates and keys have it: item after item.
#[derive(Clone, Copy)]
pub struct Der<'a>(pub &'a [u8]);

const YES: u8 = 1;
pub const NUMBER: u8 = 2;
pub const BITS: u8 = 3;
pub const BYTES: u8 = 4;
pub const NAME: u8 = 6;
pub const LIST: u8 = 0x30;
pub const SET: u8 = 0x31;

impl<'a> Der<'a> {
    pub fn tag(&self) -> Option<u8> {
        self.0.first().copied()
    }
    /// The next item: what is in it, and all of it with its head.
    pub fn next(&mut self) -> Option<(&'a [u8], &'a [u8])> {
        let all = self.0;
        // No tag here is longer than a byte.
        if all.first()? & 0x1f == 0x1f {
            return None;
        }
        let (head, size) = match usize::from(*all.get(1)?) {
            size @ 0..=0x7f => (2, size),
            0x81 => (3, Some(usize::from(*all.get(2)?)).filter(|&size| size >= 0x80)?),
            0x82 => (4, Some(usize::from(*all.get(2)?) << 8 | usize::from(*all.get(3)?)).filter(|&size| size >= 0x100)?),
            _ => return None,
        };
        let (item, rest) = all.split_at_checked(head + size)?;
        self.0 = rest;
        Some((&item[head..], item))
    }
    /// What is in the next item, which has to be one of these.
    pub fn take(&mut self, tag: u8) -> Option<&'a [u8]> {
        (self.tag()? == tag).then(|| self.next())?.map(|(inside, _)| inside)
    }
    pub fn inside(&mut self, tag: u8) -> Option<Self> {
        self.take(tag).map(Self)
    }
    /// The same if there is one: None only for one that is wrong.
    pub fn maybe(&mut self, tag: u8) -> Option<Option<Self>> {
        if self.tag() == Some(tag) { self.inside(tag).map(Some) } else { Some(None) }
    }
    /// A number that is not negative, without a zero in front.
    pub fn number(&mut self) -> Option<&'a [u8]> {
        match self.take(NUMBER)? {
            [0, number @ ..] => Some(number),
            number if number.first()? & 0x80 == 0 => Some(number),
            _ => None,
        }
    }
    /// Yes or no; no if it is left out.
    pub fn yes(&mut self) -> Option<bool> {
        self.maybe(YES)?.map_or(Some(false), |one| one.0.first().filter(|_| one.0.len() == 1).map(|&byte| byte != 0))
    }
    /// A string of bits that are whole bytes.
    pub fn bits(&mut self) -> Option<&'a [u8]> {
        self.take(BITS)?.split_first().filter(|(&unused, _)| unused == 0).map(|(_, bits)| bits)
    }
    /// Nothing may be left.
    pub fn end(&self) -> Option<()> {
        self.0.is_empty().then_some(())
    }
}
