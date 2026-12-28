//! The network the modem is in (QMI's network access service): which, how well it is heard, and on
//! what band.
use super::super::qmi::{u16_at, u32_at};
use super::{names, result, Address, Band, Desk, Line, Message, Radio, Signal, Status, Wanted};

pub const SERVICE: u32 = 3;
pub const PORT: u32 = 0x7007;

const SERVING: u16 = 0x24;
const BAND: u16 = 0x31;
const PREFER: u16 = 0x33;
const SIGNAL: u16 = 0x4f;

/// The only technology this uses, as a bit among those allowed, and as the modem names what it is on.
const LTE_ALLOWED: u16 = 0x10;
const LTE: u8 = 8;

pub struct Access {
    pub line: Line,
    /// The modem was told to use LTE alone.
    pub preferred: bool,
    look_again: u64,
    signal_again: u64,
    band_again: u64,
}
impl Access {
    pub const NEW: Self =
        Access { line: Line::new(PORT), preferred: false, look_again: 0, signal_again: 0, band_again: 0 };

    pub fn gone(&mut self, status: &mut Status) {
        (self.line.asked, self.band_again) = (None, 0);
        (status.registered, status.attached, status.technology, status.band) = (0, false, 0, None);
    }

    pub fn ask<R: Radio>(&mut self, to: Address, status: &Status, desk: &mut Desk<R>) {
        let (now, there) = (desk.now, status.registered == 1);
        if !self.line.free(now, 3000) {
            return;
        }
        if status.wanted == Wanted::On && status.mode == 0 && !self.preferred {
            // Until the modem is restarted, not for good.
            self.preferred = self.line.ask(to, desk, PREFER, |m| m.value(0x11, &LTE_ALLOWED.to_le_bytes()).value(0x17, &[0]));
            return;
        }
        let (question, again, pause) = if there && now >= self.signal_again {
            (SIGNAL, &mut self.signal_again, 3000)
        } else if there && now >= self.band_again {
            (BAND, &mut self.band_again, 5000)
        } else if now >= self.look_again {
            (SERVING, &mut self.look_again, if there && status.up != 0 { 5000 } else { 1000 })
        } else {
            return;
        };
        *again = now + if self.line.ask(to, desk, question, |m| m) { pause } else { 250 };
    }

    pub fn hear<R: Radio>(&mut self, m: &Message, status: &mut Status, desk: &mut Desk<R>) {
        let Some(asked) = self.line.answered(m) else { return };
        let result = result(m).unwrap_or(Err(0));
        match m.id {
            PREFER => match result {
                Ok(()) => desk.note("cell: NAS LTE pref accepted ", 1u32),
                Err(error) => desk.failed("cell: NAS LTE pref err ", error),
            },
            SERVING => match result.ok().and_then(|()| Serving::read(m)) {
                Some(serving) => {
                    (status.registered, status.attached) = (serving.registered, serving.attached);
                    (status.roaming, status.technology) = (serving.roaming, serving.technology);
                    if let Some(name) = serving.operator.map(names::operator).filter(|name| !name.get().is_empty()) {
                        status.operator = name;
                    }
                    if status.registered != 1 {
                        status.band = None;
                    }
                }
                None => desk.counts.failed += 1,
            },
            SIGNAL => {
                let value = m.values.filter(|(number, value)| *number == 0x14 && value.len() >= 6).last();
                if let Some((_, &[rssi, rsrq, a, b, c, d, ..])) = value.filter(|_| result.is_ok()) {
                    let (rsrp, snr) = (i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d]));
                    status.signal = Signal { rssi: rssi as i8 as i16, rsrp, rsrq: rsrq as i8, snr };
                }
            }
            _ => match result.map(|()| read_band(m)) {
                Ok(Some((band, width))) => {
                    let width = width.or(status.band.map(|band| band.width)).unwrap_or(0);
                    status.band = Some(Band { width, ..band });
                }
                Err(error) if error != 0 => self.band_again = asked + 15_000,
                _ => {}
            },
        }
    }
}

struct Serving<'a> {
    registered: u8,
    attached: bool,
    roaming: bool,
    technology: u8,
    operator: Option<&'a [u8]>,
}
impl<'a> Serving<'a> {
    fn read(m: &Message<'a>) -> Option<Self> {
        let mut serving = None;
        let (mut roaming, mut operator) = (false, None);
        for (number, value) in m.values {
            match (number, value) {
                (1, &[registered, _, packets, _, count, ref rest @ ..]) => {
                    let on = rest.get(..count as usize)?;
                    let on = &on[..on.len().min(8)];
                    let technology = if on.contains(&LTE) { LTE } else { on.first().map_or(0, |first| *first) };
                    serving = Some((registered, packets == 1, technology));
                }
                (0x10, &[indicator, ..]) => roaming = indicator == 0,
                // Behind the numbers of its country and its own.
                (0x12, &[_, _, _, _, count, ref rest @ ..]) => operator = Some(rest.get(..count as usize)?),
                _ => {}
            }
        }
        let (registered, attached, technology) = serving?;
        Some(Serving { registered, attached, roaming, technology, operator })
    }
}

/// The band and, if the modem says so, its width.
fn read_band(m: &Message) -> Option<(Band, Option<u8>)> {
    let last = |wanted: u8| m.values.filter(|(number, _)| *number == wanted).last().map_or(&[][..], |found| found.1);
    // One for each technology it is on: which, the band, and the channel in two bytes or in four.
    let on = |value: &[u8], bytes: usize| {
        let entries = list(value, bytes)?;
        let entry = entries.clone().find(|entry| entry[0] == LTE).or(entries.clone().next())?;
        let channel = u32_at(entry, 3).or(u16_at(entry, 3).map(u32::from))?;
        let name = u16_at(entry, 1)?;
        let number = if entry[0] == LTE { lte_band(name) } else { 0 };
        Some((entry[0], Band { number, name, channel, width: 0 }))
    };
    let (technology, band) = on(last(0x11), 7).or(on(last(1), 5))?;
    let width = list(last(0x12), 5).and_then(|widths| {
        let fits = |entry: &&[u8]| entry[0] == technology || entry[0] == LTE;
        let entry = widths.clone().find(fits).or(widths.clone().next())?;
        let step = u32_at(entry, 1)? as usize;
        Some([14, 30, 50, 100, 150, 200].get(step).map_or(0, |width| *width))
    });
    Some((band, width))
}
/// So many entries of that size behind their count.
fn list(value: &[u8], bytes: usize) -> Option<core::slice::ChunksExact<'_, u8>> {
    let (count, entries) = value.split_first()?;
    Some(entries.get(..*count as usize * bytes)?.chunks_exact(bytes))
}
/// The band's number from the modem's name for it. 0: not an LTE band.
fn lte_band(name: u16) -> u16 {
    match name {
        120..=133 => name - 119,
        134 => 17,
        135..=142 => name - 102,
        143..=146 => name - 125,
        147 => 24,
        148 => 25,
        149..=151 => name - 108,
        152 => 23,
        153 => 26,
        154 => 32,
        155..=157 => name - 30,
        158..=160 => name - 130,
        161 => 66,
        162 => 250,
        163 => 46,
        164 => 27,
        165 => 31,
        166 => 47,
        167 => 48,
        168 => 71,
        _ => 0,
    }
}
