//! The resolver: names for addresses, asked of the network's servers over UDP.
//!
//! Who needs an address asks for it again on each pass until there is one, or until it is clear
//! that there will be none. A question goes on by itself meanwhile, also when nobody waits for it
//! any more, and counts against the app that began it: an app cannot fill the table with names
//! nobody answers for.
use smoltcp::wire::{DnsFlags, DnsPacket, DnsQueryType, DnsRcode, DnsRecord, DnsRecordData, IpAddress};

/// Questions and answers there is room for: an app's questions (`EACH`), all apps' together
/// (`APPS`), the runtime's own (`EACH`), and what is left for Radio.
pub const NAMES: usize = 44;
pub const EACH: usize = 3;
pub const APPS: usize = 36;
const _: () = assert!(NAMES >= APPS + EACH + 4);
/// Radio itself, as who asks. 0 is the runtime, the rest are apps.
pub const RADIO: u32 = u32::MAX;
pub const LONGEST: usize = 253;
pub const SERVER_PORT: u16 = 53;
/// How long each try waits for its answer; the servers take turns.
const TRIES_MS: [i64; 6] = [1_000, 1_000, 2_000, 2_000, 3_000, 3_000];
/// How long an answer counts: as long as it says, within these.
const KEPT_S: core::ops::RangeInclusive<u32> = 5..=86_400;
/// For how long a name without an address is not asked for again.
const FAILED_MS: i64 = 1_000;
const QUERY: usize = 12 + LONGEST + 2 + 4;

/// Which addresses are of use.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Want {
    Four,
    Six,
    /// An IPv4 one if there is no other.
    SixThenFour,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Answer {
    Address(IpAddress),
    /// Not yet: ask again.
    Wait,
    Never,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Free,
    Asking { six: bool, number: u16, port: u16, tries: u8, next: i64 },
    Known { address: IpAddress, until: i64 },
    Failed { until: i64 },
}
#[derive(Clone, Copy)]
struct Entry {
    name: [u8; LONGEST],
    bytes: u8,
    want: Want,
    owner: u32,
    state: State,
}
impl Entry {
    fn name(&self) -> &[u8] {
        &self.name[..usize::from(self.bytes)]
    }
}

pub struct Names([Entry; NAMES]);

/// The question for a name's addresses, in a packet of its own.
fn question(name: &[u8], six: bool, number: u16, out: &mut [u8; QUERY]) -> Option<usize> {
    out[..12].fill(0);
    out[..2].copy_from_slice(&number.to_be_bytes());
    // The server is to find out itself; and there is one question.
    (out[2], out[5]) = (1, 1);
    let mut at = 12;
    for label in name.split(|byte| *byte == b'.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        out[at] = label.len() as u8;
        out[at + 1..at + 1 + label.len()].copy_from_slice(label);
        at += 1 + label.len();
    }
    let kind = u16::from(if six { DnsQueryType::Aaaa } else { DnsQueryType::A });
    out[at] = 0;
    out[at + 1..at + 3].copy_from_slice(&kind.to_be_bytes());
    out[at + 3..at + 5].copy_from_slice(&[0, 1]);
    Some(at + 5)
}

/// What a server says.
enum Said {
    Address(IpAddress, u32),
    /// The name has none of this kind, or is no name at all.
    None { name: bool },
    /// It cannot tell.
    Unable,
}
/// An answer to a question of so many bytes. None: it is not one.
fn read(message: &[u8], asked: &[u8], six: bool) -> Option<Said> {
    let packet = DnsPacket::new_checked(message).ok()?;
    if !packet.flags().contains(DnsFlags::RESPONSE) || packet.transaction_id() != u16::from_be_bytes([asked[0], asked[1]]) {
        return None;
    }
    // The server repeats the question; some write its letters another way.
    if packet.question_count() != 1 || !message.get(12..asked.len())?.eq_ignore_ascii_case(&asked[12..]) {
        return None;
    }
    match packet.rcode() {
        DnsRcode::NoError => {}
        DnsRcode::NXDomain => return Some(Said::None { name: false }),
        _ => return Some(Said::Unable),
    }
    let mut rest = &message[asked.len()..];
    for _ in 0..packet.answer_record_count() {
        let Ok((more, record)) = DnsRecord::parse(rest) else { break };
        match record.data {
            DnsRecordData::A(address) if !six => return Some(Said::Address(address.into(), record.ttl)),
            DnsRecordData::Aaaa(address) if six => return Some(Said::Address(address.into(), record.ttl)),
            _ => rest = more,
        }
    }
    Some(Said::None { name: true })
}

impl Names {
    pub const fn new() -> Self {
        Self([Entry { name: [0; LONGEST], bytes: 0, want: Want::Four, owner: 0, state: State::Free }; NAMES])
    }
    /// Another network: none of this is true there.
    pub fn forget(&mut self) {
        self.0.iter_mut().for_each(|entry| entry.state = State::Free);
    }

