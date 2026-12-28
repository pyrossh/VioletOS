//! The motion sensor's messages. A program on the audio processor owns the sensor: it is asked for
//! a sensor by kind, for that sensor's name, and for its readings. What it is asked and answers is
//! Protobuf in QMI (qmi.rs).
use super::qmi::{self, Message, Writer};

/// The service that has the sensors.
pub const SERVICE: u32 = 400;
const REQUEST: u16 = 0x20;
const REPORT: u16 = 0x21;
const LONG_REPORT: u16 = 0x22;

/// What a sensor or its answer was refused for. The numbers are shown over USB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i8)]
pub enum Error {
    Malformed = -2,
    OtherSensor = -4,
    /// Only news about the sensor, such as its settings: no reading.
    NoReading = -5,
    OtherEvent = -6,
    Count = -7,
    OtherKind = -8,
    Absent = -9,
    Old = -10,
    Range = -12,
    Reliability = -13,
}
use Error::*;

/// A sensor's own number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sensor {
    pub low: u64,
    pub high: u64,
}
/// The one that finds the others.
const FINDER: Sensor = Sensor { low: 0xabab_abab_abab_abab, high: 0xabab_abab_abab_abab };

// What a sensor is asked, and what it tells.
const NAME: u32 = 1;
const NAME_IS: u32 = 128;
const FIND: u32 = 512;
const READINGS: u32 = 513;
const FOUND: u32 = 768;
const READING: u32 = 1025;
/// News that has no reading: its name, an error, its settings, the end of a search.
fn is_news(event: u32) -> bool {
    matches!(event, 128..=131 | 133 | 768 | 769)
}

/// Readings in a second.
const RATE: u32 = 25f32.to_bits();

/// "Which sensor is of this kind?" `out` gets the message; its length comes back.
pub fn find(out: &mut [u8], transaction: u16, kind: &[u8]) -> Option<usize> {
    let mut wanted = Bytes::<80>::new();
    wanted.add(&[0x0a, kind.len() as u8]).add(kind);
    wanted.add(&[0x10, 1]); // tell of later ones too
    wanted.add(&[0x18, 0]); // not the default one only
    ask(out, transaction, FINDER, FIND, wanted.get()?, false)
}
/// "What are you called?"
pub fn ask_name(out: &mut [u8], transaction: u16, sensor: Sensor) -> Option<usize> {
    ask(out, transaction, sensor, NAME, &[], true)
}
/// "Tell me your readings from now on."
pub fn ask_readings(out: &mut [u8], transaction: u16, sensor: Sensor) -> Option<usize> {
    let rate = RATE.to_le_bytes();
    ask(out, transaction, sensor, READINGS, &[0x0d, rate[0], rate[1], rate[2], rate[3]], true)
}
fn ask(out: &mut [u8], transaction: u16, sensor: Sensor, what: u32, settings: &[u8], long: bool) -> Option<usize> {
    let mut asked = Bytes::<128>::new();
    asked.add(&[0x0a, 18, 0x09]).add(&sensor.low.to_le_bytes());
    asked.add(&[0x11]).add(&sensor.high.to_le_bytes());
    asked.add(&[0x15]).add(&what.to_le_bytes());
    asked.add(&[0x1a, 4, 0x08, 1, 0x10, 0]); // for the main processor, waking it
    if settings.is_empty() {
        asked.add(&[0x22, 0]);
    } else {
        asked.add(&[0x22, settings.len() as u8 + 2, 0x12, settings.len() as u8]).add(settings);
    }
    asked.add(&[0x38, 1]); // about sensors
    let asked = asked.get()?;
    let message = Writer::new(out, qmi::REQUEST, transaction, REQUEST)
        .pieces(1, &[&(asked.len() as u16).to_le_bytes(), asked]);
    if long { message.value(0x10, &[1]) } else { message }.finish()
}

