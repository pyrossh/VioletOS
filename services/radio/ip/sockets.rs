//! Open apps' sockets: what the runtime asks for in the shared pages (page.rs), step by step.
//!
//! Nothing here waits. A connect is resolved, made, and handed through the other phone's relay
//! if that is the way, one step a pass and each with a deadline, so that a name nobody answers
//! for or a computer that is not there delays no other slot, nor the rest of Radio.
use super::links::{random, Links, Way};
use super::names::{is_number, Answer, Names, Want};
use super::packet::{u16_at, v4, v6, Datagram, MAX_DATAGRAM};
use super::page::{self, Page, NAME, SLOTS};
use super::streams::{Refused, Role, Streams, PARKED_EACH, PORTS};
use super::{clat, dhcp, Outside};
use smoltcp::socket::tcp::State;
use smoltcp::wire::IpAddress;

// Errors, by the numbers apps know.
const NO_NAME: u32 = 2;
const AGAIN: u32 = 11;
const DENIED: u32 = 13;
const INVALID: u32 = 22;
const NOT_SUPPORTED: u32 = 95;
const PORT_TAKEN: u32 = 98;
const NO_NETWORK: u32 = 101;
const RESET: u32 = 104;
const NO_ROOM: u32 = 105;
const TIMEOUT: u32 = 110;
const REFUSED: u32 = 111;
const UNREACHABLE: u32 = 113;

/// How long a step may take.
const RESOLVE_MS: i64 = 5_000;
const CONNECT_MS: i64 = 8_000;
const RELAY_MS: i64 = 5_000;
/// Slots that may listen at once, and connections one of them may have waiting.
const LISTENERS: usize = 8;
const BACKLOG: usize = PARKED_EACH;

/// The other phone's relay (SOCKS5, RFC 1928 and 1929), for a phone that is on no network but the
/// one it makes for that one.
pub const RELAY_PORT: u16 = 1081;
const RELAY_USER: &[u8] = b"violet";
/// The longest message of its handshake: a name and what goes with it.
pub const RELAY_MESSAGE: usize = 8 + NAME;

