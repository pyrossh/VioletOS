//! The system VPN's way through Radio. The VPN app (runtime/open/vpn_mailbox.rs) has the keys:
//! Radio gives it every packet of the phone's to encrypt, and sends what it encrypted to the
//! VPN's server, and the other way round, over two mailboxes in page 0 of the sockets' pages.
//!
//! While a VPN is wanted nothing else may leave the phone. `protected` is asked before anything
//! is sent on another way, and `allows` looks at every Wi-Fi frame once more below that: only
//! ARP, DHCP and the VPN's own datagrams pass. That holds from the moment the app writes that it
//! wants a VPN, when the app or Radio dies, and until the app says itself that it is over.
use super::dhcp;
use super::names::{Answer, Names, Want, RADIO};
use super::packet::{is_computer, u16_at, u32_at};
use super::page::Page;
use smoltcp::wire::IpAddress;

const MAGIC: u32 = 0x3150_4e56;
/// The longest packet in a mailbox.
pub const MAILBOX: usize = 1536;

// Page 0, in bytes. Each word is written by one side, a serial after what it stands for.
const SIGNATURE: usize = 0x40;
const COMMAND: usize = 0x44;
const COMMAND_DONE: usize = 0x48;
const MODE: usize = 0x4c;
const STATUS: usize = 0x50;
const LOCAL: usize = 0x54;
const PEER: usize = 0x58;
const NAMES: usize = 0x5c;
const PORT: usize = 0x60;
const MTU: usize = 0x64;
/// Radio's mailbox to the app: serial, serial taken, what it is, how long. Then the app's.
const OUT: [usize; 4] = [0x68, 0x6c, 0x70, 0x74];
const IN: [usize; 4] = [0x78, 0x7c, 0x80, 0x84];
/// Which app has the VPN, and a number it changes while it lives.
const CLAIM: usize = 0x88;
const HEARTBEAT: usize = 0x8c;
/// A name the app wants the address of before the VPN is there.
const ASKED: usize = 0x90;
const ANSWERED: usize = 0x94;
const ASKED_BY: usize = 0x98;
const NAME_BYTES: usize = 0x9c;
const NAME_ADDRESS: usize = 0xa0;
const OUT_BYTES: usize = 0x100;
const IN_BYTES: usize = 0x700;
const NAME: usize = 0xd00;
const LONGEST_NAME: usize = 253;
const _: () = assert!(OUT_BYTES + MAILBOX <= IN_BYTES && IN_BYTES + MAILBOX <= NAME && NAME + LONGEST_NAME <= 0x1000);

// Modes: what the app wants.
const START: u32 = 1;
const STOP: u32 = 2;
/// No VPN, and nothing else either.
const LOCK: u32 = 3;
// What there is.
const OFF: u32 = 0;
const LOCKED: u32 = 1;
const ACTIVE: u32 = 2;
const FAILED: u32 = 3;
/// Radio began again, or the app went or is another: the VPN has to be set up anew.
const REVOKED: u32 = 4;

/// A packet of the phone's own, or an encrypted one.
pub const PLAIN: u32 = 1;
pub const ENCRYPTED: u32 = 2;
/// For how long the app may be silent.
const SILENT_MS: i64 = 10_000;

#[derive(Clone, Copy)]
pub struct Config {
    /// The phone's address in the VPN, the server's on the Internet, the VPN's resolver.
    pub local: u32,
    pub peer: u32,
    pub names: u32,
    pub port: u16,
    pub mtu: u16,
}
/// The phone's end on the Wi-Fi network.
#[derive(Clone, Copy, PartialEq)]
pub struct Outer {
    pub ip: u32,
    pub port: u16,
}
pub struct Tunnel {
    /// None: this board has no VPN.
    page: Option<Page>,
    begun: bool,
    locked: bool,
    config: Option<Config>,
    pub outer: Option<Outer>,
    claim: u32,
    heartbeat: u32,
    heard: i64,
    /// Counts what makes every connection's way another one.
    pub epoch: u32,
}

