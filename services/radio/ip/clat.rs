//! IPv4 over a mobile network that carries only IPv6 (464XLAT): each IPv4 packet becomes an IPv6
//! one to the network's translator, and its answers IPv4 again (RFC 7915). An IPv4 address stands
//! in an IPv6 one after the translator's prefix (RFC 6052), which the network says itself or
//! hides in the address of ipv4only.arpa (RFC 7050).

/// The address IPv4 connections have on this side (RFC 7335).
pub const OWN: [u8; 4] = [192, 0, 0, 4];

/// How long a translator's prefix may be, in bits, and where the IPv4 address's bytes then are.
const PLACES: [(u8, [usize; 4]); 6] = [
    (96, [12, 13, 14, 15]),
    (64, [9, 10, 11, 12]),
    (56, [7, 9, 10, 11]),
    (48, [6, 7, 9, 10]),
    (40, [5, 6, 7, 9]),
    (32, [4, 5, 6, 7]),
];
const ICMP: u8 = 1;
const TCP: u8 = 6;
const UDP: u8 = 17;
const FRAGMENT: u8 = 44;
const ICMP6: u8 = 58;

/// The translator's prefix.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Prefix {
    pub bits: u8,
    pub bytes: [u8; 16],
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Clat {
    pub prefix: Prefix,
    /// The IPv6 address translated packets come from.
    pub source: [u8; 16],
    /// It is the phone's only IPv6 address: its own IPv6 connections use it too.
    pub shared: bool,
}

/// What an IPv6 packet from the network is.
#[derive(PartialEq, Debug)]
pub enum Incoming {
    /// Not a translated one: the phone's own IPv6.
    Other,
    Bad,
    /// So many bytes of an IPv4 packet; and the longest one the way there takes, if it says so.
    Packet(usize, Option<u16>),
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}
fn put(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_be_bytes());
}
/// The Internet's sum of some bytes, not folded yet.
fn sum(bytes: &[u8]) -> u32 {
    let pairs = bytes.chunks_exact(2);
    let last = pairs.remainder().first().map_or(0, |last| u32::from(*last) << 8);
    pairs.map(|two| u32::from(u16::from_be_bytes([two[0], two[1]]))).sum::<u32>() + last
}
fn fold(mut sum: u32) -> u16 {
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    sum as u16
}
/// The checksum of an IPv6 packet's contents, with the addresses that count along.
fn checksum(source: &[u8], to: &[u8], kind: u8, contents: &[u8]) -> u16 {
    !fold(sum(source) + sum(to) + contents.len() as u32 + u32::from(kind) + sum(contents))
}
/// A checksum after its packet's addresses changed (RFC 1624).
fn adjusted(checksum: u16, old: &[u8], new: &[u8]) -> u16 {
    let without = old.chunks_exact(2).map(|two| u32::from(!u16::from_be_bytes([two[0], two[1]]))).sum::<u32>();
    !fold(u32::from(!checksum) + without + sum(new))
}

impl Prefix {
    fn places(&self) -> Option<&'static [usize; 4]> {
        PLACES.iter().find(|(bits, _)| *bits == self.bits).map(|(_, places)| places)
    }
    /// An IPv4 address as the translator writes it.
    pub fn embed(&self, address: [u8; 4]) -> Option<[u8; 16]> {
        let places = self.places()?;
        let known = usize::from(self.bits / 8);
        let mut out = [0; 16];
        out[..known].copy_from_slice(&self.bytes[..known]);
        places.iter().zip(address).for_each(|(place, byte)| out[*place] = byte);
        Some(out)
    }
    /// The IPv4 address in one of the translator's.
    pub fn extract(&self, address: &[u8]) -> Option<[u8; 4]> {
        let places = self.places()?;
        let known = usize::from(self.bits / 8);
        let zero = matches!(self.bits, 40..=64);
        if address.len() != 16 || address[..known] != self.bytes[..known] || zero && address[8] != 0 {
            return None;
        }
        Some(places.map(|place| address[place]))
    }
    /// The prefix before one of the two known addresses of ipv4only.arpa.
    pub fn before_known(address: [u8; 16]) -> Option<Self> {
        PLACES.iter().find_map(|(bits, _)| {
            let known = usize::from(bits / 8);
            let mut prefix = Self { bits: *bits, bytes: [0; 16] };
            prefix.bytes[..known].copy_from_slice(&address[..known]);
            matches!(prefix.extract(&address)?, [192, 0, 0, 170 | 171]).then_some(prefix)
        })
    }
}

