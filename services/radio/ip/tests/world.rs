//! A world for one phone: a Wi-Fi network with a router, resolvers and servers behind it, the
//! mobile network's end, and the runtime's side of the sockets' pages. Everything answers at
//! once, and the clock moves only when a test moves it (or while Radio waits, a millisecond a
//! look at Wi-Fi), so nothing here depends on how fast the host is.
use crate::ip::page::{self, Layout, Page};
use crate::ip::packet::{packet, v4, Datagram, Packet};
use crate::ip::streams::{Lent, CONNECTIONS};
use crate::ip::{Board, Memory, Net, Outside};
use smoltcp::iface::SocketStorage;
use smoltcp::phy::ChecksumCapabilities;
use smoltcp::wire::{IpAddress, IpProtocol, IpRepr, TcpControl, TcpPacket, TcpRepr, TcpSeqNumber};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};

pub const PHONE_MAC: [u8; 6] = [2, 0, 0, 0, 0, 9];
pub const ROUTER_MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];
pub const ROUTER: u32 = 0x0a00_0001;
pub const PHONE: u32 = 0x0a00_0017;
pub const SERVER: u32 = 0x5db8_d822;

/// What a resolver says of a name.
#[derive(Clone)]
pub enum Say {
    Four(u32),
    Six([u8; 16]),
    Both(u32, [u8; 16]),
    Nothing,
    Unable,
    Silence,
}
/// What a computer does with a connection.
#[derive(Clone, Copy, PartialEq)]
pub enum Manner {
    Takes,
    Refuses,
    Silent,
}
/// The other side's end of a connection.
pub struct Peer {
    pub own: (IpAddress, u16),
    pub phone: (IpAddress, u16),
    pub established: bool,
    pub received: Vec<u8>,
    pub queue: VecDeque<u8>,
    /// Sent, not confirmed.
    flight: Vec<u8>,
    flight_from: u32,
    pub next: u32,
    pub window: usize,
    scale: u8,
    pub mss: usize,
    pub phone_ended: bool,
    pub reset: bool,
    pub ends: bool,
    pub end_sent: bool,
    /// Does not confirm what arrives.
    pub mute: bool,
    /// The largest segment that arrived.
    pub largest: usize,
}

#[derive(Default)]
pub struct Internet {
    pub names: HashMap<String, Say>,
    pub asked: Vec<(String, bool)>,
    /// Questions nobody answered: from where, whom, and the question.
    pub unanswered: Vec<((IpAddress, u16), IpAddress, Vec<u8>)>,
    pub manners: HashMap<u32, Manner>,
    /// What a computer says as soon as somebody is connected.
    pub greets: HashMap<u32, Vec<u8>>,
    pub peers: Vec<Peer>,
    pub datagrams: Vec<((IpAddress, u16), (IpAddress, u16), Vec<u8>)>,
    pub others: Vec<Vec<u8>>,
    /// Every so many packets one is lost.
    pub loses: usize,
    count: usize,
    /// Packets for the phone.
    pub back: VecDeque<Vec<u8>>,
    /// What ends a resolver's silence: it changes the letters it repeats.
    pub shouts: bool,
}

fn segment(own: (IpAddress, u16), phone: (IpAddress, u16), control: TcpControl, seq: u32, ack: Option<u32>, window: u16, first: bool, data: &[u8]) -> Vec<u8> {
    let tcp = TcpRepr {
        src_port: own.1, dst_port: phone.1, control, seq_number: TcpSeqNumber(seq as i32), ack_number: ack.map(|ack| TcpSeqNumber(ack as i32)),
        window_len: window, window_scale: first.then_some(4), max_seg_size: first.then_some(1460), sack_permitted: false,
        sack_ranges: [None; 3], timestamp: None, payload: data,
    };
    let head = IpRepr::new(own.0, phone.0, IpProtocol::Tcp, tcp.buffer_len(), 64);
    let mut out = vec![0; head.buffer_len()];
    let sums = ChecksumCapabilities::default();
    head.emit(&mut out[..], &sums);
    tcp.emit(&mut TcpPacket::new_unchecked(&mut out[head.header_len()..]), &own.0, &phone.0, &sums);
    out
}
pub fn datagram(from: (IpAddress, u16), to: (IpAddress, u16), data: &[u8]) -> Vec<u8> {
    let mut out = vec![0; 1600];
    let about = Datagram { from: from.0, from_port: from.1, to: to.0, to_port: to.1, data };
    let bytes = about.write(&mut out).expect("a datagram");
    out.truncate(bytes);
    out
}