fn real(ip: u32) -> bool {
    // The runtime's stand-ins for names (198.18.0.0/15) are nobody's addresses.
    is_computer(ip) && ip & 0xfffe_0000 != 0xc612_0000
}
/// A whole IPv4 packet, nothing after it.
fn is_ipv4(packet: &[u8]) -> bool {
    packet.len() >= 20 && packet[0] >> 4 == 4 && packet[0] & 15 >= 5 && usize::from(packet[0] & 15) * 4 <= packet.len()
        && usize::from(u16_at(packet, 2)) == packet.len()
}
fn is_wireguard(packet: &[u8], mtu: u16) -> bool {
    match packet {
        [1, 0, 0, 0, ..] => packet.len() == 148,
        [2, 0, 0, 0, ..] => packet.len() == 92,
        [3, 0, 0, 0, ..] => packet.len() == 64,
        [4, 0, 0, 0, ..] => (32..=usize::from(mtu) + 48).contains(&packet.len()),
        _ => false,
    }
}

impl Tunnel {
    pub const fn new(page: Option<Page>) -> Self {
        Self { page, begun: false, locked: false, config: None, outer: None, claim: 0, heartbeat: 0, heard: 0, epoch: 0 }
    }
    fn get(&self, at: usize) -> u32 {
        self.page.map_or(0, |page| page.at(at).load(core::sync::atomic::Ordering::Acquire))
    }
    fn set(&self, at: usize, value: u32) {
        if let Some(page) = self.page {
            page.at(at).store(value, core::sync::atomic::Ordering::Release);
        }
    }
    fn settled(&self) -> bool {
        self.get(COMMAND) == self.get(COMMAND_DONE)
    }
    fn running(&self) -> bool {
        self.active() && self.get(MODE) == START && self.settled()
    }

    /// Nothing may leave the phone but through the VPN. The page says so also before the first
    /// `poll` of a Radio that began again; and while a command waits, unless it is to stop.
    pub fn protected(&self) -> bool {
        if self.page.is_none() {
            return false;
        }
        let mode = self.get(MODE);
        // The app writes the mode before the command's serial: it counts from there on.
        self.locked || self.get(STATUS) != OFF || matches!(mode, START | LOCK) || !self.settled() && mode != STOP
    }
    /// Packets go through the VPN.
    pub fn active(&self) -> bool {
        self.outer.is_some() && self.begun && self.get(STATUS) == ACTIVE
    }
    pub fn config(&self) -> Option<Config> {
        self.config.filter(|_| self.active())
    }

    /// Whether a Wi-Fi frame may pass: the second look, below everything that chooses a way.
    pub fn allows(&self, frame: &[u8], outgoing: bool) -> bool {
        if !self.protected() {
            return true;
        }
        if frame.len() < 14 {
            return false;
        }
        let packet = &frame[14..];
        match u16_at(frame, 12) {
            0x0806 => return packet.len() >= 28 && packet[..6] == [0, 1, 8, 0, 6, 4] && matches!(u16_at(packet, 6), 1 | 2),
            0x0800 if packet.len() >= 28 => {}
            _ => return false,
        }
        // Ethernet may add bytes at the end. No options, no pieces, nothing but UDP.
        let whole = usize::from(u16_at(packet, 2));
        let plain = packet[0] == 0x45 && packet[9] == 17 && u16_at(packet, 6) & 0x3fff == 0;
        let Some(udp) = packet.get(20..whole).filter(|udp| plain && udp.len() >= 8) else { return false };
        if usize::from(u16_at(udp, 4)) != udp.len() {
            return false;
        }
        let (from, to, data) = (u16_at(udp, 0), u16_at(udp, 2), &udp[8..]);
        let (client, server) = if outgoing { (from, to) } else { (to, from) };
        if client == dhcp::CLIENT_PORT && server == dhcp::SERVER_PORT {
            // A real DHCP message, not just any datagram to its port.
            return dhcp::is_message(data, outgoing);
        }
        let (Some(outer), Some(config), true) = (self.outer, self.config, self.running()) else { return false };
        let ends = (u32_at(packet, 12), u32_at(packet, 16));
        let (own, peer) = if outgoing { ends } else { (ends.1, ends.0) };
        own == outer.ip && client == outer.port && peer == config.peer && server == config.port && is_wireguard(data, config.mtu)
    }

