//! Wi-Fi's own program with its radio, and the access points around it.
use super::machine::load;
use super::{get, put, store, unwords, words};
use crate::radio::handshake::{access_point::RSN, authenticator::Authenticator, Way};
use std::collections::VecDeque;

const MEMORY: usize = 0xc660_0000;
const REGISTERS: usize = 0x0ca4_0000;
/// Where it sees the memory.
const SEEN: usize = 0xa000_0000;
/// The buffers that are free: how far their ring is filled, and the ring.
const FILLED: usize = MEMORY + 0x10_1000;
const FREE: usize = MEMORY + 0x10_0000;
/// Its parts' numbers, for packets and for commands.
const PACKETS: u8 = 2;
const COMMANDS: u8 = 7;
pub const OWN: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];

fn part(kind: u32, words: &[u32]) -> Vec<u8> {
    [&(kind << 16 | 4 * words.len() as u32).to_le_bytes()[..], &unwords(words)].concat()
}
fn address(at: [u8; 6]) -> [u32; 2] {
    let [a, b, c, d, e, f] = at;
    [u32::from_le_bytes([a, b, c, d]), u32::from_le_bytes([e, f, 0, 0])]
}

/// What an access point tells of itself. Without `secure` anybody may join.
pub fn beacon(at: [u8; 6], name: &str, channel: u8, secure: bool) -> Vec<u8> {
    let head = [&[0x80, 0, 0, 0][..], &[255; 6], &at, &at, &[0; 10], &[100, 0, if secure { 0x11 } else { 1 }, 0]].concat();
    let rates = [1, 8, 0x82, 0x84, 0x8b, 0x96, 0x0c, 0x12, 0x18, 0x24, 3, 1, channel];
    [&head[..], &[0, name.len() as u8], name.as_bytes(), &rates, if secure { &RSN } else { &[] }].concat()
}
#[derive(Default)]
pub struct Chip {
    read: [u32; 12],
    written: [usize; 12],
    out: VecDeque<(usize, Vec<u8>)>,
    begun: bool,
    /// It has its buffers: packets can come and go.
    pub filled: bool,
    /// Of the buffers so many went back and forth.
    taken: u32,
    /// The access points, by what each tells of itself.
    pub air: Vec<Vec<u8>>,
    pub commands: Vec<(u32, Vec<u8>)>,
    /// Commands that it says nothing to.
    pub ignores: Vec<u32>,
    /// The access point does not let the phone in; does not hear frames; says nothing of keys.
    pub refuses: bool,
    pub deaf: bool,
    pub silent: bool,
    /// The access point it talks to, and whether that has keys.
    peer: [u8; 6],
    secure: bool,
    keys: u32,
    /// What the password makes, and the exchange of keys.
    pub secret: [u8; 32],
    pub agree: Option<Authenticator>,
    /// The packets that Radio sent, each as a frame.
    pub sent: Vec<Vec<u8>>,
    arrives: Vec<([u32; 4], Vec<u8>)>,
}
impl Chip {
    fn say(&mut self, pipe: usize, part: u8, message: &[u8]) {
        let head = [part, 0, message.len() as u8, (message.len() >> 8) as u8, 0, 0, 0, 0];
        self.out.push_back((pipe, [&head[..], message].concat()));
    }
    /// Something happened. Behind such a message it says how many commands it still takes.
    pub fn happened(&mut self, what: u32, parts: &[Vec<u8>]) {
        let mut message = [what.to_le_bytes().to_vec(), parts.concat()].concat();
        message.extend([1, 4, 0, 0, 0, 0, 0, 1]);
        let head = [COMMANDS, 2, message.len() as u8, (message.len() >> 8) as u8, 8, 0, 0, 0];
        self.out.push_back((2, [&head[..], &message].concat()));
    }
    /// A frame that is no packet, 45 dB above the noise.
    pub fn frame(&mut self, frame: &[u8]) {
        let mut bytes = frame.to_vec();
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        self.happened(0x7001, &[part(44, &[6, 45, 0, 0, frame.len() as u32, 0]), part(17, &words(&bytes))]);
    }
    fn management(&self, kind: u8, to: [u8; 6], body: &[u8]) -> Vec<u8> {
        [&[kind, 0, 0, 0][..], &to, &self.peer, &self.peer, &[0, 0], body].concat()
    }
    /// The access point sends the phone away.
    pub fn disconnect(&mut self, why: u8) {
        let frame = self.management(0xc0, OWN, &[why, 0]);
        self.frame(&frame);
    }
    /// A packet comes from the network.
    pub fn arrive(&mut self, to: [u8; 6], from: [u8; 6], kind: u16, data: &[u8]) {
        let encrypted = self.keys >= 2;
        // Every other frame has two bytes more in its head.
        let urgent = self.taken % 2 == 1;
        let begin = [if urgent { 0x88 } else { 8 }, if encrypted { 0x42 } else { 2 }, 0, 0];
        let head = [&begin[..], &to, &self.peer, &from, &[0, 0], if urgent { &[0, 0] } else { &[] }].concat();
        let frame = [&head[..], &[0xaa, 0xaa, 3, 0, 0, 0], &kind.to_be_bytes(), data].concat();
        // What it says of the frame: whole, one piece, and with which keys it came.
        let how = if encrypted { [1 << 31, 6 << 28 | 1 << 13] } else { [1 << 31 | 1 << 24, 7 << 28] };
        self.arrives.push(([how[0], how[1], 1 << 8, 3 << 14], frame));
    }
    /// A packet of the exchange of keys comes from the access point.
    pub fn key_packet(&mut self, which: fn(&mut Authenticator) -> Vec<u8>) {
        let packet = which(self.agree.as_mut().unwrap());
        self.arrive(OWN, self.peer, 0x888e, &packet);
    }
    /// The next one comes as if somebody without the keys had sent it.
    pub fn arrive_in_clear(&mut self, to: [u8; 6], from: [u8; 6], kind: u16, data: &[u8]) {
        self.arrive(to, from, kind, data);
        let (how, frame) = self.arrives.last_mut().unwrap();
        (how[0], how[1], frame[1]) = (1 << 31 | 1 << 24, 7 << 28, 2);
    }

