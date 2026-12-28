//! The mobile network: IP packets as they are, no Ethernet around them. A network with only IPv6
//! gets IPv4 through its translator (clat.rs), found with `probe`.
use super::clat::{self, Clat, Incoming, Prefix};
use super::names::{Answer, Names, Want, RADIO};
use super::packet::{is_computer, u16_at, u32_at, v4, v6, Pieces, LONGEST};
use smoltcp::wire::IpAddress;

/// What the modem says of the connection, as service.rs has it (QMI's WDS, wlan/).
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Bearer {
    /// 1: IPv4 is up, 2: IPv6 is.
    pub up: u8,
    /// Its number in the data path (QMAP).
    pub mux: u8,
    pub has_v4: u8,
    pub has_v6: u8,
    pub v6_network: u8,
    /// The network named its translator itself.
    pub has_prefix: u8,
    pub prefix_bits: u8,
    pub pad: u8,
    pub mtu: u16,
    pub pad1: u16,
    pub ip: u32,
    pub mask: u32,
    pub router: u32,
    pub names: [u32; 2],
    pub ip6: [u8; 16],
    pub router6: [u8; 16],
    pub names6: [[u8; 16]; 2],
    pub prefix: [u8; 16],
}
impl Bearer {
    /// With the usual values where the modem says nothing. None: no connection.
    fn complete(mut self) -> Option<Self> {
        let or = |value: u8, usual| if value == 0 { usual } else { value };
        (self.mux, self.v6_network, self.prefix_bits) = (or(self.mux, 1), or(self.v6_network, 64), or(self.prefix_bits, 96));
        (self.has_v4, self.has_v6) = ((self.has_v4 != 0) as u8, (self.has_v6 != 0) as u8);
        let least = if self.has_v6 != 0 { 1280 } else { 576 };
        self.mtu = if self.mtu == 0 { 1420 } else { self.mtu.clamp(least, LONGEST as u16) };
        (self.up != 0 && self.has_v4 + self.has_v6 != 0).then_some(self)
    }
}

/// Google's resolvers, for a network that names none; the IPv6 one gives names without an IPv6
/// address one behind the translator (DNS64).
const USUAL_NAMES6: [u8; 16] = [0x20, 1, 0x48, 0x60, 0x48, 0x60, 0, 0, 0, 0, 0, 0, 0, 0, 0x64, 0x64];
const USUAL_NAMES: u32 = 0x0808_0808;
const LEAST6: u16 = 1280;
const PROBE_AGAIN_MS: i64 = 2_000;

pub struct Cellular {
    pub bearer: Option<Bearer>,
    pub clat: Option<Clat>,
    /// The longest packet of each kind the way takes: less than the network's if a router said so.
    longest: u16,
    longest6: u16,
    probe_at: i64,
    /// Counts what makes every connection's way another one.
    pub epoch: u32,
    /// Packets since somebody last asked.
    pub received: u32,
    pub sent: u32,
}

impl Cellular {
    pub const fn new() -> Self {
        Self { bearer: None, clat: None, longest: 0, longest6: 0, probe_at: 0, epoch: 0, received: 0, sent: 0 }
    }
    /// True: something changed.
    pub fn configure(&mut self, bearer: Bearer) -> bool {
        let bearer = bearer.complete();
        if bearer == self.bearer {
            return false;
        }
        self.close();
        let Some(bearer) = bearer else { return true };
        self.bearer = Some(bearer);
        (self.longest, self.longest6) = (bearer.mtu, bearer.mtu);
        if bearer.has_prefix != 0 {
            self.translate(Prefix { bits: bearer.prefix_bits, bytes: bearer.prefix });
        }
        true
    }
    pub fn close(&mut self) {
        (self.bearer, self.clat, self.probe_at, self.sent) = (None, None, 0, 0);
        self.epoch += 1;
    }

