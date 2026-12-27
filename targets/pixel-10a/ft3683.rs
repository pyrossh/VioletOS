//! The touch controller, a FocalTech FT3683U: its registers over the bus, its reports, and which
//! of the fingers in them points.

use super::regs::Regs;
use super::spi;

/// Two registers that name the chip.
const CHIP: [(u8, u8); 2] = [(0xa3, 0x56), (0x9f, 0x72)];
/// Its interrupt is off after a reset; the reports are then in sixteenths of a pixel.
const TELL: u8 = 0xeb;
pub const REPORT: u8 = 0x01;
pub const REPORT_BYTES: usize = 90;

const HEAD: usize = 7;
const CHECKED_READ: u8 = 0xa0;
const REFUSED: u8 = 0xa0;
const LONGEST: usize = HEAD + REPORT_BYTES + 2;
/// Between two exchanges it must not be selected for this long.
const REST_US: u32 = 150;

pub fn checksum(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0xffff, |sum, &b| {
        (0..8).fold(sum ^ b as u16, |s, _| if s & 1 != 0 { s >> 1 ^ 0x8408 } else { s >> 1 })
    })
}

/// `out.len()` bytes from `register`, checked; tried three times.
pub fn read(r: &mut impl Regs, register: u8, out: &mut [u8]) -> bool {
    let n = out.len();
    let mut f = [0u8; LONGEST];
    if HEAD + n + 2 > f.len() {
        return false;
    }
    for _ in 0..3 {
        r.us(REST_US);
        f.fill(0);
        f[..4].copy_from_slice(&[register, CHECKED_READ, (n >> 8) as u8, n as u8]);
        if !spi::exchange(r, &mut f[..HEAD + n + 2]) || f[3] & REFUSED != 0 {
            continue;
        }
        let sum = checksum(&f[HEAD..HEAD + n]);
        if [f[HEAD + n], f[HEAD + n + 1]] == sum.to_le_bytes() {
            out.copy_from_slice(&f[HEAD..HEAD + n]);
            return true;
        }
    }
    false
}

pub fn write(r: &mut impl Regs, register: u8, value: u8) -> bool {
    (0..3).any(|_| {
        r.us(REST_US);
        let mut f = [register, 0, 0, 1, 0, 0, 0, value];
        spi::exchange(r, &mut f) && f[3] & REFUSED == 0
    })
}

fn register(r: &mut impl Regs, register: u8) -> Option<u8> {
    let mut b = [0];
    read(r, register, &mut b).then_some(b[0])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    Bus,
    /// Nothing that says it is this chip within half a second (what the two registers said).
    Chip([Option<u8>; 2]),
    /// It would not turn its interrupt on.
    Interrupt,
}

/// The loader took it out of reset: wait until it answers, then have it tell of touches.
pub fn start(r: &mut impl Regs) -> Result<(), Problem> {
    if !spi::start(r) {
        return Err(Problem::Bus);
    }
    let mut said = [None; 2];
    for attempt in 0..25 {
        if attempt > 0 {
            r.us(20_000);
        }
        said = CHIP.map(|(at, _)| register(r, at));
        if said == CHIP.map(|(_, is)| Some(is)) {
            let on = (0..3).any(|_| write(r, TELL, 1) && register(r, TELL) == Some(1));
            return if on { Ok(()) } else { Err(Problem::Interrupt) };
        }
    }
    Err(Problem::Chip(said))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Event {
    Down,
    Up,
    #[default]
    Contact,
}

/// A finger in a report: where it is in sixteenths of a pixel of the panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Finger {
    pub id: u8,
    pub event: Event,
    pub x: u32,
    pub y: u32,
    pub pressure: u8,
}
pub const FINGERS: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub fingers: [Finger; FINGERS],
    pub count: usize,
    /// The controller's own time. The same as the last one's: the same report again.
    pub time: u32,
}

/// One report; None if it is not one. `count` 0: the controller started again, nothing is held.
pub fn parse(b: &[u8; REPORT_BYTES]) -> Option<Report> {
    let time = u32::from_be_bytes([b[84], b[85], b[86], b[87]]);
    let mut fingers = [Finger::default(); FINGERS];
    let mut count = 0;
    if b[1..6].iter().all(|&v| v == 0xff) {
        return Some(Report { fingers, count, time });
    }
    let (first, length, wide) = match b[1] >> 4 {
        0 => (3, 6, false),
        2 => (4, 8, true),
        _ => return None,
    };
    let told = (b[1] & 0xf) as usize;
    for p in b[first..].chunks_exact(length).take(if wide { told } else { FINGERS }) {
        let id = p[2] >> 4;
        if id as usize >= FINGERS {
            if wide {
                return None;
            }
            break; // the short form ends with an unused place
        }
        let event = match p[0] >> 6 {
            0 => Event::Down,
            1 => Event::Up,
            2 => Event::Contact,
            _ => return None,
        };
        let part = if wide { p[4] } else { 0 };
        fingers[count] = Finger {
            id,
            event,
            x: ((p[0] & 0xf) as u32) << 12 | (p[1] as u32) << 4 | (part >> 4) as u32,
            y: ((p[2] & 0xf) as u32) << 12 | (p[3] as u32) << 4 | (part & 0xf) as u32,
            pressure: if wide { p[5] } else { p[4] },
        };
        count += 1;
    }
    let sound = if wide { told != 0 && told <= FINGERS } else { count != 0 && (told != 0 || fingers[..count].iter().all(|f| f.event != Event::Down)) };
    sound.then_some(Report { fingers, count, time })
}