/// The answer to a question: its transaction, and what went wrong as QMI (0: nothing) and as the
/// sensors' service see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    pub transaction: u16,
    pub error: u16,
    pub refusal: u32,
}
pub fn answer(packet: &[u8]) -> Result<Answer, Error> {
    let message = Message::read(packet).filter(|m| m.kind == qmi::RESPONSE && m.id == REQUEST).ok_or(Malformed)?;
    let mut answer = Answer { transaction: message.transaction, error: 0, refusal: 0 };
    let mut values = message.values;
    for (number, value) in values.by_ref() {
        match (number, value) {
            (0x02, [r0, r1, e0, e1]) => {
                let error = u16::from_le_bytes([*e0, *e1]);
                answer.error = if u16::from_le_bytes([*r0, *r1]) == 0 { 0 } else { error.max(1) };
            }
            (0x11, [a, b, c, d]) => answer.refusal = u32::from_le_bytes([*a, *b, *c, *d]),
            _ => {}
        }
    }
    if values.cut { Err(Malformed) } else { Ok(answer) }
}
/// What a sensor tells by itself: the report in the packet.
pub fn report(packet: &[u8]) -> Result<&[u8], Error> {
    let message = Message::read(packet)
        .filter(|m| m.kind == qmi::INDICATION && matches!(m.id, REPORT | LONG_REPORT))
        .ok_or(Malformed)?;
    let mut report = None;
    let mut values = message.values;
    for (number, value) in values.by_ref() {
        if number == 0x02 && value.len() >= 2 {
            let bytes = u16::from_le_bytes([value[0], value[1]]) as usize;
            report = Some(value[2..].get(..bytes).ok_or(Malformed)?);
        }
    }
    if values.cut { Err(Malformed) } else { report.ok_or(Malformed) }
}

/// The first sensor of this kind that the finder tells of.
pub fn found(report: &[u8], kind: &[u8]) -> Result<Sensor, Error> {
    let mut result = Err(Count);
    let mut events = 0;
    let from = each_event(report, |event| {
        events += 1;
        if result.is_err() {
            if event.what == FOUND {
                result = found_one(event.about, kind);
            } else if !is_news(event.what) {
                result = Err(OtherEvent);
            }
        }
        false
    })?;
    if from != FINDER {
        return Err(OtherSensor);
    }
    if events == 1 && result == Err(Count) { Err(NoReading) } else { result }
}
fn found_one(about: &[u8], kind: &[u8]) -> Result<Sensor, Error> {
    let (mut its_kind, mut first) = (None, None);
    for field in Fields(about) {
        match field? {
            (1, Value::Bytes(text)) if its_kind.is_none() => its_kind = Some(text),
            (2, Value::Bytes(sensor)) => {
                let sensor = Sensor::read(sensor)?;
                first.get_or_insert(sensor);
            }
            (1 | 2, _) => return Err(Malformed),
            _ => {}
        }
    }
    if its_kind.ok_or(Malformed)? != kind {
        return Err(OtherKind);
    }
    let sensor = first.ok_or(Absent)?;
    if sensor == Sensor::default() || sensor == FINDER { Err(OtherSensor) } else { Ok(sensor) }
}

/// A sensor's name; what is no letter is a question mark.
pub type Name = [u8; 23];
pub fn name(report: &[u8]) -> Result<Name, Error> {
    let mut name = None;
    each_event(report, |event| {
        if event.what == NAME_IS {
            name = name_in(event.about).ok();
        }
        name.is_some()
    })?;
    name.ok_or(Absent)
}
fn name_in(about: &[u8]) -> Result<Name, Error> {
    for field in Fields(about) {
        let (1, property) = field? else { continue };
        let (mut number, mut value) = (None, None);
        for field in Fields(property.bytes()?) {
            match field? {
                (1, Value::Number(n)) => number = Some(n),
                (2, Value::Bytes(b)) => value = Some(b),
                (1 | 2, _) => return Err(Malformed),
                _ => {}
            }
        }
        let (Some(0), Some(value)) = (number, value) else { continue };
        for field in Fields(value) {
            let (1, element) = field? else { continue };
            for field in Fields(element.bytes()?) {
                let (2, text) = field? else { continue };
                let mut name = Name::default();
                let text = text.bytes()?.iter().take_while(|c| **c != 0);
                name.iter_mut().zip(text).for_each(|(to, c)| *to = if (0x20..0x7f).contains(c) { *c } else { b'?' });
                return if name[0] == 0 { Err(Absent) } else { Ok(name) };
            }
        }
    }
    Err(Absent)
}

