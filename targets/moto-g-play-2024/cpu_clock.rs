//! The processor's two clocks and its heat. The SM6225's OSM (operating state manager) runs each
//! cluster at the step of its table that is asked for; the supervisor asks for the highest, and
//! for less while the cluster is hot: from 85 C the middle of its table, from 95 C the lowest,
//! and back up at 75 C (from the lowest to the middle at 80 C).
use super::shared::{Number, View};
use super::usb_rules::Text;
use super::{print, OSM_BIG, OSM_LITTLE};
use crate::registers::Registers;
use crate::sel4;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The sensors' readings.
pub static SENSORS: View = View::NONE;
/// Both clocks' registers are mapped.
pub static CLOCKS: View = View::NONE;

// ---- The sensors ----

/// The one beside the little cores, and the one in the GPU. The big cores have one each.
const LITTLE_SENSOR: usize = 12;
const GPU_SENSOR: usize = 15;
const BIG_SENSORS: core::ops::RangeInclusive<usize> = 6..=9;

/// What a sensor said: its word, how often it was read, and the thousandths of a degree if one of
/// up to sixteen looks found a whole reading.
pub struct Reading {
    pub raw: u32,
    pub reads: u32,
    pub heat: Option<i32>,
}
fn read(sensors: Registers, sensor: usize) -> Reading {
    const LAST: usize = 0xa0;
    const VALID: u32 = 1 << 21;
    let mut raw = 0;
    for reads in 1..=16 {
        raw = sensors.read(LAST + 4 * sensor);
        if raw & VALID != 0 {
            // Bits 11 to 0, signed, tenths of a degree.
            return Reading { raw, reads, heat: Some(((raw << 20) as i32 >> 20) * 100) };
        }
    }
    Reading { raw, reads: 16, heat: None }
}
/// The hottest big core of those that answer.
pub fn big_heat() -> Option<i32> {
    let sensors = SENSORS.registers()?;
    BIG_SENSORS.filter_map(|sensor| read(sensors, sensor).heat).max()
}
pub fn little_heat() -> Option<i32> {
    read(SENSORS.registers()?, LITTLE_SENSOR).heat
}
pub fn gpu_heat() -> Reading {
    SENSORS.registers().map_or(Reading { raw: 0, reads: 0, heat: None }, |sensors| read(sensors, GPU_SENSOR))
}
/// The hottest big core, and whether all four said something possible: the one that does not
/// answer may be the hot one.
pub fn every_big_heat() -> (bool, i32) {
    let mut most = 0;
    let Some(sensors) = SENSORS.registers() else { return (false, 0) };
    for sensor in BIG_SENSORS {
        match read(sensors, sensor).heat {
            Some(heat) if (1..=125_000).contains(&heat) => most = most.max(heat),
            _ => return (false, most),
        }
    }
    (true, most)
}

// ---- The clocks ----

const ENABLE: usize = 0;
/// The table's rows, 32 bytes each: the multiplier of 19.2 MHz is in the first word.
const TABLE: usize = 0x110;
const ROWS: usize = 12;
const VOTE: usize = 0x704;
const STEP: usize = 0x920;

pub struct Cluster {
    va: u64,
    name: &'static str,
    /// Its table's length; 0: there is no clock to set.
    steps: Number,
    /// 0 cool, 1 hot, 2 very hot.
    level: Number,
}
pub static LITTLE: Cluster = Cluster { va: OSM_LITTLE, name: "lit_therm ", steps: Number::ZERO, level: Number::ZERO };
pub static BIG: Cluster = Cluster { va: OSM_BIG, name: "big_therm ", steps: Number::ZERO, level: Number::ZERO };

