//! What is agreed with the modem before packets go: with its data path's driver (IPA) where what
//! is in the data path's memory, with its ports (DPM) which ends of it are used, and with its data
//! service (WDA) what a packet looks like on the way.
use super::super::qmi::{self, u32_at, Message, Writer};
use super::super::{answer, result, word, Address};
use super::chip::{end, CONTEXTS, FROM_RADIO, HEADERS, IPA, MODEM, QUOTAS, TO_RADIO, V4_FILTERS, V4_ROUTES, V6_FILTERS, V6_ROUTES};
use super::rings::BUFFER;
use super::{filters, Data, Radio, Text};

/// The modem's services, and the ports here that speak with them.
pub const WDA: u32 = 0x1a;
pub const DPM: u32 = 0x2f;
pub const DRIVER: u32 = 0x31;
pub const WDA_PORT: u32 = 0x7009;
pub const DRIVER_PORT: u32 = 0x700a;
pub const DPM_PORT: u32 = 0x700c;

/// The kinds of end the modem may know the data path by, and which of that kind. The last: none.
const ENDS: [[u32; 2]; 5] = [[4, 1], [4, 0], [5, 1], [5, 0], [0, 0]];
const EMBEDDED: [u32; 2] = ENDS[0];
/// So many looks are waited for an answer, or before it all is tried again, and so often.
const LOOKS: u8 = 64;
const ROUNDS: u8 = 16;

#[derive(Clone, Copy, PartialEq)]
enum Asked {
    No,
    /// So many looks ago.
    Yes(u8),
    Answered(bool),
}
pub struct Talk {
    transaction: u16,
    pub wda: Option<Address>,
    dpm: Option<Address>,
    pub driver: Option<Address>,
    /// The program that asked to hear when this side is ready.
    pub listener: Option<Address>,
    port: Asked,

    pub begun: bool,
    pub begun_ok: bool,
    pub told: bool,
    pub ready: bool,

    /// The format was asked for with the end of this number in `ENDS`.
    pub format_asked: bool,
    pub format: bool,
    end: u8,
    /// None of them was right: the modem is asked what it has, and then it begins anew.
    refused: bool,
    asked_back: Asked,
    waits: u8,
    rounds: u8,
    /// So many packets may come in one piece.
    pub together: u32,
    /// What the registers say was looked at after that.
    pub checked: bool,

    pub format_error: u16,
    pub driver_error: u16,
    filters: u32,
}
/// For the diagnosis: what the modem's driver said.
pub struct Heard {
    pub messages: u8,
    pub listens: bool,
    pub filters: bool,
    pub config: bool,
    pub ready: bool,
    pub ready_whole: bool,
    pub ready_state: bool,
    pub answered: bool,
}

/// Why it is a failure, in one number.
fn error(result: Option<Result<(), u16>>) -> u16 {
    result.and_then(Result::err).filter(|error| *error != 0).unwrap_or(0xffff)
}
fn pair(values: [u32; 2]) -> [u8; 8] {
    let mut bytes = [0; 8];
    bytes.as_chunks_mut().0.iter_mut().zip(values).for_each(|(to, value)| *to = value.to_le_bytes());
    bytes
}

impl Heard {
    /// The bits USB shows of it, and the messages.
    pub fn word(&self) -> u32 {
        let bits = [self.listens, self.filters, self.config, self.ready, self.ready_whole, self.ready_state, self.answered];
        bits.into_iter().enumerate().fold((self.messages as u32) << 8, |word, (i, bit)| word | (bit as u32) << i)
    }
    pub const NONE: Self = Heard {
        messages: 0,
        listens: false,
        filters: false,
        config: false,
        ready: false,
        ready_whole: false,
        ready_state: false,
        answered: false,
    };
}

impl Talk {
    /// All zeros.
    pub const NEW: Self = Talk {
        transaction: 0,
        wda: None,
        dpm: None,
        driver: None,
        listener: None,
        port: Asked::No,
        begun: false,
        begun_ok: false,
        told: false,
        ready: false,
        format_asked: false,
        format: false,
        end: 0,
        refused: false,
        asked_back: Asked::No,
        waits: 0,
        rounds: 0,
        together: 0,
        checked: false,
        format_error: 0,
        driver_error: 0,
        filters: 0,
    };
    /// The end the modem is told, for the diagnosis.
    pub fn end(&self) -> [u32; 2] {
        ENDS[self.end as usize]
    }
    fn next(&mut self) -> u16 {
        self.transaction = self.transaction.wrapping_add(1);
        self.transaction.wrapping_add(1)
    }
    fn begin_formats(&mut self) {
        (self.end, self.format_asked, self.refused, self.waits, self.asked_back) = (0, false, false, 0, Asked::No);
    }
    fn next_end(&mut self) {
        if (self.end as usize) < ENDS.len() - 1 {
            self.end += 1;
            self.format_asked = false;
        } else {
            (self.refused, self.waits) = (true, 0);
        }
    }
}

