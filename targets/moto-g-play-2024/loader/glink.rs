//! The first talk with the audio DSP: two queues in the shared memory (GLINK), one channel on them
//! that takes commands, and the commands which bring the sound's way to the speakers up
//! (speaker_graph.py). Radio goes on from there (audio_transport.c).
use super::console::line;
use super::ext4::le32;
use super::handoff::DSP_READY;
use super::machine::{barrier, frequency, get, put, ticks, until};
use super::smem::{locked, Heap, Item};
use super::smmu::Sound;
use super::speaker::{self, Pins};
use super::{codec, payload, wlan};

const DSP: u32 = 2;
// Items of their heap: what this side is and that it is awake, how far the queues are read and
// written, and the queues.
const NEWS: u32 = 429;
const ITS_NEWS: u32 = 443;
const PLACES: u32 = 478;
const SENT: u32 = 479;
const RECEIVED: u32 = 480;

// What a message is about.
const VERSION: u32 = 0;
const VERSION_TAKEN: u32 = 1;
const OPEN: u32 = 2;
const OPENED: u32 = 4;
/// Room for messages: how long, and a number for it.
const OFFERS: u32 = 5;
const DONE: u32 = 6;
const ASK_OFFER: u32 = 7;
const OFFER_ANSWER: u32 = 8;
const DATA: u32 = 9;
const MORE_DATA: u32 = 12;
const RING_WHEN_READ: u32 = 13;
/// And the room is offered again.
const DONE_AGAIN: u32 = 14;
const SIGNALS: u32 = 15;

/// The commands' channel by this side's number. The DSP has another for it.
const COMMANDS: u32 = 1;
/// What this side has room for, four times.
const OFFERED: u32 = 2048;

fn ring(bit: u32) {
    put(0x0f11_1008, 1 << bit);
}

struct Link {
    heap: Heap,
    /// Where this side's queue is read and written, and the DSP's.
    places: usize,
    send: Item,
}
/// A whole one, which is in the queue until it is `taken`.
struct Message {
    what: u32,
    channel: u32,
    value: u32,
    queue: Item,
    at: u32,
    bytes: u32,
}
impl Message {
    /// Of what comes after the first two words.
    fn word(&self, i: u32) -> u32 {
        get(self.queue.at + ((self.at + 8 + 4 * i) % self.queue.bytes) as usize)
    }
    /// The name of a channel that opens is this one. A zero may end it.
    fn names(&self, name: &str) -> bool {
        let byte = |i: u32| (self.word(i / 4) >> (8 * (i % 4))) as u8;
        let (bytes, n) = (self.value & 0xffff, name.len() as u32);
        (bytes == n || bytes == n + 1 && byte(n) == 0) && name.bytes().zip(0..).all(|(c, i)| byte(i) == c)
    }
}

