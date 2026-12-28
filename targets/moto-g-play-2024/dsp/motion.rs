//! The motion sensor. Programs on the DSP offer services, by QRTR: each message says from which
//! node and port it is and to which it goes. One of the services has the sensors (sensors.rs).
use super::super::machine::{barrier, frequency, ticks};
use super::super::queues::{Channel, Message, Queues, DATA};
use super::super::shared::Shared;
use super::sensors::{self, Name, Readings};

type Word = Shared<u32>;
/// What power.rs reads, and the computer over USB.
#[repr(C)]
pub struct Page {
    magic: Word,
    state: Word,
    /// Which sensor it is, and how far the reading is to be relied on.
    id: Word,
    /// Readings so far. It changes after the reading did.
    count: Word,
    xyz: [Shared<i32>; 3],
    links: Word,
    /// The services on the DSP: number and port.
    services: [Word; 7],
    room: Word,
    calls: Word,
    /// What the last report was refused for, and its length; what the last answer refused.
    refused: Word,
    answer: Word,
    /// Of the last reading, as the DSP counts.
    time: Word,
    name: [Word; 4],
}
const MAGIC: u32 = 0x4343_4156;

/// How far it is, by the numbers that others know.
#[derive(Clone, Copy, PartialEq)]
enum State {
    Reads = 1,
    /// The DSP's services are not known yet; they are; one was asked for the sensor.
    Starts = 2,
    HasService = 3,
    Asked = 4,
    HasSensor = 5,
    Refused = 6,
}

// QRTR's messages.
const TO_PROGRAM: u32 = 1;
const HELLO: u32 = 2;
const NEW_SERVICE: u32 = 4;
/// "Send more": some messages ask for that.
const GO_ON: u32 = 7;
const NODE: u32 = 1;
/// The port for messages about services and nodes.
const CONTROL: u32 = 0xffff_fffe;
/// This side's ports: for which sensor it is, for its readings and for its name.
const FINDS: u32 = 0x5001;
const READS: u32 = 0x5003;
const NAMES: u32 = 0x5004;
const PORTS: [u32; 3] = [FINDS, READS, NAMES];
/// The sensors' word for this one.
const KIND: &[u8] = b"accel";

/// Room for a QMI message, in words, and for one from the DSP, in bytes.
const ASK: usize = 64;
const TOLD: usize = 4096;
pub type Room = [u8; TOLD];

pub struct Motion {
    pub channel: Channel<16>,
    /// The number of the last room that the DSP was offered.
    pub offered: u32,
    greeted: bool,
    greets: bool,
    /// Node and port to be told to go on, and the port here that this is about.
    owed: Option<[u32; 3]>,
    /// Node and port of the service with the sensors.
    service: Option<[u32; 2]>,
    services: usize,
    state: State,
    asked: u32,
    ask_at: u64,
    readings: Option<Readings>,
    readings_asked: bool,
    name_asked: bool,
    kind: u32,
    heard: u32,
    pub done: u32,
    told: &'static mut Room,
}

impl Motion {
    pub const fn new(told: &'static mut Room) -> Self {
        Motion {
            channel: Channel::new(2),
            offered: 0,
            greeted: false,
            greets: false,
            owed: None,
            service: None,
            services: 0,
            state: State::Starts,
            asked: 0,
            ask_at: 0,
            readings: None,
            readings_asked: false,
            name_asked: false,
            kind: 0,
            heard: 0,
            done: 0,
            told,
        }
    }
    pub fn start(&mut self, page: &Page) {
        page.xyz.iter().for_each(|axis| axis.set(0));
        let rest = [&page.count, &page.room, &page.calls, &page.refused, &page.answer, &page.time];
        page.services.iter().chain(&page.name).chain(rest).for_each(|word| word.set(0));
        page.id.set(4 << 8);
        page.state.set(self.state as u32);
        page.magic.set(MAGIC);
    }