    /// The address of a name, for `owner`.
    pub fn ask(&mut self, name: &[u8], want: Want, owner: u32, now: i64) -> Answer {
        let name = name.strip_suffix(b".").unwrap_or(name);
        if name.is_empty() || name.len() > LONGEST || question(name, false, 0, &mut [0; QUERY]).is_none() {
            return Answer::Never;
        }
        let same = |entry: &Entry| entry.state != State::Free && entry.want == want && entry.name().eq_ignore_ascii_case(name);
        match self.0.iter().find(|entry| same(entry)).map(|entry| entry.state) {
            Some(State::Known { address, until }) if now < until => return Answer::Address(address),
            Some(State::Failed { until }) if now < until => return Answer::Never,
            Some(State::Asking { .. }) => return Answer::Wait,
            _ => {}
        }
        let asking = |entry: &&Entry| matches!(entry.state, State::Asking { .. });
        let mine = self.0.iter().filter(asking).filter(|entry| entry.owner == owner).count();
        let apps = self.0.iter().filter(asking).filter(|entry| !matches!(entry.owner, 0 | RADIO)).count();
        if owner != RADIO && mine >= EACH || !matches!(owner, 0 | RADIO) && apps >= APPS {
            return Answer::Wait;
        }
        // In the place of what was known of it (a name has one place), or else of what was over first.
        let over = |entry: &Entry| match entry.state {
            _ if same(entry) => Some(i64::MIN),
            State::Free => Some(i64::MIN + 1),
            State::Known { until, .. } | State::Failed { until } => Some(until),
            State::Asking { .. } => None,
        };
        let place = self.0.iter_mut().filter(|entry| over(entry).is_some()).min_by_key(|entry| over(entry));
        if let Some(entry) = place {
            entry.name[..name.len()].copy_from_slice(name);
            (entry.bytes, entry.want, entry.owner) = (name.len() as u8, want, owner);
            entry.state = State::Asking { six: want != Want::Four, number: 0, port: 0, tries: 0, next: now };
        }
        Answer::Wait
    }

    /// Ask, and ask again. `fresh` gives a number and a port nobody can guess, if there are
    /// any now: without them a try passes in silence. `send` takes a question to a server from
    /// this port.
    pub fn poll(&mut self, servers: [Option<IpAddress>; 2], now: i64, mut fresh: impl FnMut() -> Option<(u16, u16)>, mut send: impl FnMut(IpAddress, u16, &[u8])) {
        let count = servers.iter().flatten().count();
        for entry in &mut self.0 {
            let State::Asking { six, number, port, tries, next } = &mut entry.state else { continue };
            if now < *next {
                continue;
            }
            let wait = TRIES_MS.get(usize::from(*tries));
            let server = servers.iter().flatten().nth(usize::from(*tries) % count.max(1));
            let (Some(wait), Some(server)) = (wait, server) else {
                entry.state = State::Failed { until: now + FAILED_MS };
                continue;
            };
            if *tries == 0 || *port == 0 {
                (*number, *port) = fresh().unwrap_or((0, 0));
            }
            (*tries, *next) = (*tries + 1, now + wait);
            let (six, number, port) = (*six, *number, *port);
            let mut out = [0; QUERY];
            if let Some(bytes) = question(entry.name(), six, number, &mut out).filter(|_| port != 0) {
                send(*server, port, &out[..bytes]);
            }
        }
    }
    /// A datagram from a server's port to this one. True: it was for the resolver.
    pub fn take(&mut self, servers: [Option<IpAddress>; 2], from: IpAddress, port: u16, message: &[u8], now: i64) -> bool {
        let to = |entry: &&mut Entry| matches!(entry.state, State::Asking { port: own @ 1.., tries: 1.., .. } if own == port);
        let Some(entry) = self.0.iter_mut().find(to).filter(|_| servers.contains(&Some(from))) else { return false };
        let State::Asking { six, number, port, tries, .. } = entry.state else { return false };
        let mut asked = [0; QUERY];
        let Some(bytes) = question(entry.name(), six, number, &mut asked) else { return false };
        entry.state = match read(message, &asked[..bytes], six) {
            None => entry.state,
            Some(Said::Address(address, seconds)) => {
                let seconds = seconds.clamp(*KEPT_S.start(), *KEPT_S.end());
                State::Known { address, until: now + i64::from(seconds) * 1000 }
            }
            Some(Said::None { name: true }) if six && entry.want == Want::SixThenFour => {
                State::Asking { six: false, number, port, tries: 0, next: now }
            }
            Some(Said::None { .. }) => State::Failed { until: now + FAILED_MS },
            // The other one may know.
            Some(Said::Unable) => State::Asking { six, number, port, tries, next: now },
        };
        true
    }
}

/// A name that is an address in one of the forms resolvers read as one: "10.0.0.9", "167772169",
/// "0x0a000009", "10.9". The runtime never sends one (names.rs there), and it is not asked for:
/// whoever checked the name did not check that address.
pub fn is_number(name: &[u8]) -> bool {
    let name = name.strip_suffix(b".").unwrap_or(name);
    let digits = |part: &[u8]| match part {
        [b'0', b'x' | b'X', hex @ ..] => !hex.is_empty() && hex.iter().all(u8::is_ascii_hexdigit),
        part => !part.is_empty() && part.iter().all(u8::is_ascii_digit),
    };
    name.contains(&b':') || name.split(|byte| *byte == b'.').all(digits)
}