    /// The app has taken the last packet.
    pub fn is_empty(&self) -> bool {
        self.get(OUT[0]) == self.get(OUT[1])
    }
    /// Give the app a packet.
    pub fn give(&self, kind: u32, packet: &[u8]) -> bool {
        let fits = match (kind, self.config) {
            (PLAIN, Some(config)) => is_ipv4(packet) && packet.len() <= usize::from(config.mtu) && u32_at(packet, 12) == config.local,
            (_, Some(config)) => is_wireguard(packet, config.mtu),
            _ => false,
        };
        let (Some(page), true) = (self.page, fits && packet.len() <= MAILBOX && self.running() && self.is_empty()) else { return false };
        page.write(OUT_BYTES, packet);
        self.set(OUT[2], kind);
        self.set(OUT[3], packet.len() as u32);
        self.set(OUT[0], self.get(OUT[0]).wrapping_add(1));
        true
    }
    /// The app's next packet: what it is, and how long.
    pub fn take(&mut self, now: i64, to: &mut [u8; MAILBOX]) -> Option<(u32, usize)> {
        self.watch(now);
        let (Some(page), Some(config), true) = (self.page, self.config, self.running()) else { return None };
        let serial = self.get(IN[0]);
        if serial == self.get(IN[1]) {
            return None;
        }
        let (kind, bytes) = (self.get(IN[2]), self.get(IN[3]) as usize);
        let good = (1..=MAILBOX).contains(&bytes);
        if good {
            // Copied before it is acknowledged: the app may write the next one then.
            page.read(IN_BYTES, &mut to[..bytes]);
        }
        self.set(IN[1], serial);
        let packet = to.get(..bytes)?;
        let fits = match kind {
            ENCRYPTED => is_wireguard(packet, config.mtu),
            PLAIN => is_ipv4(packet) && bytes <= usize::from(config.mtu) && u32_at(packet, 16) == config.local,
            _ => false,
        };
        (good && fits).then_some((kind, bytes))
    }
    /// Forget what is in either mailbox, so that nothing old waits there.
    fn empty(&self) {
        self.set(OUT[0], self.get(OUT[1]));
        self.set(IN[1], self.get(IN[0]));
    }

