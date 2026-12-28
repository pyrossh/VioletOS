//! The DSP's programs ask this processor for files (files.rs) by remote calls, FastRPC. It works
//! the other way round: this side calls the DSP's listener, which answers with what a program asks
//! for, and the next call brings what became of it. The sensors come up only with their files.
use super::super::machine::{barrier, bytes, get, put};
use super::super::queues::{Channel, Message, Queues, DATA};
use super::files::{Files, MEMORY_BYTES};

/// The memory for calls, here and as the DSP knows it. Each call has a page of it that says what
/// the call takes and returns.
const HERE: usize = 0xc694_0000;
const THERE: u64 = 0x3_8000_0000;
/// The answer to the last request, the next request, and one that is too long for that.
const ANSWER: u32 = 0x8000;
const ANSWER_BYTES: u32 = 8192;
const REQUEST: u32 = 0xa000;
const REQUEST_BYTES: u32 = 8192;
const LONG: u32 = 0xc000;
const LONG_BYTES: u32 = 16384;
const FILES: u32 = 0x1_0000;

/// A call to the DSP. Its answer has the same number.
struct Call {
    number: u32,
    page: u32,
    /// This side's program and thread, as the DSP numbers them.
    from: [u32; 2],
    whom: u32,
    /// Which of its calls, and how many pieces that takes and returns.
    what: u32,
}
const PROGRAM: u32 = 100;
const fn call(number: u32, page: u32, from: [u32; 2], whom: u32, what: u32) -> Call {
    Call { number, page, from, whom, what }
}
/// This program is there; it wants to hear requests.
const ATTACH: Call = call(1, 0, [0, 1], 1, 0x0001_0000);
const LISTEN: Call = call(2, 0x1000, [PROGRAM, 1], 3, 0x0300_0000);
/// What became of the last request, and give the next; and all of one that was too long.
const NEXT: Call = call(3, 0x2000, [PROGRAM, 1], 3, 0x0402_0200);
const FETCH: Call = call(6, 0x7000, [PROGRAM, 1], 3, 0x0501_0200);
/// Open the library that brings others the requests, and start it.
const OPEN: Call = call(4, 0x5000, [PROGRAM, 2], 0, 0x0002_0200);
const START: Call = call(5, 0x6000, [PROGRAM, 2], 0, 0);
const LIBRARY: &[u8; 22] = b"adsp_default_listener\0";

/// How far something is that is done once.
#[derive(Clone, Copy, PartialEq)]
enum Once {
    Not,
    Asked,
    Done,
}
use Once::*;

/// A request: its number, whom it is for, which call, and how many bytes it gives.
type Request = [u32; 4];

pub struct Calls {
    pub channel: Channel<8>,
    files: &'static mut Files<'static>,
    attached: Once,
    listens: Once,
    library: Once,
    started: Once,
    /// The library by its number there, and where in the page the DSP writes that.
    library_is: u32,
    library_at: u32,
    /// Where in the page the DSP writes the next request, while it is asked for that.
    next_at: u32,
    waits: bool,
    /// A long request, and whether it is on its way.
    long: Option<(Request, bool)>,
    /// Of the last request: its number, what became of it, and how long the answer is.
    last: [u32; 3],
    pub requests: u32,
    pub answers: u32,
}

