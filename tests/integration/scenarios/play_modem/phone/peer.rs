//! The modem: its side of the queues, its services, and the programs on it that answer Radio.
use super::network::Network;
use super::{framed, get, message, put, queues, smem, store, unwords, value, words, Pipe, GOOD};
use std::collections::VecDeque;

const TABLE: usize = smem::MEMORY + 0x1f_f000;
/// The heap for the modem and this processor, and the one for everybody.
const OURS: usize = smem::MEMORY + 0x4_0000;
const EVERYBODYS: usize = smem::MEMORY + 0x8_0000;
const MARK: u32 = u32::from_le_bytes(*b"$SMP");
/// Its number for the channel, and Radio's.
const CHANNEL: u32 = 3;
const RADIO: u32 = 1;
const CONTROL: u32 = 0xffff_fffe;

/// The shared memory as the bootloader leaves it, and in it the modem's signals.
pub fn prepare() {
    let word = |name: &[u8; 4]| u32::from_le_bytes(*name);
    let fill = |at: usize, all: &[u32]| (0..).step_by(4).zip(all).for_each(|(i, word)| put(at + i, *word));
    fill(TABLE, &[word(b"$TOC"), 1, 2]);
    for (i, (heap, bytes, of)) in [(OURS, 0x2_0000, 1), (EVERYBODYS, 0x4000, smem::EVERYONE)].into_iter().enumerate() {
        fill(TABLE + 32 + 48 * i, &[(heap - smem::MEMORY) as u32, bytes, 0, of, 32]);
        fill(heap, &[word(b"$PRT"), of, bytes, 32, bytes]);
    }
    let at = add(EVERYBODYS, 421, 88);
    store(at, b"SFR Init: wdog or kernel error suspected.\0");
    let at = add(OURS, 435, 340);
    fill(at, &[0, 0, 0, 2 << 16 | 16]);
    store(at + 20, b"slave-kernel\0\0\0\0\0\0\0\0ipa\0");
    fill(at, &[MARK, 1]);
}
fn add(heap: usize, number: u32, bytes: u32) -> usize {
    let (end, room) = (get(heap + 12), bytes.next_multiple_of(8));
    let at = heap + end as usize;
    let mark = number << 16 | 0xa5a5;
    [mark, room, room - bytes, 0].into_iter().enumerate().for_each(|(i, word)| put(at + 4 * i, word));
    put(heap + 12, end + 16 + room);
    at + 16
}
fn find(heap: usize, number: u32) -> Option<(usize, u32)> {
    let mut at = 32;
    while at < get(heap + 12) {
        let [mark, bytes, padding] = [0, 4, 8].map(|i| get(heap + at as usize + i));
        if mark >> 16 == number {
            return Some((heap + at as usize + 16, bytes - padding));
        }
        at += 16 + bytes;
    }
    None
}
/// A word of the modem's signals: its kernel's (0), or the one about the data path (1).
pub fn signal(which: usize, value: u32) {
    put(find(OURS, 435).unwrap().0 + 36 + 20 * which, value);
}
/// A word of Radio's.
pub fn signal_of_radio(which: usize) -> u32 {
    get(find(OURS, 428).unwrap().0 + 36 + 20 * which)
}
/// What the modem leaves when it stops: one line, and a report.
pub fn last_words(line: &str, report: &str) {
    store(find(EVERYBODYS, 421).unwrap().0, format!("{line}\0").as_bytes());
    let at = add(EVERYBODYS, 611, report.len() as u32 + 1);
    store(at, format!("{report}\0").as_bytes());
}

/// Its services: number, instance and port.
const SERVICES: [(u32, u32, u32); 12] = [
    (1, 1, 20),
    (2, 1, 21),
    (3, 1, 22),
    (0xb, 1, 23),
    (0x24, 1, 24),
    (0x1a, 1, 25),
    (0x2f, 1, 26),
    (0x31, 1, 27),
    (0x10, 1, 28),
    (0x45, 1, 29),
    (0x42, 0xb401, 30),
    (0x42, 0x101, 31),
];
/// The port of the data path's driver when it asks by itself.
pub const DRIVER: u32 = 40;

