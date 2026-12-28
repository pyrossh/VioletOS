//! IP packets Radio reads and writes itself: datagrams, and packets in pieces. smoltcp's own
//! types take them apart; connections and echoes are its alone (streams.rs).
use smoltcp::phy::ChecksumCapabilities;
use smoltcp::wire::{IpAddress, IpProtocol, IpRepr, IpVersion, Ipv4Address, Ipv4Packet, Ipv6Address, Ipv6Packet, UdpPacket, UdpRepr};

/// The longest packet of any network here.
pub const LONGEST: usize = 1600;
/// The longest datagram an app may send, and all that any network takes in one packet.
pub const MAX_DATAGRAM: usize = 1472;

pub fn v4(address: u32) -> IpAddress {
    IpAddress::Ipv4(Ipv4Address::from_bits(address))
}
pub fn v6(address: [u8; 16]) -> IpAddress {
    IpAddress::Ipv6(Ipv6Address::from_octets(address))
}
/// An address other computers can have: not nobody's, this phone's own or a group's.
pub fn is_computer(address: u32) -> bool {
    !matches!(address >> 24, 0 | 127 | 224..)
}
pub fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}
pub fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// A packet's addresses, and what it carries. None: it is no whole packet.
#[derive(Clone, Copy, Debug)]
pub struct Packet<'a> {
    pub from: IpAddress,
    pub to: IpAddress,
    pub kind: IpProtocol,
    pub contents: &'a [u8],
}
pub fn packet(bytes: &[u8]) -> Option<Packet<'_>> {
    if bytes.is_empty() {
        return None; // smoltcp looks at the first byte.
    }
    match IpVersion::of_packet(bytes).ok()? {
        IpVersion::Ipv4 => {
            let packet = Ipv4Packet::new_checked(bytes).ok()?;
            if !packet.verify_checksum() || packet.more_frags() || packet.frag_offset() != 0 {
                return None;
            }
            let (from, to) = (packet.src_addr().into(), packet.dst_addr().into());
            Some(Packet { from, to, kind: packet.next_header(), contents: packet.payload() })
        }
        IpVersion::Ipv6 => {
            let packet = Ipv6Packet::new_checked(bytes).ok()?;
            let (from, to) = (packet.src_addr().into(), packet.dst_addr().into());
            Some(Packet { from, to, kind: packet.next_header(), contents: packet.payload() })
        }
    }
}

/// A datagram, with what it carries.
#[derive(Clone, Copy, Debug)]
pub struct Datagram<'a> {
    pub from: IpAddress,
    pub from_port: u16,
    pub to: IpAddress,
    pub to_port: u16,
    pub data: &'a [u8],
}
impl<'a> Packet<'a> {
    pub fn datagram(&self) -> Option<Datagram<'a>> {
        if self.kind != IpProtocol::Udp {
            return None;
        }
        let udp = UdpPacket::new_checked(self.contents).ok()?;
        let good = UdpRepr::parse(&udp, &self.from, &self.to, &ChecksumCapabilities::default()).ok()?;
        Some(Datagram { from: self.from, from_port: good.src_port, to: self.to, to_port: good.dst_port, data: udp.payload() })
    }
}
impl Datagram<'_> {
    /// Write it as an IP packet: how long that is.
    pub fn write(&self, out: &mut [u8]) -> Option<usize> {
        let udp = UdpRepr { src_port: self.from_port, dst_port: self.to_port };
        let bytes = udp.header_len() + self.data.len();
        if self.from.version() != self.to.version() {
            return None;
        }
        let head = IpRepr::new(self.from, self.to, IpProtocol::Udp, bytes, 64);
        let sums = ChecksumCapabilities::default();
        let out = out.get_mut(..head.buffer_len())?;
        head.emit(&mut *out, &sums);
        let mut packet = UdpPacket::new_unchecked(&mut out[head.header_len()..]);
        udp.emit(&mut packet, &self.from, &self.to, self.data.len(), |room| room.copy_from_slice(self.data), &sums);
        Some(head.buffer_len())
    }
}

/// Finish an IPv4 packet that goes out whole: with a number, and no word against cutting it
/// further on. smoltcp marks its packets as not to be cut, but does not listen when a router
/// answers that one was too long.
pub fn may_be_cut(packet: &mut [u8], number: u16) {
    let mut packet = Ipv4Packet::new_unchecked(packet);
    packet.set_ident(number);
    packet.set_dont_frag(false);
    packet.fill_checksum();
}