impl Data {
    /// A service of the modem's is there, or is gone.
    pub fn service(&mut self, service: u32, at: Option<Address>, around: &impl Radio) {
        let talk = &mut self.now.talk;
        match service {
            DRIVER => {
                talk.driver = at;
                if at.is_none() {
                    (talk.ready, talk.begun) = (false, false);
                }
            }
            WDA => {
                talk.wda = at;
                if at.is_none() {
                    talk.begin_formats();
                    (talk.format, talk.rounds) = (false, 0);
                }
            }
            DPM => {
                let is_new = talk.dpm.is_none();
                talk.dpm = at;
                if at.is_none() {
                    talk.port = Asked::No;
                } else if is_new {
                    around.note("ipa: dpm svc up", at.map_or(0, |at| at.port as u64));
                    if talk.refused && !talk.format {
                        talk.begin_formats();
                    }
                }
            }
            _ => {}
        }
    }

    /// Say what is to be said now. Each question waits for the one before it.
    pub fn say(&mut self, around: &impl Radio) {
        let talk = &self.now.talk;
        for (service, known) in [(WDA, talk.wda), (DRIVER, talk.driver), (DPM, talk.dpm)] {
            if let (None, Some(at)) = (known, around.service(service)) {
                self.service(service, Some(at), around);
            }
        }
        let (memory, runs) = (self.memory(), self.now.runs);
        let talk = &mut self.now.talk;
        let mut out = [0; 160];
        if talk.ready {
            talk.ask_port(&mut out, around);
            talk.try_again(&mut out, around);
        }
        if let Some(driver) = talk.driver.filter(|_| runs && !talk.begun) {
            let bytes = begin(&mut out, talk.next(), memory);
            talk.begun = around.send(DRIVER_PORT, driver, &out[..bytes]);
        }
        talk.tell_ready(&mut out, around);
        let port_done = talk.dpm.is_none() || matches!(talk.port, Asked::Answered(_));
        let wants = talk.ready && port_done && !talk.format && !talk.format_asked && !matches!(talk.asked_back, Asked::Yes(_));
        if let Some(wda) = talk.wda.filter(|_| wants) {
            let bytes = format(&mut out, talk.next(), talk.end());
            talk.format_asked = around.send(WDA_PORT, wda, &out[..bytes]);
        }
        if talk.format && !talk.checked {
            talk.checked = true;
            if self.packets_sent == 0 && !self.delays.spoke() {
                check(around);
            }
        }
    }

    /// A message to one of the ports.
    pub fn hear(&mut self, port: u32, from: Address, packet: &[u8], around: &impl Radio) {
        let Some(m) = Message::exactly(packet) else { return };
        let is_answer = m.kind == qmi::RESPONSE;
        match (port, m.id) {
            (DPM_PORT, 0x20) if is_answer => {
                let result = result(&m);
                self.now.talk.port = Asked::Answered(result == Some(Ok(())));
                match result {
                    Some(Ok(())) => around.note("ipa: dpm open ok", from.port as u64),
                    _ => around.note("ipa: dpm open err", error(result) as u64),
                }
            }
            (WDA_PORT, 0x20 | 0x21) if is_answer => self.hear_format(&m, around),
            (DRIVER_PORT, _) => {
                self.heard.messages = self.heard.messages.wrapping_add(1);
                self.hear_driver(from, &m, around);
            }
            _ => {}
        }
    }

    /// The modem said what a packet looks like, or that the question was wrong.
    fn hear_format(&mut self, m: &Message, around: &impl Radio) {
        let (talk, asked_back) = (&mut self.now.talk, m.id == 0x21);
        if asked_back && matches!(talk.asked_back, Asked::Yes(_)) {
            talk.asked_back = Asked::Answered(false);
        }
        let result = result(m);
        // No Ethernet header, and frames.rs's both ways.
        let mut values = [None; 0x18];
        m.values.clone().for_each(|(number, value)| {
            if let Some(place) = values.get_mut(number as usize) {
                *place = u32_at(value, 0).or(*place);
            }
        });
        let known = result == Some(Ok(())) && [values[0x11], values[0x12], values[0x13]] == [Some(2), Some(5), Some(5)];
        match result {
            _ if known => {
                (talk.format, talk.refused, talk.waits) = (true, false, 0);
                talk.together = values[0x15].unwrap_or(0);
            }
            Some(Ok(())) if asked_back => {}
            Some(Ok(())) => {
                talk.format_error = 0xfffe;
                talk.next_end();
            }
            _ if asked_back => around.note("ipa: wda get err", error(result) as u64),
            _ => {
                talk.format_error = error(result);
                around.note("ipa: wda set err", talk.format_error as u64);
                talk.next_end();
            }
        }
    }