    /// Take the app's commands and follow the Wi-Fi network. `wifi`: the phone's address on it,
    /// while sockets go that way; `online`: there is some network. `port` gives a free port, if it can now.
    pub fn poll(&mut self, wifi: Option<u32>, online: bool, now: i64, port: impl FnOnce() -> Option<u16>) {
        if self.page.is_none() {
            return;
        }
        if !self.begun {
            self.begun = true;
            if self.protected() {
                // Another Radio had it. The app has to begin again, and until then nothing goes.
                self.locked = true;
                self.set(STATUS, REVOKED);
                self.epoch += 1;
            }
            self.set(SIGNATURE, MAGIC);
        }
        let serial = self.get(COMMAND);
        if serial != self.get(COMMAND_DONE) {
            self.command(wifi, online, now, port);
            self.set(COMMAND_DONE, serial);
        } else {
            if !self.locked && self.protected() {
                self.locked = true;
                self.set(STATUS, LOCKED);
                self.epoch += 1;
            }
            if self.locked {
                self.watch(now);
                self.follow(wifi, online, port);
            }
        }
        if self.locked && !self.active() {
            self.empty();
        }
    }
    fn command(&mut self, wifi: Option<u32>, online: bool, now: i64, port: impl FnOnce() -> Option<u16>) {
        (self.locked, self.config, self.outer) = (true, None, None);
        self.epoch += 1;
        // The app reads and writes no packet until the command is done.
        self.empty();
        match self.get(MODE) {
            STOP => {
                self.locked = false;
                self.set(STATUS, OFF);
            }
            LOCK => self.set(STATUS, LOCKED),
            START => {
                let (local, peer, names) = (self.get(LOCAL), self.get(PEER), self.get(NAMES));
                let (port_, mtu) = (self.get(PORT), self.get(MTU));
                let good = [local, peer, names].into_iter().all(real) && local != peer && (1..=0xffff).contains(&port_)
                    && (1280..=1420).contains(&mtu) && self.get(CLAIM) != 0;
                self.set(STATUS, if good { LOCKED } else { FAILED });
                if good {
                    self.config = Some(Config { local, peer, names, port: port_ as u16, mtu: mtu as u16 });
                    (self.claim, self.heartbeat, self.heard) = (self.get(CLAIM), self.get(HEARTBEAT), now);
                    self.follow(wifi, online, port);
                }
            }
            _ => self.set(STATUS, FAILED),
        }
    }
    /// The VPN goes over Wi-Fi, from the address the phone has there.
    fn follow(&mut self, wifi: Option<u32>, online: bool, port: impl FnOnce() -> Option<u16>) {
        let Some(config) = self.config else { return };
        if self.outer.is_some_and(|outer| Some(outer.ip) != wifi) {
            self.outer = None;
            self.set(STATUS, LOCKED);
            self.empty();
            self.epoch += 1;
        }
        match wifi {
            Some(ip) if self.outer.is_none() && ip != config.local => {
                // Without a port it stays locked, and the next pass asks again.
                let Some(port) = port() else { return };
                self.outer = Some(Outer { ip, port });
                self.set(STATUS, ACTIVE);
                self.epoch += 1;
            }
            None if !online => self.set(STATUS, LOCKED),
            _ if self.outer.is_none() => self.set(STATUS, FAILED),
            _ => {}
        }
    }
    /// The app that has the VPN is still the same, and lives.
    fn watch(&mut self, now: i64) {
        if self.config.is_none() || !self.settled() {
            return;
        }
        let heartbeat = self.get(HEARTBEAT);
        if heartbeat != self.heartbeat {
            (self.heartbeat, self.heard) = (heartbeat, now);
        }
        if self.get(MODE) == START && self.get(CLAIM) == self.claim && now - self.heard < SILENT_MS {
            return;
        }
        (self.config, self.outer) = (None, None);
        self.set(STATUS, REVOKED);
        self.empty();
        self.epoch += 1;
    }

    /// Resolve the name of the VPN's server for the app: the runtime's resolver gives stand-ins.
    /// Only before the VPN is there, over ordinary Wi-Fi: no name is asked for past a VPN.
    pub fn resolve(&self, over_wifi: bool, names: &mut Names, now: i64) {
        let (Some(page), serial) = (self.page, self.get(ASKED)) else { return };
        if serial == self.get(ANSWERED) {
            return;
        }
        let (claim, bytes) = (self.get(ASKED_BY), self.get(NAME_BYTES) as usize);
        let allowed = over_wifi && claim != 0 && claim == self.get(CLAIM) && !self.protected() && self.settled();
        let mut name = [0; LONGEST_NAME];
        let answer = match name.get_mut(..bytes).filter(|_| allowed && bytes != 0) {
            // The bridge checked the name; it may have changed since.
            Some(name) => {
                page.read(NAME, name);
                let good = name.iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'));
                if good { names.ask(name, Want::Four, RADIO, now) } else { Answer::Never }
            }
            None => Answer::Never,
        };
        let ip = match answer {
            Answer::Wait => return,
            Answer::Address(IpAddress::Ipv4(ip)) if real(ip.to_bits()) => ip.to_bits(),
            _ => 0,
        };
        self.set(NAME_ADDRESS, ip);
        self.set(ANSWERED, serial);
    }
}
