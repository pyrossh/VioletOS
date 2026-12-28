//! TCP connections: smoltcp's, one at a time, with who each is for and when it is given up.
//!
//! A connection has its own buffers, lent for as long as it lasts: what a peer sends waits there
//! until the app's ring has room, and what an app sent until the peer has it. An app may be done
//! with one that is not over; those end by themselves (`Role::Closing`), and the oldest of them
//! makes room when all are taken.
use super::links::{capabilities, random, Links, Road, Way};
use super::packet::{is_computer, v4, v6, Packet};
use super::sockets::Listener;
use super::Board;
use smoltcp::iface::{Config, Interface, PollResult, SocketHandle, SocketSet, SocketStorage};
use smoltcp::phy::{Device, DeviceCapabilities};
use smoltcp::socket::tcp::{CongestionControl, Socket, SocketBuffer, State};
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpEndpoint, IpProtocol, TcpPacket};

/// The apps' 32 slots, connections that wait for an accept or are being made (`PARKED`, `HALF`)
/// and Radio's own.
pub const CONNECTIONS: usize = 48;
/// Connections nobody has accepted yet: on the phone, and for one app.
pub const PARKED: usize = 8;
pub const PARKED_EACH: usize = PARKED / 2;
/// Others whose handshake is not over.
const HALF: usize = 7;
/// How long one waits for an accept, before it is reset.
const PARK_MS: i64 = 10_000;
/// How long a handshake may take, or the end of a connection the app is done with.
const HALF_MS: i64 = 20_000;
const CLOSING_MS: i64 = 20_000;
/// How long a peer may be silent while something it should confirm is on its way.
const SILENT_MS: i64 = 120_000;
/// Rounds of sending in one go, a packet of each connection in each.
const ROUNDS: usize = 64;
/// The ports the phone picks itself. The runtime picks its from above them (loopback.rs there).
pub const PORTS: core::ops::RangeInclusive<u16> = 0xc000..=0xdfff;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Role {
    /// An app's, by the slot it has.
    Slot(usize),
    /// Radio's own HTTPS.
    Radio,
    /// Comes to a listening slot, and waits there once it is made.
    Half(usize),
    Parked(usize),
    Closing,
}

pub struct Line {
    set: SocketSet<'static>,
    socket: SocketHandle,
    pub role: Role,
    /// When it got its role.
    since: i64,
    /// Which came first.
    order: u32,
    /// The peer sends nothing more.
    pub ended: bool,
    /// The peer reset it, or was given up.
    pub reset: bool,
    /// Since when the peer has not confirmed our end.
    end_sent: Option<i64>,
}
impl Line {
    pub fn socket(&mut self) -> &mut Socket<'static> {
        self.set.get_mut(self.socket)
    }
    pub fn state(&self) -> State {
        self.set.get::<Socket>(self.socket).state()
    }
    fn ends(&self) -> Option<(IpEndpoint, IpEndpoint)> {
        let socket = self.set.get::<Socket>(self.socket);
        socket.local_endpoint().zip(socket.remote_endpoint())
    }
    pub fn peer(&self) -> Option<IpEndpoint> {
        self.ends().map(|(_, peer)| peer)
    }
    fn is(&mut self, role: Role, now: i64) {
        (self.role, self.since) = (role, now);
    }
    /// Our end has gone out, or is about to, and is not confirmed.
    pub fn ends_unconfirmed(&self) -> bool {
        matches!(self.state(), State::FinWait1 | State::Closing | State::LastAck)
    }
    /// Take what came of a packet or a while.
    fn look(&mut self, now: i64) {
        let state = self.state();
        self.ended |= matches!(state, State::CloseWait | State::LastAck | State::Closing | State::TimeWait);
        self.end_sent = if self.ends_unconfirmed() { self.end_sent.or(Some(now)) } else { None };
        // Only while there is something to confirm: a quiet connection is a good one.
        let waits = self.socket().send_queue() > 0;
        self.socket().set_timeout(waits.then_some(Duration::from_millis(SILENT_MS as u64)));
    }
    /// Take as much of what the peer sent as `take` can.
    pub fn receive(&mut self, mut take: impl FnMut(&[u8]) -> usize) -> usize {
        self.socket().recv(|bytes| {
            let taken = take(bytes);
            (taken, taken)
        }).unwrap_or(0)
    }
    /// Give it as much to send as there is room for.
    pub fn send(&mut self, mut give: impl FnMut(&mut [u8]) -> usize) -> usize {
        self.socket().send(|room| {
            let given = give(room);
            (given, given)
        }).unwrap_or(0)
    }
}

/// What the phone is on a network.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Shape {
    pub way: Way,
    pub address: Option<(u32, u8)>,
    pub address6: Option<[u8; 16]>,
    pub longest: usize,
}