#[derive(Clone, PartialEq, Debug)]
pub struct Packet {
    pub kind: u32,
    pub from: u32,
    pub to: u32,
    pub body: Vec<u8>,
}
#[derive(Default)]
pub struct Modem {
    up: bool,
    open: bool,
    out: VecDeque<Vec<u32>>,
    /// Radio has room for a packet in these.
    rooms: VecDeque<u32>,
    packets: VecDeque<Packet>,
    greeted: bool,
    told: usize,
    /// All that Radio sent.
    pub said: Vec<Packet>,
    pub network: Network,
    /// Wi-Fi's program runs.
    pub wifi: bool,
    pub dead: bool,
    /// So many times its data service does not know the end of the data path it is asked about.
    pub refused_formats: u32,
    /// So many packets come in one piece: 0 is 1.
    pub together: u32,
    /// The data path's driver does not say by itself that it is ready.
    pub slow: bool,
}
impl Modem {
    fn heard_first_signals(&self) -> bool {
        find(OURS, 428).is_some_and(|(at, _)| get(at) == MARK && get(at + 4) == 1)
    }
    pub fn act(&mut self) {
        if self.dead || !self.up && !self.heard_first_signals() {
            return;
        }
        if !self.up {
            self.up = true;
            add(OURS, 480, 0x4000);
        }
        let queue = |i: usize, number: u32| {
            let (at, bytes) = find(OURS, number).unwrap();
            Pipe { places: find(OURS, 478).unwrap().0 + 8 * i, at, bytes }
        };
        let (heard, says) = (queue(0, 479), queue(1, 480));
        while let Some(m) = heard.read() {
            self.hear(&m);
        }
        self.think();
        while let Some((packet, room)) = self.packets.front().zip(self.rooms.front()) {
            pieces(packet, *room).into_iter().for_each(|piece| self.out.push_back(piece));
            (_, _) = (self.packets.pop_front(), self.rooms.pop_front());
        }
        while self.out.front().is_some_and(|m| says.write(m)) {
            self.out.pop_front();
        }
    }
    fn hear(&mut self, m: &[u32]) {
        let ours = |what: u32| CHANNEL << 16 | what;
        match (m[0] & 0xffff, m[0] >> 16) {
            (queues::VERSION, 1) => {
                self.out.push_back(vec![1 << 16 | queues::VERSION_TAKEN, 0]);
                self.out.push_back(vec![1 << 16 | queues::VERSION, 0]);
            }
            (queues::OPEN, RADIO) => {
                assert_eq!(&unwords(&m[2..])[..7], b"IPCRTR\0");
                self.out.push_back(vec![RADIO << 16 | queues::OPENED, 0]);
                self.out.push_back(framed(&[9 << 16 | queues::OPEN, 10], b"glink_ssr\0"));
                self.out.push_back(framed(&[ours(queues::OPEN), 7], b"IPCRTR\0"));
            }
            (queues::OFFERS, RADIO) => {
                assert_eq!(m[2], 8192);
                self.rooms.push_back(m[3]);
                if !std::mem::replace(&mut self.open, true) {
                    let sizes = [8192, 8192, 1024, 1024, 256, 256, 256, 256, 256, 256, 256, 256];
                    let rooms = sizes.into_iter().zip(100..).flat_map(|(bytes, number)| [bytes, number]);
                    self.out.push_back([ours(queues::OFFERS), sizes.len() as u32].into_iter().chain(rooms).collect());
                }
            }
            (queues::DATA, RADIO) => {
                let bytes = m[2] as usize;
                self.out.push_back(vec![ours(queues::DONE_AGAIN), m[1]]);
                self.packet(&unwords(&m[4..])[..bytes]);
            }
            (queues::DONE, RADIO) => assert!(!self.rooms.contains(&m[1])),
            (queues::VERSION_TAKEN, 1) | (queues::OPENED | queues::CLOSED, _) => {}
            other => panic!("to the modem: {other:?}"),
        }
    }
    /// It tells of its services once it was greeted, one after the other.
    fn think(&mut self) {
        if self.greeted && self.told < SERVICES.len() {
            if self.told == 0 {
                self.control(2, [0; 4]);
            }
            let (service, instance, port) = SERVICES[self.told];
            self.control(4, [service, instance, 0, port]);
            self.told += 1;
        }
    }
    pub fn told_all(&self) -> bool {
        self.told == SERVICES.len() && self.packets.is_empty() && self.out.is_empty()
    }
    pub fn control(&mut self, kind: u32, words: [u32; 4]) {
        let body = unwords(&[kind, words[0], words[1], words[2], words[3]]);
        self.packets.push_back(Packet { kind, from: CONTROL, to: CONTROL, body });
    }
    /// A message to one of Radio's ports.
    pub fn tell(&mut self, from: u32, to: u32, body: Vec<u8>) {
        self.packets.push_back(Packet { kind: 1, from, to, body });
    }
    /// What Radio sent from a port to another: the messages.
    pub fn sent(&self, from: u32, to: u32) -> Vec<&[u8]> {
        self.said.iter().filter(|p| (p.kind, p.from, p.to) == (1, from, to)).map(|p| &p.body[..]).collect()
    }