/// An address of the phone's own network for translated packets. Its last bytes make up for the
/// addresses' difference, so a checksum stays right for whoever looks at it on the way.
pub fn source_in(network: &[u8], prefix: &Prefix) -> [u8; 16] {
    let mut out = [0; 16];
    out[..8].copy_from_slice(&network[..8]);
    out[8..14].copy_from_slice(&[2, 0, 0x5e, 0x0f, 0x46, 0x4c]);
    let widest = Prefix { bits: 96, ..*prefix };
    let fixed = prefix.embed([0; 4]).or_else(|| widest.embed([0; 4])).unwrap_or_default();
    let others = !fold(sum(&out[..14]) + sum(&fixed));
    put(&mut out, 14, fold(sum(&OWN) + u32::from(others)));
    out
}

impl Clat {
    /// An IPv4 packet of the phone's as IPv6: how long it is. None: it does not go out.
    pub fn outgoing(&self, packet: &[u8], out: &mut [u8]) -> Option<usize> {
        if packet.len() < 20 || packet[0] >> 4 != 4 {
            return None;
        }
        let head = usize::from(packet[0] & 15) * 4;
        let whole = usize::from(u16_at(packet, 2));
        if head < 20 || whole < head || whole > packet.len() {
            return None;
        }
        let to: [u8; 4] = packet[16..20].try_into().ok()?;
        // To one computer somewhere else, and to go further than this phone.
        if matches!(to[0], 0 | 127 | 224..=239) || to == [255; 4] || packet[8] <= 1 {
            return None;
        }
        let kind = match packet[9] {
            ICMP => ICMP6,
            kind @ (TCP | UDP) => kind,
            _ => return None,
        };
        let place = u16_at(packet, 6);
        let (more, offset) = (place & 0x2000 != 0, (place & 0x1fff) << 3);
        let piece = more || offset != 0;
        let start = if piece { 48 } else { 40 };
        let contents = whole - head;
        let out = out.get_mut(..start + contents)?;
        let to = self.prefix.embed(to)?;
        out[..4].copy_from_slice(&[0x60 | packet[1] >> 4, packet[1] << 4, 0, 0]);
        put(out, 4, (start - 40 + contents) as u16);
        out[6] = if piece { FRAGMENT } else { kind };
        out[7] = packet[8] - 1;
        out[8..24].copy_from_slice(&self.source);
        out[24..40].copy_from_slice(&to);
        if piece {
            out[40..42].copy_from_slice(&[kind, 0]);
            put(out, 42, offset | u16::from(more));
            out[44..48].copy_from_slice(&[0, 0, packet[4], packet[5]]);
        }
        let (addresses, inner) = out.split_at_mut(start);
        let addresses = &addresses[8..40];
        inner.copy_from_slice(&packet[head..whole]);
        if offset != 0 {
            return Some(start + contents);
        }
        match kind {
            TCP if contents >= 20 => put(inner, 16, adjusted(u16_at(inner, 16), &packet[12..20], addresses)),
            UDP if contents >= 8 => {
                let old = u16_at(inner, 6);
                // Without a checksum a first piece cannot get one: it counts the whole.
                let new = match old {
                    0 if piece => return None,
                    0 => checksum(&addresses[..16], &addresses[16..], UDP, inner),
                    _ => adjusted(old, &packet[12..20], addresses),
                };
                put(inner, 6, if new == 0 { 0xffff } else { new });
            }
            ICMP6 if contents >= 8 && !piece => {
                inner[0] = match (inner[0], inner[1]) {
                    (8, 0) => 128,
                    (0, 0) => 129,
                    _ => return None,
                };
                put(inner, 2, 0);
                put(inner, 2, checksum(&addresses[..16], &addresses[16..], ICMP6, inner));
            }
            _ => return None,
        }
        Some(start + contents)
    }