    /// The network has a translator with this prefix.
    fn translate(&mut self, prefix: Prefix) {
        let Some(bearer) = self.bearer.filter(|bearer| bearer.has_v6 != 0 && bearer.has_v4 == 0) else { return };
        // An address of its own for translated packets, if the phone has a whole network of them.
        let shared = bearer.v6_network > 64;
        let source = if shared { bearer.ip6 } else { clat::source_in(&bearer.ip6, &prefix) };
        if prefix.embed([0; 4]).is_some() {
            self.clat = Some(Clat { prefix, source, shared });
            // An IPv6 header is 20 bytes longer.
            self.longest = bearer.mtu.max(LEAST6) - 20;
        }
    }
    /// IPv4 needs a translator nobody has named yet.
    pub fn waits(&self) -> bool {
        self.clat.is_none() && self.bearer.is_some_and(|bearer| bearer.has_v6 != 0 && bearer.has_v4 == 0)
    }
    /// Find it: the address a resolver with DNS64 gives for ipv4only.arpa has its prefix.
    pub fn probe(&mut self, names: &mut Names, now: i64) {
        if !self.waits() || now < self.probe_at {
            return;
        }
        match names.ask(b"ipv4only.arpa", Want::Six, RADIO, now) {
            Answer::Wait => return,
            Answer::Address(IpAddress::Ipv6(address)) => {
                if let Some(prefix) = Prefix::before_known(address.octets()) {
                    self.translate(prefix);
                }
            }
            _ => {}
        }
        self.probe_at = now + PROBE_AGAIN_MS;
    }

    /// The phone's addresses there.
    pub fn address(&self) -> Option<u32> {
        let bearer = self.bearer?;
        let own = (bearer.has_v4 != 0).then_some(bearer.ip);
        own.or(self.clat.map(|_| u32::from_be_bytes(clat::OWN))).filter(|ip| is_computer(*ip))
    }
    pub fn address6(&self) -> Option<[u8; 16]> {
        self.bearer.filter(|bearer| bearer.has_v6 != 0).map(|bearer| bearer.ip6)
    }
    /// The longest packet there, for IPv4 or IPv6.
    pub fn longest(&self, six: bool) -> usize {
        usize::from(if six { self.longest6 } else { self.longest })
    }
    pub fn resolvers(&self) -> [Option<IpAddress>; 2] {
        let Some(bearer) = self.bearer else { return [None; 2] };
        let six = bearer.names6.into_iter().filter(|name| bearer.has_v6 != 0 && *name != [0; 16]).map(v6);
        let four = bearer.names.into_iter().filter(|name| bearer.has_v4 != 0 && *name != 0).map(v4);
        let mut found = six.chain(four);
        let first = found.next().unwrap_or(if bearer.has_v6 != 0 { v6(USUAL_NAMES6) } else { v4(USUAL_NAMES) });
        [Some(first), found.next()]
    }

    /// A packet of the phone's as the network takes it.
    pub fn outgoing<'a>(&self, packet: &'a [u8], room: &'a mut [u8; LONGEST]) -> Option<&'a [u8]> {
        let bearer = self.bearer?;
        match (packet.first()? >> 4, self.clat) {
            (4, _) if bearer.has_v4 != 0 => Some(packet),
            (4, Some(clat)) => clat.outgoing(packet, room).map(|bytes| &room[..bytes]),
            (6, _) if bearer.has_v6 != 0 => Some(packet),
            _ => None,
        }
    }
    /// A packet of the network's as the phone takes it: whole, and translated if it is the
    /// translator's. `own` says whether one is for the phone's own IPv6, where translated ones
    /// have the same address.
    pub fn incoming<'a>(
        &mut self, mux: u8, packet: &'a [u8], now: i64, own: impl Fn(&[u8]) -> bool, pieces: &'a mut Pieces, room: &'a mut [u8; LONGEST],
    ) -> Option<&'a [u8]> {
        let bearer = self.bearer.filter(|bearer| mux == 0 || mux == bearer.mux)?;
        if packet.len() < 20 || packet.len() > LONGEST {
            return None;
        }
        match packet[0] >> 4 {
            4 if bearer.has_v4 != 0 => packet.get(..usize::from(u16_at(packet, 2))),
            6 if bearer.has_v6 != 0 && packet.len() >= 40 => {
                let mut packet = packet.get(..40 + usize::from(u16_at(packet, 4)))?;
                if Pieces::is_piece(packet) {
                    packet = pieces.add(packet, now)?;
                }
                if let Some(clat) = self.clat.filter(|clat| !clat.shared || !own(packet)) {
                    match clat.incoming(packet, room) {
                        Incoming::Bad => return None,
                        Incoming::Packet(bytes, longest) => {
                            self.longest = self.longest.min(longest.unwrap_or(u16::MAX));
                            return Some(&room[..bytes]);
                        }
                        Incoming::Other => {}
                    }
                }
                // One of the phone's own was too long for a router on the way.
                if packet.len() >= 88 && packet[6] == 58 && packet[40..42] == [2, 0] && packet[56..72] == bearer.ip6 {
                    let most = u32_at(packet, 44).max(LEAST6.into());
                    self.longest6 = self.longest6.min(most.min(0xffff) as u16);
                }
                Some(packet)
            }
            _ => None,
        }
    }
}