/// The memory connections are lent, and how it is divided.
#[derive(Clone, Copy)]
pub struct Lent {
    lines: *mut Option<Line>,
    storage: *mut SocketStorage<'static>,
    buffers: *mut u8,
}
impl Lent {
    /// # Safety
    /// `lines` and `storage` are for `CONNECTIONS`, with anything in them, `buffers` as long as
    /// the board's `buffers()`, and nobody else ever has any of them.
    pub const unsafe fn new(lines: *mut Option<Line>, storage: *mut SocketStorage<'static>, buffers: *mut u8) -> Self {
        Self { lines, storage, buffers }
    }
}

pub struct Streams {
    lines: &'static mut [Option<Line>],
    lent: Lent,
    board: &'static Board,
    pub shape: Option<Shape>,
    interface: Option<Interface>,
    /// Which connection sends first the next time.
    turn: usize,
    order: u32,
}

/// A network of this packet length: `Interface` asks for no more when it is made.
struct Nowhere(usize);
impl Device for Nowhere {
    type RxToken<'a> = super::links::Arrived<'a>;
    type TxToken<'a> = super::links::Leaving<'a>;
    fn receive(&mut self, _: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        None
    }
    fn transmit(&mut self, _: Instant) -> Option<Self::TxToken<'_>> {
        None
    }
    fn capabilities(&self) -> DeviceCapabilities {
        capabilities(self.0)
    }
}

impl Streams {
    pub fn new(board: &'static Board, lent: Lent) -> Self {
        // SAFETY: the memory is all this one's (`Lent::new`).
        let lines = unsafe {
            (0..CONNECTIONS).for_each(|place| lent.lines.add(place).write(None));
            core::slice::from_raw_parts_mut(lent.lines, CONNECTIONS)
        };
        Self { lines, lent, board, shape: None, interface: None, turn: 0, order: 0 }
    }

    /// Another network, or none: what was open is gone.
    pub fn forget(&mut self) {
        self.lines.iter_mut().for_each(|line| *line = None);
    }
    /// The phone's place on the network. Asked for again before each new connection too, with
    /// another `seed`: what one peer sees of its numbers says nothing of the next one's.
    pub fn place(&mut self, shape: Option<Shape>, seed: u64, now: i64) {
        self.shape = shape;
        self.interface = shape.map(|shape| {
            let mut config = Config::new(HardwareAddress::Ip);
            config.random_seed = seed;
            let mut interface = Interface::new(config, &mut Nowhere(shape.longest), Instant::from_millis(now));
            interface.update_ip_addrs(|own| {
                let four = shape.address.filter(|(ip, _)| is_computer(*ip)).map(|(ip, network)| IpCidr::new(v4(ip), network));
                let six = shape.address6.map(v6).filter(IpAddress::is_unicast).map(|ip| IpCidr::new(ip, 128));
                four.into_iter().chain(six).for_each(|address| {
                    let _ = own.push(address);
                });
            });
            interface
        });
    }

    pub fn find(&mut self, role: Role) -> Option<&mut Line> {
        self.lines.iter_mut().flatten().find(|line| line.role == role)
    }
    pub fn count(&self, role: impl Fn(Role) -> bool) -> usize {
        self.lines.iter().flatten().filter(|line| role(line.role)).count()
    }

    /// Room for another connection, with its buffers; its socket is not used yet.
    fn open(&mut self, role: Role, links: &mut Links) -> Option<&mut Line> {
        let free = self.lines.iter().position(Option::is_none);
        let place = match free {
            Some(place) => place,
            None => {
                // The one that has been closing for longest: its peer hears that it is over.
                let closing = |line: &Option<Line>| line.as_ref().filter(|line| line.role == Role::Closing).map(|line| line.order);
                let oldest = (0..CONNECTIONS).filter(|place| closing(&self.lines[*place]).is_some()).min_by_key(|place| closing(&self.lines[*place]))?;
                self.lines[oldest].as_mut()?.socket().abort();
                self.send_from(oldest, links);
                self.lines[oldest] = None;
                oldest
            }
        };
        let (receive, send, at) = self.board.buffer(place);
        // SAFETY: the memory is this place's alone (`Lent::new`), and the last connection that
        // had it is gone: only its `Line` could reach it.
        let (storage, receive, send) = unsafe {
            self.lent.storage.add(place).write(SocketStorage::EMPTY);
            (
                core::slice::from_raw_parts_mut(self.lent.storage.add(place), 1),
                core::slice::from_raw_parts_mut(self.lent.buffers.add(at), receive),
                core::slice::from_raw_parts_mut(self.lent.buffers.add(at + receive), send),
            )
        };
        let mut set = SocketSet::new(storage);
        let mut socket = Socket::new(SocketBuffer::new(receive), SocketBuffer::new(send));
        socket.set_nagle_enabled(false);
        socket.set_congestion_control(CongestionControl::Reno);
        let socket = set.add(socket);
        self.order = self.order.wrapping_add(1);
        let line = Line { set, socket, role, since: links.now, order: self.order, ended: false, reset: false, end_sent: None };
        Some(self.lines[place].insert(line))
    }
    /// A port no connection has, if there is a number to choose it by.
    fn port(&self, links: &Links) -> Option<u16> {
        let taken = |port: u16| self.lines.iter().flatten().any(|line| line.ends().is_some_and(|(own, _)| own.port == port));
        let span = PORTS.end() - PORTS.start() + 1;
        let first = random(links.outside)? as u16 % span;
        (0..span).map(|step| PORTS.start() + (first + step) % span).find(|port| !taken(*port))
    }
    /// None: no connection may begin now, for its numbers could be guessed.
    fn renew(&mut self, links: &Links) -> Option<()> {
        self.place(self.shape, links.seed()?, links.now);
        Some(())
    }

