//! The modem's programs for the mobile network, the card in the phone, and the network around it.
use super::super::qmi::Message;
use super::{message, value, GOOD};
use std::collections::HashMap;

// The ports here that ask, by what they ask.
pub const DEVICE: u32 = 0x7004;
pub const CARD: u32 = 0x7005;
pub const PROFILES: u32 = 0x7006;
pub const ACCESS: u32 = 0x7007;
pub const CONNECTIONS: [u32; 2] = [0x7008, 0x700b];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Card {
    None,
    /// It cannot be read.
    Broken,
    /// It is not ready yet.
    Seen,
    Locked,
    Ready,
}
/// How it lists the operators' settings.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Lists {
    /// The kind is one byte.
    Short,
    /// It is four, and only who asks for all pages gets more than the first.
    Pages,
}
pub struct Network {
    /// 0: on the air, 1: not, 3: off.
    pub mode: u8,
    pub card: Card,
    /// The digits behind 310 in the card's number.
    pub operator: u8,
    pub lists: Lists,
    /// The settings in use are known.
    pub chosen: bool,
    pub mtu: Option<u32>,
    /// Answers that it gives in place of its own.
    pub says: HashMap<(u32, u16), Vec<(u8, Vec<u8>)>>,
    /// Requests that it does not do, and why.
    pub refuses: fn(&mut Network, u32, &Message) -> Option<u16>,
    /// All that it was asked: by which port, and what.
    pub asked: Vec<(u32, Vec<u8>)>,
    pub families: HashMap<u32, u8>,
    pub handle: u32,
}
impl Default for Network {
    fn default() -> Self {
        let refuses = |_: &mut Network, _: u32, _: &Message| None;
        Network { mode: 1, card: Card::Ready, operator: 0x62, lists: Lists::Short, chosen: true, mtu: Some(1420), says: HashMap::new(), refuses, asked: vec![], families: HashMap::new(), handle: 100 }
    }
}
pub const ICCID: [u8; 10] = [0x98, 0x10, 0x62, 0x00, 0x12, 0x34, 0x56, 0x78, 0x90, 0xf1];
const V6: [u8; 17] = [0x26, 0x07, 0xfb, 0x90, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 5, 64];
const DNS6: [u8; 16] = [0xfd, 0x00, 0x97, 0x6a, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9];
const NAT64: [u8; 19] = [0x03, 0x10, 0x02, 0x60, 0, 12, 0, 0x26, 0x07, 0x77, 0, 0, 0, 0, 0, 0, 0, 0, 0];

