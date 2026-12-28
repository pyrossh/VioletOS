//! The phone's address on a Wi-Fi network: asking for one and keeping it (RFC 2131), and giving
//! the one there is to the other phone when this one is the network (`answer`).
use super::packet::{is_computer, u32_at};
use super::wifi::Address;

pub const SERVER_PORT: u16 = 67;
pub const CLIENT_PORT: u16 = 68;
/// Room for a message Radio writes.
pub const MESSAGE: usize = 308;
const OPTIONS: usize = 240;
const COOKIE: u32 = 0x6382_5363;

// What a message is for (option 53).
const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;
// The other options.
const NETWORK: u8 = 1;
const ROUTER: u8 = 3;
const NAMES: u8 = 6;
const EVERYBODY: u8 = 28;
const WANTED: u8 = 50;
const SECONDS: u8 = 51;
const KIND: u8 = 53;
const SERVER: u8 = 54;
const LIST: u8 = 55;
const LONGEST: u8 = 57;
const RENEW: u8 = 58;
const REBIND: u8 = 59;

/// The least time between two tries to keep an address.
const RENEW_AGAIN_MS: i64 = 60_000;
/// Requests for an offered address before looking for another.
const REQUESTS: u8 = 4;

/// An option's value in a message, if the message is one.
fn option(message: &[u8], wanted: u8) -> Option<&[u8]> {
    if message.len() < OPTIONS || u32_at(message, 236) != COOKIE {
        return None;
    }
    let mut rest = &message[OPTIONS..];
    loop {
        match rest {
            [0, more @ ..] => rest = more,
            [255, ..] | [] | [_] => return None,
            [kind, bytes, more @ ..] => {
                let (value, more) = more.split_at_checked(usize::from(*bytes))?;
                if *kind == wanted {
                    return Some(value);
                }
                rest = more;
            }
        }
    }
}
/// The address, or the number, an option holds; the first if it has more.
fn number(message: &[u8], wanted: u8) -> Option<u32> {
    option(message, wanted).filter(|value| value.len() >= 4).map(|value| u32_at(value, 0))
}
fn kind(message: &[u8]) -> Option<u8> {
    option(message, KIND)?.first().copied()
}
/// Write options after a message's fixed part, and end it.
fn finish(out: &mut [u8; MESSAGE], options: &[(u8, &[u8])]) {
    out[236..OPTIONS].copy_from_slice(&COOKIE.to_be_bytes());
    let mut at = OPTIONS;
    for (kind, value) in options.iter().filter(|(_, value)| !value.is_empty()) {
        out[at..at + 2].copy_from_slice(&[*kind, value.len() as u8]);
        out[at + 2..at + 2 + value.len()].copy_from_slice(value);
        at += 2 + value.len();
    }
    out[at] = 255;
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Lease {
    pub address: Address,
    /// The network's resolvers; 0: none.
    pub names: [u32; 2],
    server: u32,
    /// Until when it is good, and from when on the phone asks to keep it: first who gave it,
    /// then anybody.
    end: i64,
    renew: i64,
    rebind: i64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    Off,
    /// Asked everybody for an address.
    Looking,
    /// Asked for this one, of this server.
    Asking { ip: u32, server: u32 },
    Kept,
}

pub struct Client {
    state: State,
    pub lease: Option<Lease>,
    /// The present exchange, and when it began.
    number: u32,
    since: i64,
    tries: u8,
    next: i64,
}

impl Client {
    pub const fn new() -> Self {
        Self { state: State::Off, lease: None, number: 0, since: 0, tries: 0, next: 0 }
    }
    pub fn stop(&mut self) {
        *self = Self::new();
    }
    pub fn start(&mut self, now: i64, number: u32) {
        *self = Self { state: State::Looking, lease: None, number, since: now, tries: 0, next: now };
    }

    /// The message to send now, if there is one, and whom to: 0 for everybody. `fresh` numbers
    /// another exchange, if one begins; without one it is the next number, for the network hears
    /// it anyway.
    pub fn poll(&mut self, mac: [u8; 6], now: i64, fresh: impl Fn() -> Option<u32>, out: &mut [u8; MESSAGE]) -> Option<u32> {
        let next = self.number.wrapping_add(1);
        if self.state == State::Off {
            return None;
        }
        if self.state == State::Kept {
            match self.lease {
                Some(lease) if now < lease.end => {}
                _ => self.start(now, fresh().unwrap_or(next)),
            }
        }
        if now < self.next {
            return None;
        }
        if matches!(self.state, State::Asking { .. }) && self.tries >= REQUESTS {
            self.start(now, fresh().unwrap_or(next));
        }
        self.tries = self.tries.saturating_add(1);
        self.next = now + (500 << self.tries.min(7)).min(60_000);
        out.fill(0);
        out[..3].copy_from_slice(&[1, 1, 6]);
        out[4..8].copy_from_slice(&self.number.to_be_bytes());
        let mut to = 0;
        let (kind, wanted, server) = match (self.state, self.lease) {
            (State::Asking { ip, server }, _) => (REQUEST, ip.to_be_bytes(), server.to_be_bytes()),
            (State::Kept, Some(lease)) => {
                // Half of what is left of the time, each time.
                let (until, whom) = if now < lease.rebind { (lease.rebind, lease.server) } else { (lease.end, 0) };
                self.next = now + ((until - now) / 2).max(RENEW_AGAIN_MS).min(lease.end - now);
                to = whom;
                out[12..16].copy_from_slice(&lease.address.ip.to_be_bytes());
                (REQUEST, [0; 4], [0; 4])
            }
            _ => (DISCOVER, [0; 4], [0; 4]),
        };
        let seconds = ((now - self.since) / 1000).min(0xffff) as u16;
        out[8..10].copy_from_slice(&seconds.to_be_bytes());
        out[28..34].copy_from_slice(&mac);
        let asked: (&[u8], &[u8]) = if matches!(self.state, State::Asking { .. }) { (&wanted, &server) } else { (&[], &[]) };
        let list = [NETWORK, ROUTER, EVERYBODY, NAMES];
        finish(out, &[(KIND, &[kind]), (WANTED, asked.0), (SERVER, asked.1), (LONGEST, &1500u16.to_be_bytes()), (LIST, &list)]);
        Some(to)
    }

    /// An answer. True: the phone has its address since now.
    pub fn take(&mut self, message: &[u8], mac: [u8; 6], now: i64) -> bool {
        let mine = message.len() >= OPTIONS && message[..3] == [2, 1, 6] && u32_at(message, 4) == self.number && message[28..34] == mac;
        let Some(kind) = kind(message).filter(|_| mine) else { return false };
        let server = number(message, SERVER).unwrap_or(0);
        let ip = u32_at(message, 16);
        match (self.state, kind) {
            (State::Looking, OFFER) if is_computer(ip) && server != 0 => {
                (self.state, self.tries, self.next) = (State::Asking { ip, server }, 0, now);
                false
            }
            (State::Asking { ip: asked, server: whom }, ACK) if ip == asked && (server == whom || server == 0) => {
                self.keep(message, ip, whom, now);
                true
            }
            (State::Kept, ACK) if self.lease.is_some_and(|lease| lease.address.ip == ip) => {
                let before = self.lease.map_or(0, |lease| lease.server);
                self.keep(message, ip, if server != 0 { server } else { before }, now);
                false
            }
            // Not that one, or not any more.
            (State::Asking { .. } | State::Kept, NAK) => {
                self.start(now, self.number.wrapping_add(1));
                false
            }
            _ => false,
        }
    }
    fn keep(&mut self, message: &[u8], ip: u32, server: u32, now: i64) {
        let time = |option, usual: i64| number(message, option).map_or(usual, |seconds| i64::from(seconds) * 1000);
        let all = time(SECONDS, 3_600_000).max(RENEW_AGAIN_MS);
        let rebind = time(REBIND, all / 8 * 7).min(all);
        let renew = time(RENEW, all / 2).min(rebind);
        let mask = number(message, NETWORK).unwrap_or(0xffff_ff00);
        let names = option(message, NAMES).unwrap_or(&[]);
        let name = |place: usize| names.get(place * 4..place * 4 + 4).map_or(0, |bytes| u32_at(bytes, 0));
        self.lease = Some(Lease {
            address: Address { ip, network: mask.leading_ones() as u8, router: number(message, ROUTER).unwrap_or(0) },
            names: [name(0), name(1)],
            server,
            end: now + all,
            renew: now + renew,
            rebind: now + rebind,
        });
        (self.state, self.since, self.tries, self.next) = (State::Kept, now, 0, now + renew);
    }
}

/// The phone as the network: its own address, the one it gives, and the bits both have in common.
pub const HOST: Address = Address { ip: 0xc0a8_4d01, network: 24, router: 0 };
pub const GUEST: u32 = 0xc0a8_4d02;

/// Answer the other phone's question for an address with the one lease there is. It names no
/// router and no resolver: that phone keeps its own way to the Internet. None: no answer. True:
/// it has the address now.
pub fn answer(question: &[u8], out: &mut [u8; MESSAGE]) -> Option<bool> {
    let kind = kind(question)?;
    if question[..3] != [1, 1, 6] || !matches!(kind, DISCOVER | REQUEST) {
        return None;
    }
    out.fill(0);
    out[..3].copy_from_slice(&[2, 1, 6]);
    out[4..8].copy_from_slice(&question[4..8]);
    out[10..12].copy_from_slice(&question[10..12]);
    out[16..20].copy_from_slice(&GUEST.to_be_bytes());
    out[20..24].copy_from_slice(&HOST.ip.to_be_bytes());
    out[28..44].copy_from_slice(&question[28..44]);
    let given = kind == REQUEST;
    finish(out, &[
        (KIND, &[if given { ACK } else { OFFER }]),
        (SERVER, &HOST.ip.to_be_bytes()),
        (SECONDS, &86_400u32.to_be_bytes()),
        (NETWORK, &0xffff_ff00u32.to_be_bytes()),
    ]);
    Some(given)
}

/// A message of a client to a server, or the other way: what the VPN lets pass (tunnel.rs).
pub fn is_message(bytes: &[u8], from_client: bool) -> bool {
    bytes.len() >= OPTIONS && bytes[0] == if from_client { 1 } else { 2 } && u32_at(bytes, 236) == COOKIE
}