    /// Begin a connection. None: there is no room, or no way there.
    pub fn connect(&mut self, role: Role, to: IpAddress, port: u16, links: &mut Links) -> Result<(), Refused> {
        let everybody = matches!(to, IpAddress::Ipv4(ip) if ip.is_broadcast());
        if !to.is_unicast() || everybody || port == 0 {
            return Err(Refused::NoWay);
        }
        let Some(own) = self.renew(links).and_then(|()| self.port(links)) else { return Err(Refused::NoWay) };
        let Some(mut interface) = self.interface.take() else { return Err(Refused::NoWay) };
        let begun = match self.open(role, links) {
            None => Err(Refused::Full),
            Some(line) => line.socket().connect(interface.context(), (to, port), own).map_err(|_| Refused::NoWay),
        };
        self.interface = Some(interface);
        if begun == Err(Refused::NoWay) {
            self.lines.iter_mut().filter(|line| line.as_ref().is_some_and(|line| line.role == role)).for_each(|line| *line = None);
        }
        begun
    }

    /// Whether a TCP packet is one of an open connection's.
    pub fn knows(&self, packet: &Packet) -> bool {
        self.of(packet).is_some()
    }
    fn of(&self, packet: &Packet) -> Option<usize> {
        let tcp = TcpPacket::new_checked(packet.contents).ok().filter(|_| packet.kind == IpProtocol::Tcp)?;
        let ends = (IpEndpoint::new(packet.to, tcp.dst_port()), IpEndpoint::new(packet.from, tcp.src_port()));
        self.lines.iter().position(|line| line.as_ref().is_some_and(|line| line.state() != State::Closed && line.ends() == Some(ends)))
    }

    /// A packet from the network that is no datagram of somebody's here: a connection's, one that
    /// begins one, or one smoltcp answers by itself (an echo, a closed port).
    pub fn take(&mut self, bytes: &[u8], packet: &Packet, listeners: &[Option<Listener>], links: &mut Links) {
        let Some(shape) = self.shape else { return };
        let tcp = TcpPacket::new_checked(packet.contents).ok().filter(|_| packet.kind == IpProtocol::Tcp);
        let (to, resets) = tcp.as_ref().map_or((0, false), |tcp| (tcp.dst_port(), tcp.rst()));
        let begins = tcp.is_some_and(|tcp| tcp.syn() && !tcp.ack() && !tcp.rst());
        let mut place = self.of(packet);
        if let Some(over) = place.filter(|place| begins && self.lines[*place].as_ref().is_some_and(|line| line.state() == State::TimeWait && line.role == Role::Closing)) {
            // The peer uses the port of one that is over for the next already.
            (self.lines[over], place) = (None, None);
        }
        if let (None, true, Some(slot)) = (place, begins, listeners.iter().position(|known| known.is_some_and(|known| known.port == to))) {
            place = self.arrives(slot, listeners, links);
            if place.is_none() {
                return; // The peer tries again; by then there may be room.
            }
        }
        let now = Instant::from_millis(links.now);
        let Some(interface) = &mut self.interface else { return };
        let mut road = Road { links, way: shape.way, longest: shape.longest, packet: Some(bytes) };
        let Some((place, line)) = place.and_then(|place| self.lines[place].as_mut().map(|line| (place, line))) else {
            interface.poll_ingress_single(now, &mut road, &mut SocketSet::new(&mut [][..]));
            return;
        };
        interface.poll_ingress_single(now, &mut road, &mut line.set);
        line.look(links.now);
        line.reset |= line.state() == State::Closed && resets;
        if let Role::Half(slot) = line.role {
            match line.state() {
                State::SynReceived => {}
                State::Listen | State::Closed => self.lines[place] = None,
                // Made: it waits for an accept, unless too many do.
                _ => {
                    let owner = |slot: usize| listeners.get(slot).copied().flatten().map(|known| known.owner);
                    let of_owner = self.count(|role| matches!(role, Role::Parked(other) if owner(other) == owner(slot)));
                    let all = self.count(|role| matches!(role, Role::Parked(_)));
                    let role = if of_owner < PARKED_EACH && all < PARKED { Role::Parked(slot) } else { Role::Closing };
                    if let Some(line) = &mut self.lines[place] {
                        line.is(role, links.now);
                        if role == Role::Closing {
                            line.socket().abort();
                        }
                    }
                }
            }
        }
    }
    /// Somebody wants a connection with a listening slot: a place for it, if it may have one.
    fn arrives(&mut self, slot: usize, listeners: &[Option<Listener>], links: &mut Links) -> Option<usize> {
        let known = listeners[slot]?;
        let of_slot = self.count(|role| role == Role::Half(slot) || role == Role::Parked(slot));
        let half = self.count(|role| matches!(role, Role::Half(_)));
        if of_slot >= known.backlog || half >= HALF {
            return None;
        }
        self.renew(links)?;
        let line = self.open(Role::Half(slot), links)?;
        line.socket().listen(known.port).ok()?;
        let order = line.order;
        self.lines.iter().position(|line| line.as_ref().is_some_and(|line| line.order == order))
    }
    /// The connection that has waited longest for this listening slot.
    pub fn accept(&mut self, listener: usize, slot: usize, now: i64) -> Option<&mut Line> {
        let waits = self.lines.iter_mut().flatten().filter(|line| line.role == Role::Parked(listener));
        let line = waits.min_by_key(|line| line.order)?;
        line.is(Role::Slot(slot), now);
        Some(line)
    }