    /// An IPv6 packet from the network as the IPv4 one it stands for.
    pub fn incoming(&self, packet: &[u8], out: &mut [u8]) -> Incoming {
        if packet.len() < 40 || packet[0] >> 4 != 6 {
            return Incoming::Other;
        }
        let Some(from) = self.prefix.extract(&packet[8..24]) else { return Incoming::Other };
        if !self.shared && packet[24..40] != self.source {
            return Incoming::Other;
        }
        match self.translated(packet, from, out) {
            Some((bytes, longest)) => Incoming::Packet(bytes, longest),
            None => Incoming::Bad,
        }
    }
    fn translated(&self, packet: &[u8], from: [u8; 4], out: &mut [u8]) -> Option<(usize, Option<u16>)> {
        let mut contents = packet[40..].get(..usize::from(u16_at(packet, 4)))?;
        let mut kind = packet[6];
        // In one piece, and to stay so.
        let (mut place, mut number, mut longest) = (0x4000, 0, None);
        let piece = kind == FRAGMENT;
        if piece {
            let (about, rest) = contents.split_at_checked(8)?;
            let at = u16_at(about, 2);
            (kind, number, contents) = (about[0], u16_at(about, 6), rest);
            place = at >> 3 | (at & 1) << 13;
        }
        // The last router it may pass.
        if packet[7] <= 1 {
            return None;
        }
        let whole = 20 + contents.len();
        let (head, inner) = out.get_mut(..whole)?.split_at_mut(20);
        inner.copy_from_slice(contents);
        let mut bytes = inner.len();
        let mut addresses = [0; 8];
        addresses[..4].copy_from_slice(&from);
        addresses[4..].copy_from_slice(&OWN);
        if place & 0x1fff == 0 {
            match kind {
                TCP if bytes >= 20 => put(inner, 16, adjusted(u16_at(inner, 16), &packet[8..40], &addresses)),
                UDP if bytes >= 8 && u16_at(inner, 6) != 0 => {
                    let new = adjusted(u16_at(inner, 6), &packet[8..40], &addresses);
                    put(inner, 6, if new == 0 { 0xffff } else { new });
                }
                ICMP6 if bytes >= 8 && !piece => {
                    longest = control(&mut inner[..8])?;
                    // What is wrong with a packet: the packet itself, IPv6 still, is left out.
                    if matches!(inner[0], 3 | 11) {
                        bytes = 8;
                    }
                    put(inner, 2, 0);
                    put(inner, 2, !fold(sum(&inner[..bytes])));
                }
                _ => return None,
            }
        }
        let kind = match kind {
            ICMP6 => ICMP,
            TCP | UDP => kind,
            _ => return None,
        };
        head.fill(0);
        head[..2].copy_from_slice(&[0x45, packet[0] << 4 | packet[1] >> 4]);
        put(head, 2, 20 + bytes as u16);
        put(head, 4, number);
        put(head, 6, place);
        head[8..10].copy_from_slice(&[packet[7] - 1, kind]);
        head[12..].copy_from_slice(&addresses);
        put(head, 10, !fold(sum(head)));
        Some((20 + bytes, longest))
    }
}

/// An ICMPv6 message's beginning as ICMP's; and the longest IPv4 packet the way takes, if it is
/// about one that was too long. None: IPv4 has nothing like it.
fn control(head: &mut [u8]) -> Option<Option<u16>> {
    let mut longest = None;
    let (kind, code, rest) = match (head[0], head[1]) {
        (128, 0) => (8, 0, None),
        (129, 0) => (0, 0, None),
        (2, 0) => {
            let most = u32::from_be_bytes(head[4..8].try_into().ok()?);
            let most = if most > 1280 { (most - 20).min(0xffff) as u16 } else { 1260 };
            longest = Some(most);
            (3, 4, Some(most))
        }
        (1, 1) => (3, 10, Some(0)),
        (1, 3) => (3, 3, Some(0)),
        (1, _) => (3, 1, Some(0)),
        (3, code) => (11, code, Some(0)),
        _ => return None,
    };
    head[..2].copy_from_slice(&[kind, code]);
    if let Some(rest) = rest {
        put(head, 4, 0);
        put(head, 6, rest);
    }
    Some(longest)
}