impl Peer {
    fn say(&self, control: TcpControl, seq: u32, data: &[u8]) -> Vec<u8> {
        segment(self.own, self.phone, control, seq, Some(self.next), 0xffff, false, data)
    }
}
impl Internet {
    fn lost(&mut self) -> bool {
        self.count += 1;
        self.loses != 0 && self.count % self.loses == 0
    }
    /// A packet of the phone's.
    pub fn take(&mut self, bytes: &[u8]) {
        if self.lost() {
            return;
        }
        let Some(about) = packet(bytes) else {
            self.others.push(bytes.to_vec());
            return;
        };
        match about.kind {
            IpProtocol::Udp => {
                let datagram = about.datagram().expect("a good datagram");
                if datagram.to_port == 53 {
                    self.question(datagram);
                } else {
                    self.datagrams.push(((datagram.from, datagram.from_port), (datagram.to, datagram.to_port), datagram.data.to_vec()));
                }
            }
            IpProtocol::Tcp => self.segment(about),
            _ => self.others.push(bytes.to_vec()),
        }
    }
    fn question(&mut self, about: Datagram) {
        let (mut name, mut at) = (String::new(), 12);
        while about.data[at] != 0 {
            let bytes = usize::from(about.data[at]);
            if !name.is_empty() {
                name.push('.');
            }
            name.push_str(&String::from_utf8_lossy(&about.data[at + 1..at + 1 + bytes]));
            at += 1 + bytes;
        }
        let six = about.data[at + 2] == 28;
        self.asked.push((name.clone(), six));
        let say = self.names.get(&name).cloned().unwrap_or(Say::Nothing);
        if matches!(say, Say::Silence) {
            self.unanswered.push(((about.from, about.from_port), about.to, about.data.to_vec()));
            return;
        }
        let answer = answer(about.data, &say, six, self.shouts);
        self.back.push_back(datagram((about.to, 53), (about.from, about.from_port), &answer));
    }
    fn segment(&mut self, about: Packet) {
        let tcp = TcpPacket::new_checked(about.contents).unwrap();
        let (own, phone) = ((about.to, tcp.dst_port()), (about.from, tcp.src_port()));
        assert!(tcp.verify_checksum(&about.from, &about.to));
        let known = self.peers.iter().rposition(|peer| peer.own == own && peer.phone == phone && !peer.reset);
        if tcp.syn() && !tcp.ack() {
            let ip = if let IpAddress::Ipv4(ip) = own.0 { ip.to_bits() } else { 0 };
            let next = (tcp.seq_number().0 as u32).wrapping_add(1);
            match self.manners.get(&ip).copied().unwrap_or(Manner::Takes) {
                Manner::Silent => {}
                Manner::Refuses => self.back.push_back(segment(own, phone, TcpControl::Rst, 0, Some(next), 0, false, &[])),
                Manner::Takes => {
                    if let Some(known) = known {
                        self.peers.remove(known);
                    }
                    let mut mss = 536;
                    let mut scale = 0;
                    let repr = TcpRepr::parse(&tcp, &about.from, &about.to, &ChecksumCapabilities::default()).unwrap();
                    mss = repr.max_seg_size.map_or(mss, usize::from);
                    scale = repr.window_scale.unwrap_or(scale);
                    let mut peer = Peer::new(own, phone, mss);
                    (peer.next, peer.scale, peer.window) = (next, scale, tcp.window_len().into());
                    peer.queue.extend(self.greets.get(&ip).into_iter().flatten());
                    self.back.push_back(segment(own, phone, TcpControl::Syn, 999, Some(next), 0xffff, true, &[]));
                    self.peers.push(peer);
                }
            }
            return;
        }
        let Some(known) = known else { return };
        let peer = &mut self.peers[known];
        if tcp.rst() {
            peer.reset = true;
            return;
        }
        peer.window = usize::from(tcp.window_len()) << peer.scale;
        if tcp.syn() {
            // The phone takes a connection we began.
            let repr = TcpRepr::parse(&tcp, &about.from, &about.to, &ChecksumCapabilities::default()).unwrap();
            peer.next = (tcp.seq_number().0 as u32).wrapping_add(1);
            peer.mss = repr.max_seg_size.map_or(536, usize::from);
            peer.scale = repr.window_scale.unwrap_or(0);
            peer.window = tcp.window_len().into();
            peer.established = true;
            let packet = peer.say(TcpControl::None, peer.flight_from, &[]);
            self.back.push_back(packet);
            return;
        }
        peer.established = true;
        let acknowledged = (tcp.ack_number().0 as u32).wrapping_sub(peer.flight_from) as usize;
        if acknowledged > 0 && acknowledged <= peer.flight.len() + 1 {
            peer.flight.drain(..acknowledged.min(peer.flight.len()));
            peer.flight_from = peer.flight_from.wrapping_add(acknowledged as u32);
        }
        let seq = tcp.seq_number().0 as u32;
        let data = tcp.payload();
        peer.largest = peer.largest.max(data.len());
        let old = peer.next.wrapping_sub(seq) as usize;
        if !peer.mute && (!data.is_empty() || tcp.fin()) {
            if old <= data.len() {
                peer.received.extend_from_slice(&data[old..]);
                peer.next = peer.next.wrapping_add((data.len() - old) as u32);
                if tcp.fin() && !peer.phone_ended {
                    peer.phone_ended = true;
                    peer.next = peer.next.wrapping_add(1);
                }
            }
            let packet = peer.say(TcpControl::None, peer.flight_from.wrapping_add(peer.flight.len() as u32 + peer.end_sent as u32), &[]);
            self.back.push_back(packet);
        }
    }
    /// Send what the peers have to, as far as the phone's windows go.
    pub fn send(&mut self, again: bool) {
        for peer in 0..self.peers.len() {
            loop {
                let peer = &mut self.peers[peer];
                if !peer.established || peer.reset {
                    break;
                }
                if again && !peer.flight.is_empty() {
                    let bytes = peer.flight.len().min(peer.mss);
                    let packet = peer.say(TcpControl::Psh, peer.flight_from, &peer.flight[..bytes]);
                    self.back.push_back(packet);
                    break;
                }
                let room = peer.window.saturating_sub(peer.flight.len()).min(peer.mss).min(peer.queue.len());
                let seq = peer.flight_from.wrapping_add(peer.flight.len() as u32);
                if room == 0 {
                    if peer.ends && peer.queue.is_empty() && (!peer.end_sent || again && peer.flight.is_empty()) {
                        peer.end_sent = true;
                        let packet = peer.say(TcpControl::Fin, seq, &[]);
                        self.back.push_back(packet);
                    }
                    break;
                }
                let data: Vec<u8> = peer.queue.drain(..room).collect();
                peer.flight.extend_from_slice(&data);
                let packet = peer.say(TcpControl::Psh, seq, &data);
                if !self.lost() {
                    self.back.push_back(packet);
                }
            }
        }
    }
    /// Somebody dials the phone.
    pub fn dial(&mut self, own: (IpAddress, u16), phone: (IpAddress, u16)) -> usize {
        self.back.push_back(segment(own, phone, TcpControl::Syn, 999, None, 0xffff, true, &[]));
        self.peers.push(Peer::new(own, phone, 536));
        self.peers.len() - 1
    }
    /// The peer of this address's last connection.
    pub fn peer(&mut self, ip: u32) -> &mut Peer {
        self.peers.iter_mut().rfind(|peer| peer.own.0 == v4(ip)).expect("nobody called there")
    }
    pub fn resets(&mut self, ip: u32) {
        let peer = self.peer(ip);
        peer.reset = true;
        let packet = peer.say(TcpControl::Rst, peer.flight_from.wrapping_add(peer.flight.len() as u32), &[]);
        self.back.push_back(packet);
    }
}
impl Peer {
    fn new(own: (IpAddress, u16), phone: (IpAddress, u16), mss: usize) -> Self {
        Self {
            own, phone, established: false, received: Vec::new(), queue: VecDeque::new(), flight: Vec::new(), flight_from: 1000, next: 0, window: 0,
            scale: 0, mss, phone_ended: false, reset: false, ends: false, end_sent: false, mute: false, largest: 0,
        }
    }
}
/// A resolver's answer to a question.
pub fn answer(question: &[u8], say: &Say, six: bool, shouts: bool) -> Vec<u8> {
    let mut out = question.to_vec();
    if shouts {
        out[12..].iter_mut().for_each(|byte| *byte = byte.to_ascii_uppercase());
    }
    (out[2], out[3]) = (0x81, 0x80);
    let mut record = |kind: u8, data: &[u8]| {
        out[7] += 1;
        out.extend_from_slice(&[0xc0, 12, 0, kind, 0, 1, 0, 0, 0, 60, 0, data.len() as u8]);
        out.extend_from_slice(data);
    };
    match say {
        Say::Four(ip) | Say::Both(ip, _) if !six => {
            // Behind another name first, as with most large sites.
            record(5, b"\x03cdn\xc0\x0c");
            record(1, &ip.to_be_bytes());
        }
        Say::Six(ip) | Say::Both(_, ip) if six => record(28, ip),
        Say::Nothing => out[3] = 0x83,
        Say::Unable => out[3] = 0x82,
        _ => {}
    }
    out
}