impl Link {
    fn send(&self, what: u32, channel: u32, value: u32, body: &[u32]) -> bool {
        let (read, written, room) = (get(self.places), get(self.places + 4), self.send.bytes);
        if (read | written) % 8 != 0 || read >= room || written >= room {
            return false;
        }
        let free = if written < read { read - written } else { room - written + read };
        let words = 2 + body.len().next_multiple_of(2);
        // The DSP may still have to ask for a ring.
        if free < 4 * words as u32 + 16 {
            return false;
        }
        let all = [channel << 16 | what, value].into_iter().chain(body.iter().copied()).chain([0]);
        let mut at = written;
        for word in all.take(words) {
            put(self.send.at + at as usize, word);
            at = (at + 4) % room;
        }
        put(self.places + 4, at);
        ring(8);
        true
    }
    /// The next one: Ok(None) if it is not there yet, and Err if it makes no sense.
    fn next(&self) -> Result<Option<Message>, ()> {
        // The DSP makes its queue when it is ready to.
        let Some(queue) = self.heap.find(RECEIVED).ok().flatten().filter(|q| q.bytes >= 16 && q.bytes % 8 == 0) else { return Ok(None) };
        let (at, written) = (get(self.places + 8), get(self.places + 12));
        if (at | written) % 8 != 0 || at >= queue.bytes || written >= queue.bytes || at == written {
            return Ok(None);
        }
        let there = (written + queue.bytes - at) % queue.bytes;
        let word = |i: u32| get(queue.at + ((at + 4 * i) % queue.bytes) as usize);
        let (first, value) = (word(0), word(1));
        let what = first & 0xffff;
        let bytes = match what {
            OPEN if !(1..=32).contains(&(value & 0xffff)) => return Err(()),
            OPEN => 8 + (value & 0xffff).next_multiple_of(8),
            OFFERS if value > 256 => return Err(()),
            OFFERS => 8 + 8 * value,
            DATA | MORE_DATA if there < 16 => return Ok(None),
            DATA | MORE_DATA if word(2) > queue.bytes - 16 => return Err(()),
            DATA | MORE_DATA => 16 + word(2).next_multiple_of(8),
            _ => 8,
        };
        Ok((bytes <= there).then_some(Message { what, channel: first >> 16, value, queue, at, bytes }))
    }
    /// Its place in the queue is free.
    fn taken(&self, m: &Message) {
        put(self.places + 8, (m.at + m.bytes) % m.queue.bytes);
        if m.what == RING_WHEN_READ {
            ring(8);
        }
    }
    fn offer(&self, number: u32) -> bool {
        self.send(OFFERS, COMMANDS, 1, &[OFFERED, number])
    }
    /// The DSP opens other channels too. Radio serves two of them, and shows them all.
    fn other_channel(&self, m: &Message) {
        let (to, length) = (&wlan::handoff().dsp, m.channel << 16 | m.value & 0xffff);
        line("adsp: peer GLINK_OPEN ch/len ", length as u64);
        let n = to.seen.get() as usize;
        if n < to.seen_length.len() {
            to.seen_length[n].set(length);
            to.seen_name[0][n].set(m.word(0));
            to.seen_name[1][n].set(if m.value & 0xffff > 4 { m.word(1) } else { 0 });
            to.seen.set(n as u32 + 1);
        }
        for (name, number) in [("IPCRTR", &to.questions), ("fastrpcglink-apps-dsp", &to.requests)] {
            if m.names(name) && self.send(OPENED, m.channel, 0, &[]) {
                number.set(m.channel);
            }
        }
    }

    /// Open the commands' channel: its number there.
    fn connect(&self) -> Option<u32> {
        put(self.places + 4, 0);
        put(self.places + 8, 0);
        if !self.send(VERSION, 1, 0, &[]) {
            line("modem: cannot send GLINK version ", 0);
            return None;
        }
        let (mut asked, mut opened, mut channel, mut failed) = (false, false, 0, false);
        let done = until(3_000_000, || {
            let m = match self.next() {
                Ok(None) => return false,
                Ok(Some(m)) => m,
                Err(()) => {
                    failed = true;
                    return true;
                }
            };
            // What has no answer yet, because there is no room to send it, stays there.
            let taken = match m.what {
                VERSION if m.channel == 1 => self.send(VERSION_TAKEN, 1, 0, &[]),
                VERSION_TAKEN if m.channel == 1 => {
                    if !asked {
                        asked = self.send(OPEN, COMMANDS, 10, &[u32::from_le_bytes(*b"adsp"), u32::from_le_bytes(*b"_app"), b's' as u32]);
                        line("adsp: GLINK v1 acknowledged ", asked as u64);
                    }
                    asked
                }
                OPEN if m.channel != 0 && m.names("adsp_apps") => {
                    let answered = self.send(OPENED, m.channel, 0, &[]);
                    if answered {
                        channel = m.channel;
                    }
                    answered
                }
                OPEN if m.channel != 0 => {
                    self.other_channel(&m);
                    true
                }
                OPENED if m.channel == COMMANDS && asked => {
                    opened = true;
                    true
                }
                RING_WHEN_READ => true,
                _ => {
                    line("modem: GLINK paused at command ", (m.channel << 16 | m.what) as u64);
                    failed = true;
                    return true;
                }
            };
            if taken {
                self.taken(&m);
            }
            opened && channel != 0
        });
        if !done {
            line("adsp: GLINK timeout, peer SMP2P bytes ", self.heap.find(ITS_NEWS).ok().flatten().map_or(0, |i| i.bytes) as u64);
        }
        (done && !failed).then_some(channel)
    }
}

