//! Packets between the programs on the phone's processors (QRTR). Each processor is a node, with
//! ports for its programs. Every node tells the others which services it has, and where.
use super::Address;

pub const KIND_DATA: u32 = 1;
pub const KIND_HELLO: u32 = 2;
pub const KIND_NEW_SERVICE: u32 = 4;
const KIND_SERVICE_GONE: u32 = 5;
/// The other side read what it was asked to confirm: more may go.
pub const KIND_GO_ON: u32 = 7;
const KIND_LOOKUP: u32 = 10;

/// This side, and the modem.
pub const HERE: u32 = 1;
pub const MODEM: u32 = 0;
/// The port of a node that hears of services. The older header has 16 bits for it.
pub const CONTROL: u32 = 0xffff_fffe;
fn is_control(port: u32) -> bool {
    matches!(port, CONTROL | 0xfffe)
}

/// What goes before a packet of so many bytes, and how many words the packet itself takes.
pub fn head(kind: u32, from: u32, to: Address, bytes: usize) -> ([u32; 8], usize) {
    ([1, kind, HERE, from, 0, bytes as u32, to.node, to.port], bytes.div_ceil(4))
}
fn word(bytes: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(4 * i..4 * i + 4)?.try_into().ok()?))
}

pub struct Packet<'p> {
    pub kind: u32,
    pub from: Address,
    pub port: u32,
    /// The other side wants to know when it is read.
    pub confirm: bool,
    pub body: &'p [u8],
}
impl<'p> Packet<'p> {
    /// There are two headers. This one's node is not looked at: the modem speaks to nobody else.
    pub fn read(all: &'p [u8]) -> Option<Self> {
        let [first, second, third, fourth] = [word(all, 0)?, word(all, 1)?, word(all, 2)?, word(all, 3)?];
        let half = |word: u32| (word & 0xffff, word >> 16);
        let (kind, from, port, confirm, bytes, begin) = match first {
            1 => {
                let from = Address { node: third, port: fourth };
                (second, from, word(all, 7)?, word(all, 4)? != 0, word(all, 5)?, 32)
            }
            _ if first & 0xff == 3 => {
                let (node, port) = half(third);
                (first >> 8 & 0xff, Address { node, port }, half(fourth).1, first >> 16 & 1 != 0, second, 16 + (first >> 24) as usize)
            }
            _ => return None,
        };
        if begin % 4 != 0 {
            return None;
        }
        Some(Packet { kind, from, port, confirm, body: all.get(begin..)?.get(..bytes as usize)? })
    }
    /// What it says of services, if it does.
    pub fn news(&self) -> Option<News> {
        let to_all = is_control(self.port) || self.port == 0xffff;
        if self.body.len() != 20 || !is_control(self.from.port) || !to_all || word(self.body, 0) != Some(self.kind) {
            return None;
        }
        let [service, instance, node, port] = [1, 2, 3, 4].map(|i| word(self.body, i).unwrap_or(0));
        let at = Address { node, port };
        match self.kind {
            KIND_NEW_SERVICE => Some(News::Service { service, instance, at }),
            KIND_SERVICE_GONE => Some(News::Gone { service, at }),
            KIND_LOOKUP => Some(News::Lookup { service }),
            _ => None,
        }
    }
}
pub enum News {
    Service { service: u32, instance: u32, at: Address },
    Gone { service: u32, at: Address },
    /// Somebody looks for one.
    Lookup { service: u32 },
}
/// The packet that says of one of this side's services that it is there.
pub fn service(number: u32, version: u32, port: u32) -> [u8; 20] {
    list([KIND_NEW_SERVICE, number, version, HERE, port])
}
pub fn list(words: [u32; 5]) -> [u8; 20] {
    let mut out = [0; 20];
    out.chunks_exact_mut(4).zip(words).for_each(|(to, word)| to.copy_from_slice(&word.to_le_bytes()));
    out
}

/// The modem's services, and what the page tells of them and of packets that nobody wanted.
pub struct Services {
    known: [Option<(u32, Address)>; 64],
    pub seen: u32,
    pub gone: u32,
    /// The numbers of all that were there at some time: a bit for each below 64, and six others.
    pub numbers: u64,
    pub large: [u16; 6],
    lookup: u32,
    lookups: u32,
    dropped: u32,
    drops: u32,
}
impl Services {
    pub const NONE: Self =
        Services { known: [None; 64], seen: 0, gone: 0, numbers: 0, large: [0; 6], lookup: 0, lookups: 0, dropped: 0, drops: 0 };

    pub fn find(&self, service: u32) -> Option<Address> {
        self.known.iter().flatten().find(|known| known.0 == service).map(|known| known.1)
    }
    pub fn add(&mut self, service: u32, at: Address) {
        self.seen = self.seen.wrapping_add(1);
        if service < 64 {
            self.numbers |= 1 << service;
        } else {
            let number = service.min(0xffff) as u16;
            if let Some(place) = self.large.iter_mut().find(|place| **place == 0 || **place == number) {
                *place = number;
            }
        }
        let new = Some((service, at));
        if !self.known.contains(&new) {
            if let Some(place) = self.known.iter_mut().find(|place| place.is_none()) {
                *place = new;
            }
        }
    }
    pub fn remove(&mut self, service: u32, at: Address) {
        self.gone = self.gone.wrapping_add(1);
        self.known.iter_mut().filter(|known| **known == Some((service, at))).for_each(|known| *known = None);
    }
    pub fn clear(&mut self) {
        self.known = [None; 64];
    }
    pub fn wanted(&mut self, service: u32) {
        (self.lookup, self.lookups) = (service, (self.lookups + 1).min(0xffff));
    }
    /// A packet to a port that nobody has.
    pub fn drop(&mut self, port: u32) {
        (self.dropped, self.drops) = (port, (self.drops + 1).min(0xff));
    }
    /// The last such port and how many there were.
    pub fn dropped(&self) -> u32 {
        self.dropped & 0xffff | self.drops << 16
    }
    /// The same of the services that somebody looked for.
    pub fn lookups(&self) -> u32 {
        self.lookup & 0xffff | self.lookups << 16
    }
}
