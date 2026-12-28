//! The commands for Wi-Fi's program (Qualcomm's wireless module interface, WMI). A command is a
//! number and parts, and each part has a number for its kind.
use super::Address;

// The kinds of parts that are lists: of words, of bytes, of other parts, of pairs of words.
const WORDS: u32 = 0x10;
const BYTES: u32 = 0x11;
const PARTS: u32 = 0x12;
const PAIRS: u32 = 0x13;

pub struct Command {
    words: [u32; 264],
    count: usize,
}
impl Command {
    fn new(number: u32) -> Self {
        Command { words: [0; 264], count: 0 }.with([number])
    }
    fn with(mut self, words: impl IntoIterator<Item = u32>) -> Self {
        for (to, word) in self.words[self.count..].iter_mut().zip(words) {
            *to = word;
            self.count += 1;
        }
        self
    }
    fn part<const N: usize>(self, kind: u32, words: [u32; N]) -> Self {
        self.with([kind << 16 | 4 * N as u32]).with(words)
    }
    fn bytes(self, bytes: &[u8]) -> Self {
        let words = bytes.chunks(4).map(|piece| piece.iter().rev().fold(0, |word, byte| word << 8 | *byte as u32));
        self.with([BYTES << 16 | bytes.len().next_multiple_of(4) as u32]).with(words)
    }
    pub fn get(&self) -> &[u32] {
        &self.words[..self.count]
    }
}
/// A device's address in the first six bytes of two words.
fn words([a, b, c, d, e, f]: Address) -> [u32; 2] {
    [u32::from_le_bytes([a, b, c, d]), u32::from_le_bytes([e, f, 0, 0])]
}

/// The program begins with what it said of itself, and with this many antennas.
pub fn begin(interface: [u32; 6], antennas: u32) -> Command {
    let [a, b, c, d, e, f] = interface;
    let chains = (1 << antennas) - 1;
    // So many of everything as Android's driver wants for this chip. The last one: it tells in one
    // message of several frames that went.
    let mut numbers = [
        4, 33, 4, 4, 2, 66, 16, 0, 0, 100, 100, 100, 40, 1, 4, 4, 4, 8, 0, 0, 0, 1024, 2, 0, 0, 0, 0, 2, 1024, 2, 1, 32, 2, 5, 0,
        6, 0, 1, 1, 0, 0, 0, 0, 1 << 9,
    ];
    (numbers[7], numbers[8]) = (chains, chains);
    Command::new(1).part(0x4a, [a, b, c, d, e, f, 0]).part(0x4b, numbers).part(PARTS, [])
}

/// The channels that are listened to, in MHz: those that everybody may use first. An access point
/// with two radios often has the fast one on a channel that weather radar may take (5250 to
/// 5730). The phone only listens there.
pub const CHANNELS: [u32; 36] = [
    5180, 5200, 5220, 5240, 5745, 5765, 5785, 5805, 5825, 2412, 2417, 2422, 2427, 2432, 2437, 2442, 2447, 2452, 2457, 2462, 5260,
    5280, 5300, 5320, 5500, 5520, 5540, 5560, 5580, 5600, 5620, 5640, 5660, 5680, 5700, 5720,
];
pub fn channels() -> Command {
    let count = CHANNELS.len() as u32;
    let all = Command::new(0x3003).part(0x4f, [count]).with([PARTS << 16 | 28 * count]);
    CHANNELS.into_iter().fold(all, |all, mhz| {
        let how = match mhz {
            ..5000 => 0x881,
            5251..5730 => 0x1c80,
            _ => 0x1880,
        };
        all.part(0x50, [mhz, mhz, 0, how, 40 << 8 | 40 << 16, 40 << 8])
    })
}
/// This phone as somebody who joins networks.
pub fn device(own: Address) -> Command {
    let [a, b] = words(own);
    Command::new(0x5001).part(0x56, [0, 2, 0, a, b])
}
pub const ASKER: u32 = 0xa001;
/// Listen on all of them, for so long on each.
pub fn scan(number: u32, ms: u32) -> Command {
    let count = CHANNELS.len() as u32;
    let how = [
        number, ASKER, 0, 1, 0x17f, 50, ms, 50, 500, 0, 0, 0, 20_000, 5, 0x31, 0, count, 1, 0, 0, 0, 0, 0, 0, 0,
    ];
    Command::new(0x3001)
        .part(0x4d, how)
        .part(WORDS, CHANNELS)
        .part(PAIRS, [])
        .part(PAIRS, [0xffff_ffff, 0xffff])
        .part(BYTES, [])
}