    /// Whoever had it is done with it: it ends as a connection should if everything arrived on
    /// both sides, else at once. So does one nobody accepted.
    pub fn release(&mut self, role: Role, now: i64) {
        let taken = matches!(role, Role::Slot(_) | Role::Radio);
        for line in self.lines.iter_mut().flatten().filter(|line| line.role == role) {
            line.is(Role::Closing, now);
            let socket = line.socket();
            if !taken || socket.send_queue() > 0 || socket.recv_queue() > 0 || matches!(socket.state(), State::SynSent | State::SynReceived) {
                socket.abort();
            } else {
                socket.close();
            }
        }
    }
    /// End what has taken too long, and free what is over.
    pub fn poll(&mut self, now: i64) {
        for place in self.lines.iter_mut() {
            let Some(line) = place else { continue };
            line.look(now);
            let age = now - line.since;
            let late = match line.role {
                Role::Half(_) => age >= HALF_MS,
                Role::Parked(_) => age >= PARK_MS,
                Role::Closing => age >= CLOSING_MS,
                _ => line.end_sent.is_some_and(|since| now - since >= SILENT_MS),
            };
            let over = line.state() == State::Closed;
            if late && !over {
                line.socket().abort();
                line.reset = true;
                if !matches!(line.role, Role::Slot(_) | Role::Radio) {
                    line.is(Role::Closing, now);
                }
            } else if over && !matches!(line.role, Role::Slot(_) | Role::Radio) && (line.peer().is_none() || age >= CLOSING_MS) {
                *place = None;
            } else if over && matches!(line.role, Role::Parked(_)) {
                line.is(Role::Closing, now);
            }
        }
    }

    fn send_from(&mut self, place: usize, links: &mut Links) -> bool {
        let (Some(shape), Some(interface), Some(line)) = (self.shape, &mut self.interface, &mut self.lines[place]) else { return false };
        let now = Instant::from_millis(links.now);
        let mut road = Road { links, way: shape.way, longest: shape.longest, packet: None };
        interface.poll_egress(now, &mut road, &mut line.set) == PollResult::SocketStateChanged
    }
    /// Send what there is to send, a packet of each in turn, for as long as the way takes them.
    pub fn send(&mut self, links: &mut Links) {
        let Some(shape) = self.shape else { return };
        for _ in 0..ROUNDS {
            let mut sent = false;
            for step in 0..CONNECTIONS {
                if !links.is_open(shape.way) {
                    self.turn = (self.turn + step) % CONNECTIONS;
                    return;
                }
                sent |= self.send_from((self.turn + step) % CONNECTIONS, links);
            }
            if !sent {
                return;
            }
        }
    }
}

/// Why there is no connection.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Refused {
    Full,
    NoWay,
}
const _: () = assert!(CONNECTIONS >= super::page::SLOTS + PARKED + HALF + 1);
