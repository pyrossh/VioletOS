//! The power processor: it takes votes, and says whether it did.
use super::{put, queues, Pipe};
use std::collections::VecDeque;

const MEMORY: usize = 0x045f_0000;
const QUEUE: [(usize, u32); 2] = [(0x100, 0x400), (0x2000, 0x200)];
/// Its number for the one channel.
const OURS: u32 = 7;
const NAME: &[u8] = b"rpm_requests\0";

/// Its list of everybody's queues.
pub fn prepare() {
    let list = MEMORY + 0x6f00;
    let word = |name: &[u8; 4]| u32::from_le_bytes(*name);
    let queues = [(b"abcd", 0x3000, 0x100), (b"r2pa", 0x100, 0x400), (b"pa2r", 0x2000, 0x200)];
    let head = [word(b"0trg"), queues.len() as u32].into_iter();
    let all = head.chain(queues.iter().flat_map(|(name, at, bytes)| [word(name), *at, *bytes]));
    (0..).step_by(4).zip(all).for_each(|(at, word)| put(list + at, word));
    // Somebody used them before.
    for (at, _) in QUEUE {
        [0, 4].into_iter().for_each(|i| put(MEMORY + at + i, 16));
    }
}

/// What was wanted: the time (0: awake), the supply's kind and number, and how much of it.
#[derive(Clone, PartialEq, Debug)]
pub struct Vote {
    pub asleep: bool,
    pub what: String,
    pub number: u32,
    pub value: u64,
}
#[derive(Default)]
pub struct Power {
    out: VecDeque<Vec<u32>>,
    pub votes: Vec<Vote>,
    /// How often the channel was opened. The real one stops the phone at the second time.
    pub opened: u32,
    /// The kinds that it refuses, and those that it says nothing to.
    pub refuses: Vec<&'static str>,
    pub ignores: Vec<&'static str>,
}
impl Power {
    pub fn act(&mut self) {
        let [heard, says] = QUEUE.map(|(at, bytes)| Pipe { places: MEMORY + at, at: MEMORY + at + 8, bytes });
        while let Some(m) = heard.read() {
            match (m[0] & 0xffff, m[0] >> 16) {
                (queues::VERSION, 1) => {
                    self.out.push_back(vec![1 << 16 | queues::VERSION_TAKEN, 0]);
                    self.out.push_back(vec![1 << 16 | queues::VERSION, 0]);
                }
                (queues::OPEN, 1) => {
                    assert_eq!(&super::unwords(&m[2..])[..NAME.len()], NAME);
                    self.opened += 1;
                    // Another channel does not matter.
                    self.out.push_back(super::framed(&[9 << 16 | queues::OPEN, 6], b"other\0"));
                    self.out.push_back(super::framed(&[OURS << 16 | queues::OPEN, NAME.len() as u32], NAME));
                    self.out.push_back(vec![1 << 16 | queues::OPENED, 0]);
                }
                (queues::DATA, 1) => self.vote(&m[4..]),
                (queues::VERSION_TAKEN, 1) | (queues::OPENED, OURS) => {}
                other => panic!("to the power processor: {other:?}"),
            }
        }
        while self.out.front().is_some_and(|m| says.write(m)) {
            self.out.pop_front();
        }
    }
    fn vote(&mut self, m: &[u32]) {
        let [request, bytes, number, when, kind, which, settings] = m[..7] else { panic!("{m:x?}") };
        assert_eq!((request, bytes), (u32::from_le_bytes(*b"req\0"), settings + 20));
        let what: String = kind.to_le_bytes().into_iter().take_while(|c| *c != 0).map(char::from).collect();
        let value = m[9] as u64 | if m[8] == 8 { (m[10] as u64) << 32 } else { 0 };
        self.votes.push(Vote { asleep: when != 0, what: what.clone(), number: which, value });
        if self.ignores.contains(&&*what) {
            return;
        }
        let mut answer = vec![u32::from_le_bytes(*b"msg#"), 4, number];
        if self.refuses.contains(&&*what) {
            answer.extend([u32::from_le_bytes(*b"err\0"), 5, u32::from_le_bytes(*b"none"), 0]);
        }
        let bytes = 4 * answer.len() as u32;
        let mut all = vec![OURS << 16 | queues::DATA, 0, bytes + 8, 0, u32::from_le_bytes(*b"req\0"), bytes];
        all.extend(answer);
        all.resize(all.len().next_multiple_of(2), 0);
        self.out.push_back(all);
    }
    /// The last vote for a supply while the phone is awake.
    pub fn now(&self, what: &str, number: u32) -> Option<u64> {
        self.votes.iter().rev().find(|vote| !vote.asleep && vote.what == what && vote.number == number).map(|vote| vote.value)
    }
    /// The mobile data path has its clock.
    pub fn data_path(&self) -> bool {
        !self.refuses.contains(&"ipa") && self.now("ipa", 0).is_some_and(|khz| khz > 0)
    }
}