/// How the phone is moved, in millionths of a metre per second squared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub xyz: [i32; 3],
    /// 0 (not to be relied on) to 3.
    pub reliability: u32,
    pub time: u64,
}
/// The sensor whose readings are taken, each once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Readings {
    pub sensor: Sensor,
    last: u64,
}
impl Readings {
    pub const fn of(sensor: Sensor) -> Self {
        Readings { sensor, last: 0 }
    }
    /// The newest reading in a report. A report that is refused changes nothing, so a good copy of
    /// it can still come.
    pub fn take(&mut self, report: &[u8]) -> Result<Reading, Error> {
        let mut last = self.last;
        let mut newest = None;
        let mut error = NoReading;
        let from = each_event(report, |event| {
            if event.what == READING {
                match reading(&event, last) {
                    Ok(reading) => {
                        last = reading.time;
                        newest = Some(reading);
                    }
                    Err(e) => error = e,
                }
            } else if !is_news(event.what) {
                error = OtherEvent;
            }
            false
        })?;
        if from != self.sensor {
            return Err(OtherSensor);
        }
        self.last = last;
        newest.ok_or(error)
    }
}
fn reading(event: &Event, last: u64) -> Result<Reading, Error> {
    let mut axes = [0; 3];
    let mut count = 0;
    let mut axis = |bits: u32| {
        *axes.get_mut(count).ok_or(Count)? = bits;
        count += 1;
        Ok(())
    };
    let mut reliability = None;
    for field in Fields(event.about) {
        match field? {
            (1, Value::Four(bits)) => axis(bits)?,
            (1, Value::Bytes(all)) if all.len() % 4 == 0 => {
                all.chunks_exact(4).try_for_each(|b| axis(u32::from_le_bytes([b[0], b[1], b[2], b[3]])))?
            }
            (2, Value::Number(n)) if reliability.is_none() => reliability = Some(n),
            (1 | 2, _) => return Err(Malformed),
            _ => {}
        }
    }
    let reliability = reliability.ok_or(Malformed)?;
    if count != 3 {
        return Err(Count);
    }
    if reliability > 3 {
        return Err(Reliability);
    }
    if event.time <= last {
        return Err(Old);
    }
    let [x, y, z] = axes.map(millionths);
    Ok(Reading { xyz: [x?, y?, z?], reliability: reliability as u32, time: event.time })
}
/// 16 times the Earth's pull, the most that the sensor measures.
const MOST: u64 = 156_906_400;
/// A float's bits as millionths, rounded. Radio computes with whole numbers only.
fn millionths(bits: u32) -> Result<i32, Error> {
    let exponent = (bits >> 23 & 0xff) as i32;
    let fraction = (bits & 0x7f_ffff) as u64 | if exponent == 0 { 0 } else { 0x80_0000 };
    let value = fraction * 1_000_000;
    let value = match exponent.max(1) - 150 {
        20.. => return Err(Range),
        up @ 0.. => value << up,
        ..=-63 => 0,
        down => value + (1 << -down - 1) >> -down,
    };
    if value > MOST {
        return Err(Range);
    }
    Ok(if bits >> 31 == 1 { -(value as i32) } else { value as i32 })
}