/// The drivers, and the Ethernet of the network.
pub struct Air {
    pub clock: Cell<u32>,
    seed: Cell<u64>,
    /// There are no random numbers now.
    pub dry: Cell<bool>,
    pub internet: RefCell<Internet>,
    /// Frames on the way to the phone.
    pub frames: RefCell<VecDeque<Vec<u8>>>,
    /// All the phone sent, if somebody wants to see it.
    pub seen: RefCell<Vec<Vec<u8>>>,
    /// Computers that are not there.
    pub absent: RefCell<HashSet<u32>>,
    pub leases: Cell<bool>,
    pub lease_seconds: Cell<u32>,
    pub names_at: Cell<[u32; 2]>,
    pub refuses: Cell<bool>,
    pub refused: Cell<u32>,
    pub gone: Cell<bool>,
    pub cell_ready: Cell<bool>,
    pub cell: RefCell<Vec<(u8, Vec<u8>)>>,
    /// Whether a look at Wi-Fi moves the clock: Radio waits in there.
    pub passes: Cell<bool>,
    /// Whether the Internet answers over Wi-Fi: not what went there through a VPN.
    pub answers: Cell<bool>,
}
pub fn frame(to: [u8; 6], from: [u8; 6], kind: u16, data: &[u8]) -> Vec<u8> {
    [&to[..], &from, &kind.to_be_bytes(), data].concat()
}
impl Air {
    fn dhcp(&self, about: &Datagram) {
        let option = |wanted: u8| {
            let mut rest = &about.data[240..];
            while rest[0] != 255 {
                let (value, more) = rest[2..].split_at(usize::from(rest[1]));
                if rest[0] == wanted {
                    return Some(value.to_vec());
                }
                rest = more;
            }
            None
        };
        if !self.leases.get() {
            return;
        }
        let kind = option(53).unwrap()[0];
        let mut out = vec![0; 240];
        out[..3].copy_from_slice(&[2, 1, 6]);
        out[4..8].copy_from_slice(&about.data[4..8]);
        out[16..20].copy_from_slice(&PHONE.to_be_bytes());
        out[28..34].copy_from_slice(&about.data[28..34]);
        out[236..240].copy_from_slice(&[99, 130, 83, 99]);
        let names = self.names_at.get();
        out.extend_from_slice(&[53, 1, if kind == 1 { 2 } else { 5 }, 54, 4]);
        out.extend_from_slice(&ROUTER.to_be_bytes());
        out.extend_from_slice(&[51, 4]);
        out.extend_from_slice(&self.lease_seconds.get().to_be_bytes());
        out.extend_from_slice(&[1, 4, 255, 255, 255, 0, 3, 4]);
        out.extend_from_slice(&ROUTER.to_be_bytes());
        if names[0] != 0 {
            out.extend_from_slice(&[6, 8]);
            names.iter().for_each(|ip| out.extend_from_slice(&ip.to_be_bytes()));
        }
        out.push(255);
        let packet = datagram((v4(ROUTER), 67), (v4(PHONE), 68), &out);
        self.frames.borrow_mut().push_back(frame(about.data[28..34].try_into().unwrap(), ROUTER_MAC, 0x800, &packet));
    }
    fn network_takes(&self, bytes: &[u8]) {
        self.seen.borrow_mut().push(bytes.to_vec());
        assert!((42..=1514).contains(&bytes.len()) && bytes[6..12] == PHONE_MAC, "a frame no network takes");
        let data = &bytes[14..];
        match (bytes[12], bytes[13]) {
            (8, 6) => {
                let wanted = u32::from_be_bytes(data[24..28].try_into().unwrap());
                let ours = matches!(wanted >> 8, 0x0a_0000 | 0xc0_a84d) && wanted != PHONE;
                if data[7] == 1 && ours && !self.absent.borrow().contains(&wanted) {
                    let answer = [&[0, 1, 8, 0, 6, 4, 0, 2][..], &ROUTER_MAC, &wanted.to_be_bytes(), &data[8..14], &data[14..18]].concat();
                    self.frames.borrow_mut().push_back(frame(PHONE_MAC, ROUTER_MAC, 0x806, &answer));
                }
            }
            (8, 0) => {
                if let Some(about) = packet(data).and_then(|packet| packet.datagram()).filter(|about| about.to_port == 67) {
                    return self.dhcp(&about);
                }
                self.internet.borrow_mut().take(data);
            }
            _ => panic!("a frame of no kind"),
        }
    }
}
impl Outside for Air {
    fn now(&self) -> u32 {
        self.clock.get()
    }
    fn random(&self, bytes: &mut [u8]) -> bool {
        for byte in bytes {
            let mut seed = self.seed.get();
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            self.seed.set(seed);
            *byte = (seed >> 24) as u8;
        }
        !self.dry.get()
    }
    fn wifi_send(&self, frame: &[u8]) -> bool {
        if self.refuses.get() {
            self.refused.set(self.refused.get() + 1);
            return false;
        }
        self.network_takes(frame);
        true
    }
    fn wifi_receive(&self, to: &mut [u8]) -> Option<usize> {
        if self.gone.get() {
            return None;
        }
        // Whoever waits for a frame lets time pass.
        if self.passes.get() && self.frames.borrow().is_empty() {
            self.clock.set(self.clock.get().wrapping_add(1));
            self.internet.borrow_mut().send(false);
        }
        if self.answers.get() {
            let packets = std::mem::take(&mut self.internet.borrow_mut().back);
            self.frames.borrow_mut().extend(packets.iter().map(|packet| frame(PHONE_MAC, ROUTER_MAC, 0x800, packet)));
        }
        let Some(frame) = self.frames.borrow_mut().pop_front() else { return Some(0) };
        to[..frame.len()].copy_from_slice(&frame);
        Some(frame.len())
    }
    fn cell_ready(&self) -> bool {
        self.cell_ready.get()
    }
    fn cell_send(&self, mux: u8, packet: &[u8]) -> bool {
        if self.refuses.get() {
            return false;
        }
        self.cell.borrow_mut().push((mux, packet.to_vec()));
        true
    }
}