    fn packet(&mut self, all: &[u8]) {
        let head = words(&all[..32]);
        let [1, kind, 1, from, 0, bytes, 0, to] = head[..] else { panic!("{head:x?}") };
        assert_eq!(all.len(), 32 + (bytes as usize).next_multiple_of(4));
        let body = all[32..32 + bytes as usize].to_vec();
        self.greeted |= kind == 2;
        let answers = if kind == 1 && body[0] == 0 { self.answer(from, to, &body) } else { vec![] };
        self.said.push(Packet { kind, from, to, body });
        answers.into_iter().for_each(|(back, answer)| self.tell(to, back, answer));
    }
    /// The answers to a request, each for a port of Radio's.
    fn answer(&mut self, from: u32, to: u32, m: &[u8]) -> Vec<(u32, Vec<u8>)> {
        let half = |at: usize| u16::from_le_bytes([m[at], m[at + 1]]);
        let (transaction, id) = (half(1), half(3));
        let good = |values: &[(u8, &[u8])]| (from, message(2, transaction, id, &[&[GOOD], values].concat()));
        let told = |port: u32, id: u16| (port, message(4, 0, id, &[]));
        match (from, id) {
            // Whether the program with Wi-Fi runs.
            (0x7000, 0x20) => vec![good(&[(0x10, &0x1fff_ffffu32.to_le_bytes())])],
            // Wi-Fi's program wants its memory, tells when it has it, when it is ready, and runs.
            (0x7001 | 0x7002, 0x2d) => {
                let piece = |i: u64| [&(0x5190_0000 + i * 0x8_0000).to_le_bytes()[..], &0x8_0000u32.to_le_bytes(), &[i as u8]].concat();
                vec![good(&[(3, &[vec![2], piece(0), piece(1)].concat())])]
            }
            (0x7001 | 0x7002, 0x2e) => vec![good(&[]), told(0x7001, 0x2b)],
            (0x7001 | 0x7002, 0x26) => vec![good(&[]), told(0x7001, 0x21)],
            (0x7001 | 0x7002, _) => {
                self.wifi |= id == 0x22;
                vec![good(&[])]
            }
            (0x7003 | 0x700c, _) => vec![good(&[])],
            (0x7004..=0x7008 | 0x700b, _) => self.network.answer(from, m).into_iter().map(|m| (from, m)).collect(),
            // The data path: its driver wants to hear when Radio is ready, and then is ready too.
            (0x700a, 0x21) => {
                self.tell(DRIVER, from, message(0, 5, 0x20, &[(0x10, &[1])]));
                if !self.slow {
                    self.tell(DRIVER, from, message(0, 6, 0x35, &[(1, &[1])]));
                }
                vec![good(&[(0x12, &[1])])]
            }
            (0x700a, 0x24) => vec![good(&[])],
            (0x7009, _) if self.refused_formats > 0 => {
                self.refused_formats -= 1;
                vec![(from, message(2, transaction, id, &[(2, &[1, 0, 0x46, 0])]))]
            }
            (0x7009, _) => {
                let format = [(0x11, 2u32), (0x12, 5), (0x13, 5), (0x15, self.together.max(1)), (0x16, 2048)].map(|(n, v)| (n, v.to_le_bytes()));
                vec![good(&format.each_ref().map(|(number, value)| (*number, &value[..])))]
            }
            _ => panic!("from {from:x} to {to}: {id:x} {:x?}", value(m, 1)),
        }
    }
}
/// A packet for one of Radio's rooms: in pieces if it is long. Its header is one of two kinds.
fn pieces(packet: &Packet, room: u32) -> Vec<Vec<u32>> {
    let Packet { kind, from, to, ref body } = *packet;
    let head = if kind == 1 {
        vec![1, kind, 0, from, 0, body.len() as u32, 1, to]
    } else {
        // Its control port in half a word.
        vec![3 | kind << 8, body.len() as u32, (from & 0xffff) << 16, 0xffff | (to & 0xffff) << 16]
    };
    let all = [unwords(&head), body.clone()].concat();
    let mut left = all.len();
    let whats = std::iter::once(queues::DATA).chain(std::iter::repeat(queues::MORE_DATA));
    let piece = |(piece, what): (&[u8], u32)| {
        left -= piece.len();
        framed(&[CHANNEL << 16 | what, room, piece.len() as u32, left as u32], piece)
    };
    all.chunks(2000).zip(whats).map(piece).collect()
}