/// The relay's password, once the other phone has its address.
#[derive(Clone, Copy)]
pub struct Password {
    pub bytes: [u8; 64],
    pub length: u8,
}
/// The steps of its handshake.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Relay {
    Hello,
    Password,
    Connect,
}
impl Relay {
    /// What to send in this step: how long it is.
    pub fn message(self, password: &Password, ip: u32, port: u16, name: &[u8], out: &mut [u8; RELAY_MESSAGE]) -> usize {
        let mut bytes = 0;
        let mut add = |part: &[u8]| {
            out[bytes..bytes + part.len()].copy_from_slice(part);
            bytes += part.len();
        };
        match self {
            Self::Hello => add(&[5, 1, 2]),
            Self::Password => {
                add(&[1, RELAY_USER.len() as u8]);
                add(RELAY_USER);
                add(&[password.length]);
                add(&password.bytes[..usize::from(password.length)]);
            }
            Self::Connect => {
                add(&[5, 1, 0]);
                if name.is_empty() {
                    add(&[1]);
                    add(&ip.to_be_bytes());
                } else {
                    // The other phone resolves it.
                    add(&[3, name.len() as u8]);
                    add(name);
                }
                add(&port.to_be_bytes());
            }
        }
        bytes
    }
    /// Its answer: how long it is once all of it is there, or the error it is.
    pub fn answer(self, bytes: &[u8]) -> Result<Option<usize>, u32> {
        let whole = match self {
            Self::Hello | Self::Password => 2,
            Self::Connect => match bytes {
                [5, 0, _, 1, ..] => 10,
                [5, 0, _, 4, ..] => 22,
                [5, 0, _, 3, name, ..] => 7 + usize::from(*name),
                [5, 0, _, 3] => 5,
                [5, 0, _, _, ..] => return Err(REFUSED),
                [5, code, _, _, ..] => {
                    return Err(*[5, 5, DENIED, NO_NETWORK, UNREACHABLE, REFUSED, TIMEOUT, NOT_SUPPORTED, 97].get(usize::from(*code)).unwrap_or(&REFUSED));
                }
                [_, _, _, _, ..] => return Err(REFUSED),
                _ => 4,
            },
        };
        if bytes.len() < whole {
            return Ok(None);
        }
        match self {
            Self::Hello if bytes[..2] != [5, 2] => Err(REFUSED),
            Self::Password if bytes[1] != 0 => Err(DENIED),
            _ => Ok(Some(whole)),
        }
    }
    /// The step after; none if this was the last.
    pub fn next(self) -> Option<Self> {
        match self {
            Self::Hello => Some(Self::Password),
            Self::Password => Some(Self::Connect),
            Self::Connect => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Listener {
    pub port: u16,
    pub backlog: usize,
    /// The app it is for.
    pub owner: u32,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    /// Waits for an address, or for the way there.
    Resolve,
    Connect,
    /// A step of the relay's handshake, and whether our part of it is sent.
    Relay(Relay, bool),
    Up,
    Listen,
}
#[derive(Clone, Copy)]
struct Slot {
    phase: Phase,
    /// Who the socket is for (`page::OWNER`), as the command said it.
    owner: u32,
    /// When the present step is given up. A datagram's to a name begins with the datagram.
    deadline: i64,
    waits: bool,
    /// The port datagrams come to.
    udp: Option<u16>,
    relayed: bool,
    /// The app sends no more, and the connection knows it.
    shut: bool,
}
const NEW: Slot = Slot { phase: Phase::Idle, owner: 0, deadline: 0, waits: false, udp: None, relayed: false, shut: false };

pub struct Sockets {
    pub page: Page,
    slots: [Slot; SLOTS],
    pub listeners: [Option<Listener>; SLOTS],
    /// Slots served; none before the first pass.
    count: usize,
    /// Another network came since the last pass.
    pub moved: bool,
    /// Something happened since somebody last asked.
    pub active: u32,
}

/// The parts of Radio's network a slot's step needs.
pub struct Parts<'a> {
    pub links: &'a mut Links,
    pub streams: &'a mut Streams,
    pub names: &'a mut Names,
    pub password: Option<Password>,
}
impl Parts<'_> {
    fn want(&self) -> Want {
        match self.streams.shape {
            Some(shape) if shape.way == Way::Cell && shape.address6.is_some() => Want::SixThenFour,
            _ => Want::Four,
        }
    }
    /// There is no way for IPv4 yet, but one may be found.
    fn no_ipv4_yet(&self) -> bool {
        self.streams.shape.is_some_and(|shape| shape.way == Way::Cell) && self.links.cell.waits()
    }
    fn own(&self) -> u32 {
        self.streams.shape.and_then(|shape| shape.address).map_or(0, |(ip, _)| ip)
    }
    /// An address as the runtime sees it: one of the translator's is the IPv4 one it stands for.
    fn seen(&self, address: IpAddress) -> u32 {
        match address {
            IpAddress::Ipv4(ip) => ip.to_bits(),
            IpAddress::Ipv6(ip) => {
                let clat: Option<clat::Clat> = self.links.cell.clat;
                clat.and_then(|clat| clat.prefix.extract(&ip.octets())).map_or(0, u32::from_be_bytes)
            }
        }
    }
}

impl Sockets {
    pub const fn new(page: Page) -> Self {
        Self { page, slots: [NEW; SLOTS], listeners: [None; SLOTS], count: 0, moved: false, active: 0 }
    }

