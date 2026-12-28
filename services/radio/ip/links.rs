//! The networks the phone is on, and how a packet gets out to each. smoltcp hands every packet of
//! a connection to `Road`; datagrams come to `Links::send` from the rest of Radio.
use super::cellular::Cellular;
use super::packet::{in_pieces, may_be_cut, u32_at, Datagram, LONGEST};
use super::tunnel::{Outer, Tunnel, PLAIN};
use super::wifi::{Address, Ethernet, Frame, Place, FRAME, HEADER};
use super::{dhcp, Outside};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;
use smoltcp::wire::IpAddress;

/// A way to the Internet.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Way {
    Wifi,
    Cell,
    Tunnel,
}

/// The Wi-Fi network: one the phone joined, or its own with the other phone in it.
pub struct Wifi {
    pub attached: bool,
    pub hosting: bool,
    /// The other phone has its address.
    pub leased: bool,
    /// Radio lost the network: nothing goes until it joins again.
    pub lost: bool,
    pub ethernet: Ethernet,
    pub dhcp: dhcp::Client,
    pub epoch: u32,
    /// Frames the last look for them found.
    pub frames: u32,
}
impl Wifi {
    pub fn address(&self) -> Option<Address> {
        match (self.attached, self.hosting) {
            (true, true) => Some(dhcp::HOST),
            (true, false) => self.dhcp.lease.map(|lease| lease.address),
            _ => None,
        }
    }
    /// The phone's address on a network it joined.
    pub fn joined(&self) -> Option<Address> {
        self.address().filter(|_| !self.hosting)
    }
}

/// How long a packet the driver refuses is offered again, and how often at most.
const HELD_MS: i64 = 1_000;
const HELD_WAIT_MS: i64 = 50;

/// A packet the driver had no room for. Dropped, it would cost its connection a second's wait.
struct Held {
    way: Way,
    mux: u8,
    bytes: usize,
    since: i64,
    next: i64,
    wait: i64,
}

/// The buffers of `Links`, in Radio's memory but not in its image.
pub struct Room {
    /// A packet on its way out, with room before it for Ethernet.
    frame: [u8; HEADER + LONGEST],
    other: [u8; LONGEST],
    held: [u8; HEADER + LONGEST],
}
impl Room {
    pub const fn new() -> Self {
        Self { frame: [0; HEADER + LONGEST], other: [0; LONGEST], held: [0; HEADER + LONGEST] }
    }
}

pub struct Links {
    pub outside: &'static dyn Outside,
    pub now: i64,
    pub wifi: Wifi,
    pub cell: Cellular,
    pub tunnel: Tunnel,
    /// Packets' numbers, for whoever cuts one.
    number: u32,
    held: Option<Held>,
    room: &'static mut Room,
}

/// Send a frame, or keep it for a moment if Wi-Fi has no room.
fn frame_out(outside: &dyn Outside, tunnel: &Tunnel, held: &mut Option<Held>, kept: &mut [u8], now: i64, frame: &[u8]) {
    if held.is_none() && frame.len() <= FRAME && tunnel.allows(frame, true) && !outside.wifi_send(frame) {
        kept[..frame.len()].copy_from_slice(frame);
        *held = Some(Held { way: Way::Wifi, mux: 0, bytes: frame.len(), since: now, next: now + 2, wait: 2 });
    }
}

/// A number nobody can guess, if there is one now.
pub fn random(outside: &dyn Outside) -> Option<u32> {
    let mut bytes = [0; 4];
    outside.random(&mut bytes).then(|| u32::from_ne_bytes(bytes))
}

impl Links {
    pub fn new(outside: &'static dyn Outside, ethernet: Ethernet, cell: Cellular, tunnel: Tunnel, room: &'static mut Room) -> Self {
        let wifi = Wifi { attached: false, hosting: false, leased: false, lost: false, ethernet, dhcp: dhcp::Client::new(), epoch: 0, frames: 0 };
        Self { outside, now: 0, wifi, cell, tunnel, number: 0, held: None, room }
    }
    /// What the numbers of a connection or a network come from.
    pub fn seed(&self) -> Option<u64> {
        let mut bytes = [0; 8];
        self.outside.random(&mut bytes).then(|| u64::from_ne_bytes(bytes))
    }

    // ---- Wi-Fi ----

