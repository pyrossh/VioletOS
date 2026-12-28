//! An access point for tests, which agrees on keys in every way (the phone's own, access_point.rs, has one).
//! test_handshake.py has another one, which has nothing of the phone's code in it.
use super::frame::{self, Keys, Sign, ACK, HIDDEN, INSTALL, PAIRWISE, SECURE, SIGNED};
use super::Way;
use crypto::cipher::wrap;

pub struct Authenticator {
    pub way: Way,
    pub own: [u8; 6],
    pub phone: [u8; 6],
    pub secret: [u8; 32],
    /// What the third packet has of the beacon: the RSN element, and its extension.
    pub rsn: Vec<u8>,
    pub more: Vec<u8>,
    /// More for the third packet, such as Transition Disable.
    pub extra: Vec<u8>,
    pub nonce: [u8; 32],
    pub counter: u64,
    /// The keys for everybody, with their numbers. A network without 802.11w has no second one.
    pub group: (u8, [u8; 16]),
    pub integrity: Option<(u8, [u8; 16])>,
    keys: Option<Keys>,
    /// The elements in the phone's packet, and what it answered to the third.
    pub elements: Vec<u8>,
    pub done: bool,
}

/// An element with a key in it (a KDE), by its number.
fn key(number: u8, about: &[u8], key: &[u8]) -> Vec<u8> {
    [&[0xdd, (4 + about.len() + key.len()) as u8, 0, 0x0f, 0xac, number], about, key].concat()
}

impl Authenticator {
    pub fn new(way: Way, own: [u8; 6], phone: [u8; 6], secret: [u8; 32], rsn: &[u8], more: &[u8], protects: bool) -> Self {
        Self {
            way,
            own,
            phone,
            secret,
            rsn: rsn.to_vec(),
            more: more.to_vec(),
            extra: Vec::new(),
            nonce: [0x5a; 32],
            counter: 0,
            group: (1, [0x47; 16]),
            integrity: protects.then_some((4, [0x49; 16])),
            keys: None,
            elements: Vec::new(),
            done: false,
        }
    }
    /// The phone's key for what goes between the two.
    pub fn traffic(&self) -> Option<[u8; 16]> {
        self.keys.as_ref().map(|keys| keys.traffic)
    }
    /// The first packet.
    pub fn first(&mut self) -> Vec<u8> {
        self.counter += 1;
        let mut packet = vec![0; frame::HEAD];
        frame::write(&mut packet, Sign::of(self.way) as u16 | PAIRWISE | ACK, 16, self.counter, &self.nonce, &[]);
        packet
    }
    /// A packet from the phone: what this answers.
    pub fn hear(&mut self, packet: &[u8]) -> Option<Vec<u8>> {
        let mut packet = packet.to_vec();
        let (head, packet) = frame::read(&mut packet).expect("a packet of the handshake");
        let sign = head.sign.expect("a way to sign");
        assert_eq!((sign, head.info & SIGNED, head.counter), (Sign::of(self.way), SIGNED, self.counter));
        if head.data == 0 {
            assert!(self.keys.as_ref().unwrap().signed(sign, packet), "the phone's answer is signed");
            self.done = true;
            return None;
        }
        let keys = Keys::new(self.way, &self.secret, [&self.own, &self.phone], [&self.nonce, &head.nonce]);
        if !keys.signed(sign, packet) {
            // Another password.
            return None;
        }
        self.elements = packet[frame::HEAD..].to_vec();
        self.keys = Some(keys);
        Some(self.third())
    }
    /// The third packet, with the next number.
    pub fn third(&mut self) -> Vec<u8> {
        let data = [&self.rsn[..], &self.more, &self.keys_for_all(), &self.extra].concat();
        self.hidden(PAIRWISE | INSTALL, self.nonce, data)
    }
    /// New keys for everybody.
    pub fn new_group(&mut self) -> Vec<u8> {
        self.hidden(0, [0; 32], self.keys_for_all())
    }
    fn keys_for_all(&self) -> Vec<u8> {
        let mut data = key(1, &[self.group.0, 0], &self.group.1);
        if let Some((number, secret)) = &self.integrity {
            data.extend(key(9, &[*number, 0, 1, 0, 0, 0, 0, 0], secret));
        }
        data
    }
    fn hidden(&mut self, info: u16, nonce: [u8; 32], data: Vec<u8>) -> Vec<u8> {
        self.counter += 1;
        // Filled up to whole pieces, behind the room that hiding it takes.
        let mut data = [vec![0; 8], data, vec![0xdd]].concat();
        data.resize(data.len().next_multiple_of(8), 0);
        let keys = self.keys.as_ref().unwrap();
        wrap(&keys.hide, &mut data);
        let mut packet = vec![0; frame::HEAD + data.len()];
        let sign = Sign::of(self.way);
        frame::write(&mut packet, sign as u16 | info | ACK | SIGNED | SECURE | HIDDEN, 16, self.counter, &nonce, &[&data]);
        keys.sign(sign, &mut packet);
        packet
    }
}
