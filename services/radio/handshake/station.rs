//! The phone's side.
//!
//! The access point sends the first packet, with a number of its own. The phone makes the keys and answers
//! with its number, signed. The third packet, which shows that the access point has the keys too, brings
//! those for everybody; the phone answers and installs them. Later the access point sends new ones for
//! everybody whenever it likes.
//!
//! Only a signed packet counts, and each only once. Keys are never installed twice: a third packet that is
//! sent again is answered, but the numbers of packets go on (the KRACK attacks were about that).
use super::frame::{self, Data, Head, Keys, Not, Sign};
use super::{Link, Way};
use crypto::cipher::unwrap;
use crypto::{same, wipe};

/// What both sides said of themselves, and the secret that both know.
pub struct Begin<'a> {
    pub way: Way,
    pub own: &'a [u8; 6],
    pub access_point: &'a [u8; 6],
    pub secret: &'a [u8; 32],
    /// The RSN element of the access point's beacon, and its extension (empty: it has none). The third packet
    /// must have the same: a beacon is not signed, and somebody else's could have promised less.
    pub theirs: &'a [u8],
    pub their_more: &'a [u8],
    /// The phone's, as when it joined.
    pub ours: &'a [u8],
    pub our_more: &'a [u8],
    /// Whether management frames are protected (802.11w).
    pub protects: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    /// There are keys, or new ones for the group.
    Done,
    /// So far so good, or it was not for this.
    Nothing,
    /// Anybody could have sent this. It does not count.
    Refused,
    /// The access point is not who it should be, or the driver did not do its part. The link must end.
    GaveUp,
}

/// An element, or none.
struct Element {
    size: usize,
    bytes: [u8; 257],
}
impl Element {
    fn new(from: &[u8]) -> Option<Self> {
        let mut bytes = [0; 257];
        bytes.get_mut(..from.len())?.copy_from_slice(from);
        Some(Self { size: from.len(), bytes })
    }
    fn get(&self) -> &[u8] {
        &self.bytes[..self.size]
    }
}

pub struct Station {
    way: Way,
    own: [u8; 6],
    access_point: [u8; 6],
    secret: [u8; 32],
    theirs: [Element; 2],
    ours: [Element; 2],
    protects: bool,
    /// The phone's number, until it was used.
    nonce: Option<[u8; 32]>,
    /// The keys, if the access point has them too, and those that were in use before: each with the access
    /// point's number that made them. Anybody can send a number, and that must not touch the keys in use.
    next: Option<(Keys, [u8; 32])>,
    keys: Option<(Keys, [u8; 32])>,
    /// What the driver has.
    installed: bool,
    group: [u8; 16],
    integrity: [u8; 16],
    /// The last signed packet's.
    counter: Option<u64>,
    /// The access point is not who it should be: nothing counts any more.
    over: bool,
    disable: u8,
}

impl Station {
    pub fn new(begin: &Begin) -> Option<Self> {
        // SAE without it would not be WPA3.
        if begin.theirs.is_empty() || begin.way == Way::Sae && !begin.protects {
            return None;
        }
        Some(Self {
            way: begin.way,
            own: *begin.own,
            access_point: *begin.access_point,
            secret: *begin.secret,
            theirs: [Element::new(begin.theirs)?, Element::new(begin.their_more)?],
            ours: [Element::new(begin.ours)?, Element::new(begin.our_more)?],
            protects: begin.protects,
            nonce: None,
            next: None,
            keys: None,
            installed: false,
            group: [0; 16],
            integrity: [0; 16],
            counter: None,
            over: false,
            disable: 0,
        })
    }
    /// The ways to join that the network wants no more (Transition Disable): bit 0 is a WPA2 password.
    pub fn disable(&self) -> u8 {
        self.disable
    }