// What the commands and their answers are (Qualcomm's GPR and APM), by the first number of each.
const START_GRAPH: u32 = 0x0100_1002;
const SET: u32 = 0x0100_1006;
const MAP: u32 = 0x0100_100c;
const UNMAP: u32 = 0x0100_100d;
/// Keep a part of the chip on: its audio core, or a clock.
const HOLD: u32 = 0x0100_100f;
const CORE: u32 = 0x0800_1032;
const CLOCK: u32 = 0x0800_102c;
const ANSWER: u32 = 0x0200_1005;
const MAPPED: u32 = 0x0200_1001;
const HELD: u32 = 0x0200_1002;
const STATE: u32 = 0x0200_1007;
/// Is it ready for commands?
const QUESTION: [u32; 8] = [24, 0, 0x1860, 0x0302, 3, 1, 0, 0x0100_1021];

/// The commands, each its size and its words. The one that is up is as it goes out: its size, 0,
/// and then its words.
struct Commands {
    left: &'static [u8],
    frame: [u32; 1024],
}
impl Commands {
    fn next(&mut self) -> bool {
        let Some((bytes, rest)) = self.left.split_first_chunk::<4>() else { return false };
        let bytes = u32::from_le_bytes(*bytes) as usize;
        if bytes < 24 || bytes % 4 != 0 || bytes / 4 + 2 > self.frame.len() || bytes > rest.len() {
            return false;
        }
        let (command, rest) = rest.split_at(bytes);
        self.left = rest;
        self.frame[..2].copy_from_slice(&[bytes as u32, 0]);
        (0..bytes / 4).for_each(|i| self.frame[2 + i] = le32(command, 4 * i));
        true
    }
    fn up(&self) -> &[u32] {
        &self.frame[..2 + self.frame[0] as usize / 4]
    }
    fn what(&self) -> u32 {
        self.frame[7]
    }
    /// Of a HOLD: what, and of the clocks which.
    fn of(&self) -> u32 {
        self.frame[13]
    }
}

/// Room for a message at the DSP: its number for it, and how long.
type Offer = (u32, u32);
/// Up to 32 of them.
struct Offers([Offer; 32], usize);
impl Offers {
    fn all(&self) -> &[Offer] {
        &self.0[..self.1]
    }
    fn add(&mut self, offer: Offer) {
        if self.1 < self.0.len() {
            self.0[self.1] = offer;
            self.1 += 1;
        } else if let Some(least) = self.0.iter_mut().min_by_key(|o| o.1).filter(|o| o.1 < offer.1) {
            *least = offer;
        }
    }
    fn take(&mut self, i: usize) -> Offer {
        self.1 -= 1;
        self.0.swap(i, self.1);
        self.0[self.1]
    }
}