pub const WIDTH: u32 = 720;
pub const HEIGHT: u32 = 1600;
/// VioletOS's picture is shown one and a half times as large, this many rows down (scale.rs).
pub const TOP: u32 = 24;

/// Where in VioletOS's picture a finger is; one beside it is at its edge.
pub fn place(f: &Finger) -> (u32, u32) {
    ((f.x / 24).min(WIDTH - 1), (f.y.saturating_sub(16 * TOP) / 24).min(HEIGHT - 1))
}

pub const CONTACTS: usize = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Contact {
    pub id: u8,
    pub event: Event,
    pub x: u32,
    pub y: u32,
    pub pressure: u8,
}
impl Contact {
    /// As events.c passes it on: the place, then id, held, the event (1 down, 2 moved, 4 up) and pressure.
    pub fn words(&self) -> [u32; 2] {
        let event = match self.event {
            Event::Down => 1,
            Event::Contact => 2,
            Event::Up => 4,
        };
        let held = (self.event != Event::Up) as u32;
        [self.x | self.y << 16, self.id as u32 | held << 8 | event << 16 | (self.pressure as u32) << 24]
    }
}

/// What Touch tells the system: the finger that points, and all of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Touch {
    pub x: u32,
    pub y: u32,
    pub down: bool,
    pub any: bool,
    pub primary: u8,
    /// The finger that pointed until now stopped here, in the same report that another began.
    pub before: Option<(u32, u32)>,
    pub contacts: [Contact; CONTACTS],
    pub count: usize,
}

#[derive(Clone, Copy)]
pub struct Hand {
    last: Touch,
    pointing: Option<u8>,
    began: (u32, u32),
    /// Fingers that lay there when the pointing one left: they do not take over.
    ignored: u16,
    time: Option<u32>,
}

/// A finger that moved less than this between two reports, and in all, rests.
const STEP: u32 = 4;
const DRIFT: u32 = 16;

fn apart(a: (u32, u32), b: (u32, u32)) -> u32 {
    a.0.abs_diff(b.0).max(a.1.abs_diff(b.1))
}

impl Hand {
    pub const fn new() -> Self {
        let none = Contact { id: 0, event: Event::Up, x: 0, y: 0, pressure: 0 };
        let last = Touch { x: 0, y: 0, down: false, any: false, primary: 0, before: None, contacts: [none; CONTACTS], count: 0 };
        Self { last, pointing: None, began: (0, 0), ignored: 0, time: None }
    }
    /// The state as the last report left it.
    pub fn last(&self) -> Touch {
        Touch { before: None, ..self.last }
    }
    /// Take a report in. None: one already seen.
    pub fn take(&mut self, report: &Report) -> Option<Touch> {
        if report.count != 0 && self.time.replace(report.time) == Some(report.time) {
            return None;
        }
        let fingers = &report.fingers[..report.count];
        let bit = |f: &Finger| 1u16 << f.id;
        let held = fingers.iter().filter(|f| f.event != Event::Up).fold(0, |m, f| m | bit(f));
        // Lifted, or put down again: it counts again.
        self.ignored &= fingers.iter().filter(|f| f.event == Event::Contact).fold(0, |m, f| m | bit(f));
        let was = (self.last.x, self.last.y);
        let mut before = None;
        let mut next = None;
        match self.pointing {
            Some(id) => match fingers.iter().find(|f| f.id == id) {
                Some(f) if f.event != Event::Up => {
                    let at = place(f);
                    next = Some((id, at));
                    if apart(at, was) <= STEP && apart(at, self.began) < DRIFT {
                        if let Some(other) = fingers.iter().find(|f| f.id != id && f.event == Event::Down) {
                            before = Some(was);
                            self.ignored |= 1 << id;
                            next = Some((other.id, place(other)));
                        }
                    }
                }
                gone => {
                    self.ignored |= held;
                    if let Some(f) = gone {
                        (self.last.x, self.last.y) = place(f);
                    }
                }
            },
            None => {
                let counts = |f: &&Finger| self.ignored & 1 << f.id == 0;
                let first = |e: Event| fingers.iter().filter(counts).find(|f| f.event == e);
                next = first(Event::Down).or_else(|| first(Event::Contact)).map(|f| (f.id, place(f)));
            }
        }
        if let Some((id, at)) = next {
            if self.pointing != Some(id) {
                self.began = at;
            }
            (self.last.x, self.last.y) = at;
            self.last.primary = id;
        }
        self.pointing = next.map(|(id, _)| id);
        self.last.down = next.is_some();
        self.last.any = held != 0;
        self.last.before = before;
        self.last.contacts = Default::default();
        self.last.count = 0;
        // Those held first: they may not all fit.
        for lifted in [false, true] {
            for f in fingers.iter().filter(|f| (f.event == Event::Up) == lifted) {
                if self.last.count < CONTACTS {
                    let (x, y) = place(f);
                    self.last.contacts[self.last.count] = Contact { id: f.id, event: f.event, x, y, pressure: f.pressure };
                    self.last.count += 1;
                }
            }
        }
        Some(self.last)
    }
}