pub struct World {
    pub net: Net,
    pub air: &'static Air,
    pub page: Page,
    pub base: *mut u8,
    pub online: u32,
    pub layout: Layout,
    served: usize,
}
impl World {
    /// A phone that has just started, on no network.
    pub fn new(board: &'static Board) -> Self {
        let extent = match board.page.tx {
            8192 => 0x24_d000,
            _ => 0xa4_3000,
        };
        Self::with(board, extent, extent)
    }
    pub fn with(board: &'static Board, mapped: usize, said: usize) -> Self {
        let words = Box::leak(vec![0u64; mapped / 8 + 512].into_boxed_slice());
        let base = words.as_mut_ptr().cast::<u8>();
        let base = unsafe { base.add(base.align_offset(4096)) };
        let page = unsafe { Page::new(base, board.page) };
        page.set_word(page::EXTENT, said as u32);
        let air: &'static Air = Box::leak(Box::new(Air {
            clock: Cell::new(u32::MAX - 3000), seed: Cell::new(0x9e37_79b9_7f4a_7c15), dry: Cell::new(false), internet: RefCell::default(), frames: RefCell::default(),
            seen: RefCell::default(), absent: RefCell::default(), leases: Cell::new(true), lease_seconds: Cell::new(86_400),
            names_at: Cell::new([ROUTER, 0x0a00_0002]), refuses: Cell::new(false), refused: Cell::new(0), gone: Cell::new(false),
            cell_ready: Cell::new(true), cell: RefCell::default(), passes: Cell::new(false), answers: Cell::new(true),
        }));
        Self { net: Self::radio(air, board, page), air, page, base, online: 0, layout: board.page, served: 0 }
    }
    fn radio(air: &'static Air, board: &'static Board, page: Page) -> Net {
        let lines = Box::leak(Box::new([const { None }; CONNECTIONS])).as_mut_ptr();
        let storage = Box::leak(Box::new([SocketStorage::EMPTY; CONNECTIONS])).as_mut_ptr();
        let buffers = Box::leak(vec![0u8; board.buffers()].into_boxed_slice()).as_mut_ptr();
        Net::new(air, board, page, Box::leak(Box::new(Memory::new())), unsafe { Lent::new(lines, storage, buffers) })
    }
    /// Radio starts again; the pages stay.
    pub fn restart(&mut self, board: &'static Board) {
        self.net = Self::radio(self.air, board, self.page);
    }
    /// A phone on the Wi-Fi network.
    pub fn joined(board: &'static Board) -> Self {
        let mut world = Self::new(board);
        world.join();
        world
    }
    pub fn join(&mut self) {
        self.air.passes.set(true);
        assert!(self.net.join(PHONE_MAC), "no address");
        self.air.passes.set(false);
        self.net.choose(true);
        self.online = 1;
        self.step(1);
    }
    pub fn internet(&self) -> std::cell::RefMut<'static, Internet> {
        self.air.internet.borrow_mut()
    }
    pub fn name(&self, name: &str, say: Say) {
        self.internet().names.insert(name.into(), say);
    }
    pub fn time(&self, ms: u32) {
        self.air.clock.set(self.air.clock.get().wrapping_add(ms));
    }
    /// One pass of Radio's.
    pub fn pass(&mut self) {
        self.internet().send(false);
        self.net.poll();
        self.net.poll_sockets(self.online);
    }
    /// So many milliseconds, a pass in each.
    pub fn step(&mut self, ms: u32) {
        for _ in 0..ms {
            self.time(1);
            self.pass();
        }
    }
    /// A long time, with a pass now and then.
    pub fn wait(&mut self, ms: u32) {
        for _ in 0..ms / 50 {
            self.time(50);
            self.pass();
        }
    }

    // ---- The runtime's side (runtime/open/net.rs) ----

    /// Where a slot's rings are, as the runtime counts.
    pub fn ring(&self, slot: usize) -> usize {
        let each = self.layout.tx + self.layout.rx;
        let first = if self.layout.tx == 8192 { 3 } else { 0 };
        if slot < first { 0x5000 + slot * each } else { 0x4_3000 + (slot - first) * each }
    }
    pub fn get(&self, slot: usize, word: usize) -> u32 {
        self.page.get(slot, word)
    }
    pub fn set(&self, slot: usize, word: usize, value: u32) {
        self.page.set(slot, word, value);
    }
    pub fn command(&mut self, slot: usize, command: u32, ip: u32, port: u16, name: &str) {
        self.command_for(slot, 7, command, ip, port, name);
    }
    pub fn command_for(&mut self, slot: usize, owner: u32, command: u32, ip: u32, port: u16, name: &str) {
        let mut bytes = [0; 256];
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        self.page.write(0x1000 + slot * 512 + 64, &bytes);
        for (word, value) in [
            (page::COMMAND, command), (page::ADDRESS, ip), (page::PORT, port.into()), (page::TX_HEAD, 0), (page::RX_TAIL, 0),
            (page::SHUT, 0), (page::OWNER, owner), (page::COMMAND_SEQ, self.get(slot, page::COMMAND_SEQ).wrapping_add(1)),
        ] {
            self.set(slot, word, value);
        }
    }
    pub fn connect(&mut self, slot: usize, ip: u32, port: u16) {
        self.command(slot, page::CMD_CONNECT, ip, port, "");
    }
    /// Connect, and be connected.
    pub fn connected(&mut self, slot: usize, ip: u32) {
        self.connect(slot, ip, 80);
        self.step(4);
        assert_eq!(self.state(slot), page::OPEN, "slot {slot}: {}", self.get(slot, page::ERROR));
    }
    pub fn close(&mut self, slot: usize) {
        self.command(slot, page::CMD_CLOSE, 0, 0, "");
    }
    /// The slot's state, once its last command is taken.
    pub fn state(&self, slot: usize) -> u32 {
        if self.get(slot, page::COMMAND_SEQ) == self.get(slot, page::DONE_SEQ) { self.get(slot, page::STATE) } else { page::CONNECTING }
    }
    pub fn failed(&self, slot: usize) -> Option<u32> {
        (self.state(slot) == page::FAILED).then(|| self.get(slot, page::ERROR))
    }
    /// Queue bytes to send, as many as the ring takes.
    pub fn send(&mut self, slot: usize, bytes: &[u8]) -> usize {
        let taken = self.get(slot, page::COMMAND_SEQ) == self.get(slot, page::DONE_SEQ);
        let (head, tail) = (self.get(slot, page::TX_HEAD), if taken { self.get(slot, page::TX_TAIL) } else { 0 });
        let room = self.layout.tx - head.wrapping_sub(tail) as usize;
        let bytes = &bytes[..bytes.len().min(room)];
        for (at, byte) in bytes.iter().enumerate() {
            unsafe { *self.base.add(self.ring(slot) + (head as usize + at) % self.layout.tx) = *byte };
        }
        self.set(slot, page::TX_HEAD, head.wrapping_add(bytes.len() as u32));
        bytes.len()
    }
    /// Read what has arrived, up to so much.
    pub fn read(&mut self, slot: usize, most: usize) -> Vec<u8> {
        if self.get(slot, page::COMMAND_SEQ) != self.get(slot, page::DONE_SEQ) {
            return Vec::new();
        }
        let (head, tail) = (self.get(slot, page::RX_HEAD), self.get(slot, page::RX_TAIL));
        let bytes = (head.wrapping_sub(tail) as usize).min(most);
        assert!(bytes <= self.layout.rx, "more in the ring than it holds");
        let at = self.ring(slot) + self.layout.tx;
        let out = (0..bytes).map(|k| unsafe { *self.base.add(at + (tail as usize + k) % self.layout.rx) }).collect();
        self.set(slot, page::RX_TAIL, tail.wrapping_add(bytes as u32));
        out
    }
    pub fn say(&mut self, slot: usize, ip: u32, port: u16, name: &str, data: &[u8]) {
        let bytes = [&(7 + name.len() as u16 + data.len() as u16).to_le_bytes()[..], &ip.to_le_bytes(), &port.to_le_bytes(), &[name.len() as u8], name.as_bytes(), data].concat();
        assert_eq!(self.send(slot, &bytes), bytes.len());
    }
    pub fn hear(&mut self, slot: usize) -> Option<(u32, u16, Vec<u8>)> {
        let head = self.read(slot, 9);
        if head.is_empty() {
            return None;
        }
        let bytes = usize::from(u16::from_le_bytes([head[0], head[1]])) - 7;
        assert_eq!(head[8], 0);
        Some((u32::from_le_bytes(head[2..6].try_into().unwrap()), u16::from_le_bytes([head[6], head[7]]), self.read(slot, bytes)))
    }
}
/// Bytes that show it if one is missing or in the wrong place.
pub fn pattern(seed: usize, bytes: usize) -> Vec<u8> {
    (0..bytes).map(|at| ((at * 131 + at / 251 + seed * 17) % 251) as u8).collect()
}
