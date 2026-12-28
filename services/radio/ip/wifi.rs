//! Wi-Fi's Ethernet: whom an IP packet goes to (ARP), and what of a frame is one for this phone.
//! The phone joins somebody's network, or it is the network itself and the other phone its guest
//! (`hosting`; dhcp.rs has the lease for either).
use super::packet::{is_computer, u16_at, u32_at};

pub const HEADER: usize = 14;
/// The longest frame Wi-Fi takes.
pub const FRAME: usize = HEADER + 1500;
const EVERYBODY: [u8; 6] = [0xff; 6];
const IP: u16 = 0x0800;
const ARP: u16 = 0x0806;
/// Computers of the network whose place is known, or asked for.
const NEIGHBOURS: usize = 10;
/// Packets that wait for an answer.
const WAITING: usize = 6;
/// How long an answer counts, and after how much of that it is asked for again in time.
const KNOWN_MS: i64 = 300_000;
const AGAIN_MS: i64 = 270_000;
/// Between questions, and how many of them.
const ASK_MS: i64 = 1_000;
const ASKS: u8 = 5;

/// What the network gave the phone.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Address {
    pub ip: u32,
    /// How many bits of it name the network.
    pub network: u8,
    /// 0: none.
    pub router: u32,
}
impl Address {
    fn mask(&self) -> u32 {
        u32::MAX.checked_shl(32 - u32::from(self.network)).unwrap_or(0)
    }
    /// The address that reaches everybody on the network.
    fn all(&self) -> u32 {
        self.ip | !self.mask()
    }
    pub fn is_everybody(&self, ip: u32) -> bool {
        ip == u32::MAX || self.network < 31 && ip == self.all()
    }
    fn is_near(&self, ip: u32) -> bool {
        (ip ^ self.ip) & self.mask() == 0
    }
}

#[derive(Clone, Copy)]
struct Neighbour {
    ip: u32,
    mac: Option<[u8; 6]>,
    /// When its answer came, or the last question went.
    at: i64,
    asked: u8,
}
struct Packet {
    ip: u32,
    frame: [u8; FRAME],
    bytes: usize,
}
/// Their room.
pub struct Waiting([Packet; WAITING]);
impl Waiting {
    pub const fn new() -> Self {
        Self([const { Packet { ip: 0, frame: [0; FRAME], bytes: 0 } }; WAITING])
    }
}

pub struct Ethernet {
    pub mac: [u8; 6],
    neighbours: [Neighbour; NEIGHBOURS],
    waiting: &'static mut Waiting,
}

/// What a frame is.
#[derive(PartialEq, Debug)]
pub enum Frame<'a> {
    /// An IP packet for this phone or for everybody.
    Packet(&'a [u8]),
    Nothing,
}

/// Where a packet goes on Ethernet.
#[derive(PartialEq, Debug)]
pub enum Place {
    Known([u8; 6]),
    /// It has to be asked for.
    Unknown(u32),
    /// No way there.
    None,
}

/// An ARP packet with its header.
fn arp(kind: u8, own: [u8; 6], own_ip: u32, to: [u8; 6], ip: u32) -> [u8; 42] {
    let mut frame = [0; 42];
    let about = if to == EVERYBODY { [0; 6] } else { to };
    frame[..6].copy_from_slice(&to);
    frame[6..12].copy_from_slice(&own);
    frame[12..22].copy_from_slice(&[8, 6, 0, 1, 8, 0, 6, 4, 0, kind]);
    frame[22..28].copy_from_slice(&own);
    frame[28..32].copy_from_slice(&own_ip.to_be_bytes());
    frame[32..38].copy_from_slice(&about);
    frame[38..].copy_from_slice(&ip.to_be_bytes());
    frame
}

impl Ethernet {
    pub fn new(waiting: &'static mut Waiting) -> Self {
        Self { mac: [0; 6], neighbours: [Neighbour { ip: 0, mac: None, at: 0, asked: 0 }; NEIGHBOURS], waiting }
    }
    /// Another network, or the same one again: nothing of the last is true.
    pub fn begin(&mut self, mac: [u8; 6]) {
        self.mac = mac;
        self.neighbours.iter_mut().for_each(|neighbour| neighbour.ip = 0);
        self.waiting.0.iter_mut().for_each(|waiting| waiting.bytes = 0);
    }

