//! How long packets take: until the hardware is done with one, and until the next one arrives. It
//! is said now and then, and shows over USB as long as nothing else happens.
use super::super::{machine, text::Text};

#[derive(Clone, Copy, Default)]
struct Times {
    last: u32,
    most: u32,
}
impl Times {
    fn add(&mut self, us: u32) {
        *self = Times { last: us, most: self.most.max(us) };
    }
}
/// A part of a TCP connection: where it begins, how long it is, and the other side's port.
/// Nothing is 0 bytes at port 0.
#[derive(Clone, Copy, PartialEq)]
struct Segment {
    at: u32,
    bytes: u16,
    port: u16,
    there: bool,
}
/// The last ones that went one way, and how many of all came again.
struct Segments {
    last: [Segment; 16],
    next: usize,
    again: u32,
}
impl Segments {
    const NONE: Self = Segments { last: [Segment { at: 0, bytes: 0, port: 0, there: false }; 16], next: 0, again: 0 };
    /// The port of what this packet has, if it has any.
    fn add(&mut self, packet: &[u8], sent: bool) -> Option<u16> {
        let (protocol, body) = match packet.first()? >> 4 {
            4 => (*packet.get(9)?, packet.get((packet[0] & 15) as usize * 4..)?),
            6 if packet.get(6)? == &44 => (*packet.get(40)?, packet.get(48..)?),
            6 => (packet[6], packet.get(40..)?),
            _ => return None,
        };
        let number = |at: usize| Some(u16::from_be_bytes([*body.get(at)?, *body.get(at + 1)?]));
        let port = number(if sent { 2 } else { 0 })?;
        match protocol {
            6 if body.len() >= 20 => {
                let bytes = body.len().checked_sub((body[12] >> 4) as usize * 4).filter(|_| body[12] >> 4 >= 5)?;
                let segment = Segment { at: (number(4)? as u32) << 16 | number(6)? as u32, bytes: bytes as u16, port, there: true };
                // One without bytes counts only if it begins or ends the connection.
                if bytes == 0 && body[13] & 3 == 0 {
                } else if self.last.contains(&segment) {
                    self.again += 1;
                } else {
                    self.last[self.next] = segment;
                    self.next = (self.next + 1) % self.last.len();
                }
                Some(port)
            }
            17 if body.len() >= 8 => Some(port),
            _ => None,
        }
    }
}

pub struct Delays {
    /// When the frame in each place of the ring was sent; 0: nothing is there.
    sent: [u64; 128],
    done: Times,
    /// The first packet nothing has come back for yet, and how many went since something came.
    waits: Option<u64>,
    since: u32,
    answered: Times,
    looked: Option<u64>,
    most_between: u64,
    segments: [Segments; 2],
    port: u16,
    said: u32,
}
/// What there is to say, and the numbers of it in one word.
pub type Said = (Text<47>, u64);

fn us(from: u64, to: u64) -> u32 {
    let (hz, ticks) = (machine::frequency().max(1), to.saturating_sub(from));
    u32::try_from(ticks / hz * 1_000_000 + ticks % hz * 1_000_000 / hz).unwrap_or(u32::MAX)
}
fn ms(us: u32) -> u32 {
    us.saturating_add(500) / 1000
}

impl Delays {
    /// All zeros.
    pub const NEW: Self = Delays {
        sent: [0; 128],
        done: Times { last: 0, most: 0 },
        waits: None,
        since: 0,
        answered: Times { last: 0, most: 0 },
        looked: None,
        most_between: 0,
        segments: [Segments::NONE; 2],
        port: 0,
        said: 0,
    };
    /// Something was said already.
    pub fn spoke(&self) -> bool {
        self.said != 0
    }
    /// Radio looks at the rings, or it does not since there is no connection.
    pub fn look(&mut self, ready: bool) {
        let now = ready.then(machine::ticks);
        if let (Some(before), Some(now)) = (self.looked, now) {
            self.most_between = self.most_between.max(now.saturating_sub(before));
        }
        self.looked = now;
    }
    pub fn sent(&mut self, place: usize, packet: Option<&[u8]>) {
        let now = machine::ticks();
        self.sent[place] = now;
        if let Some(packet) = packet {
            self.port = self.segments[0].add(packet, true).unwrap_or(self.port);
            self.since += 1;
            self.waits = self.waits.or(Some(now));
        }
    }
    /// The hardware is done with the frame at that place.
    pub fn done(&mut self, place: usize) {
        let sent = core::mem::take(&mut self.sent[place]);
        if sent != 0 {
            self.done.add(us(sent, machine::ticks()));
        }
    }
    /// The longest so far. If it got longer than that and is long, say so.
    pub fn longest(&self) -> u32 {
        self.done.most
    }
    pub fn slow(&mut self, before: u32) -> Option<Said> {
        (self.done.last >= 2000 && self.done.most > before).then(|| self.say(self.answered.last, self.since))
    }
    /// A packet arrived.
    pub fn received(&mut self, packet: &[u8]) -> Option<Said> {
        if let Some(port) = self.segments[1].add(packet, false).filter(|port| *port != 0) {
            self.port = port;
        }
        let from = self.waits.take()?;
        let (us, before) = (us(from, machine::ticks()), self.answered.most);
        self.answered.add(us);
        let since = core::mem::take(&mut self.since);
        let usual = ms(us) < 200 && self.done.last < 2000 && us <= before;
        if usual && self.said >= 8 && self.said % 64 != 0 {
            self.said = self.said.wrapping_add(1);
            return None;
        }
        Some(self.say(us, since))
    }
    fn say(&mut self, us_back: u32, since: u32) -> Said {
        self.said = self.said.wrapping_add(1);
        let (done, back, between) = (self.done.last, ms(us_back), ms(us(0, self.most_between)));
        let again = [self.segments[0].again, self.segments[1].again];
        let mut text = Text::EMPTY;
        let numbers: [(&[u8], u32); 7] = [
            (b"ipa: c=", done),
            (b"u r=", back),
            (b"m g=", between),
            (b"m n=", since),
            (b" rt=", again[0]),
            (b"/", again[1]),
            (b" p", self.port as u32),
        ];
        for (name, value) in numbers {
            text.add(name);
            text.add_number(value);
        }
        let half = |value: u32| value.min(0xffff) as u64;
        (text, half(done) << 48 | half(again[0]) << 32 | half(back) << 16 | half(between))
    }
}