    fn say(&mut self, link: &Queues, kind: u32, from: u32, [node, port]: [u32; 2], what: &[u32], bytes: usize) -> bool {
        let mut message = [0; 8 + ASK];
        message[..8].copy_from_slice(&[1, kind, NODE, from, 0, bytes as u32, node, port]);
        message[8..8 + what.len()].copy_from_slice(what);
        self.channel.send(link, &message[..8 + what.len()])
    }
    fn say_go_on(&mut self, link: &Queues, [node, port, about]: [u32; 3]) -> bool {
        self.say(link, GO_ON, about, [node, port], &[GO_ON, NODE, about, 0, 0], 20)
    }
    /// Ask the sensors' service something.
    fn ask(&mut self, link: &Queues, from: u32, question: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        let mut bytes = [0; 4 * ASK];
        let (Some(service), Some(long)) = (self.service, question(&mut bytes)) else { return false };
        let words: [u32; ASK] = core::array::from_fn(|i| u32::from_le_bytes([bytes[4 * i], bytes[4 * i + 1], bytes[4 * i + 2], bytes[4 * i + 3]]));
        self.say(link, TO_PROGRAM, from, service, &words[..long.div_ceil(4)], long)
    }

    pub fn hear(&mut self, link: &Queues, m: &Message, page: &Page) {
        let bytes = m.word(0);
        let [version, kind, node, port, wants_more, long, _, to] = core::array::from_fn(|i| m.word(2 + i as u32));
        if m.what != DATA || m.word(1) != 0 || !(32..=TOLD as u32).contains(&bytes) || version != 1 {
            return;
        }
        self.heard = self.heard.wrapping_add(1);
        if wants_more != 0 && !self.say_go_on(link, [node, port, to]) {
            self.owed = Some([node, port, to]);
        }
        match kind {
            HELLO => self.greets = true,
            NEW_SERVICE if bytes >= 52 => {
                let [what, service, _, node, port] = core::array::from_fn(|i| m.word(10 + i as u32));
                if what == NEW_SERVICE && service != 0 {
                    self.has_service(service, node, port, page);
                }
            }
            TO_PROGRAM if PORTS.contains(&to) && long <= bytes - 32 => {
                for (i, word) in (10..).zip(self.told[..long as usize].chunks_mut(4)) {
                    word.copy_from_slice(&m.word(i).to_le_bytes()[..word.len()]);
                }
                self.told(to, long as usize, page);
            }
            _ => {}
        }
    }
    fn has_service(&mut self, service: u32, node: u32, port: u32, page: &Page) {
        let entry = service << 16 | port & 0xffff;
        let known = page.services[..self.services].iter().any(|known| known.get() == entry);
        if let Some(place) = page.services.get(self.services).filter(|_| !known) {
            place.set(entry);
            self.services += 1;
        }
        if service == sensors::SERVICE {
            self.service = Some([node, port]);
            if self.state == State::Starts {
                self.state = State::HasService;
            }
        }
    }
    fn told(&mut self, to: u32, long: usize, page: &Page) {
        let packet = &self.told[..long];
        if let Ok(answer) = sensors::answer(packet) {
            page.answer.set(1 << 31 | (answer.error as u32) << 16 | (answer.transaction as u32 & 0xff) << 8 | answer.refusal & 0xff);
            if to != NAMES && (answer.error != 0 || answer.refusal != 0) {
                self.state = State::Refused;
            }
            return;
        }
        let refused = match (sensors::report(packet), &mut self.readings) {
            (Err(error), _) => Err(error),
            (Ok(report), _) if to == NAMES => sensors::name(report).map(|name| {
                self.kind = kind(&name);
                page.id.set(self.kind << 8 | page.id.get() & 0xff);
                let letters = name.first_chunk::<16>().map_or([0; 4], |name| core::array::from_fn(|i| u32::from_le_bytes([name[4 * i], name[4 * i + 1], name[4 * i + 2], name[4 * i + 3]])));
                page.name.iter().zip(letters).for_each(|(to, letters)| to.set(letters));
            }),
            (Ok(report), None) if to == FINDS => sensors::found(report, KIND).map(|sensor| {
                self.readings = Some(Readings::of(sensor));
                self.state = State::HasSensor;
            }),
            (Ok(report), Some(readings)) if to == READS => readings.take(report).map(|reading| {
                page.xyz.iter().zip(reading.xyz).for_each(|(to, axis)| to.set(axis));
                page.id.set((if self.kind == 0 { 4 } else { self.kind }) << 8 | reading.reliability);
                page.time.set(reading.time as u32);
                barrier();
                page.count.set(page.count.get().wrapping_add(1));
                barrier();
                self.state = State::Reads;
            }),
            _ => Ok(()),
        };
        if let Err(error) = refused {
            page.refused.set((long as u32) << 8 | error as i8 as u8 as u32);
        }
    }

