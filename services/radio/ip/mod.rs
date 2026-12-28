//! The network of the handsets' Radio, from the frames of Wi-Fi and the packets of the modem to
//! the sockets apps have. smoltcp makes the connections; the rest is here:
//!
//! - `links`: the networks the phone is on, and the way out to each. `wifi` is Ethernet and ARP,
//!   `dhcp` the phone's address there (or the other phone's, if this one is the network),
//!   `cellular` the mobile network and `clat` IPv4 over one that has only IPv6, `tunnel` the VPN.
//! - `packet`: datagrams and packets in pieces. `names`: the resolver.
//! - `streams`: TCP connections. `sockets`: what apps ask for, in the pages of `page`.
//! - `client`: Radio's own HTTPS connection. `exports`: all of it by name, for the rest of Radio.
//!
//! Radio calls it over and over (`Net::poll`, `Net::poll_sockets`); nothing in it waits but
//! `client`, which goes on polling meanwhile. There is one way to the Internet at a time (`way`):
//! the VPN if one is wanted, else Wi-Fi, else the mobile network. When it changes, every
//! connection ends, and what the old one's resolver said is forgotten.
pub mod cellular;
pub mod clat;
pub mod client;
pub mod dhcp;
#[cfg(any(target_os = "none", live, test))]
pub mod clock;
#[cfg(any(target_os = "none", live))]
pub mod exports;
pub mod links;
pub mod names;
pub mod packet;
pub mod page;
pub mod sockets;
pub mod streams;
pub mod tunnel;
pub mod wifi;

use cellular::{Bearer, Cellular};
use links::{Links, Room, Way};
use names::Names;
use packet::{v4, Datagram, Pieces, LONGEST};
use page::{Layout, Page};
use smoltcp::wire::{IpAddress, IpProtocol};
use sockets::{Parts, Password, Sockets};
use streams::{Lent, Shape, Streams, CONNECTIONS, PORTS};
use tunnel::{Tunnel, ENCRYPTED, MAILBOX};
use wifi::{Ethernet, Waiting};

/// What the network needs of the rest of Radio.
pub trait Outside {
    /// Milliseconds since some moment; they may wrap.
    fn now(&self) -> u32;
    /// Numbers nobody can guess. False: there are none now. What needed them is not done with
    /// others: it is refused, or done later.
    fn random(&self, bytes: &mut [u8]) -> bool;
    /// Send an Ethernet frame. False: there is no room for one now.
    fn wifi_send(&self, frame: &[u8]) -> bool;
    /// The next frame: how long it is, 0 for none. None: the network is lost.
    fn wifi_receive(&self, frame: &mut [u8]) -> Option<usize>;
    /// The modem takes a packet.
    fn cell_ready(&self) -> bool;
    fn cell_send(&self, mux: u8, packet: &[u8]) -> bool;
}

/// The buffers of some connections: how many, and each one's for receiving and for sending.
#[derive(Clone, Copy)]
pub struct Buffers {
    pub count: usize,
    pub receive: usize,
    pub send: usize,
}
/// What differs between the handsets.
pub struct Board {
    pub page: Layout,
    /// The buffers connections get first, and the rest's.
    pub first: Buffers,
    pub rest: Buffers,
    pub vpn: bool,
}
impl Board {
    /// All the memory for connections' buffers.
    pub const fn buffers(&self) -> usize {
        self.first.count * (self.first.receive + self.first.send) + self.rest.count * (self.rest.receive + self.rest.send)
    }
    /// A connection's: how much for receiving, for sending, and where.
    const fn buffer(&self, place: usize) -> (usize, usize, usize) {
        let (first, rest) = (&self.first, &self.rest);
        if place < first.count {
            return (first.receive, first.send, place * (first.receive + first.send));
        }
        let before = first.count * (first.receive + first.send);
        (rest.receive, rest.send, before + (place - first.count) * (rest.receive + rest.send))
    }
}
/// The Moto G Pure: 4 MiB. A window of 64 KiB is what its Wi-Fi fills.
pub static PURE: Board = Board {
    page: page::PURE,
    first: Buffers { count: 0, receive: 0, send: 0 },
    rest: Buffers { count: CONNECTIONS, receive: 65536, send: 16384 },
    vpn: false,
};
/// The Moto G Play: 9.5 MiB. Sixteen connections have windows for a fast network far away.
pub static PLAY: Board = Board {
    page: page::PLAY,
    first: Buffers { count: 16, receive: 262_144, send: 196_608 },
    rest: Buffers { count: CONNECTIONS - 16, receive: 65536, send: 16384 },
    vpn: true,
};
const _: () = assert!(PURE.first.count + PURE.rest.count == CONNECTIONS && PLAY.first.count + PLAY.rest.count == CONNECTIONS);