/// The radio goes to an access point's channel.
pub fn tune(mhz: u32) -> Command {
    let mut how = [0; 18];
    (how[2], how[3]) = (100, 1);
    let low = (mhz < 5000) as u32;
    Command::new(0x5003).part(0x58, how).part(0x50, [mhz, mhz, 0, low, 20 << 8 | 20 << 16, 20 << 8]).part(PARTS, [])
}
/// The access point is somebody to talk to.
pub fn peer(at: Address) -> Command {
    let [a, b] = words(at);
    Command::new(0x6001).part(0x61, [0, a, b, 0])
}
/// What it agreed to.
pub struct Terms<'a> {
    pub number: u32,
    pub abilities: u32,
    pub open: bool,
    pub mhz: u32,
    pub rates: &'a [u8],
}
pub fn agreed(at: Address, terms: &Terms) -> Command {
    let mut how = [0; 19];
    [how[0], how[1]] = words(at);
    how[3] = 1;
    how[4] = terms.number;
    how[5] = if terms.open { 1 } else { 5 };
    how[6] = terms.abilities;
    how[7] = 1;
    // One stream.
    how[12] = 1;
    how[14] = (terms.mhz < 5000) as u32;
    how[17] = terms.rates.len() as u32;
    Command::new(0x6005).part(0x65, how).bytes(terms.rates).part(BYTES, []).part(0x66, [0; 4])
}
pub fn up(at: Address, number: u32) -> Command {
    let [a, b] = words(at);
    Command::new(0x5005).part(0x5c, [0, number, a, b])
}
/// A frame of the phone's own, which is in the memory at `address`. Its beginning goes along.
pub fn frame(number: u32, address: u32, frame: &[u8]) -> Command {
    let begin = &frame[..frame.len().min(64)];
    let how = [0, number, 0, address, 0, frame.len() as u32, begin.len().next_multiple_of(4) as u32];
    Command::new(0x7008).part(0x1a6, how).bytes(begin)
}
/// A key: for frames to all, or for those to this phone. `from`: which frame it begins with.
pub fn key(at: Address, number: u32, to_all: bool, from: [u8; 8], key: &[u8; 16]) -> Command {
    let mut how = [0; 23];
    [how[1], how[2]] = words(at);
    (how[3], how[4], how[5]) = (number, to_all as u32, 4);
    let [a, b, c, d, e, f, g, h] = from;
    (how[6], how[7]) = (u32::from_le_bytes([a, b, c, d]), u32::from_le_bytes([e, f, g, h]));
    how[20] = 16;
    Command::new(0x5009).part(0x60, how).bytes(key)
}
/// The keys are there: anything may go.
pub fn allow(at: Address) -> Command {
    let [a, b] = words(at);
    Command::new(0x6004).part(0x64, [0, a, b, 3, 1])
}
/// Tell the access point now and then that the phone is there, every so many seconds.
pub fn stay(seconds: u32) -> Command {
    Command::new(0x1c005).part(0x7f, [0, 1, 1, seconds]).part(0x80, [0; 4])
}

// The way back, in this order.
pub fn down() -> Command {
    Command::new(0x5007).part(0x5e, [0])
}
pub fn forget(at: Address) -> Command {
    let [a, b] = words(at);
    Command::new(0x6002).part(0x62, [0, a, b])
}
pub fn stop() -> Command {
    Command::new(0x5006).part(0x5d, [0])
}

/// The parts of a message: the number of each part's kind, and what is in it.
#[derive(Clone, Copy)]
pub struct Parts<'m>(pub &'m [u8]);
impl<'m> Iterator for Parts<'m> {
    type Item = (u32, &'m [u8]);
    fn next(&mut self) -> Option<Self::Item> {
        let (head, rest) = self.0.split_first_chunk::<4>()?;
        let bytes = u16::from_le_bytes([head[0], head[1]]) as usize;
        let part = rest.get(..bytes)?;
        self.0 = &rest[bytes..];
        Some((u16::from_le_bytes([head[2], head[3]]) as u32, part))
    }
}
/// The word with this number.
pub fn word(part: &[u8], i: usize) -> u32 {
    super::super::qmi::u32_at(part, 4 * i).unwrap_or(0)
}