    /// A frame from the network. `send` takes the answer to a question and what waited for one.
    pub fn take<'a>(&mut self, frame: &'a [u8], own: Option<Address>, now: i64, send: &mut dyn FnMut(&[u8])) -> Frame<'a> {
        if frame.len() < HEADER || frame[..6] != self.mac && frame[0] & 1 == 0 {
            return Frame::Nothing;
        }
        match u16_at(frame, 12) {
            IP => Frame::Packet(&frame[HEADER..]),
            ARP => {
                if let Some(own) = own {
                    self.learn(&frame[HEADER..], own, now, send);
                }
                Frame::Nothing
            }
            _ => Frame::Nothing,
        }
    }
    fn learn(&mut self, arp_packet: &[u8], own: Address, now: i64, send: &mut dyn FnMut(&[u8])) {
        if arp_packet.len() < 28 || arp_packet[..6] != [0, 1, 8, 0, 6, 4] {
            return;
        }
        let (kind, from, ip) = (u16_at(arp_packet, 6), arp_packet[8..14].try_into().unwrap_or(EVERYBODY), u32_at(arp_packet, 14));
        let ours = u32_at(arp_packet, 24) == own.ip;
        // Somebody of this network says where they are. Who is new counts only if they mean us.
        if from[0] & 1 == 0 && from != [0; 6] && is_computer(ip) && own.is_near(ip) && ip != own.ip {
            if let Some(place) = self.place_of(ip, ours, now) {
                *place = Neighbour { ip, mac: Some(from), at: now, asked: 0 };
                for waiting in self.waiting.0.iter_mut().filter(|waiting| waiting.bytes != 0 && waiting.ip == ip) {
                    waiting.frame[..6].copy_from_slice(&from);
                    send(&waiting.frame[..core::mem::take(&mut waiting.bytes)]);
                }
            }
        }
        if ours && kind == 1 && from[0] & 1 == 0 {
            send(&arp(2, self.mac, own.ip, from, ip));
        }
    }
    /// The place an address has in the table; a new one takes the one of least use.
    fn place_of(&mut self, ip: u32, make: bool, now: i64) -> Option<&mut Neighbour> {
        let known = self.neighbours.iter().position(|neighbour| neighbour.ip == ip);
        let free = || {
            let worth = |neighbour: &Neighbour| if neighbour.ip == 0 { i64::MIN } else { neighbour.at.min(now) - if neighbour.mac.is_none() { KNOWN_MS } else { 0 } };
            (0..NEIGHBOURS).min_by_key(|place| worth(&self.neighbours[*place])).filter(|_| make)
        };
        let place = known.or_else(free)?;
        Some(&mut self.neighbours[place])
    }

    /// Where the packet's next stop is.
    pub fn place(&mut self, to: u32, own: Address, now: i64, send: &mut dyn FnMut(&[u8])) -> Place {
        if own.is_everybody(to) {
            return Place::Known(EVERYBODY);
        }
        if to >> 28 == 0xe {
            let [_, b, c, d] = to.to_be_bytes();
            return Place::Known([1, 0, 0x5e, b & 0x7f, c, d]);
        }
        let ip = if own.is_near(to) { to } else { own.router };
        if ip == 0 || ip == own.ip {
            return Place::None;
        }
        let mac = self.mac;
        let known = self.neighbours.iter_mut().find(|neighbour| neighbour.ip == ip);
        match known {
            Some(Neighbour { mac: Some(place), at, asked, .. }) if now - *at < KNOWN_MS => {
                // Asked again before it runs out, while it still counts.
                if now - *at >= AGAIN_MS + i64::from(*asked) * ASK_MS && *asked < ASKS {
                    *asked += 1;
                    send(&arp(1, mac, own.ip, EVERYBODY, ip));
                }
                Place::Known(*place)
            }
            Some(neighbour) if neighbour.mac.is_none() => Place::Unknown(ip),
            _ => {
                if let Some(place) = self.place_of(ip, true, now) {
                    *place = Neighbour { ip, mac: None, at: now, asked: 1 };
                }
                send(&arp(1, mac, own.ip, EVERYBODY, ip));
                Place::Unknown(ip)
            }
        }
    }
    /// Keep a frame until its next stop has answered, if there is room.
    pub fn wait(&mut self, ip: u32, frame: &[u8]) {
        let free = self.waiting.0.iter_mut().find(|waiting| waiting.bytes == 0);
        if let Some(place) = free.filter(|_| frame.len() <= FRAME) {
            (place.ip, place.bytes) = (ip, frame.len());
            place.frame[..frame.len()].copy_from_slice(frame);
        }
    }
    /// Ask again for who has not answered, and give up on who never does.
    pub fn poll(&mut self, own: Option<Address>, now: i64, send: &mut dyn FnMut(&[u8])) {
        let Some(own) = own else { return };
        for neighbour in &mut self.neighbours {
            if neighbour.ip == 0 || neighbour.mac.is_some() || now - neighbour.at < ASK_MS {
                continue;
            }
            if neighbour.asked < ASKS {
                (neighbour.at, neighbour.asked) = (now, neighbour.asked + 1);
                send(&arp(1, self.mac, own.ip, EVERYBODY, neighbour.ip));
            } else {
                self.waiting.0.iter_mut().filter(|waiting| waiting.ip == neighbour.ip).for_each(|waiting| waiting.bytes = 0);
                neighbour.ip = 0;
            }
        }
    }
    /// Say where this phone is to a network that has just taken it in, and ask where the router
    /// is: everything goes there first.
    pub fn announce(&mut self, own: Address, now: i64, send: &mut dyn FnMut(&[u8])) {
        send(&arp(1, self.mac, own.ip, EVERYBODY, own.ip));
        self.place(own.router, own, now, send);
    }
}