/// The network's larger memory: not on Radio's stack, nor in its image.
pub struct Memory {
    names: Names,
    waiting: Waiting,
    pieces: Pieces,
    room: Room,
}
impl Memory {
    pub const fn new() -> Self {
        Self { names: Names::new(), waiting: Waiting::new(), pieces: Pieces::new(), room: Room::new() }
    }
}

/// Frames of Wi-Fi's taken in one go: the driver's rings hold 128.
const FRAMES: u32 = 32;

pub struct Net {
    pub links: Links,
    streams: Streams,
    names: &'static mut Names,
    pieces: &'static mut Pieces,
    pub sockets: Sockets,
    password: Password,
    /// Radio has settled on Wi-Fi, and does not only try a network.
    chosen: bool,
    /// The way everything goes since `settle` last looked, and which of its kind.
    present: (Option<Way>, u32),
    /// The outside's clock when it was last read.
    clock: u32,
    /// When the present HTTPS connection began (client.rs).
    began: i64,
}

impl Net {
    pub fn new(outside: &'static dyn Outside, board: &'static Board, page: Page, memory: &'static mut Memory, lent: Lent) -> Self {
        let Memory { names, waiting, pieces, room } = memory;
        let links = Links::new(outside, Ethernet::new(waiting), Cellular::new(), Tunnel::new(board.vpn.then_some(page)), room);
        Self {
            links,
            streams: Streams::new(board, lent),
            names,
            pieces,
            sockets: Sockets::new(page),
            password: Password { bytes: [0; 64], length: 0 },
            chosen: false,
            present: (None, 0),
            clock: outside.now(),
            began: 0,
        }
    }

    fn tick(&mut self) {
        let now = self.links.outside.now();
        self.links.now += i64::from(now.wrapping_sub(self.clock));
        self.clock = now;
    }
    /// The way to the Internet now.
    pub fn way(&self) -> Option<Way> {
        let Links { wifi, cell, tunnel, .. } = &self.links;
        if tunnel.protected() {
            return tunnel.active().then_some(Way::Tunnel);
        }
        // A network that is only being tried does not take the mobile one's place yet.
        if wifi.attached && (self.chosen || cell.bearer.is_none()) {
            return Some(Way::Wifi);
        }
        cell.bearer.map(|_| Way::Cell)
    }
    /// The resolvers there.
    fn resolvers(&self) -> [Option<IpAddress>; 2] {
        let Links { wifi, cell, tunnel, .. } = &self.links;
        match self.present.0 {
            Some(Way::Wifi) => wifi.dhcp.lease.map_or([0; 2], |lease| lease.names).map(|ip| (ip != 0).then(|| v4(ip))),
            Some(Way::Cell) => cell.resolvers(),
            Some(Way::Tunnel) => [tunnel.config().map(|config| v4(config.names)), None],
            None => [None; 2],
        }
    }
    /// Follow what has changed about the networks.
    fn settle(&mut self) {
        let way = self.way();
        let Links { wifi, cell, tunnel, .. } = &self.links;
        let epoch = match way {
            Some(Way::Wifi) => wifi.epoch,
            Some(Way::Cell) => cell.epoch,
            _ => tunnel.epoch,
        };
        let shape = way.and_then(|way| {
            let (address, address6) = match way {
                Way::Wifi => (wifi.address().map(|own| (own.ip, own.network)), None),
                Way::Cell => (cell.address().map(|ip| (ip, 32)), cell.address6()),
                Way::Tunnel => (tunnel.config().map(|config| (config.local, 32)), None),
            };
            // One length for both kinds: smoltcp knows only one.
            let longest = self.links.longest(way, false).min(self.links.longest(way, true));
            (address.is_some() || address6.is_some()).then_some(Shape { way, address, address6, longest })
        });
        if (way, epoch) != self.present {
            self.present = (way, epoch);
            self.streams.forget();
            self.names.forget();
            self.sockets.moved = true;
        }
        if shape != self.streams.shape {
            // Without a seed there is no place on the network yet: the next pass asks again.
            let (shape, seed) = shape.and_then(|shape| Some((shape, self.links.seed()?))).unzip();
            self.streams.place(shape, seed.unwrap_or(0), self.links.now);
        }
    }

    // ---- What Radio says of the networks ----