/// Something a sensor tells.
struct Event<'a> {
    what: u32,
    time: u64,
    about: &'a [u8],
}
/// Goes through a report's events until `each` has enough; the sensor that the report is from.
fn each_event<'a>(report: &'a [u8], mut each: impl FnMut(Event<'a>) -> bool) -> Result<Sensor, Error> {
    let (mut sensor, mut events) = (None, false);
    for field in Fields(report) {
        match field? {
            (1, Value::Bytes(bytes)) if sensor.is_none() => sensor = Some(Sensor::read(bytes)?),
            (2, Value::Bytes(bytes)) => {
                events = true;
                if each(Event::read(bytes)?) {
                    return Ok(sensor.unwrap_or_default());
                }
            }
            (1 | 2, _) => return Err(Malformed),
            _ => {}
        }
    }
    sensor.filter(|_| events).ok_or(Malformed)
}
impl Sensor {
    fn read(bytes: &[u8]) -> Result<Self, Error> {
        let (mut low, mut high) = (None, None);
        for field in Fields(bytes) {
            match field? {
                (1, Value::Eight(n)) if low.is_none() => low = Some(n),
                (2, Value::Eight(n)) if high.is_none() => high = Some(n),
                (1 | 2, _) => return Err(Malformed),
                _ => {}
            }
        }
        Ok(Sensor { low: low.ok_or(Malformed)?, high: high.ok_or(Malformed)? })
    }
}
impl<'a> Event<'a> {
    fn read(bytes: &'a [u8]) -> Result<Self, Error> {
        let (mut what, mut time, mut about) = (None, None, None);
        for field in Fields(bytes) {
            match field? {
                (1, Value::Four(n)) if what.is_none() => what = Some(n),
                (2, Value::Eight(n)) if time.is_none() => time = Some(n),
                (3, Value::Bytes(b)) if about.is_none() => about = Some(b),
                (1..=3, _) => return Err(Malformed),
                _ => {}
            }
        }
        match (what, time, about) {
            (Some(what), Some(time), Some(about)) => Ok(Event { what, time, about }),
            _ => Err(Malformed),
        }
    }
}

/// Protobuf's fields: a number and a value each.
struct Fields<'a>(&'a [u8]);
enum Value<'a> {
    Number(u64),
    Four(u32),
    Eight(u64),
    Bytes(&'a [u8]),
}
impl<'a> Value<'a> {
    fn bytes(self) -> Result<&'a [u8], Error> {
        match self {
            Value::Bytes(bytes) => Ok(bytes),
            _ => Err(Malformed),
        }
    }
}
impl<'a> Iterator for Fields<'a> {
    type Item = Result<(u32, Value<'a>), Error>;
    /// Whoever gets an error stops there.
    fn next(&mut self) -> Option<Self::Item> {
        (!self.0.is_empty()).then(|| self.field().ok_or(Malformed))
    }
}
impl<'a> Fields<'a> {
    fn field(&mut self) -> Option<(u32, Value<'a>)> {
        let tag = u32::try_from(self.number()?).ok()?;
        let value = match tag & 7 {
            _ if tag >> 3 == 0 => return None,
            0 => Value::Number(self.number()?),
            1 => Value::Eight(u64::from_le_bytes(*self.take(8)?.first_chunk()?)),
            2 => {
                let bytes = usize::try_from(self.number()?).ok()?;
                Value::Bytes(self.take(bytes)?)
            }
            5 => Value::Four(u32::from_le_bytes(*self.take(4)?.first_chunk()?)),
            _ => return None,
        };
        Some((tag >> 3, value))
    }
    fn take(&mut self, bytes: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(bytes)?;
        self.0 = rest;
        Some(taken)
    }
    /// Seven bits in a byte, the lowest first.
    fn number(&mut self) -> Option<u64> {
        let mut number = 0;
        for at in 0..10 {
            let byte = self.take(1)?[0];
            if at == 9 && byte > 1 {
                return None;
            }
            number |= ((byte & 0x7f) as u64) << (7 * at);
            if byte & 0x80 == 0 {
                return Some(number);
            }
        }
        None
    }
}

/// Bytes put together; none if they were too many.
struct Bytes<const N: usize> {
    bytes: [u8; N],
    len: usize,
}
impl<const N: usize> Bytes<N> {
    fn new() -> Self {
        Bytes { bytes: [0; N], len: 0 }
    }
    fn add(&mut self, more: &[u8]) -> &mut Self {
        if let Some(place) = self.bytes.get_mut(self.len..self.len + more.len()) {
            place.copy_from_slice(more);
        }
        self.len += more.len();
        self
    }
    fn get(&self) -> Option<&[u8]> {
        self.bytes.get(..self.len)
    }
}