    /// A packet of kind 0x888e from the access point. Its data is opened in its place.
    pub fn hear(&mut self, packet: &mut [u8], link: &mut impl Link) -> Heard {
        if self.over {
            return Heard::GaveUp;
        }
        let (head, packet) = match frame::read(packet) {
            Ok(read) => read,
            Err(Not::AKey) => return Heard::Nothing,
            Err(Not::Good) => return Heard::Refused,
        };
        let heard = self.key(&head, packet, link);
        self.over = heard == Heard::GaveUp;
        heard
    }

    fn key(&mut self, head: &Head, packet: &mut [u8], link: &mut impl Link) -> Heard {
        use frame::{ACK, HIDDEN, NUMBER, PAIRWISE, REQUEST, SIGNED, SMK};
        let is = |bit: u16| head.info & bit != 0;
        if self.counter.is_some_and(|last| head.counter <= last) || is(SMK) || !is(ACK) || is(REQUEST) {
            return Heard::Refused;
        }
        let Some(sign) = head.sign.filter(|sign| sign.fits(self.way)) else { return Heard::Refused };
        if is(SIGNED) {
            if !self.from_access_point(sign, packet) {
                return Heard::Refused;
            }
            self.counter = Some(head.counter);
        }
        let mut data = &mut packet[frame::HEAD..][..head.data];
        if is(HIDDEN) {
            let Some((keys, _)) = self.keys.as_ref().filter(|_| is(SIGNED)) else { return Heard::Refused };
            let Some(open) = unwrap(&keys.hide, data) else { return Heard::Refused };
            data = open;
        }
        let heard = match (is(PAIRWISE), is(SIGNED)) {
            (true, _) if is(NUMBER) => Some(Heard::Refused),
            (true, false) => Some(self.first(head, sign, data, link)),
            (true, true) => self.third(head, sign, data, link),
            (false, true) => self.new_group(head, sign, data, link),
            // The group's keys, from anybody.
            (false, false) => Some(Heard::Nothing),
        };
        if is(HIDDEN) {
            wipe(data);
        }
        heard.unwrap_or(Heard::GaveUp)
    }

    /// Whether a packet is signed with the newest keys, which are in use from then on, or with the old.
    fn from_access_point(&mut self, sign: Sign, packet: &[u8]) -> bool {
        if self.next.as_ref().is_some_and(|(keys, _)| keys.signed(sign, packet)) {
            // The next handshake has another number: these keys are never made again.
            (self.keys, self.installed, self.nonce) = (self.next.take(), false, None);
            return true;
        }
        self.keys.as_ref().is_some_and(|(keys, _)| keys.signed(sign, packet))
    }

    /// The access point's number. Anybody can send that: the keys in use stay until the third packet, and
    /// nothing in it, nor what becomes of the answer, ends the link.
    fn first(&mut self, head: &Head, sign: Sign, data: &[u8], link: &mut impl Link) -> Heard {
        use frame::{HEAD, PAIRWISE, SECURE, SIGNED};
        // It may name the secret it means. There is only one here, and with another the third packet fails.
        if Data::read(data).is_none() {
            return Heard::Nothing;
        }
        // A first packet that comes again has the same answer, so that a third one to either will do.
        let nonce = match self.nonce {
            Some(nonce) => nonce,
            None => {
                let mut nonce = [0; 32];
                if !link.random(&mut nonce) {
                    return Heard::Nothing;
                }
                *self.nonce.insert(nonce)
            }
        };
        let keys = Keys::new(self.way, &self.secret, [&self.own, &self.access_point], [&nonce, &head.nonce]);
        let mut packet = [0; HEAD + 2 * 257];
        let secure = if self.keys.is_some() { SECURE } else { 0 };
        let [ours, more] = &self.ours;
        let size = frame::write(&mut packet, sign as u16 | PAIRWISE | SIGNED | secure, 0, head.counter, &nonce, &[ours.get(), more.get()]);
        keys.sign(sign, &mut packet[..size]);
        // One that did not go counts for nothing: the access point asks again.
        if link.send(&packet[..size]) {
            self.next = Some((keys, head.nonce));
        }
        Heard::Nothing
    }