    /// Join the network the phone is connected to now, or be one.
    pub fn enter(&mut self, mac: [u8; 6], hosting: bool) {
        self.tick();
        self.chosen = false;
        self.links.enter(mac, hosting);
        self.settle();
    }
    pub fn leave(&mut self) {
        self.tick();
        self.chosen = false;
        self.links.leave();
        self.settle();
    }
    /// Use Wi-Fi from now on, or not. True: the way has changed.
    pub fn choose(&mut self, wifi: bool) -> bool {
        self.chosen = wifi;
        let before = self.present;
        self.settle();
        before != self.present
    }
    pub fn set_password(&mut self, password: &[u8]) {
        let length = password.len().min(self.password.bytes.len());
        self.password.bytes[..length].copy_from_slice(&password[..length]);
        self.password.length = length as u8;
    }
    /// The relay's password, while the other phone is there to relay.
    fn relay(&self) -> Option<Password> {
        let wifi = &self.links.wifi;
        (wifi.hosting && wifi.leased && !wifi.lost).then_some(self.password)
    }
    pub fn configure(&mut self, bearer: Bearer) -> bool {
        let changed = self.links.cell.configure(bearer);
        self.settle();
        changed
    }
    pub fn close_cell(&mut self) {
        self.links.cell.close();
        self.settle();
    }

    // ---- Packets in ----

    /// An IP packet for the phone, from this way.
    fn arrives(links: &mut Links, streams: &mut Streams, names: &mut Names, sockets: &mut Sockets, resolvers: [Option<IpAddress>; 2], way: Way, bytes: &[u8]) {
        let Some(packet) = packet::packet(bytes) else { return };
        let own = match packet.to {
            IpAddress::Ipv4(ip) => {
                let ip = ip.to_bits();
                let near = links.wifi.address().filter(|_| way == Way::Wifi);
                let mine = streams.shape.and_then(|shape| shape.address).is_some_and(|(own, _)| own == ip);
                if near.is_some_and(|own| own.is_everybody(ip)) { None } else { Some(mine || near.is_some_and(|own| own.ip == ip)) }
            }
            IpAddress::Ipv6(ip) => Some(streams.shape.and_then(|shape| shape.address6) == Some(ip.octets())),
        };
        let here = streams.shape.is_some_and(|shape| shape.way == way);
        if packet.kind == IpProtocol::Udp {
            let Some(about) = packet.datagram() else { return };
            if way == Way::Wifi && Self::belongs_to_wifi(links, &about) || own == Some(false) || !here {
                return;
            }
            if about.from_port == names::SERVER_PORT && names.take(resolvers, about.from, about.to_port, about.data, links.now)
                || sockets.datagram(&about, links) || own.is_none()
            {
                return;
            }
        }
        if here && own == Some(true) {
            streams.take(bytes, &packet, &sockets.listeners, links);
        }
    }
    /// The datagrams that are about the Wi-Fi network itself, and the VPN's.
    fn belongs_to_wifi(links: &mut Links, about: &Datagram) -> bool {
        if let (Some(outer), Some(config)) = (links.tunnel.outer, links.tunnel.config()) {
            if about.to_port == outer.port && about.to == v4(outer.ip) && about.from == v4(config.peer) && about.from_port == config.port {
                links.tunnel.give(ENCRYPTED, about.data);
                return true;
            }
        }
        if !links.wifi.hosting {
            let answer = about.to_port == dhcp::CLIENT_PORT;
            if answer {
                links.answered(about.data);
            }
            return answer;
        }
        if about.to_port != dhcp::SERVER_PORT {
            return false;
        }
        let mut message = [0; dhcp::MESSAGE];
        if let Some(leased) = dhcp::answer(about.data, &mut message) {
            let mac = about.data[28..34].try_into().unwrap_or([0xff; 6]);
            links.wifi.leased |= leased;
            links.message(Some(mac), Datagram {
                from: v4(dhcp::HOST.ip), from_port: dhcp::SERVER_PORT, to: v4(u32::MAX), to_port: dhcp::CLIENT_PORT, data: &message,
            });
        }
        true
    }
    /// A packet from the modem.
    pub fn from_cell(&mut self, mux: u8, packet: &[u8]) -> bool {
        if self.links.tunnel.protected() {
            return false;
        }
        let resolvers = self.resolvers();
        let Self { links, streams, names, pieces, sockets, .. } = self;
        let mut room = [0; LONGEST];
        // Its own IPv6 address may be the translator's end too: then it is the phone's own if one
        // of its connections, or its resolver, knows it.
        let own = |bytes: &[u8]| packet::packet(bytes).is_some_and(|packet| streams.knows(&packet) || resolvers.contains(&Some(packet.from)));
        let Some(packet) = links.cell.incoming(mux, packet, links.now, own, pieces, &mut room) else { return false };
        links.cell.received += 1;
        Self::arrives(links, streams, names, sockets, resolvers, Way::Cell, packet);
        true
    }
    fn from_wifi(&mut self) {
        self.links.wifi.frames = 0;
        if !self.links.wifi.attached {
            return;
        }
        let mut frame = [0; LONGEST];
        while self.links.wifi.frames < FRAMES {
            let bytes = match self.links.outside.wifi_receive(&mut frame) {
                Some(0) => break,
                Some(bytes) => bytes,
                None => {
                    self.links.wifi.lost = true;
                    0
                }
            };
            self.links.wifi.frames += 1;
            if bytes == 0 {
                break;
            }
            let resolvers = self.resolvers();
            if let Some(packet) = self.links.frame(&frame[..bytes]) {
                Self::arrives(&mut self.links, &mut self.streams, self.names, &mut self.sockets, resolvers, Way::Wifi, packet);
            }
            // The phone may have an address now.
            self.settle();
        }
    }
    fn from_tunnel(&mut self) {
        let mut packet = [0; MAILBOX];
        // A datagram Wi-Fi has no room for stays with the app.
        if !self.links.is_open(Way::Wifi) {
            return;
        }
        let Some((kind, bytes)) = self.links.tunnel.take(self.links.now, &mut packet) else { return };
        let packet = &packet[..bytes];
        match (self.links.tunnel.outer, self.links.tunnel.config()) {
            (Some(outer), Some(config)) if kind == ENCRYPTED => {
                if self.links.wifi.joined().is_some_and(|own| own.ip == outer.ip) {
                    self.links.send_encrypted(outer, v4(config.peer), config.port, packet);
                }
            }
            _ => {
                let resolvers = self.resolvers();
                Self::arrives(&mut self.links, &mut self.streams, self.names, &mut self.sockets, resolvers, Way::Tunnel, packet);
            }
        }
    }

