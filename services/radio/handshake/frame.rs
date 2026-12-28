//! The packets of a handshake (EAPOL-Key, IEEE 802.11-2020 12.7.2), and the keys that sign and hide what
//! is in them (12.7.1).
use super::Way;
use crypto::cipher::cmac;
use crypto::{hmac, same, wipe, Hash};

/// What a packet says it is.
pub const PAIRWISE: u16 = 1 << 3;
pub const INSTALL: u16 = 1 << 6;
pub const ACK: u16 = 1 << 7;
pub const SIGNED: u16 = 1 << 8;
pub const SECURE: u16 = 1 << 9;
pub const REQUEST: u16 = 1 << 11;
pub const HIDDEN: u16 = 1 << 12;
pub const SMK: u16 = 1 << 13;
/// The number of a group's key, where WPA had it. A pairwise key has none.
pub const NUMBER: u16 = 3 << 4;

/// Everything in front of a packet's data.
pub const HEAD: usize = 99;
/// Where the code is that signs it.
const CODE: core::ops::Range<usize> = 81..97;
/// A packet's kind and descriptor, for RSN and for the WPA before it.
const KEY: u8 = 3;
const RSN: u8 = 2;
const WPA: u8 = 254;

/// How a packet is signed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sign {
    Sha1 = 2,
    Cmac = 3,
    /// CMAC too: what SAE has said to use.
    AsAgreed = 0,
}
impl Sign {
    fn new(info: u16) -> Option<Self> {
        match info & 7 {
            0 => Some(Self::AsAgreed),
            2 => Some(Self::Sha1),
            3 => Some(Self::Cmac),
            _ => None,
        }
    }
    pub fn of(way: Way) -> Self {
        match way {
            Way::Sae => Self::AsAgreed,
            _ if way.sha256() => Self::Cmac,
            _ => Self::Sha1,
        }
    }
    /// Whether `way` goes with it. Some access points sign with CMAC where SHA-1 was agreed on: that is
    /// not weaker.
    pub fn fits(self, way: Way) -> bool {
        self == Self::of(way) || self == Self::Cmac && !way.sha256()
    }
}