    pub fn leave(&mut self) {
        let wifi = &mut self.wifi;
        (wifi.attached, wifi.hosting, wifi.leased, wifi.lost) = (false, false, false, false);
        wifi.dhcp.stop();
        wifi.epoch += 1;
        self.held = self.held.take().filter(|held| held.way != Way::Wifi);
    }
    /// A network is there: the phone's own, or one it asks for an address.
    pub fn enter(&mut self, mac: [u8; 6], hosting: bool) {
        self.leave();
        self.wifi.ethernet.begin(mac);
        (self.wifi.attached, self.wifi.hosting) = (true, hosting);
        let Some(seed) = self.seed() else {
            self.wifi.lost = true; // As if it had gone: Radio joins again.
            return;
        };
        self.number = seed as u32;
        if !hosting {
            self.wifi.dhcp.start(self.now, (seed >> 32) as u32);
        }
    }
    /// Work on Ethernet's own packets with a way out for them.
    fn ethernet<T>(&mut self, work: impl FnOnce(&mut Ethernet, Option<Address>, i64, &mut dyn FnMut(&[u8])) -> T) -> T {
        let own = self.wifi.address();
        let Self { outside, now, wifi, tunnel, held, room, .. } = self;
        work(&mut wifi.ethernet, own, *now, &mut |frame| frame_out(*outside, tunnel, held, &mut room.held, *now, frame))
    }
    /// The packet in a frame from the network, if it has one for the phone.
    pub fn frame<'a>(&mut self, frame: &'a [u8]) -> Option<&'a [u8]> {
        if !self.tunnel.allows(frame, false) {
            return None;
        }
        match self.ethernet(|ethernet, own, now, send| ethernet.take(frame, own, now, send)) {
            Frame::Packet(packet) => Some(packet),
            Frame::Nothing => None,
        }
    }
    /// A message about the phone's address: a question, or the answer to the other phone's.
    pub fn message(&mut self, to: Option<[u8; 6]>, about: Datagram) {
        let Some(bytes) = about.write(&mut self.room.frame[HEADER..]) else { return };
        match to {
            Some(mac) => self.frame_to(mac, bytes),
            None => self.send_written(Way::Wifi, bytes),
        }
    }
    fn frame_to(&mut self, mac: [u8; 6], bytes: usize) {
        let Self { outside, now, wifi, tunnel, held, room, .. } = self;
        let Room { frame, held: kept, .. } = &mut **room;
        frame[..6].copy_from_slice(&mac);
        frame[6..12].copy_from_slice(&wifi.ethernet.mac);
        frame[12..HEADER].copy_from_slice(&[8, 0]);
        frame_out(*outside, tunnel, held, kept, *now, &frame[..HEADER + bytes]);
    }
    /// The timers of the phone's address and of its neighbours'.
    pub fn poll(&mut self) {
        self.offer_again();
        if !self.wifi.attached {
            return;
        }
        self.ethernet(|ethernet, own, now, send| ethernet.poll(own, now, send));
        if self.wifi.hosting {
            return;
        }
        let (before, outside) = (self.wifi.joined(), self.outside);
        let mut message = [0; dhcp::MESSAGE];
        let to = self.wifi.dhcp.poll(self.wifi.ethernet.mac, self.now, || random(outside), &mut message);
        if self.wifi.joined() != before {
            self.wifi.epoch += 1;
        }
        if let Some(server) = to {
            let whole = if server == 0 { u32::MAX } else { server };
            let from = self.wifi.joined().map_or(0, |own| own.ip);
            let about = Datagram {
                from: super::packet::v4(from), from_port: dhcp::CLIENT_PORT, to: super::packet::v4(whole), to_port: dhcp::SERVER_PORT, data: &message,
            };
            self.message((server == 0).then_some([0xff; 6]), about);
        }
    }
    /// An answer about the phone's address.
    pub fn answered(&mut self, message: &[u8]) {
        let before = self.wifi.joined();
        let got = self.wifi.dhcp.take(message, self.wifi.ethernet.mac, self.now);
        if self.wifi.joined() != before {
            self.wifi.epoch += 1;
        }
        if got {
            self.ethernet(|ethernet, own, now, send| {
                if let Some(own) = own {
                    ethernet.announce(own, now, send);
                }
            });
        }
    }

    // ---- Packets out ----

    /// The longest packet that goes this way whole.
    pub fn longest(&self, way: Way, six: bool) -> usize {
        match way {
            Way::Wifi => FRAME - HEADER,
            Way::Cell => self.cell.longest(six),
            Way::Tunnel => self.tunnel.config().map_or(0, |config| config.mtu.into()),
        }
    }
    /// Whether a packet sent now would go. If not, it had better stay where it is.
    pub fn is_open(&self, way: Way) -> bool {
        self.held.is_none() && match way {
            Way::Wifi => self.wifi.attached && !self.wifi.lost,
            Way::Cell => self.outside.cell_ready(),
            Way::Tunnel => self.tunnel.is_empty(),
        }
    }
    /// Send a datagram, in pieces if it is too long to go whole.
    pub fn send(&mut self, way: Way, about: Datagram) {
        let Some(bytes) = about.write(&mut self.room.frame[HEADER..]) else { return };
        let most = self.longest(way, matches!(about.to, IpAddress::Ipv6(_)));
        if bytes <= most {
            return self.send_written(way, bytes);
        }
        let mut packet = [0; LONGEST];
        packet[..bytes].copy_from_slice(&self.room.frame[HEADER..HEADER + bytes]);
        self.number = self.number.wrapping_add(1);
        // A translator's IPv6 has one more header for a piece than for a whole packet.
        in_pieces(&packet[..bytes], most - 8, self.number, |piece| {
            self.room.frame[HEADER..HEADER + piece.len()].copy_from_slice(piece);
            self.go(way, piece.len());
            self.held.is_none()
        });
    }
    /// Send the packet that is in the room for one.
    fn send_written(&mut self, way: Way, bytes: usize) {
        let packet = &mut self.room.frame[HEADER..HEADER + bytes];
        if packet[0] >> 4 == 4 {
            self.number = self.number.wrapping_add(1);
            may_be_cut(packet, self.number as u16);
        }
        self.go(way, bytes);
    }
    fn go(&mut self, way: Way, bytes: usize) {
        match way {
            Way::Wifi => {
                let to = u32_at(&self.room.frame, HEADER + 16);
                match self.ethernet(|ethernet, own, now, send| own.map_or(Place::None, |own| ethernet.place(to, own, now, send))) {
                    Place::Known(mac) => self.frame_to(mac, bytes),
                    Place::Unknown(ip) => {
                        let frame = &mut self.room.frame[..HEADER + bytes];
                        frame[6..12].copy_from_slice(&self.wifi.ethernet.mac);
                        frame[12..HEADER].copy_from_slice(&[8, 0]);
                        self.wifi.ethernet.wait(ip, frame);
                    }
                    Place::None => {}
                }
            }
            Way::Cell if !self.tunnel.protected() => {
                let Room { frame, other, held } = &mut *self.room;
                let mux = self.cell.bearer.map_or(1, |bearer| bearer.mux);
                let Some(packet) = self.cell.outgoing(&frame[HEADER..HEADER + bytes], other) else { return };
                if self.outside.cell_send(mux, packet) {
                    self.cell.sent += 1;
                } else {
                    held[..packet.len()].copy_from_slice(packet);
                    self.held = Some(Held { way, mux, bytes: packet.len(), since: self.now, next: self.now, wait: 0 });
                }
            }
            Way::Cell => {}
            Way::Tunnel => {
                self.tunnel.give(PLAIN, &self.room.frame[HEADER..HEADER + bytes]);
            }
        }
    }
    /// What the driver refused: again, a little later each time.
    fn offer_again(&mut self) {
        let Some(held) = &mut self.held else { return };
        if self.now < held.next {
            return;
        }
        let packet = &self.room.held[..held.bytes];
        let gone = match held.way {
            Way::Wifi => !self.wifi.attached || !self.tunnel.allows(packet, true) || self.outside.wifi_send(packet),
            _ => {
                let sent = self.cell.bearer.is_some() && !self.tunnel.protected() && self.outside.cell_send(held.mux, packet);
                self.cell.sent += sent as u32;
                sent
            }
        };
        if gone || self.now - held.since >= HELD_MS {
            self.held = None;
        } else {
            held.wait = (held.wait * 2).min(HELD_WAIT_MS);
            held.next = self.now + held.wait;
        }
    }
    /// The VPN's own datagram, to its server over Wi-Fi.
    pub fn send_encrypted(&mut self, outer: Outer, peer: IpAddress, port: u16, data: &[u8]) {
        let from = super::packet::v4(outer.ip);
        self.send(Way::Wifi, Datagram { from, from_port: outer.port, to: peer, to_port: port, data });
    }
}