    /// One pass. `online`: 0 not, 1 on a network, 2 through the relay.
    pub fn poll(&mut self, online: u32, parts: &mut Parts) {
        let page = self.page;
        self.count = page.begin();
        if core::mem::take(&mut self.moved) {
            for slot in 0..self.count {
                if self.slots[slot].phase != Phase::Idle {
                    self.fail(slot, UNREACHABLE, parts);
                }
            }
        }
        if page.word(page::ONLINE) != online {
            page.set_word(page::ONLINE, online);
            for slot in 0..self.count {
                if online == 0 && page.get(slot, page::STATE) != page::IDLE {
                    self.fail(slot, UNREACHABLE, parts);
                }
            }
        }
        for slot in 0..self.count {
            let serial = page.get(slot, page::COMMAND_SEQ);
            if serial != page.get(slot, page::DONE_SEQ) {
                self.active += 1;
                self.renew(slot, parts);
                if online == 0 {
                    self.fail(slot, UNREACHABLE, parts);
                } else if let Err(error) = self.command(slot, online, parts) {
                    self.fail(slot, error, parts);
                }
                page.set(slot, page::DONE_SEQ, serial);
            }
            if online == 0 {
                continue;
            }
            let step = match self.slots[slot].phase {
                // A connection this Radio does not have, as it began again.
                Phase::Idle if matches!(page.get(slot, page::STATE), page::CONNECTING | page::OPEN | page::PEER_CLOSED) => Err(RESET),
                Phase::Idle => Ok(()),
                Phase::Listen => {
                    let waiting = parts.streams.count(|role| role == Role::Parked(slot)) as u32;
                    if page.get(slot, page::WAITING) != waiting {
                        page.set(slot, page::WAITING, waiting);
                        self.active += 1;
                    }
                    Ok(())
                }
                Phase::Up if self.slots[slot].udp.is_some() => {
                    self.send_datagrams(slot, parts);
                    Ok(())
                }
                Phase::Up => self.carry(slot, parts),
                _ => self.advance(slot, parts),
            };
            if let Err(error) = step {
                self.fail(slot, error, parts);
            }
        }
    }

    /// End what the slot had.
    fn drop(&mut self, slot: usize, parts: &mut Parts) {
        for role in [Role::Slot(slot), Role::Half(slot), Role::Parked(slot)] {
            parts.streams.release(role, parts.links.now);
        }
        (self.slots[slot], self.listeners[slot]) = (NEW, None);
    }
    fn fail(&mut self, slot: usize, error: u32, parts: &mut Parts) {
        self.drop(slot, parts);
        self.page.set(slot, page::PENDING, 0);
        self.page.set(slot, page::ERROR, error);
        self.page.set(slot, page::STATE, page::FAILED);
        self.active += 1;
    }
    /// End the slot's last use, and only then empty Radio's side of its rings for the next: the
    /// runtime may have given the slot to another app before Radio saw the close.
    fn renew(&mut self, slot: usize, parts: &mut Parts) {
        self.drop(slot, parts);
        for word in [page::PENDING, page::TX_TAIL, page::RX_HEAD, page::LOCAL_PORT, page::LOCAL_IP, page::WAITING, page::ERROR] {
            self.page.set(slot, word, 0);
        }
    }

    fn command(&mut self, slot: usize, online: u32, parts: &mut Parts) -> Result<(), u32> {
        let page = self.page;
        self.slots[slot].owner = page.get(slot, page::OWNER);
        let port = page.get(slot, page::PORT) as u16;
        match page.get(slot, page::COMMAND) {
            page::CMD_CLOSE => page.set(slot, page::STATE, page::IDLE),
            page::CMD_CONNECT => {
                page.set(slot, page::STATE, page::CONNECTING);
                let mut room = [0; NAME];
                if is_number(page.name(slot, &mut room)) && room[0] != 0 {
                    return Err(NO_NAME);
                }
                if online == 2 {
                    self.slots[slot].relayed = true;
                    parts.password.ok_or(NO_NETWORK)?;
                    return self.connect(slot, v4(dhcp::GUEST), RELAY_PORT, parts);
                }
                (self.slots[slot].phase, self.slots[slot].deadline) = (Phase::Resolve, parts.links.now + RESOLVE_MS);
                self.advance(slot, parts)?;
            }
            page::CMD_UDP if online == 2 => return Err(NO_NETWORK),
            page::CMD_UDP => {
                let port = if port == 0 { self.free_port(parts.links.outside).ok_or(NO_NETWORK)? } else { port };
                let taken = port == dhcp::CLIENT_PORT || self.has_port(port) || parts.links.tunnel.outer.is_some_and(|outer| outer.port == port);
                if taken {
                    return Err(PORT_TAKEN);
                }
                (self.slots[slot].phase, self.slots[slot].udp) = (Phase::Up, Some(port));
                page.set(slot, page::LOCAL_PORT, port.into());
                page.set(slot, page::STATE, page::OPEN);
            }
            // The relay carries only connections the phone makes.
            page::CMD_LISTEN if online == 2 => return Err(NOT_SUPPORTED),
            page::CMD_LISTEN if port == 0 => return Err(INVALID),
            page::CMD_LISTEN => {
                let known = self.listeners.iter().flatten();
                if known.clone().any(|known| known.port == port) {
                    return Err(PORT_TAKEN);
                }
                if known.count() >= LISTENERS {
                    return Err(NO_ROOM);
                }
                let backlog = (page.get(slot, page::ADDRESS) as usize).clamp(1, BACKLOG);
                self.listeners[slot] = Some(Listener { port, backlog, owner: self.slots[slot].owner });
                self.slots[slot].phase = Phase::Listen;
                page.set(slot, page::LOCAL_PORT, port.into());
                page.set(slot, page::LOCAL_IP, parts.own());
                page.set(slot, page::STATE, page::OPEN);
            }
            page::CMD_ACCEPT => {
                let listener = page.get(slot, page::ADDRESS) as usize;
                let known = self.listeners.get(listener).copied().flatten();
                known.filter(|known| known.owner == self.slots[slot].owner).ok_or(INVALID)?;
                let line = parts.streams.accept(listener, slot, parts.links.now).ok_or(AGAIN)?;
                let (peer, over) = (line.peer(), line.ended && line.socket().recv_queue() == 0);
                self.slots[slot].phase = Phase::Up;
                page.set(slot, page::LOCAL_PORT, peer.map_or(0, |peer| peer.port.into()));
                page.set(slot, page::LOCAL_IP, peer.map_or(0, |peer| parts.seen(peer.addr)));
                page.set(slot, page::STATE, if over { page::PEER_CLOSED } else { page::OPEN });
                let waiting = parts.streams.count(|role| role == Role::Parked(listener));
                page.set(listener, page::WAITING, waiting as u32);
            }
            _ => return Err(INVALID),
        }
        Ok(())
    }