/// What a call takes or returns.
enum Piece<'a> {
    None,
    Words(&'a [u32]),
    Text(&'a [u8]),
    Room(u32),
    /// Somewhere else in the memory: where, and how long.
    At(u32, u32),
}
use Piece::{At, Room, Text, Words};

impl Calls {
    pub const fn new(files: &'static mut Files<'static>) -> Self {
        Calls {
            channel: Channel::new(3),
            files,
            attached: Not,
            listens: Not,
            library: Not,
            started: Not,
            library_is: 0,
            library_at: 0,
            next_at: 0,
            waits: false,
            long: None,
            last: [0, u32::MAX, 0],
            requests: 0,
            answers: 0,
        }
    }
    pub fn start(&mut self) {
        if let Some(memory) = bytes(HERE + FILES as usize, MEMORY_BYTES).first_chunk() {
            self.files.start(memory);
        }
    }
    /// The sensors have what they ask for as they start, as far as this side can tell.
    pub fn settled(&self) -> bool {
        self.started == Done || self.requests >= 1500
    }
    /// 1 and 2: attached, 3 and 5: it listens.
    pub fn stage(&self) -> u32 {
        match (self.attached, self.listens) {
            (Not, _) => 0,
            (Asked, _) => 1,
            (_, Not) => 2,
            (_, Asked) => 3,
            (_, Done) => 5,
        }
    }

    pub fn hear(&mut self, m: &Message) {
        if m.what != DATA || m.word(1) != 0 || m.word(0) < 16 {
            return;
        }
        let (number, error) = (m.word(2) >> 6, m.word(4));
        let good = error == 0;
        self.answers = self.answers.wrapping_add(1);
        if number == ATTACH.number && self.attached == Asked && good {
            self.attached = Done;
        } else if number == LISTEN.number && self.listens == Asked && good {
            self.listens = Done;
        } else if number == NEXT.number {
            self.waits = false;
            if good && self.next_at != 0 {
                let request: Request = [0, 4, 8, 12].map(|i| word(self.next_at + i));
                match request[3] {
                    0..=REQUEST_BYTES => self.answer(request, REQUEST),
                    0..=LONG_BYTES => self.long = Some((request, false)),
                    _ => self.last = [request[0], 14, 0],
                }
            }
        } else if number == FETCH.number {
            match self.long.take() {
                Some((request, true)) if good => self.answer(request, LONG),
                Some((request, true)) => self.last = [request[0], error, 0],
                early => self.long = early,
            }
        } else if number == OPEN.number && self.library == Asked && good {
            self.library_is = word(self.library_at);
            if self.library_is != 0 && word(self.library_at + 4) == 0 {
                self.library = Done;
            }
        } else if number == START.number && self.started == Asked {
            self.started = Done;
        }
    }
    fn answer(&mut self, [number, whom, what, given]: Request, at: u32) {
        self.requests = self.requests.wrapping_add(1);
        let place = |at: u32, count: u32| bytes(HERE + at as usize, count as usize);
        let (error, used) = self.files.answer(whom, what, place(at, given), place(ANSWER, ANSWER_BYTES));
        self.last = [number, error, used];
    }

    /// The next calls.
    pub fn go_on(&mut self, link: &Queues) {
        if !self.channel.can_send() {
            return;
        }
        // This asks only once: from then on the DSP takes each message again and again.
        self.channel.ask(link, 64);
        if self.attached == Not {
            if self.call(link, ATTACH, &[Words(&[PROGRAM])]).is_some() {
                self.attached = Asked;
            }
            return;
        }
        if self.attached == Done && self.listens == Not && self.call(link, LISTEN, &[]).is_some() {
            self.listens = Asked;
        }
        if self.listens != Done {
            return;
        }
        if self.library == Not {
            let lengths = [LIBRARY.len() as u32, 255];
            if let Some(at) = self.call(link, OPEN, &[Words(&lengths), Text(LIBRARY), Room(8), Room(255)]) {
                self.library_at = at;
                self.library = Asked;
            }
        } else if self.library == Done && self.started == Not {
            if self.call(link, Call { whom: self.library_is, ..START }, &[]).is_some() {
                self.started = Asked;
            }
        }
        match self.long {
            Some((request, false)) => {
                if self.call(link, FETCH, &[Words(&[request[0], 0, LONG_BYTES]), At(LONG, LONG_BYTES), Room(4)]).is_some() {
                    self.long = Some((request, true));
                }
            }
            None if !self.waits => {
                let [number, error, used] = self.last;
                let answer = if used == 0 { Piece::None } else { At(ANSWER, used) };
                let given = [number, error, used, REQUEST_BYTES];
                if let Some(at) = self.call(link, NEXT, &[Words(&given), answer, Room(16), At(REQUEST, REQUEST_BYTES)]) {
                    self.next_at = at;
                    self.waits = true;
                }
            }
            _ => {}
        }
    }
    /// Where in the memory its third piece is; None if there is no room for the call now.
    fn call(&mut self, link: &Queues, call: Call, pieces: &[Piece]) -> Option<u32> {
        if self.channel.count()[0] == 0 {
            return None;
        }
        let third = pack(call.page, pieces);
        let [low, high] = halves(THERE + call.page as u64);
        let [program, thread] = call.from;
        let message = [program, thread, call.number << 6 | 2, 0, call.whom, call.what, low, high, 4096, 0];
        self.channel.send(link, &message).then_some(third)
    }
}

fn word(at: u32) -> u32 {
    get(HERE + at as usize)
}
fn halves(v: u64) -> [u32; 2] {
    [v as u32, (v >> 32) as u32]
}
/// Write a call's page: where each piece is and how long, whether there is one, and the whole
/// pages it is in; then the pieces themselves. Returns where the third one is.
fn pack(page: u32, pieces: &[Piece]) -> u32 {
    let put = |at: u32, v: u64| {
        let at = HERE + (page + at) as usize;
        halves(v).into_iter().zip([0, 4]).for_each(|(v, i)| put(at + i, v));
    };
    (0..4096).step_by(8).for_each(|at| put(at, 0));
    let count = pieces.len() as u32;
    let mut free = (40 * count + 484).next_multiple_of(128);
    let mut third = 0;
    for (i, piece) in (0..).zip(pieces) {
        let (at, long) = match piece {
            Piece::None => (0, 0),
            Words(words) => (page + free, 4 * words.len() as u32),
            Text(text) => (page + free, text.len() as u32),
            Room(long) => (page + free, *long),
            At(at, long) => (*at, *long),
        };
        put(16 * count + 8 * i, (long != 0) as u64 | (i as u64) << 32);
        if long == 0 {
            continue;
        }
        put(16 * i, THERE + at as u64);
        put(16 * i + 8, long as u64);
        put(24 * count + 16 * i, THERE + (at & !4095) as u64);
        put(24 * count + 16 * i + 8, (at % 4096 + long).next_multiple_of(4096) as u64);
        let to = bytes(HERE + at as usize, long as usize).iter();
        match piece {
            Words(words) => to.zip(words.iter().flat_map(|word| word.to_le_bytes())).for_each(|(to, b)| to.set(b)),
            Text(text) => to.zip(*text).for_each(|(to, b)| to.set(*b)),
            _ => {}
        }
        if i == 2 {
            third = at;
        }
        if !matches!(piece, At(..)) {
            free = (free + long).next_multiple_of(128);
        }
    }
    barrier();
    third
}