impl Network {
    /// How often a port asked for something. `first`: with this byte first in its value 1.
    pub fn count(&self, port: u32, id: u16, first: Option<u8>) -> usize {
        let fits = |m: &Vec<u8>| m[3..5] == id.to_le_bytes() && first.is_none_or(|first| value(m, 1).unwrap()[0] == first);
        self.asked.iter().filter(|(by, m)| *by == port && fits(m)).count()
    }
    /// The family that a port's connection is of.
    pub fn family(&self, port: u32) -> u8 {
        self.families.get(&port).copied().unwrap_or(0)
    }
    /// Its answer, and what it tells after that.
    pub fn answer(&mut self, from: u32, asked: &[u8]) -> Vec<Vec<u8>> {
        self.asked.push((from, asked.to_vec()));
        let m = Message::exactly(asked).unwrap();
        if let Some(why) = (self.refuses)(self, from, &m) {
            return vec![message(2, m.transaction, m.id, &[(2, &[&[1, 0], &why.to_le_bytes()[..]].concat())])];
        }
        // Each of its values, behind the one that says that it went well.
        let is = |value: &[(u8, Vec<u8>)]| {
            let values: Vec<_> = value.iter().map(|(number, value)| (*number, &value[..])).collect();
            message(2, m.transaction, m.id, &[&[GOOD], &values[..]].concat())
        };
        if let Some(other) = self.says.get(&(from, m.id)) {
            return vec![is(other)];
        }
        if from == PROFILES {
            return [vec![is(&[])], self.profile(asked, m.id)].concat();
        }
        let good = match from {
            DEVICE => self.device(asked, m.id),
            CARD => self.card(asked, m.id),
            ACCESS => self.access(m.id),
            _ => self.connection(from, asked, m.id),
        };
        vec![is(&good)]
    }
    fn device(&mut self, asked: &[u8], id: u16) -> Vec<(u8, Vec<u8>)> {
        match id {
            0x25 => vec![(0x11, b"354999110011223".to_vec())],
            0x2d => vec![(1, vec![self.mode])],
            0x2e => {
                self.mode = value(asked, 1).unwrap()[0];
                vec![]
            }
            0x20 => vec![(1, [&50_000_000u32.to_le_bytes()[..], &150_000_000u32.to_le_bytes(), &[3, 2, 1, 8]].concat())],
            0x31 => vec![(1, vec![1, 0])],
            0x45 => vec![(1, 0x3_ffffu64.to_le_bytes().to_vec()), (0x10, 0x185au64.to_le_bytes().to_vec())],
            id => panic!("the device: {id:x}"),
        }
    }
    fn card(&mut self, asked: &[u8], id: u16) -> Vec<(u8, Vec<u8>)> {
        let there = self.card != Card::None;
        match id {
            0x47 => {
                let slot = [1, if there { 2 } else { 1 }, 0, 0, 0, 1, 0, 0, 0, 0];
                let number: &[u8] = if there { &ICCID } else { &[] };
                vec![(0x10, [&slot[..], &[number.len() as u8], number].concat())]
            }
            0x2f => {
                let (state, error, app) = match self.card {
                    Card::None => (0, 0, None),
                    Card::Broken => (2, 1, None),
                    Card::Seen => (1, 0, Some((1, 3))),
                    Card::Locked => (1, 0, Some((2, 1))),
                    Card::Ready => (1, 0, Some((7, 3))),
                };
                let mut all = vec![0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1, state, 0, 0, 0, error, app.is_some() as u8];
                if let Some((state, pin)) = app {
                    all.extend([2, state, 2, 0, 0, 0, 4, 0xa0, 0, 0, 0x87, 0, pin, 3, 10, 0, 0, 0]);
                }
                vec![(0x10, all)]
            }
            0x26 => {
                assert_eq!(value(asked, 2).unwrap(), b"\x01\x041234");
                self.card = Card::Ready;
                vec![(0x10, vec![3, 10])]
            }
            0x20 => {
                let file = value(asked, 2).unwrap();
                let all = match file[..2] {
                    [0xe2, 0x2f] => ICCID.to_vec(),
                    [0x07, 0x6f] => vec![8, 0x39, 0x01, self.operator, 0x10, 0x32, 0x54, 0x76, 0x98],
                    [0xad, 0x6f] => vec![0, 0, 0, 3],
                    _ => panic!("the card's file {file:x?}"),
                };
                vec![(0x11, [&(all.len() as u16).to_le_bytes()[..], &all].concat())]
            }
            id => panic!("the card: {id:x}"),
        }
    }
    /// The operators' settings come behind the answer.
    fn profile(&mut self, asked: &[u8], id: u16) -> Vec<Vec<u8>> {
        const OURS: [u8; 4] = [0x11, 0x22, 0x33, 0x44];
        const OTHER: [u8; 4] = [0x22; 4];
        let tell = |values: &[(u8, &[u8])]| vec![message(4, 0, id, &[&[(1, &[0, 0][..])], values].concat())];
        match (id, self.lists) {
            (0x20, _) => vec![],
            (0x22, _) if !self.chosen => vec![message(4, 0, id, &[(1, &[0x4a, 0])])],
            (0x22, Lists::Short) => tell(&[(0x11, &OURS)]),
            (0x22, Lists::Pages) => tell(&[]),
            (0x24, Lists::Short) => tell(&[(0x11, &[&[1, 1, 4], &OURS[..]].concat()), (0x12, &[0])]),
            (0x24, Lists::Pages) => {
                let one = |name: [u8; 4]| [&[1, 0, 0, 0, 4][..], &name].concat();
                if value(asked, 0x12).is_some_and(|all| all[0] == 1) {
                    tell(&[(0x11, &[0]), (0x12, &[vec![2], one(OTHER), one(OURS)].concat())])
                } else {
                    tell(&[(0x11, &[1]), (0x12, &[vec![1], one(OTHER)].concat())])
                }
            }
            (0x28, _) => {
                let ours = value(asked, 1).unwrap().ends_with(&OURS);
                tell(&[(0x11, &[1, 0, 0, 0]), (0x12, if ours { b"TMO-USA-Commercial" } else { b"ROW-Commercial" }), (0x13, &[0, 0, 1, 0])])
            }
            _ => panic!("the settings: {id:x}"),
        }
    }
    fn access(&mut self, id: u16) -> Vec<(u8, Vec<u8>)> {
        match id {
            0x33 => vec![],
            0x24 if matches!(self.card, Card::None | Card::Broken) => vec![(1, vec![0, 2, 2, 0, 0, 0])],
            0x24 => {
                let second: u16 = if self.operator == 0x62 { 260 } else { 240 };
                let name = [&310u16.to_le_bytes()[..], &second.to_le_bytes(), &[8], b"T-Mobile"].concat();
                vec![(1, vec![1, 1, 1, 0, 1, 8]), (0x10, vec![1]), (0x12, name), (0x26, vec![1])]
            }
            0x4f => vec![(0x14, [&[-69i8 as u8, -8i8 as u8][..], &(-92i16).to_le_bytes(), &160i16.to_le_bytes()].concat())],
            0x31 => vec![
                (1, [&[1, 8][..], &161u16.to_le_bytes(), &1250u16.to_le_bytes()].concat()),
                (0x11, [&[1, 8][..], &161u16.to_le_bytes(), &66786u32.to_le_bytes()].concat()),
                (0x12, vec![1, 8, 5, 0, 0, 0]),
            ],
            id => panic!("the network: {id:x}"),
        }
    }
    fn connection(&mut self, from: u32, asked: &[u8], id: u16) -> Vec<(u8, Vec<u8>)> {
        match id {
            0xa2 | 0x21 => vec![],
            0x4d => {
                self.families.insert(from, value(asked, 1).unwrap()[0]);
                vec![]
            }
            0x20 => {
                self.handle += 1;
                vec![(1, self.handle.to_le_bytes().to_vec())]
            }
            0x2d => {
                let mut all = if self.family(from) == 4 {
                    [(0x1e, 0x0a2b_0c01u32), (0x20, 0x0a2b_0c02), (0x15, 0x0808_0808)].map(|(n, v)| (n, v.to_le_bytes().to_vec())).to_vec()
                } else {
                    vec![(0x25, V6.to_vec()), (0x27, DNS6.to_vec()), (0x2f, NAT64.to_vec())]
                };
                all.extend(self.mtu.map(|mtu| (0x29, mtu.to_le_bytes().to_vec())));
                all
            }
            0x23 => vec![(1, [25_000_000u32, 75_000_000, 50_000_000, 150_000_000].map(u32::to_le_bytes).concat())],
            id => panic!("a connection: {id:x}"),
        }
    }
}