    fn connect(&mut self, slot: usize, to: IpAddress, port: u16, parts: &mut Parts) -> Result<(), u32> {
        let begun = parts.streams.connect(Role::Slot(slot), to, port, parts.links);
        begun.map_err(|why| if why == Refused::Full { NO_ROOM } else { UNREACHABLE })?;
        (self.slots[slot].phase, self.slots[slot].deadline) = (Phase::Connect, parts.links.now + CONNECT_MS);
        Ok(())
    }
    /// One step of a connect.
    fn advance(&mut self, slot: usize, parts: &mut Parts) -> Result<(), u32> {
        let (page, now) = (self.page, parts.links.now);
        let late = now >= self.slots[slot].deadline;
        let port = page.get(slot, page::PORT) as u16;
        let mut room = [0; NAME];
        if self.slots[slot].phase == Phase::Resolve {
            let name = page.name(slot, &mut room);
            let to = if name.is_empty() {
                if parts.no_ipv4_yet() {
                    return if late { Err(UNREACHABLE) } else { Ok(()) };
                }
                v4(page.get(slot, page::ADDRESS))
            } else {
                match parts.names.ask(name, parts.want(), self.slots[slot].owner, now) {
                    Answer::Address(address) => address,
                    Answer::Wait if !late => return Ok(()),
                    _ => return Err(NO_NAME),
                }
            };
            return self.connect(slot, to, port, parts);
        }
        let password = parts.password;
        let line = parts.streams.find(Role::Slot(slot)).ok_or(REFUSED)?;
        if self.slots[slot].phase == Phase::Connect {
            match line.state() {
                State::SynSent | State::SynReceived => return if late { Err(TIMEOUT) } else { Ok(()) },
                State::Closed => return Err(REFUSED),
                _ => {}
            }
            self.active += 1;
            if !self.slots[slot].relayed {
                self.slots[slot].phase = Phase::Up;
                page.set(slot, page::STATE, page::OPEN);
                return Ok(());
            }
            (self.slots[slot].phase, self.slots[slot].deadline) = (Phase::Relay(Relay::Hello, false), now + RELAY_MS);
        }
        while let Phase::Relay(step, sent) = self.slots[slot].phase {
            if !sent {
                let password = password.ok_or(NO_NETWORK)?;
                let mut message = [0; RELAY_MESSAGE];
                let bytes = step.message(&password, page.get(slot, page::ADDRESS), port, page.name(slot, &mut room), &mut message);
                line.socket().send_slice(&message[..bytes]).map_err(|_| REFUSED)?;
                self.slots[slot].phase = Phase::Relay(step, true);
            }
            // Nothing but the answer was taken yet, so what is there lies in one piece.
            let answer = step.answer(line.socket().peek(RELAY_MESSAGE).unwrap_or(&[]))?;
            let Some(bytes) = answer else {
                return if line.ended || line.state() == State::Closed { Err(REFUSED) } else if now >= self.slots[slot].deadline { Err(TIMEOUT) } else { Ok(()) };
            };
            // What comes after the last answer is the connection's.
            line.socket().recv(|_| (bytes, ())).map_err(|_| REFUSED)?;
            self.slots[slot].deadline = now + RELAY_MS;
            self.slots[slot].phase = step.next().map_or(Phase::Up, |next| Phase::Relay(next, false));
            self.active += 1;
        }
        page.set(slot, page::STATE, page::OPEN);
        Ok(())
    }