    // ---- Passes ----

    /// Everything that is due by itself, and what is ready to go out.
    fn run(&mut self) {
        self.links.poll();
        self.settle();
        let (resolvers, way) = (self.resolvers(), self.present.0);
        let over_wifi = way == Some(Way::Wifi) && self.links.wifi.joined().is_some();
        let Self { links, streams, names, .. } = self;
        links.tunnel.resolve(over_wifi, names, links.now);
        if way == Some(Way::Cell) {
            links.cell.probe(names, links.now);
        }
        if let Some(shape) = streams.shape.filter(|shape| links.is_open(shape.way)) {
            let outside = links.outside;
            let fresh = || {
                let mut bytes = [0; 4];
                let span = PORTS.end() - PORTS.start() + 1;
                outside.random(&mut bytes).then(|| (u16::from_ne_bytes([bytes[0], bytes[1]]), PORTS.start() + u16::from_ne_bytes([bytes[2], bytes[3]]) % span))
            };
            names.poll(resolvers, links.now, fresh, |to, from_port, data| {
                let from = match to {
                    IpAddress::Ipv4(_) => shape.address.map(|(ip, _)| v4(ip)),
                    IpAddress::Ipv6(_) => shape.address6.map(packet::v6),
                };
                if let Some(from) = from {
                    links.send(shape.way, Datagram { from, from_port, to, to_port: names::SERVER_PORT, data });
                }
            });
        }
        streams.poll(links.now);
        streams.send(links);
    }
    /// Take what has arrived, and send what is due.
    pub fn poll(&mut self) {
        self.tick();
        self.settle();
        self.from_wifi();
        if self.links.cell.bearer.is_none() {
            (self.links.cell.received, self.links.cell.sent) = (0, 0);
        }
        self.from_tunnel();
        self.run();
    }
    /// Look after the apps' sockets. `online`: 0 not, 1 on a network, 2 through the relay.
    pub fn poll_sockets(&mut self, online: u32) {
        self.tick();
        let wifi = self.links.wifi.joined().filter(|_| online == 1).map(|own| own.ip);
        let (sockets, outside) = (&self.sockets, self.links.outside);
        self.links.tunnel.poll(wifi, online != 0, self.links.now, || sockets.free_port(outside));
        self.settle();
        self.from_tunnel();
        let online = if self.links.tunnel.protected() && !self.links.tunnel.active() { 0 } else { online };
        let password = self.relay();
        let Self { links, streams, names, sockets, .. } = self;
        sockets.poll(online, &mut Parts { links, streams, names, password });
        self.run();
    }
}
