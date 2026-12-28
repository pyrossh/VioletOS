//! Short text without a heap: at most `N` bytes, all of them zero where there is none.
#![allow(dead_code)]

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Text<const N: usize> {
    bytes: [u8; N],
    len: u8,
}
impl<const N: usize> Text<N> {
    pub const EMPTY: Self = Text { bytes: [0; N], len: 0 };
    pub const fn of(text: &[u8]) -> Self {
        let mut to = Self::EMPTY;
        while (to.len as usize) < text.len() {
            to.bytes[to.len as usize] = text[to.len as usize];
            to.len += 1;
        }
        to
    }
    pub fn new(text: impl IntoIterator<Item = u8>) -> Option<Self> {
        let mut to = Self::EMPTY;
        text.into_iter().try_for_each(|c| to.push(c))?;
        Some(to)
    }
    /// As much of it as there is room for.
    pub fn cut(text: impl IntoIterator<Item = u8>) -> Self {
        let mut to = Self::EMPTY;
        text.into_iter().take(N).for_each(|c| to.push(c).unwrap_or_default());
        to
    }
    pub fn push(&mut self, c: u8) -> Option<()> {
        *self.bytes.get_mut(self.len as usize)? = c;
        self.len += 1;
        Some(())
    }
    pub fn pop(&mut self) {
        if let Some(last) = self.len.checked_sub(1) {
            self.len = last;
            self.bytes[last as usize] = 0;
        }
    }
    /// More behind it, as much as there is room for.
    pub fn add(&mut self, text: &[u8]) {
        let _ = text.iter().try_for_each(|c| self.push(*c));
    }
    pub fn add_number(&mut self, value: u32) {
        let mut digit = 1;
        while value / digit >= 10 {
            digit *= 10;
        }
        while digit > 0 {
            self.add(&[b'0' + (value / digit % 10) as u8]);
            digit /= 10;
        }
    }
    pub fn add_hex(&mut self, value: u32, digits: u32) {
        (0..digits).rev().for_each(|i| self.add(&[b"0123456789abcdef"[(value >> (i * 4) & 15) as usize]]));
    }
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(self.get()).unwrap_or_default()
    }
    pub fn get(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}