struct Talk<'a> {
    link: &'a Link,
    channel: u32,
    offers: Offers,
    /// Those with a command in them.
    used: Offers,
    largest: u32,
    /// It said that it takes commands. Until then it is asked four times a second.
    ready: bool,
    ask_at: u64,
    asked: u32,
    commands: Commands,
    /// The one that is up is on its way.
    sent: bool,
    /// Room was asked for, for the command with this number.
    wants_offer: Option<u32>,

    /// Something failed: only what undoes the rest is still sent.
    undo: bool,
    /// The DSP's number for the calibration while it reads that.
    calibration: u32,
    pins: Option<Pins>,
    memory: Option<Sound>,
    codec: u32,
}
impl Talk<'_> {
    fn speak(&mut self) {
        let link = self.link;
        if !self.ready {
            if let Some(last) = self.offers.1.checked_sub(1).filter(|_| ticks() >= self.ask_at) {
                if link.send(DATA, COMMANDS, self.offers.0[last].0, &QUESTION) {
                    self.offers.1 = last;
                    self.asked += 1;
                    self.ask_at = ticks() + frequency() / 4;
                }
            }
            return;
        }
        if self.sent {
            return;
        }
        let (bytes, number) = (self.commands.frame[0], self.commands.frame[6]);
        let offer = self.offers.all().iter().position(|o| o.1 >= bytes).filter(|_| self.used.1 < 32);
        if let Some(i) = offer.filter(|&i| link.send(DATA, COMMANDS, self.offers.0[i].0, self.commands.up())) {
            let offer = self.offers.take(i);
            self.used.add(offer);
            self.sent = true;
            line("adsp: speaker command sent ", self.commands.what() as u64);
        } else if self.wants_offer != Some(number) && link.send(ASK_OFFER, COMMANDS, bytes, &[]) {
            self.wants_offer = Some(number);
        }
    }

    /// One turn. True: there is no other.
    fn turn(&mut self) -> bool {
        self.speak();
        let link = self.link;
        let m = match link.next() {
            Ok(None) => return false,
            Ok(Some(m)) => m,
            Err(()) => return true,
        };
        let ours = m.channel == self.channel;
        match m.what {
            DATA | MORE_DATA => return self.listen(&m),
            OFFERS if ours => {
                for (bytes, number) in (0..m.value).map(|i| (m.word(2 * i), m.word(2 * i + 1))).filter(|o| o.0 >= QUESTION[0]) {
                    if bytes > self.largest {
                        self.largest = bytes;
                        line("adsp: largest receive intent ", bytes as u64);
                    }
                    self.offers.add((number, bytes));
                }
            }
            DONE | DONE_AGAIN if ours => {
                let used = self.used.all().iter().position(|o| o.0 == m.value).map(|i| self.used.take(i));
                if m.what == DONE_AGAIN && self.offers.1 < 32 {
                    self.offers.add(used.unwrap_or((m.value, QUESTION[0])));
                }
            }
            ASK_OFFER if ours => {
                line("adsp: requested receive bytes ", m.value as u64);
                if !link.send(OFFER_ANSWER, COMMANDS, 0, &[]) {
                    return true;
                }
            }
            OFFER_ANSWER => line("adsp: intent request ack ", m.value as u64),
            OPEN if !ours => link.other_channel(&m),
            OPEN | OFFERS | ASK_OFFER | DONE | DONE_AGAIN | RING_WHEN_READ | SIGNALS => {}
            _ => {
                line("modem: QRTR paused at GLINK command ", (m.channel << 16 | m.what) as u64);
                return true;
            }
        }
        link.taken(&m);
        false
    }
    fn listen(&mut self, m: &Message) -> bool {
        let bytes = m.word(0);
        let answer: [u32; 12] = core::array::from_fn(|i| if 4 * i as u32 + 4 < m.bytes - 4 { m.word(i as u32) } else { 0 });
        if bytes >= 24 {
            line("adsp: received opcode ", answer[7] as u64);
        }
        let whole = m.channel == self.channel && (1..=4).contains(&m.value) && answer[1] == 0;
        if whole && !self.link.send(DONE, COMMANDS, m.value, &[]) {
            return true;
        }
        // Its room is offered again before anything here takes its time.
        self.link.taken(m);
        if whole && !self.link.offer(m.value) {
            return true;
        }
        whole && m.what == DATA && bytes <= OFFERED && self.answered(bytes, &answer, m.queue)
    }

    fn answered(&mut self, bytes: u32, answer: &[u32; 12], queue: Item) -> bool {
        let what = answer[7];
        if bytes == 28 && answer[2] == 0x1c60 && what == STATE {
            line("adsp: SPF state ", answer[8] as u64);
            if answer[8] == 1 && !self.ready {
                self.ready = true;
                return !self.commands.next();
            }
            return false;
        }
        let command = &self.commands;
        // What it answers to, and how that went.
        let (fits, status) = match what {
            ANSWER if bytes >= 32 => (answer[8] == command.what(), answer[9]),
            HELD if bytes >= 32 => (command.what() == HOLD && command.frame[5] == 2 && answer[8] == command.of(), answer[9]),
            MAPPED if bytes == 28 => (command.what() == MAP, 0),
            _ => return false,
        };
        if matches!(what, ANSWER | HELD) {
            line("adsp: response to ", answer[8] as u64);
        }
        line("adsp: response status ", status as u64);
        if !self.sent || !fits || answer[6] != command.frame[6] {
            return false;
        }
        if what == MAPPED && command.frame[10] == 0x1000_0000 {
            // The last one. Radio plays from here on.
            self.hand_over(queue, answer[8]);
            return true;
        }
        if what == MAPPED {
            self.calibration = answer[8];
        }
        if !self.follow(status == 0) {
            self.undo = true;
        }
        !self.go_on()
    }
    /// What this side does when a command is done. False if that fails, or the command did.
    fn follow(&mut self, good: bool) -> bool {
        let (what, of, which) = (self.commands.what(), self.commands.of(), self.commands.frame[17]);
        if what == HOLD && of == CLOCK && which != 0x100 {
            line("codec: clock id/status ", (which as u64) << 32 | !good as u64);
            if good && which == 0x308 {
                super::console::serve();
                self.codec = codec::wake();
            }
        }
        if !good {
            return false;
        }
        match what {
            HOLD if of == CORE => {
                self.pins = Some(Pins::take());
                self.memory = Sound::open(payload::speaker_calibration());
                line("speaker: dedicated PCM mapping ", self.memory.is_some() as u64);
                return self.memory.is_some();
            }
            // The speakers'.
            START_GRAPH if which == 0xb000_0002 => return speaker::clocks_run(),
            UNMAP => {
                self.calibration = 0;
                if let Some(memory) = &mut self.memory {
                    memory.close_calibration();
                }
            }
            _ => {}
        }
        true
    }
    /// The next command. False if there is none.
    fn go_on(&mut self) -> bool {
        loop {
            if !self.commands.next() {
                return false;
            }
            if !self.undo || self.commands.what() == UNMAP && self.calibration != 0 {
                break;
            }
        }
        let frame = &mut self.commands.frame;
        match frame[7] {
            SET if frame[8] != 0 => frame[10] = self.calibration,
            UNMAP => frame[8] = self.calibration,
            _ => {}
        }
        self.sent = false;
        true
    }

    fn hand_over(&self, receive: Item, sound: u32) {
        let to = &wlan::handoff().dsp;
        to.places.set(self.link.places as u64);
        for (to, from) in [(&to.send, self.link.send), (&to.receive, receive)] {
            to.at.set(from.at as u64);
            to.bytes.set(from.bytes);
        }
        to.channel.set(self.channel);
        to.sound.set(sound);
        // One of its commands to play takes 72 bytes.
        let good = self.offers.all().iter().filter(|o| o.1 >= 72);
        to.offers.set(good.clone().count() as u32);
        to.offer.iter().zip(good).for_each(|(to, offer)| to.set(offer.0));
        barrier();
        wlan::handoff().dsp_ready.set(DSP_READY);
    }
    /// Nothing is left as it was only for this.
    fn end(self) {
        speaker::silence();
        if let Some(pins) = self.pins {
            pins.give_back();
        }
        if let Some(memory) = self.memory {
            memory.close();
        }
    }
}