    fn hear_driver(&mut self, from: Address, m: &Message, around: &impl Radio) {
        let mut out = [0; 256];
        let talk = &mut self.now.talk;
        let taken = |out: &mut [u8]| {
            let bytes = answer(out, m, None).finish().unwrap_or(0);
            around.send(DRIVER_PORT, from, &out[..bytes])
        };
        match (m.id, m.kind) {
            // Where everything is: it knows now.
            (0x21, qmi::RESPONSE) => match result(m) {
                Some(Ok(())) => {
                    talk.begun_ok = true;
                    let waits = m.values.clone().filter(|(number, value)| *number == 0x12 && !value.is_empty()).last();
                    talk.ready |= waits.is_none_or(|(_, value)| value[0] == 0);
                    talk.tell_ready(&mut out, around);
                }
                result => talk.driver_error = error(result),
            },
            // It wants to hear when this side is ready.
            (0x20, qmi::REQUEST) => {
                self.heard.listens = true;
                talk.listener = Some(from);
                taken(&mut out);
                talk.tell_ready(&mut out, around);
            }
            (0x23, qmi::REQUEST) => {
                self.heard.filters = true;
                self.take_filters(from, m, &mut out, around);
            }
            // Sizes of its own that change nothing here.
            (0x27, qmi::REQUEST) => {
                self.heard.config = true;
                taken(&mut out);
            }
            // It is ready, whatever number it says it with.
            (0x35, qmi::REQUEST) => {
                let state = m.values.clone().find_map(|(number, value)| (number == 1).then(|| value.first().copied()).flatten());
                (self.heard.ready, self.heard.ready_whole) = (true, state.is_some());
                self.heard.ready_state = state.is_some_and(|state| state != 0);
                self.heard.answered |= taken(&mut out);
                talk.ready = true;
            }
            _ => {}
        }
    }

    fn take_filters(&mut self, from: Address, m: &Message, out: &mut [u8], around: &impl Radio) {
        let Some(filters) = filters::read(m.values.clone()) else { return };
        let first = self.now.talk.filters + 1;
        self.filter(filters.clone(), first);

        // The modem's numbers with the handles here, and the ids it chose, with how many before.
        let (mut handles, mut ids) = ([0; 1 + filters::MOST * 8], [0; 1 + filters::MOST * 4]);
        for (i, filter) in filters.enumerate() {
            handles[0] = i as u8 + 1;
            handles[1 + i * 8..][..8].copy_from_slice(&pair([filter.number, first + i as u32]));
            if let Some(id) = filter.id {
                let at = 1 + ids[0] as usize * 4;
                ids[at..][..4].copy_from_slice(&id.to_le_bytes());
                ids[0] += 1;
            }
        }
        let (count, handles, ids) = (handles[0], &handles[..1 + handles[0] as usize * 8], &ids[..1 + ids[0] as usize * 4]);
        let talk = &mut self.now.talk;
        talk.filters += count as u32;
        // The same twice: as the answer, and to the driver's own port that they are in use.
        let mut reply = answer(out, m, None);
        if count > 0 {
            reply = reply.value(0x10, handles);
        }
        if ids.len() > 1 {
            reply = reply.value(0x11, ids);
        }
        if let Some(bytes) = reply.finish() {
            around.send(DRIVER_PORT, from, &out[..bytes]);
        }
        let end = word(m.values.clone().filter(|(number, value)| *number == 0x11 && value.len() >= 4).last().map(|(_, value)| &value[..4]));
        let mut notice = Writer::new(out, qmi::REQUEST, talk.next(), 0x24)
            .value(1, &end.unwrap_or(FROM_RADIO).to_le_bytes())
            .value(2, &[0; 2])
            .value(3, handles);
        if ids.len() > 1 {
            notice = notice.value(0x17, ids);
        }
        if let Some(bytes) = notice.finish() {
            around.send(DRIVER_PORT, talk.driver.unwrap_or(from), &out[..bytes]);
        }
    }
}