/// Cut a packet that is too long for its network, and send each piece as one of at most `most`
/// bytes. False: one was not sent, and the rest is not worth it.
pub fn in_pieces(packet: &[u8], most: usize, number: u32, mut send: impl FnMut(&[u8]) -> bool) -> bool {
    let mut piece = [0; LONGEST];
    let old = packet.first().is_some_and(|first| first >> 4 == 4);
    // IPv4 says where a piece belongs in the header, IPv6 in one more header after it.
    let (kept, head) = if old { (20, 20) } else { (40, 48) };
    if packet.len() <= kept || most > LONGEST || most < head + 8 {
        return false;
    }
    let contents = &packet[kept..];
    let each = (most - head) & !7;
    contents.chunks(each).enumerate().all(|(place, part)| {
        let (at, more) = (place * each, (place + 1) * each < contents.len());
        let bytes = head + part.len();
        piece[..kept].copy_from_slice(&packet[..kept]);
        piece[head..bytes].copy_from_slice(part);
        if old {
            piece[2..4].copy_from_slice(&(bytes as u16).to_be_bytes());
            piece[4..6].copy_from_slice(&(number as u16).to_be_bytes());
            piece[6..8].copy_from_slice(&((at / 8) as u16 | u16::from(more) << 13).to_be_bytes());
            Ipv4Packet::new_unchecked(&mut piece[..]).fill_checksum();
        } else {
            piece[4..6].copy_from_slice(&((bytes - 40) as u16).to_be_bytes());
            piece[6] = 44;
            piece[40..42].copy_from_slice(&[packet[6], 0]);
            piece[42..44].copy_from_slice(&(at as u16 | u16::from(more)).to_be_bytes());
            piece[44..48].copy_from_slice(&number.to_be_bytes());
        }
        send(&piece[..bytes])
    })
}

/// IPv6 packets that arrive in pieces: a mobile network's translator cuts long ones.
pub struct Pieces([Pile; 2]);
struct Pile {
    /// Both addresses, the number and what it carries: which packet it is.
    of: [u8; 37],
    until: i64,
    /// Which eight bytes are here, and where it ends once the last piece came.
    here: [u64; (LONGEST / 8).div_ceil(64)],
    end: Option<usize>,
    bytes: [u8; LONGEST],
}
/// How long a packet's first piece waits for the rest (RFC 8200).
const PATIENCE: i64 = 60_000;

impl Pieces {
    pub const fn new() -> Self {
        const EMPTY: Pile = Pile { of: [0; 37], until: 0, here: [0; 4], end: None, bytes: [0; LONGEST] };
        Self([EMPTY; 2])
    }
    pub fn is_piece(packet: &[u8]) -> bool {
        packet.len() >= 48 && packet[0] >> 4 == 6 && packet[6] == 44
    }
    /// Add a piece: the whole packet once nothing of it is missing.
    pub fn add(&mut self, packet: &[u8], now: i64) -> Option<&[u8]> {
        let contents = packet.get(48..40 + usize::from(u16_at(packet, 4)))?;
        let mut of = [0; 37];
        of[..32].copy_from_slice(&packet[8..40]);
        of[32..36].copy_from_slice(&packet[44..48]);
        of[36] = packet[40];
        let place = u16_at(packet, 42);
        let (at, more) = (usize::from(place & !7), place & 1 != 0);
        let end = at + contents.len();
        if contents.is_empty() || more && contents.len() % 8 != 0 || 40 + end > LONGEST {
            return None;
        }
        let known = self.0.iter().position(|pile| pile.until > now && pile.of == of);
        let pile = match known {
            Some(pile) => &mut self.0[pile],
            None => {
                let oldest = self.0.iter_mut().min_by_key(|pile| pile.until)?;
                (oldest.of, oldest.until, oldest.here, oldest.end) = (of, now + PATIENCE, [0; 4], None);
                oldest.bytes[..40].copy_from_slice(&packet[..40]);
                oldest.bytes[6] = packet[40];
                oldest
            }
        };
        let eights = at / 8..end.div_ceil(8);
        let has = |here: &[u64; 4], eight: usize| here[eight / 64] >> (eight % 64) & 1 != 0;
        if eights.clone().all(|eight| has(&pile.here, eight)) {
            return None; // The same piece twice.
        }
        // Others that lie on each other are an attack, not a network (RFC 5722).
        let over = eights.clone().any(|eight| has(&pile.here, eight));
        let past = pile.end.is_some_and(|last| !more || end > last)
            || !more && (end.div_ceil(8)..LONGEST / 8).any(|eight| has(&pile.here, eight));
        if over || past {
            pile.until = 0;
            return None;
        }
        eights.for_each(|eight| pile.here[eight / 64] |= 1 << (eight % 64));
        pile.bytes[40 + at..40 + end].copy_from_slice(contents);
        pile.end = pile.end.or((!more).then_some(end));
        let end = pile.end?;
        if !(0..end.div_ceil(8)).all(|eight| has(&pile.here, eight)) {
            return None;
        }
        pile.until = 0;
        pile.bytes[4..6].copy_from_slice(&(end as u16).to_be_bytes());
        Some(&pile.bytes[..40 + end])
    }
}