    /// `settled`: the sensors have their files.
    pub fn go_on(&mut self, link: &Queues, settled: bool) {
        if !self.channel.can_send() {
            return;
        }
        if !self.greeted {
            self.greeted = self.say(link, HELLO, CONTROL, [0, CONTROL], &[HELLO, 0, 0, 0, 0], 20);
        }
        if !self.greeted {
            return;
        }
        self.channel.ask(link, 256);
        if self.owed.is_some_and(|owed| self.say_go_on(link, owed)) {
            self.owed = None;
        }
        match self.readings.map(|readings| readings.sensor) {
            None if settled && self.service.is_some() && ticks() >= self.ask_at => {
                let number = self.asked as u16 + 1;
                if self.ask(link, FINDS, |out| sensors::find(out, number, KIND)) {
                    self.asked += 1;
                    self.ask_at = ticks() + frequency() * if self.asked < 32 { 1 } else { 5 };
                    if matches!(self.state, State::Starts | State::HasService) {
                        self.state = State::Asked;
                    }
                }
            }
            None => {}
            Some(sensor) => {
                self.readings_asked = self.readings_asked || self.ask(link, READS, |out| sensors::ask_readings(out, 0x200, sensor));
                self.name_asked = self.name_asked || self.ask(link, NAMES, |out| sensors::ask_name(out, 0x300, sensor));
            }
        }
    }
    /// What the computer sees of all this.
    pub fn show(&self, page: &Page, calls: &super::calls::Calls) {
        let [node, port] = self.service.unwrap_or_default();
        let known = [
            self.channel.opened,
            self.channel.theirs != 0,
            self.greeted,
            self.service.is_some(),
            calls.channel.opened,
            calls.channel.theirs != 0,
            self.asked != 0,
            self.greets,
        ];
        let known = known.into_iter().zip(0..).fold(0, |all, (is, bit)| all | (is as u32) << bit);
        let far = (self.readings.is_some() as u32) << 12 | (self.readings_asked as u32) << 13 | (calls.stage() & 3) << 14;
        page.links.set(known | (node & 15) << 8 | far | (port & 0xff) << 16 | (self.heard & 0xff) << 24);
        let [offers, used] = self.channel.count();
        page.room.set(offers | used << 8 | (self.asked & 0xff) << 16 | (self.done & 0xff) << 24);
        page.calls.set(calls.requests & 0xffff | (calls.answers & 0xff) << 16 | calls.stage() << 24);
        page.state.set(self.state as u32);
    }
}
/// The makes that power.rs knows; 4: another.
fn kind(name: &Name) -> u32 {
    let makes: [&[u8]; 3] = [b"stk83", b"lis2d", b"bma2x"];
    let is = |make: &&[u8]| name.windows(make.len()).any(|part| part.eq_ignore_ascii_case(make));
    makes.iter().position(is).map_or(4, |i| i as u32 + 1)
}