    /// The access point has the keys, and gives those for everybody.
    fn third(&mut self, head: &Head, sign: Sign, data: &[u8], link: &mut impl Link) -> Option<Heard> {
        use frame::{HIDDEN, INSTALL, PAIRWISE, SECURE, SIGNED};
        let data = Data::read(data)?;
        let [theirs, more] = &self.theirs;
        let promised = data.rsn == Some(theirs.get()) && data.more.unwrap_or(&[]) == more.get();
        let hidden = head.info & HIDDEN != 0 && head.info & INSTALL != 0;
        let sizes = head.key_size == 16 && data.group?.len() == 2 + 16 && self.integrity(&data).is_none_or(|key| key.len() == 8 + 16);
        if !promised || !hidden || !sizes || data.number.is_some_and(|number| number != 0) || head.nonce != self.keys.as_ref()?.1 {
            return None;
        }
        self.answer(sign as u16 | PAIRWISE | SIGNED | head.info & SECURE, sign, head.counter, link)?;
        self.nonce = None;
        let (keys, _) = self.keys.as_mut()?;
        if !self.installed {
            if !link.pairwise(&keys.traffic) {
                return None;
            }
            wipe(&mut keys.traffic);
            self.installed = true;
        }
        self.install_group(head, &data, link)?;
        self.install_integrity(&data, link)?;
        self.disable |= data.disable;
        Some(Heard::Done)
    }

    /// New keys for everybody.
    fn new_group(&mut self, head: &Head, sign: Sign, data: &[u8], link: &mut impl Link) -> Option<Heard> {
        use frame::{HIDDEN, NUMBER, SECURE, SIGNED};
        let data = Data::read(data).filter(|_| self.installed && head.info & HIDDEN != 0)?;
        if data.group?.len() != 2 + 16 {
            return None;
        }
        // Without this one the phone only hears less.
        let _ = self.install_integrity(&data, link);
        self.install_group(head, &data, link)?;
        self.answer(sign as u16 | SIGNED | SECURE | head.info & NUMBER, sign, head.counter, link)?;
        Some(Heard::Done)
    }

    /// Tells the access point that its packet came.
    fn answer(&self, info: u16, sign: Sign, counter: u64, link: &mut impl Link) -> Option<()> {
        let mut packet = [0; frame::HEAD];
        frame::write(&mut packet, info, 0, counter, &[0; 32], &[]);
        self.keys.as_ref()?.0.sign(sign, &mut packet);
        link.send(&packet).then_some(())
    }

    fn install_group(&mut self, head: &Head, data: &Data, link: &mut impl Link) -> Option<()> {
        let (about, key) = data.group?.split_first_chunk::<2>()?;
        let key: &[u8; 16] = key.try_into().ok()?;
        if !same(&self.group, key) {
            if !link.group(about[0] & 3, key, &head.from) {
                return None;
            }
            self.group = *key;
        }
        Some(())
    }
    /// The key that signs management frames, on a link where they are signed.
    fn integrity<'a>(&self, data: &Data<'a>) -> Option<&'a [u8]> {
        data.integrity.filter(|_| self.protects)
    }
    fn install_integrity(&mut self, data: &Data, link: &mut impl Link) -> Option<()> {
        let Some(given) = self.integrity(data) else { return Some(()) };
        let (number, rest) = given.split_first_chunk::<2>()?;
        let (from, key) = rest.split_first_chunk::<6>()?;
        let key: &[u8; 16] = key.try_into().ok()?;
        if same(&self.integrity, key) {
            return Some(());
        }
        match u16::from_le_bytes(*number) {
            number @ (4 | 5) if link.integrity(number as u8, key, from) => {}
            // Some access points send the number the wrong way round. Nothing they sign can be trusted then,
            // and without a key the phone does not.
            0x0400 | 0x0500 => {}
            _ => return None,
        }
        self.integrity = *key;
        Some(())
    }
}
impl Drop for Station {
    fn drop(&mut self) {
        wipe(&mut self.secret);
        wipe(&mut self.group);
        wipe(&mut self.integrity);
    }
}