    /// Bytes between a slot's rings and its connection.
    fn carry(&mut self, slot: usize, parts: &mut Parts) -> Result<(), u32> {
        let page = self.page;
        let Some(line) = parts.streams.find(Role::Slot(slot)) else {
            // Both sides have ended it; the app may still read.
            return if self.slots[slot].shut { Ok(()) } else { Err(RESET) };
        };
        let (head, before) = (page.get(slot, page::TX_HEAD), page.get(slot, page::TX_TAIL));
        let shut = page.get(slot, page::SHUT) == 1;
        if page.superseded(slot) {
            return Ok(());
        }
        let queued = head.wrapping_sub(before) as usize;
        if queued > page.layout.tx {
            return Err(RESET);
        }
        // Received first: also what came before the peer broke it off.
        let mut in_ring = page.get(slot, page::RX_HEAD);
        let mut moved = 0;
        loop {
            let room = page.room(slot);
            let taken = line.receive(|bytes| {
                let taken = bytes.len().min(room);
                page.to_ring(slot, in_ring, &bytes[..taken]);
                taken
            });
            if taken == 0 {
                break;
            }
            in_ring = in_ring.wrapping_add(taken as u32);
            page.set(slot, page::RX_HEAD, in_ring);
            moved += taken;
        }
        let empty = line.socket().recv_queue() == 0;
        if line.state() == State::Closed {
            page.set(slot, page::PENDING, 0);
            let good = self.slots[slot].shut && line.ended && !line.reset && line.socket().send_queue() == 0;
            if !good {
                return if empty { Err(RESET) } else { Ok(()) };
            }
        } else {
            let mut tail = before;
            while tail != head {
                let given = line.send(|room| {
                    let given = room.len().min(head.wrapping_sub(tail) as usize);
                    page.from_ring(slot, tail, &mut room[..given]);
                    given
                });
                if given == 0 {
                    break;
                }
                tail = tail.wrapping_add(given as u32);
            }
            if shut && tail == head && !self.slots[slot].shut {
                line.socket().close();
                self.slots[slot].shut = true;
                moved += 1;
            }
            // Said before the ring looks empty, or a close would think everything had arrived.
            let pending = line.socket().send_queue() > 0 || self.slots[slot].shut && line.ended && line.ends_unconfirmed();
            page.set(slot, page::PENDING, pending as u32);
            if tail != before {
                page.set(slot, page::TX_TAIL, tail);
                moved += 1;
            }
        }
        if line.ended && empty && page.get(slot, page::STATE) == page::OPEN {
            page.set(slot, page::STATE, page::PEER_CLOSED);
            moved += 1;
        }
        self.active += (moved != 0) as u32;
        Ok(())
    }

    // ---- Datagrams ----