/// Talk to the DSP, which runs its firmware by now. What of the sound chip works (codec.rs).
pub fn start() -> u32 {
    let (ready, to) = (&wlan::handoff().dsp_ready, &wlan::handoff().dsp);
    [ready, &to.questions, &to.requests, &to.seen].into_iter().for_each(|word| word.set(0));
    let Ok(heap) = Heap::open(|hosts| hosts == DSP || hosts == DSP << 16) else {
        line("modem: SMEM partition unavailable ", 0);
        return 0;
    };
    let items = locked(|| [(NEWS, 340), (PLACES, 32), (SENT, 16384)].map(|(number, bytes)| heap.own(number, bytes)));
    let Some([Some(news), Some(places), Some(send)]) = items else {
        line("modem: cannot reserve SMEM queues ", 0);
        return 0;
    };
    let text = |t: &[u8; 4]| u32::from_le_bytes(*t);
    // Two entries, and in the second that this processor is awake.
    let words = [
        0, 0, DSP << 16, 2 << 16 | 16, 0,
        text(b"mast"), text(b"er-k"), text(b"erne"), text(b"l\0\0\0"), 0,
        text(b"slee"), text(b"psta"), text(b"te\0\0"), 0, 1 << 12,
    ];
    for (i, word) in words.into_iter().enumerate() {
        put(news.at + 4 * i, word);
    }
    put(news.at, text(b"$SMP"));
    put(news.at + 4, 1); // the last: it counts from now on
    ring(10);

    let link = Link { heap, places: places.at, send };
    let Some(channel) = link.connect() else { return 0 };
    line("adsp: GPR adsp_apps channel open ", channel as u64);
    let mut talk = Talk {
        link: &link,
        channel,
        offers: Offers([(0, 0); 32], 0),
        used: Offers([(0, 0); 32], 0),
        largest: 0,
        ready: false,
        ask_at: 0,
        asked: 0,
        commands: Commands { left: payload::speaker_commands(), frame: [0; 1024] },
        sent: false,
        wants_offer: None,
        undo: false,
        calibration: 0,
        pins: None,
        memory: None,
        codec: 0,
    };
    if (1..=4).all(|number| link.offer(number)) && !until(12_000_000, || talk.turn()) {
        line("adsp: SPF readiness attempts ", talk.asked as u64);
    }
    let codec = talk.codec;
    if ready.get() != DSP_READY {
        talk.end();
    }
    codec
}