/// The start of a packet that came.
pub struct Head {
    pub info: u16,
    /// Not the `Sign` of any way: another version of the packet.
    pub sign: Option<Sign>,
    /// How long the key is that it is about.
    pub key_size: u16,
    /// Goes up with each packet from the access point.
    pub counter: u64,
    pub nonce: [u8; 32],
    /// The packet number the group's key has come to.
    pub from: [u8; 6],
    /// How much data follows.
    pub data: usize,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Not {
    /// Something else, or not all there.
    AKey,
    /// It has less data than it says, or is of WPA.
    Good,
}
/// Reads a packet: its start, and the packet without what may come behind it.
pub fn read(packet: &mut [u8]) -> Result<(Head, &mut [u8]), Not> {
    let short = |at: usize| u16::from_be_bytes([packet[at], packet[at + 1]]);
    if packet.len() < HEAD || packet[1] != KEY {
        return Err(Not::AKey);
    }
    let whole = 4 + usize::from(short(2));
    if whole > packet.len() || whole < HEAD || !matches!(packet[4], RSN | WPA) {
        return Err(Not::AKey);
    }
    let (info, data) = (short(5), short(97).into());
    if data > whole - HEAD || packet[4] != RSN {
        return Err(Not::Good);
    }
    let head = Head {
        info,
        sign: Sign::new(info),
        key_size: short(7),
        counter: u64::from_be_bytes(packet[9..17].try_into().unwrap()),
        nonce: packet[17..49].try_into().unwrap(),
        from: packet[65..71].try_into().unwrap(),
        data,
    };
    Ok((head, &mut packet[..whole]))
}

/// Writes a packet that is not signed yet, and says how long it is. `out` has room for it.
pub fn write(out: &mut [u8], info: u16, key_size: u16, counter: u64, nonce: &[u8; 32], data: &[&[u8]]) -> usize {
    out[..HEAD].fill(0);
    let mut size = HEAD;
    for part in data {
        out[size..size + part.len()].copy_from_slice(part);
        size += part.len();
    }
    (out[0], out[1], out[4]) = (2, KEY, RSN);
    out[2..4].copy_from_slice(&(size as u16 - 4).to_be_bytes());
    out[5..7].copy_from_slice(&info.to_be_bytes());
    out[7..9].copy_from_slice(&key_size.to_be_bytes());
    out[9..17].copy_from_slice(&counter.to_be_bytes());
    out[17..49].copy_from_slice(nonce);
    out[97..99].copy_from_slice(&((size - HEAD) as u16).to_be_bytes());
    size
}

/// The keys of the two sides for each other.
#[derive(Clone)]
pub struct Keys {
    /// Signs the packets of the handshake.
    sign: [u8; 16],
    /// Hides what is in them.
    pub hide: [u8; 16],
    /// For everything else that goes between the two.
    pub traffic: [u8; 16],
}
impl Keys {
    /// From the secret and what both sides told of themselves: which side is which does not matter.
    pub fn new(way: Way, secret: &[u8; 32], addresses: [&[u8; 6]; 2], nonces: [&[u8; 32]; 2]) -> Self {
        const LABEL: &[u8] = b"Pairwise key expansion";
        let ([a, b], [n, m]) = (addresses, nonces);
        let about: [&[u8]; 4] = [a.min(b), a.max(b), n.min(m), n.max(m)];
        let [a, b, n, m] = about;
        let mut all = [0; 64];
        let (hash, size) = if way.sha256() { (Hash::Sha256, 32) } else { (Hash::Sha1, 20) };
        for (at, out) in all.chunks_exact_mut(size).enumerate().take(48usize.div_ceil(size)) {
            let at = at as u8;
            if way.sha256() {
                hmac(hash, secret, &[&[at + 1, 0], LABEL, a, b, n, m, &384u16.to_le_bytes()], out);
            } else {
                hmac(hash, secret, &[LABEL, &[0], a, b, n, m, &[at]], out);
            }
        }
        let part = |at: usize| all[at..at + 16].try_into().unwrap();
        let keys = Self { sign: part(0), hide: part(16), traffic: part(32) };
        wipe(&mut all);
        keys
    }
    /// The code of a packet that says it is signed with `sign`.
    fn code(&self, sign: Sign, packet: &[u8]) -> [u8; 16] {
        let parts = [&packet[..CODE.start], &[0; 16], &packet[CODE.end..]];
        if sign != Sign::Sha1 {
            return cmac(&self.sign, &parts);
        }
        let mut out = [0; 20];
        hmac(Hash::Sha1, &self.sign, &parts, &mut out);
        *out.first_chunk().unwrap()
    }
    pub fn sign(&self, sign: Sign, packet: &mut [u8]) {
        let code = self.code(sign, packet);
        packet[CODE].copy_from_slice(&code);
    }
    pub fn signed(&self, sign: Sign, packet: &[u8]) -> bool {
        same(&self.code(sign, packet), &packet[CODE])
    }
}
impl Drop for Keys {
    fn drop(&mut self) {
        for key in [&mut self.sign, &mut self.hide, &mut self.traffic] {
            wipe(key);
        }
    }
}

/// What a packet's data has for a station.
#[derive(Default)]
pub struct Data<'a> {
    /// What the access point can do, as in its beacon: the RSN element, and its extension.
    pub rsn: Option<&'a [u8]>,
    pub more: Option<&'a [u8]>,
    /// The number of a pairwise key, which only a station that asked for two of them gets.
    pub number: Option<u8>,
    /// The group's key: its number, a byte, the key.
    pub group: Option<&'a [u8]>,
    /// The key that signs management frames: number and packet number, least significant byte first; the key.
    pub integrity: Option<&'a [u8]>,
    /// Ways to join that this network's stations should not use any more.
    pub disable: u8,
}
impl<'a> Data<'a> {
    /// Nothing if an element says it is longer than the data. Of two alike, the last counts.
    pub fn read(mut rest: &'a [u8]) -> Option<Self> {
        let mut data = Self::default();
        while let [kind, size, ..] = *rest {
            // The rest is there to fill it up.
            if (kind, size) == (0xdd, 0) {
                break;
            }
            let element;
            (element, rest) = rest.split_at_checked(2 + usize::from(size))?;
            match (kind, element.get(2..6)) {
                (48, _) => data.rsn = Some(element),
                (244, _) => data.more = Some(element),
                (0xdd, Some(what)) => data.take(what, &element[6..]),
                _ => {}
            }
        }
        Some(data)
    }
    fn take(&mut self, what: &[u8], body: &'a [u8]) {
        match (what, body) {
            ([0x00, 0x0f, 0xac, 1], [_, _, _, ..]) => self.group = Some(body),
            ([0x00, 0x0f, 0xac, 9], [_, _, _, ..]) => self.integrity = Some(body),
            ([0x00, 0x0f, 0xac, 10], [number, _, ..]) => self.number = Some(number & 3),
            ([0x50, 0x6f, 0x9a, 0x20], [bits, ..]) => self.disable = *bits,
            _ => {}
        }
    }
}