    pub fn has_port(&self, port: u16) -> bool {
        self.slots.iter().any(|slot| slot.udp == Some(port))
    }
    /// A port no slot has for its datagrams, if there is a number to choose it by.
    pub fn free_port(&self, outside: &dyn Outside) -> Option<u16> {
        let span = PORTS.end() - PORTS.start() + 1;
        let first = random(outside)? as u16 % span;
        (0..span).map(|step| PORTS.start() + (first + step) % span).find(|port| !self.has_port(*port))
    }
    /// A datagram for a slot: into its ring, or nowhere if the app does not read. False: no
    /// slot has its port.
    pub fn datagram(&mut self, about: &Datagram, links: &Links) -> bool {
        let Some(slot) = self.slots.iter().position(|slot| slot.udp == Some(about.to_port)) else { return false };
        let page = self.page;
        if about.data.len() > MAX_DATAGRAM || page.room(slot) < about.data.len() + 9 {
            return true;
        }
        let from = match about.from {
            IpAddress::Ipv4(ip) => ip.to_bits(),
            IpAddress::Ipv6(ip) => links.cell.clat.and_then(|clat| clat.prefix.extract(&ip.octets())).map_or(0, u32::from_be_bytes),
        };
        let mut head = [0; 9];
        head[..2].copy_from_slice(&(about.data.len() as u16 + 7).to_le_bytes());
        head[2..6].copy_from_slice(&from.to_le_bytes());
        head[6..8].copy_from_slice(&about.from_port.to_le_bytes());
        let at = page.get(slot, page::RX_HEAD);
        page.to_ring(slot, at, &head);
        page.to_ring(slot, at.wrapping_add(9), about.data);
        page.set(slot, page::RX_HEAD, at.wrapping_add(9 + about.data.len() as u32));
        self.active += 1;
        true
    }
    /// The app's datagrams to the network. One to a name waits at the ring's front until the name
    /// has its address, or is dropped as a lost one would be.
    fn send_datagrams(&mut self, slot: usize, parts: &mut Parts) {
        let page = self.page;
        page.set(slot, page::LOCAL_IP, parts.own());
        let head = page.get(slot, page::TX_HEAD);
        let mut tail = page.get(slot, page::TX_TAIL);
        let (Some(port), Some(shape), false) = (self.slots[slot].udp, parts.streams.shape, page.superseded(slot)) else { return };
        let mut room = [0; 7 + 255 + MAX_DATAGRAM];
        while tail != head && parts.links.is_open(shape.way) {
            let queued = head.wrapping_sub(tail) as usize;
            let mut length = [0; 2];
            page.from_ring(slot, tail, &mut length);
            let bytes = usize::from(u16::from_le_bytes(length));
            if queued > page.layout.tx || queued >= 2 && !(7..=room.len()).contains(&bytes) {
                tail = head; // Nothing a runtime writes: whatever is queued goes.
                break;
            }
            if queued < 2 + bytes {
                break;
            }
            let about = &mut room[..bytes];
            page.from_ring(slot, tail.wrapping_add(2), about);
            let (about, rest) = about.split_at(7);
            let to_port = u16_at(about, 4).swap_bytes();
            let to = match rest.split_at_checked(usize::from(about[6])) {
                Some((name, data)) => self.place_of(slot, name, u32::from_le_bytes([about[0], about[1], about[2], about[3]]), parts).map(|to| (to, data)),
                None => Some((None, rest)),
            };
            let Some((to, data)) = to else { break };
            self.slots[slot].waits = false;
            let from = match to {
                Some(IpAddress::Ipv4(_)) => shape.address.map(|(ip, _)| v4(ip)),
                Some(IpAddress::Ipv6(_)) => shape.address6.map(v6),
                None => None,
            };
            if let (Some(from), Some(to), true) = (from, to, data.len() <= MAX_DATAGRAM) {
                parts.links.send(shape.way, Datagram { from, from_port: port, to, to_port, data });
            }
            tail = tail.wrapping_add(2 + bytes as u32);
            self.active += 1;
        }
        if tail != page.get(slot, page::TX_TAIL) {
            page.set(slot, page::TX_TAIL, tail);
        }
    }
    /// Where a datagram goes: `Some(None)` nowhere, None not known yet.
    fn place_of(&mut self, slot: usize, name: &[u8], ip: u32, parts: &mut Parts) -> Option<Option<IpAddress>> {
        let now = parts.links.now;
        let answer = if name.is_empty() {
            if parts.no_ipv4_yet() { Answer::Wait } else { Answer::Address(v4(ip)) }
        } else if is_number(name) {
            Answer::Never
        } else {
            parts.names.ask(name, parts.want(), self.slots[slot].owner, now)
        };
        match answer {
            Answer::Address(address) => return Some(Some(address)),
            Answer::Never => return Some(None),
            Answer::Wait => {}
        }
        let known = &mut self.slots[slot];
        if !known.waits {
            (known.waits, known.deadline) = (true, now + RESOLVE_MS);
        }
        (now >= known.deadline).then_some(None)
    }
}