impl Talk {
    fn ask_port(&mut self, out: &mut [u8], around: &impl Radio) {
        let Some(dpm) = self.dpm else { return };
        self.port = match self.port {
            Asked::No => {
                let bytes = port(out, self.next());
                if around.send(DPM_PORT, dpm, &out[..bytes]) { Asked::Yes(0) } else { Asked::No }
            }
            Asked::Yes(looks) if looks + 1 < LOOKS => Asked::Yes(looks + 1),
            Asked::Yes(_) => {
                around.note("ipa: dpm tmo", LOOKS as u64);
                Asked::Answered(false)
            }
            done => done,
        };
    }
    /// The modem knew none of the ends: ask what it has, and later begin anew.
    fn try_again(&mut self, out: &mut [u8], around: &impl Radio) {
        let Some(wda) = self.wda.filter(|_| self.refused && !self.format) else { return };
        if self.asked_back == Asked::No {
            let bytes = Writer::new(out, qmi::REQUEST, self.next(), 0x21).value(0x10, &pair(EMBEDDED)).finish().unwrap_or(0);
            let sent = around.send(WDA_PORT, wda, &out[..bytes]);
            self.asked_back = if sent { Asked::Yes(0) } else { Asked::Answered(false) };
        } else if self.rounds < ROUNDS {
            self.waits += 1;
            if self.waits >= LOOKS {
                self.rounds += 1;
                self.begin_formats();
                if self.dpm.is_some() && self.port != Asked::Answered(true) {
                    self.port = Asked::No;
                }
                around.note("ipa: wda retry", self.rounds as u64);
            }
        }
    }
    /// The modem's driver is told once that this side is ready. It wants no other message.
    fn tell_ready(&mut self, out: &mut [u8], around: &impl Radio) {
        if let Some(listener) = self.listener.filter(|_| self.begun_ok && !self.told) {
            let bytes = Writer::new(out, qmi::INDICATION, self.next(), 0x22).value(2, &[0; 4]).finish().unwrap_or(0);
            self.told = around.send(DRIVER_PORT, listener, &out[..bytes]);
        }
    }
}

/// Where the parts of the data path's memory are.
fn begin(out: &mut [u8], transaction: u16, (memory, bytes): (u32, u32)) -> usize {
    const ANDROID: u32 = 3;
    let at = |at: u32| memory + at;
    let within = |(from, bytes): (u32, u32)| pair([at(from), at(from) + bytes - 1]);
    // The routes from the first to number 7 are the modem's.
    let routes = |from: u32| pair([at(from), 7]);
    Writer::new(out, qmi::REQUEST, transaction, 0x21)
        .value(0x10, &ANDROID.to_le_bytes())
        .value(0x11, &within(HEADERS))
        .value(0x12, &routes(V4_ROUTES))
        .value(0x13, &routes(V6_ROUTES))
        .value(0x14, &at(V4_FILTERS).to_le_bytes())
        .value(0x15, &at(V6_FILTERS).to_le_bytes())
        .value(0x16, &pair([at(MODEM.0), MODEM.1]))
        .value(0x17, &TO_RADIO.to_le_bytes())
        // The modem did not fail before.
        .value(0x18, &[0])
        .value(0x19, &within(CONTEXTS))
        .value(0x1f, &at(QUOTAS.0).to_le_bytes())
        .value(0x20, &QUOTAS.1.to_le_bytes())
        .value(0x24, &pair([memory, bytes]))
        .finish()
        .unwrap_or(0)
}
/// The ends of the data path that packets take.
fn port(out: &mut [u8], transaction: u16) -> usize {
    Writer::new(out, qmi::REQUEST, transaction, 0x20)
        .pieces(0x11, &[&[1], &pair(EMBEDDED), &pair([FROM_RADIO, TO_RADIO])])
        .finish()
        .unwrap_or(0)
}
/// Packets without an Ethernet header, framed (frames.rs) and one by one.
fn format(out: &mut [u8], transaction: u16, end: [u32; 2]) -> usize {
    const FRAMED: u32 = 5;
    let mut out = Writer::new(out, qmi::REQUEST, transaction, 0x20).value(0x10, &[0]);
    for (number, value) in [(0x11, 2), (0x12, FRAMED), (0x13, FRAMED), (0x15, 1), (0x16, BUFFER as u32)] {
        out = out.value(number, &value.to_le_bytes());
    }
    if end[0] != 0 {
        out = out.value(0x17, &pair(end)).value(0x18, &[0; 4]);
    }
    out.value(0x1b, &1u32.to_le_bytes()).value(0x1c, &(BUFFER as u32).to_le_bytes()).finish().unwrap_or(0)
}
/// What the data path's registers say once all is agreed on.
fn check(around: &impl Radio) {
    const COUNTER: usize = 0x1f0;
    const DROPS: usize = 0x1fc;
    const JOINING: usize = 0xb4;
    const JOIN: usize = 0x824;
    let values = [IPA.get(end(TO_RADIO, JOIN)), IPA.get(end(FROM_RADIO, JOIN)), IPA.get(JOINING), IPA.get(COUNTER)];
    let mut text = Text::<47>::EMPTY;
    for ((name, value), digits) in [&b"ipa: rb 9="[..], b" 1=", b" a=", b" c="].into_iter().zip(values).zip([8, 8, 8, 3]) {
        text.add(name);
        text.add_hex(value, digits);
    }
    let low = |value: u32| value as u64 & 0xffff;
    around.note(text.as_str(), (values[0] as u64) << 32 | low(values[3]) << 16 | low(IPA.get(DROPS)));
}