    pub fn act(&mut self) {
        if get(MEMORY + 0x1000) == 0 {
            return;
        }
        if !std::mem::replace(&mut self.begun, true) {
            // So many messages at once, each so long.
            self.say(1, 0, &[1, 0, 200, 0, 0, 8, 12, 0]);
        }
        for pipe in [0, 3, 4] {
            let registers = REGISTERS + pipe * 0x1000;
            while self.read[pipe] != get(registers + 0x3c) {
                let place = MEMORY + pipe * 0x1000 + 16 * self.read[pipe] as usize;
                let all = load(MEMORY + get(place) as usize - SEEN, get(place + 8) as usize);
                assert_eq!(all[2] as usize + ((all[3] as usize) << 8) + 8, all.len());
                self.read[pipe] = (self.read[pipe] + 1) % 16;
                put(registers + 0x44, self.read[pipe]);
                match pipe {
                    0 => self.hear(&all[8..]),
                    3 => self.command(&all[8..]),
                    _ => self.packets(&all[8..]),
                }
            }
        }
        self.give_buffers();
        while let Some((pipe, message)) = self.out.front() {
            let place = MEMORY + pipe * 0x1000 + 16 * self.written[*pipe];
            // The place is not free yet.
            if get(place + 8) != 0 {
                break;
            }
            store(MEMORY + get(place) as usize - SEEN, message);
            put(place + 8, message.len() as u32);
            self.written[*pipe] = (self.written[*pipe] + 1) % 16;
            self.out.pop_front();
        }
    }
    /// Its parts, and what it says of itself once Radio has them.
    fn hear(&mut self, m: &[u8]) {
        match m[..4] {
            [2, 0, low, high] => {
                let part = if high == 3 { PACKETS } else { COMMANDS };
                self.say(1, 0, &[3, 0, low, high, 0, part, 0, 8]);
            }
            [5, ..] => {
                let mut interface = [0; 20];
                interface[..10].copy_from_slice(&[1, 0x0100_0000, 7, 0x5f41_4351, 0x4c4d, 1, 2, 3, 4, 2]);
                // Among what it can do: tell the access point now and then that the phone is there.
                let mut abilities = [0; 20];
                abilities[7] = 1 << 1;
                self.happened(1, &[part(32, &interface), part(16, &abilities)]);
                self.happened(0x4009, &[part(5, &[0])]);
            }
            _ => panic!("to the program: {m:x?}"),
        }
    }
    fn command(&mut self, m: &[u8]) {
        let word = |i: usize| u32::from_le_bytes(m[4 * i..4 * i + 4].try_into().unwrap());
        self.commands.push((word(0), m.to_vec()));
        if self.ignores.contains(&word(0)) {
            return;
        }
        match word(0) {
            1 => {
                let own = address(OWN);
                self.happened(2, &[part(35, &[0, 0, 0, 0, 0, 0, own[0], own[1], 0])]);
            }
            // Listen: it hears everybody once.
            0x3001 => {
                let (number, asker) = (word(2), word(3));
                let is = |what: u32| vec![part(36, &[what, 0, 5180, asker, number, 0])];
                self.happened(0x3001, &is(1));
                for frame in self.air.clone() {
                    self.happened(0x3001, &is(8));
                    self.frame(&frame);
                    self.happened(0x3001, &is(256));
                }
                self.happened(0x3001, &is(2));
            }
            0x5003 => self.happened(0x5001, &[part(40, &[0; 4])]),
            0x6001 => (self.peer, self.keys) = (m[12..18].try_into().unwrap(), 0),
            // Radio's own frames: it asks to be let in, twice.
            0x7008 => {
                let frame = &m[40..];
                assert_eq!((&frame[4..10], &frame[10..16]), (&self.peer[..], &OWN[..]));
                let result = self.refuses as u8;
                let body: &[u8] = if frame[0] == 0xb0 { &[0, 0, 2, 0, 0, 0] } else { &[0x31, 4, result, 0, 1, 0xc0] };
                let answer = self.management(if frame[0] == 0xb0 { 0xb0 } else { 0x10 }, OWN, body);
                self.secure = frame[24] & 0x10 != 0;
                self.frame(&answer);
            }
            // The phone is in: now the access point begins with the keys.
            0x5005 if self.secure => {
                self.agree = Some(Authenticator::new(Way::Password, self.peer, OWN, self.secret, &RSN, &[], false));
                if !self.silent {
                    self.key_packet(Authenticator::first);
                }
            }
            0x5009 => {
                self.keys += 1;
                self.happened(0x5003, &[part(42, &[0, word(3), word(4), word(5), word(6), 0])]);
            }
            0x5006 => {
                self.keys = 0;
                self.happened(0x5002, &[part(41, &[0])]);
            }
            0x3003 | 0x5001 | 0x5005 | 0x5007 | 0x6002 | 0x6004 | 0x6005 | 0x1c005 => {}
            other => panic!("command {other:#x}"),
        }
    }
    fn packets(&mut self, m: &[u8]) {
        let word = |i: usize| u32::from_le_bytes(m[4 * i..4 * i + 4].try_into().unwrap());
        match m[0] {
            0 => self.say(1, PACKETS, &[0, 1, 3, 0]),
            // Where the places are for what goes, and how many packets come at once.
            6 => {}
            5 => self.filled = true,
            2 => assert_eq!(get(FILLED), 255),
            1 => {
                let (bytes, number) = (word(1) & 0xffff, word(1) >> 16);
                let place = MEMORY + word(2) as usize - SEEN;
                assert_eq!(get(place + 28), bytes << 16);
                let frame = load(MEMORY + get(place + 24) as usize - SEEN, bytes as usize);
                let how = if self.deaf { 2 } else { 0 };
                self.say(1, PACKETS, &[7, how, 1, 0, number as u8, (number >> 8) as u8]);
                // The phone's half of the keys: the other half comes back.
                if !self.silent && frame[30..32] == [0x88, 0x8e] {
                    if let Some(answer) = self.agree.as_mut().unwrap().hear(&frame[32..]) {
                        self.arrive(OWN, self.peer, 0x888e, &answer);
                    }
                }
                self.sent.push(frame);
            }
            other => panic!("packets {other}"),
        }
    }
    /// The frames that came go into free buffers, and Radio hears where they are.
    fn give_buffers(&mut self) {
        if !self.filled || self.arrives.is_empty() {
            return;
        }
        let mut list = vec![];
        while self.taken != get(FILLED) && !self.arrives.is_empty() {
            let (how, frame) = self.arrives.remove(0);
            let address = get(FREE + 8 * self.taken as usize);
            let buffer = MEMORY + address as usize - SEEN;
            self.taken = (self.taken + 1) % 256;
            for (place, word) in [1, 4, 9, 16].into_iter().zip(how) {
                put(buffer + 4 * place, word);
            }
            store(buffer + 360, &frame);
            list.extend(unwords(&[address, 0, frame.len() as u32]));
        }
        let head = [0x12, 0, 0, 0, 0, 0, (list.len() / 12) as u8, 0];
        self.say(1, PACKETS, &[&head[..], &list].concat());
    }
}