/// What smoltcp takes a way for: one packet in, and as many out as the way has room for.
pub struct Road<'a> {
    pub links: &'a mut Links,
    pub way: Way,
    pub longest: usize,
    pub packet: Option<&'a [u8]>,
}
pub struct Arrived<'a>(&'a [u8]);
pub struct Leaving<'a> {
    links: &'a mut Links,
    way: Way,
}
impl RxToken for Arrived<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, take: F) -> R {
        take(self.0)
    }
}
impl TxToken for Leaving<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, bytes: usize, write: F) -> R {
        let done = write(&mut self.links.room.frame[HEADER..HEADER + bytes]);
        self.links.send_written(self.way, bytes);
        done
    }
}
impl Device for Road<'_> {
    type RxToken<'b> = Arrived<'b> where Self: 'b;
    type TxToken<'b> = Leaving<'b> where Self: 'b;
    fn receive(&mut self, _: Instant) -> Option<(Arrived<'_>, Leaving<'_>)> {
        let packet = self.packet.take()?;
        Some((Arrived(packet), Leaving { links: self.links, way: self.way }))
    }
    fn transmit(&mut self, _: Instant) -> Option<Leaving<'_>> {
        self.links.is_open(self.way).then_some(Leaving { links: self.links, way: self.way })
    }
    fn capabilities(&self) -> DeviceCapabilities {
        capabilities(self.longest)
    }
}
pub fn capabilities(longest: usize) -> DeviceCapabilities {
    let mut capabilities = DeviceCapabilities::default();
    (capabilities.medium, capabilities.max_transmission_unit) = (Medium::Ip, longest);
    capabilities
}