/// What a cluster runs at: its megahertz, and one word with whether the clock is on, the step and
/// the vote.
#[derive(Clone, Copy)]
pub struct Speed {
    pub mhz: u32,
    pub word: u32,
}
impl Cluster {
    fn registers(&self) -> Registers {
        // SAFETY: the callers know that the clocks are mapped.
        unsafe { Registers::at(self.va) }
    }
    fn multiplier(&self, step: usize) -> u32 {
        self.registers().read(TABLE + 0x20 * step) & 0xff
    }
    /// The table's multipliers. It ends where they are 0 or repeat.
    fn table(&self) -> impl Iterator<Item = u32> + '_ {
        let mut last = 0;
        (0..ROWS).map_while(move |step| {
            let multiplier = self.multiplier(step);
            let more = multiplier != 0 && multiplier != last;
            last = multiplier;
            more.then_some(multiplier)
        })
    }
    pub fn speed(&self) -> Speed {
        let on = self.registers().read(ENABLE) & 1;
        let step = self.registers().read(STEP) & 0xff;
        let vote = self.registers().read(VOTE);
        let mut multiplier = self.table().enumerate().fold(0, |found, (i, m)| if i == step as usize { m } else { found });
        if multiplier == 0 && (step as usize) < ROWS {
            multiplier = self.multiplier(step as usize);
        }
        Speed { mhz: if on != 0 { multiplier * 192 / 10 } else { 0 }, word: on << 24 | step << 16 | vote & 0xffff }
    }
    fn set(&self, step: u32) -> Speed {
        const OFF: Speed = Speed { mhz: 0, word: 0 };
        if self.registers().read(ENABLE) & 1 == 0 {
            return OFF;
        }
        let steps = self.table().count() as u32;
        if steps == 0 {
            return OFF;
        }
        self.registers().command(STEP, step.min(steps - 1));
        self.speed()
    }
    /// The step it may run at now: the highest while it is cool.
    fn wanted(&self) -> u32 {
        let steps = self.steps.get();
        match self.level.get() {
            _ if steps <= 1 => 0,
            0 => steps - 1,
            1 => steps / 2,
            _ => 0,
        }
    }
    fn guard(&self, heat: i32) {
        if self.steps.get() == 0 {
            return;
        }
        let before = self.level.get();
        let level = match heat {
            95_000.. => 2,
            85_000.. => before.max(1),
            ..=75_000 => 0,
            ..=80_000 if before == 2 => 1,
            _ => before,
        };
        self.level.set(level);
        let wanted = self.wanted();
        let now = self.registers().read(STEP) & 0xff;
        if level != before || now != wanted {
            let speed = self.set(wanted);
            if level != before {
                log(self.name, speed);
            }
        }
    }
}
/// How hot both are, for the status.
pub fn levels() -> u32 {
    BIG.level.get() << 8 | LITTLE.level.get()
}

fn log(name: &str, speed: Speed) {
    let mut line = [0; 64];
    let mut t = Text::new(&mut line);
    t.str("osm: ");
    t.str(name);
    for (key, value) in [(" idx=", speed.word >> 16 & 0xff), (" vote=", speed.word & 0xffff), (" mhz=", speed.mhz)] {
        t.str(key);
        t.hex(value as u64);
    }
    t.byte(b'\n');
    let n = t.len();
    print(&line[..n]);
}

/// When the heat was last looked at.
static LOOKED: AtomicU64 = AtomicU64::new(0);

/// Both clocks as high as the heat allows, once the components are wired.
pub fn start() {
    for cluster in [&LITTLE, &BIG] {
        cluster.level.set(0);
    }
    LOOKED.store(0, Relaxed);
    for cluster in [&LITTLE, &BIG] {
        cluster.steps.set(cluster.table().count() as u32);
    }
    for (cluster, heat) in [(&LITTLE, little_heat()), (&BIG, big_heat())] {
        cluster.level.set(match heat {
            Some(95_000..) => 2,
            Some(85_000..) => 1,
            _ => 0,
        });
    }
    let little = LITTLE.set(LITTLE.wanted());
    let big = BIG.set(BIG.wanted());
    log("little_set", little);
    log("big_set   ", big);
}
/// Twice a second, by the timekeeper.
pub fn guard() {
    if !CLOCKS.mapped() || !SENSORS.mapped() {
        return;
    }
    let hz = match sel4::counter_frequency() {
        0 => 19_200_000,
        hz => hz,
    };
    let (now, last) = (sel4::counter(), LOOKED.load(Relaxed));
    if last != 0 && now - last < hz / 2 {
        return;
    }
    LOOKED.store(now, Relaxed);
    if let Some(heat) = big_heat() {
        BIG.guard(heat);
    }
    if let Some(heat) = little_heat() {
        LITTLE.guard(heat);
    }
}
