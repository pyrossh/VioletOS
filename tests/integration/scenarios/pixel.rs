//! The Pixel 10a's drivers and loader (targets/pixel-10a) against small models of its chips, and
//! the places its memory is written down in against each other.
use std::collections::{HashMap, VecDeque};

#[path = "../../../targets/pixel-10a/acpm.rs"]
mod acpm;
#[path = "../../../targets/pixel-10a/battery.rs"]
mod battery;
#[path = "../../../targets/pixel-10a/dpu.rs"]
mod dpu;
#[path = "../../../targets/pixel-10a/loader/elf.rs"]
mod elf;
#[path = "../../../targets/pixel-10a/fdt.rs"]
mod fdt;
#[path = "../../../targets/pixel-10a/flips.rs"]
mod flips;
#[path = "../../../targets/pixel-10a/ft3683.rs"]
mod ft3683;
#[path = "../../../targets/pixel-10a/i2c.rs"]
mod i2c;
#[path = "../../../targets/pixel-10a/keys.rs"]
mod keys;
#[path = "../../../targets/pixel-10a/memory.rs"]
mod memory;
#[path = "../../../targets/pixel-10a/loader/mmu.rs"]
mod mmu;
#[path = "../../../targets/pixel-10a/ramdisk.rs"]
mod ramdisk;
#[path = "../../../targets/pixel-10a/regs.rs"]
mod regs;
#[path = "../../../targets/pixel-10a/rtc.rs"]
mod rtc;
#[path = "../../../targets/pixel-10a/scale.rs"]
mod scale;
#[path = "../../../targets/pixel-10a/spi.rs"]
mod spi;
#[path = "../../../targets/pixel-10a/touch_power.rs"]
mod touch_power;

use memory::Span;
use regs::Regs;

struct Dice(u64);
impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % sides
    }
}

// ---------- the phone's chips ----------

/// Registers that keep what is written, the power controller with its chip behind the doorbell,
/// the touch controller behind its port, and the battery's chips behind theirs.
#[derive(Default)]
struct Phone {
    r: HashMap<u32, u32>,
    us: u64,
    /// The power chip's registers, and how it answers.
    supplies: HashMap<u16, u8>,
    silent: bool,
    /// (register, value) in the order they were changed.
    switched: Vec<(u16, u8)>,
    /// Its clock (second, minute, hour, weekday, day, month, year), and when the copy asked for is there.
    clock: [u8; 7],
    copied_at: u64,
    /// The battery's chips: what a read of (chip, register) gives. Then the exchange under way.
    battery: HashMap<(u8, u8), Vec<u8>>,
    deaf: bool,
    asked: Option<u8>,
    got: VecDeque<u8>,
    /// The touch controller: its registers, its report, the exchange under way.
    chip: HashMap<u8, u8>,
    report: Vec<u8>,
    awake_at: u64,
    /// So many of the next answers arrive damaged.
    noise: u32,
    sent: Vec<u8>,
    fifo: VecDeque<u8>,
    back: VecDeque<u8>,
    exchanges: u32,
}

const TABLE: u32 = acpm::SRAM + 0xa000;
const CHANNELS: u32 = 0xb000;
/// Channel 2's own: where each side of the two rings stands, and the rings.
const PLACES: u32 = 0x1_0000;
const SLOTS: u32 = 4;
const MESSAGE: u32 = 32;

impl Phone {
    fn new() -> Self {
        let mut p = Phone::default();
        p.r.insert(TABLE + 8, CHANNELS);
        p.r.insert(TABLE + 24, 3);
        let channel = acpm::SRAM + CHANNELS + acpm::PMIC * 72;
        for (word, value) in [(4, PLACES), (5, PLACES + 4), (6, PLACES + 0x100), (10, PLACES + 8), (11, PLACES + 12), (12, PLACES + 0x800), (13, SLOTS), (14, MESSAGE)] {
            p.r.insert(channel + 4 * word, value);
        }
        p.supplies.extend([(0x12e, 0x3c), (0x143, 0x2c), (0x200, 2), (0x201, 0x11)]);
        p.chip.extend([(0xa3, 0x56), (0x9f, 0x72)]);
        p.r.insert(touch_power::POWER, 1);
        // As a start before this one left it.
        touch_power::INTERRUPT.set_function(&mut p, regs::Pin::INTERRUPT);
        p
    }
    fn get(&self, pa: u32) -> u32 {
        self.r.get(&pa).copied().unwrap_or(0)
    }
    /// The phone would not answer there.
    fn has_power(&self, pa: u32) {
        assert!(!(0x1100_0000..0x1120_0000).contains(&pa) || self.get(touch_power::POWER) & 1 != 0, "{pa:x} has no power");
    }
    /// The power controller's side of the rings.
    fn doorbell(&mut self) {
        let at = |o: u32| acpm::SRAM + PLACES + o;
        while !self.silent && self.get(at(0)) != self.get(at(4)) {
            let slot = self.get(at(0));
            let [head, command] = [0, 4].map(|w| self.get(at(0x100) + slot * MESSAGE + w));
            self.r.insert(at(0), (slot + 1) % SLOTS);
            let reg = head as u16;
            assert!(matches!(reg >> 8, 1 | 2), "the first chip, its supplies or its clock");
            let was = self.supplies.get(&reg).copied().unwrap_or(0);
            if command & 0xff == 2 {
                let (value, mask) = ((command >> 8) as u8, (command >> 16) as u8);
                self.supplies.insert(reg, was & !mask | value & mask);
                self.switched.push((reg, was & !mask | value & mask));
                if reg == 0x201 && value & mask & !was & 1 != 0 {
                    self.copied_at = self.us + 1_000;
                    self.supplies.extend((0x206..).zip(self.clock));
                }
            }
            assert!(!(0x206..0x20d).contains(&reg) || self.us >= self.copied_at, "read before it was copied");
            let answer = [head, (self.supplies.get(&reg).copied().unwrap_or(0) as u32) << 8 | command & 0xff];
            let out = self.get(at(12));
            for (i, w) in answer.into_iter().enumerate() {
                self.r.insert(at(0x800) + out * MESSAGE + 4 * i as u32, w);
            }
            self.r.insert(at(12), (out + 1) % SLOTS);
        }
    }
    /// What a write to a register of the battery's bus sets off.
    fn bus(&mut self, at: u32, value: u32) {
        let set = |at: u32, bits: u32| self.r[&(i2c::PORT + at)] & bits == bits;
        let chip = || (self.r[&(i2c::PORT + 0x70)] >> 10) as u8;
        let end = match at {
            0x44 => {
                assert!(set(0x40, 1 << 31) && set(0x04, 3) && set(0x00, 9) && value >> 31 == 1);
                if value & 1 << 16 == 0 {
                    assert!(value & 0xffff == 1 && set(0x00, 1 << 7), "never more than a register's number");
                    return self.asked = None;
                }
                assert!(value & 1 << 17 != 0 && set(0x00, 1 << 6), "the last part of an exchange, and heard");
                let n = value as usize & 0xffff;
                let Some(bytes) = self.asked.take().and_then(|reg| self.battery.get(&(chip(), reg))) else { return };
                self.got.extend(&bytes[..n]);
                1 << 7
            }
            0x34 => {
                self.asked = Some(value as u8);
                // Done, or nobody has that address.
                if self.battery.keys().any(|k| k.0 == chip()) { 1 << 7 } else { 1 << 10 }
            }
            _ => return,
        };
        if !self.deaf {
            *self.r.entry(i2c::PORT + 0x24).or_default() |= end;
        }
    }
    /// The byte the touch controller sends while it receives the next one.
    fn answer(&mut self) -> u8 {
        let s = &self.sent;
        let i = s.len();
        if i == 3 && self.us < self.awake_at {
            return 0xa0;
        }
        if i < 7 || s[1] != 0xa0 {
            return 0;
        }
        let n = (s[2] as usize) << 8 | s[3] as usize;
        let mut data = if s[0] == ft3683::REPORT { self.report.clone() } else { vec![self.chip.get(&s[0]).copied().unwrap_or(0)] };
        data.resize(n, 0);
        let sum = ft3683::checksum(&data).to_le_bytes();
        data.extend(sum);
        if self.noise > 0 && i == 7 {
            return data[0] ^ 0x10;
        }
        data.get(i - 7).copied().unwrap_or(0)
    }
}

impl Regs for Phone {
    fn r32(&mut self, pa: u32) -> u32 {
        self.has_power(pa);
        match pa - (pa & 0xffff) {
            spi::PORT => match pa - spi::PORT {
                0x14 => (self.back.len() as u32) << 15 | (self.fifo.len() as u32) << 6,
                0x1c => self.back.pop_front().expect("read more than came") as u32,
                _ => self.get(pa),
            },
            i2c::PORT => match pa - i2c::PORT {
                0x30 if self.got.is_empty() => 1 << 24,
                0x38 => self.got.pop_front().expect("read more than came") as u32,
                _ => self.get(pa),
            },
            _ => self.get(pa),
        }
    }
    fn w32(&mut self, pa: u32, value: u32) {
        self.has_power(pa);
        if pa == i2c::PORT + 0x24 {
            // What happened is taken back by writing it.
            let was = self.get(pa);
            self.r.insert(pa, was & !value);
            return;
        }
        self.r.insert(pa, value);
        if pa & !0xffff == i2c::PORT {
            return self.bus(pa - i2c::PORT, value);
        }
        if pa == 0x1511_0040 {
            assert_eq!(value, 1 << acpm::PMIC);
            self.doorbell();
        }
        if pa & !0xffff != spi::PORT {
            return;
        }
        match pa - spi::PORT {
            0x00 if value & 1 << 5 != 0 => {
                self.fifo.clear();
                self.back.clear();
            }
            0x18 => self.fifo.push_back(value as u8),
            0x0c if value == 1 && !self.sent.is_empty() => {
                // No longer selected: the end of an exchange.
                let s = core::mem::take(&mut self.sent);
                self.exchanges += 1;
                self.noise = self.noise.saturating_sub(1);
                if s[1] == 0 && s.len() == 8 && self.us >= self.awake_at {
                    self.chip.insert(s[0], s[7]);
                }
            }
            _ => {}
        }
        if self.get(spi::PORT) & 3 == 3 && self.get(spi::PORT + 0x0c) == 0 {
            while let Some(b) = self.fifo.pop_front() {
                let a = self.answer();
                self.sent.push(b);
                self.back.push_back(a);
            }
        }
        assert!(self.fifo.len() <= 64 && self.back.len() <= 64, "more than the port's queues hold");
    }
    fn us(&mut self, us: u32) {
        self.us += us as u64;
    }
}

// ---------- the panel ----------

#[test]
fn the_picture_is_enlarged_as_a_plain_model_says() {
    use scale::{H, OUT_H, OUT_W, STRIDE, TOP, W};
    let mut dice = Dice(7);
    let picture: Vec<u32> = (0..W * H).map(|_| dice.roll(1 << 32) as u32).collect();
    // Of each colour of two pixels, rounded up.
    let mean = |a: u32, b: u32| (0..4).fold(0, |v, i| v | ((a >> (8 * i) & 0xff) + (b >> (8 * i) & 0xff) + 1) / 2 << (8 * i));
    let across = |x: usize, y: usize| {
        let (at, part) = (y * W + x / 3 * 2, x % 3);
        [picture[at], mean(picture[at], picture[at + 1]), picture[at + 1]][part]
    };
    let want = |x: usize, y: usize| {
        let (row, part) = (y / 3 * 2, y % 3);
        [across(x, row), mean(across(x, row), across(x, row + 1)), across(x, row + 1)][part]
    };
    let mut out = vec![0x5a5a_5a5a; STRIDE * OUT_H];
    scale::draw(&picture, &mut out, 64, 1504);
    let (from, to) = scale::rows(64, 1504);
    assert_eq!((from, to), (TOP + 96, TOP + 2256));
    for y in 0..OUT_H {
        for x in 0..STRIDE {
            let expected = if x < OUT_W && (from..to).contains(&y) { want(x, y - TOP) } else { 0x5a5a_5a5a };
            assert_eq!(out[y * STRIDE + x], expected, "pixel {x}, {y}");
        }
    }
    assert_eq!(scale::rows(0, H), (TOP, OUT_H), "the picture reaches the panel's last row");
}

#[test]
fn the_panel_never_reads_a_buffer_being_drawn_and_ends_with_the_newest_picture() {
    const BANDS: usize = scale::H / 32;
    let mut dice = Dice(99);
    for start in 0..2 {
        let mut f = flips::Flips::new(start);
        // What each band of the picture and of the two buffers shows: a number, 0 for black.
        let mut picture = [1u32; BANDS];
        let mut buffers = [[u32::MAX; BANDS]; 2];
        let (mut reads, mut given, mut on, mut version) = (start, None, true, 1);
        for step in 0..60_000 {
            let quiet = step % 600 > 560;
            if !quiet && dice.roll(3) == 0 {
                let (a, b) = (dice.roll(scale::H), dice.roll(scale::H + 1));
                let (y0, y1) = (a.min(b), a.max(b));
                version += 1;
                for (i, band) in picture.iter_mut().enumerate() {
                    if i * 32 < y1 && y0 < (i + 1) * 32 && y0 < y1 {
                        *band = version;
                    }
                }
                f.changed(y0, y1);
            }
            if !quiet && dice.roll(97) == 0 {
                on = !on;
                f.turn(on);
            }
            if quiet || dice.roll(2) == 0 {
                // The panel's next frame: it reads what it was given.
                if let Some(b) = given.take() {
                    reads = b;
                    f.taken();
                }
            }
            assert_eq!(f.waiting(), given.is_some());
            if let Some(w) = f.next() {
                assert!(given.is_none(), "a second buffer before the first was taken");
                assert_ne!(w.buffer, reads, "drawn over while the panel reads it");
                if w.black {
                    buffers[w.buffer] = [0; BANDS];
                }
                for (y0, y1) in w.rows() {
                    assert!(y0 % 32 == 0 && y1 % 32 == 0 && y0 < y1 && y1 <= scale::H);
                    buffers[w.buffer][y0 / 32..y1 / 32].copy_from_slice(&picture[y0 / 32..y1 / 32]);
                }
                f.given(&w);
                given = Some(w.buffer);
            }
            if step % 600 == 599 {
                assert!(f.next().is_none() && given.is_none(), "still at work after everything was shown");
                assert_eq!(buffers[reads], if on { picture } else { [0; BANDS] }, "step {step}, on: {on}");
            }
        }
    }
}

#[test]
fn the_display_is_taken_over_only_as_the_bootloader_leaves_it() {
    let mut p = Phone::new();
    let (width, height) = (1080, 2424);
    for (at, v) in [
        (dpu::DECON + 0x20, 0x133), (dpu::DECON + 0x30, 0x3070), (dpu::DPP + 0x08, 4 << 8 | 1), (dpu::DPP + 0x10, width),
        (dpu::DPP + 0x14, height), (dpu::DPP + 0x1c, height << 16 | width), (dpu::DPP + 0x40, 0xfac0_0000), (dpu::DSIM + 0x68, 1 << 10 | 1 << 8),
    ] {
        p.w32(at, v);
    }
    let found = dpu::Picture { at: 0xfac0_0000, stride: 4320, width, height, format: 4 };
    assert_eq!(dpu::picture(&mut p), Ok(found));
    dpu::run(&mut p);
    assert_eq!(p.get(dpu::DECON + 0x30), 0x3061, "frames go out, and nothing else of the trigger changed");
    dpu::show(&mut p, memory::PANEL[1].start as u32, memory::PANEL_STRIDE as u32);
    assert_eq!(p.get(dpu::DPP + 0x40) as u64, memory::PANEL[1].start);
    assert_eq!(p.get(dpu::DPP + 0x10), 1088);
    assert!(!dpu::taken(&mut p), "taken only at the next frame");
    // 0x51 with the level's high byte first, a long write of three bytes; never above the panel's own.
    assert!(dpu::brightness(&mut p, 9_999));
    assert_eq!((p.get(dpu::DSIM + 0x5c), p.get(dpu::DSIM + 0x58)), (0xf2_0e51, 0x0339));
    p.w32(dpu::DSIM + 0x80, 1 << 16);
    assert!(!dpu::brightness(&mut p, 100), "the link holds commands back: not sent");
    for (at, v) in [(dpu::DPP + 0x40, 0x1000), (dpu::DPP + 0x18, 5), (dpu::DPP + 0x08, 2 << 8), (dpu::DPP + 0x10, 1000)] {
        let was = p.get(at);
        p.w32(at, v);
        assert!(matches!(dpu::picture(&mut p), Err(dpu::Problem::Unknown(_))), "{at:x}");
        p.w32(at, was);
    }
    p.w32(dpu::DECON + 0x20, 0x33);
    assert_eq!(dpu::picture(&mut p), Err(dpu::Problem::Stopped(0x33)));
}

// ---------- touch ----------

/// A report in the controller's long form: (finger, event, x, y) in the panel's pixels.
fn report(time: u32, fingers: &[(u8, u8, u32, u32)]) -> Vec<u8> {
    let mut b = vec![0; ft3683::REPORT_BYTES];
    b[1] = 0x20 | fingers.len() as u8;
    for (i, &(id, event, x, y)) in fingers.iter().enumerate() {
        let (x, y) = (x * 16, y * 16);
        let at = 4 + 8 * i;
        b[at..at + 6].copy_from_slice(&[event << 6 | (x >> 12) as u8, (x >> 4) as u8, id << 4 | (y >> 12) as u8, (y >> 4) as u8, 0, 40]);
    }
    b[84..88].copy_from_slice(&time.to_be_bytes());
    b
}
const DOWN: u8 = 0;
const UP: u8 = 1;
const HELD: u8 = 2;

#[test]
fn the_touch_chip_is_awaited_and_its_answers_are_checked() {
    let mut p = Phone::new();
    p.awake_at = 200_000;
    assert_eq!(ft3683::start(&mut p), Ok(()));
    assert!(p.us >= 200_000 && p.us < 400_000, "found soon after it woke ({} us)", p.us);
    assert_eq!(p.chip[&0xeb], 1, "it tells of touches");
    p.report = report(5, &[(3, DOWN, 540, 1224)]);
    let mut b = [0; ft3683::REPORT_BYTES];
    p.noise = 2;
    assert!(ft3683::read(&mut p, ft3683::REPORT, &mut b), "damaged twice, whole the third time");
    assert_eq!(b[..], p.report[..]);
    p.noise = 3;
    assert!(!ft3683::read(&mut p, ft3683::REPORT, &mut b), "never believed when damaged");
    // Another chip, or none: it says what it read, and gives up in about half a second.
    let mut other = Phone::new();
    other.chip.insert(0x9f, 0x11);
    assert_eq!(ft3683::start(&mut other), Err(ft3683::Problem::Chip([Some(0x56), Some(0x11)])));
    assert!(other.us < 2_000_000);
}

#[test]
fn a_finger_is_where_it_is_in_the_picture() {
    assert_eq!((ft3683::TOP as usize, ft3683::WIDTH as usize, ft3683::HEIGHT as usize), (scale::TOP, scale::W, scale::H));
    for (x, y) in [(0, 0), (719, 1599), (360, 800), (1, 72), (500, 1300)] {
        // The middle of the pixel as the panel shows it.
        let (px, py) = (x * 3 / 2 + (x & 1), scale::TOP as u32 + y * 3 / 2 + (y & 1));
        let r = ft3683::parse(report(1, &[(0, HELD, px, py)]).as_slice().try_into().unwrap()).unwrap();
        assert_eq!(ft3683::place(&r.fingers[0]), (x, y));
    }
    let at = |x: u32, y: u32| ft3683::place(&ft3683::Finger { x: 16 * x, y: 16 * y, ..Default::default() });
    assert_eq!(at(1079, 0), (719, 0), "above the picture: its first row");
    assert_eq!(at(1200, 2600), (719, 1599), "never outside it");
    // Not reports: an unknown form, more fingers than there are, a finger that cannot be.
    for (i, v) in [(1, 0x51), (1, 0x2b), (6, 0xf0)] {
        let mut b = report(1, &[(0, HELD, 5, 5)]);
        b[i] = v;
        assert_eq!(ft3683::parse(b.as_slice().try_into().unwrap()), None, "byte {i} = {v:x}");
    }
}

#[test]
fn a_tap_beside_a_resting_thumb_counts_and_the_thumb_does_not_take_over_again() {
    let mut hand = ft3683::Hand::new();
    let mut time = 0;
    let mut take = |fingers: &[(u8, u8, u32, u32)]| {
        time += 1;
        hand.take(&ft3683::parse(report(time, fingers).as_slice().try_into().unwrap()).unwrap()).unwrap()
    };
    let at = |x: u32, y: u32| (x * 2 / 3, (y - 24) * 2 / 3);
    let t = take(&[(0, DOWN, 90, 2000)]);
    assert_eq!((t.x, t.y, t.down, t.primary, t.before), (at(90, 2000).0, at(90, 2000).1, true, 0, None));
    // The thumb lies still and another finger comes: that one points, and the thumb's touch ends first.
    let t = take(&[(0, HELD, 91, 2000), (1, DOWN, 600, 600)]);
    assert_eq!(((t.x, t.y), t.primary, t.before), (at(600, 600), 1, Some(at(90, 2000))));
    let t = take(&[(0, HELD, 91, 2000), (1, UP, 600, 600)]);
    assert_eq!((t.down, t.any, (t.x, t.y), t.count), (false, true, at(600, 600), 2));
    let t = take(&[(0, HELD, 300, 1500)]);
    assert!(!t.down && t.any, "the thumb was there before: it does not point now");
    take(&[(0, UP, 300, 1500)]);
    let t = take(&[(0, DOWN, 300, 1500)]);
    assert!(t.down && t.primary == 0, "put down again, it does");
    // The same report read twice is one touch.
    let same = ft3683::parse(report(100, &[(0, HELD, 300, 1500)]).as_slice().try_into().unwrap()).unwrap();
    assert!(hand.take(&same).is_some() && hand.take(&same).is_none());
}

#[test]
fn touch_is_released_from_reset_only_with_its_two_supplies_right() {
    let reset = touch_power::RESET;
    let told = |p: &mut Phone| touch_power::INTERRUPT.function(p) == regs::Pin::INTERRUPT;
    let mut p = Phone::new();
    assert_eq!(touch_power::wake(&mut p), Ok(()));
    assert!(told(&mut p), "the Touch service may use the bus");
    assert_eq!(p.switched, [(0x12e, 0xbc), (0x143, 0xac)], "each switched on, its voltage as it was");
    assert!(reset.high(&mut p) && reset.function(&mut p) == regs::Pin::OUTPUT);
    // Awake already: nothing is switched.
    p.switched.clear();
    assert_eq!(touch_power::wake(&mut p), Ok(()));
    assert!(p.switched.is_empty());
    // The bootloader left its bus without power: no register there is touched (the model minds).
    let mut p = Phone::new();
    p.r.insert(touch_power::POWER, 0);
    assert_eq!(touch_power::wake(&mut p), Err(touch_power::Problem::Off));
    assert!(p.switched.is_empty() && !reset.high(&mut p) && !told(&mut p));
    // Another voltage than the part's own: left alone, and the controller stays held.
    let mut p = Phone::new();
    p.supplies.insert(0x143, 0x3f);
    assert_eq!(touch_power::wake(&mut p), Err(touch_power::Problem::Logic(acpm::SupplyError::Voltage(2275))));
    assert_eq!(p.switched, [(0x12e, 0xbc)]);
    assert!(!reset.high(&mut p) && !told(&mut p));
    // A power controller that says nothing, or whose table is not one.
    let mut p = Phone::new();
    p.silent = true;
    assert!(matches!(touch_power::wake(&mut p), Err(touch_power::Problem::Analog(acpm::SupplyError::Message(acpm::Error::Silent)))));
    assert!(p.us < 1_000_000 && !reset.high(&mut p) && !told(&mut p));
    for (at, v) in [(TABLE + 8, 0x7fff_0000), (TABLE + 24, 1), (acpm::SRAM + CHANNELS + 2 * 72 + 4 * 13, 0), (acpm::SRAM + CHANNELS + 2 * 72 + 4 * 6, 0x5_7ff0)] {
        let mut p = Phone::new();
        p.r.insert(at, v);
        assert_eq!(touch_power::wake(&mut p), Err(touch_power::Problem::Power(acpm::Error::Table)), "{at:x}");
    }
    // The rings go round.
    let mut p = Phone::new();
    let mut c = acpm::Channel::open(&mut p, acpm::PMIC).unwrap();
    for i in 0..150u8 {
        c.update(&mut p, 0x170, 0xff, i).unwrap();
        assert_eq!(c.read(&mut p, 0x170), Ok(i));
    }
}

#[test]
fn the_phones_clock_is_read_as_utc_and_never_set() {
    let mut p = Phone::new();
    let mut c = acpm::Channel::open(&mut p, acpm::PMIC).unwrap();
    // The first is what a Pixel 10a's own log has, a second before the system's clock.
    for (clock, seconds) in [
        ([50, 37, 10, 0x10, 26, 3, 26], 1_774_521_470),
        ([59, 59, 23, 0x20, 31, 12, 27], 1_830_297_599),
        ([1, 0, 0, 0x04, 29, 2, 28], 1_835_395_201),
        ([0, 0, 0, 0x08, 1, 3, 28], 1_835_481_600),
        ([0, 0, 0, 0x40, 1, 1, 0], 946_684_800),
        ([59, 59, 23, 0x10, 31, 12, 99], 4_102_444_799),
    ] {
        p.clock = clock;
        assert_eq!(rtc::unix_time(&mut p, &mut c), Ok(Some(seconds)), "{clock:?}");
    }
    assert!(p.switched.iter().all(|&(reg, v)| reg == 0x201 && v & !1 == 0x10), "nothing but the wish for a copy");
    // No month 0 or 13, no hour 24, no day 0; and a clock that counts to 12 or in decimal digits is not ours.
    for (i, v) in [(5, 0), (5, 13), (2, 24), (4, 0), (0, 60)] {
        p.clock = [50, 37, 10, 0x10, 26, 3, 26];
        p.clock[i] = v;
        assert_eq!(rtc::unix_time(&mut p, &mut c), Ok(None), "{i}: {v}");
    }
    p.clock = [50, 37, 10, 0x10, 26, 3, 26];
    for how in [0, 1, 3] {
        p.supplies.insert(0x200, how);
        assert_eq!(rtc::unix_time(&mut p, &mut c), Ok(None));
    }
    p.silent = true;
    assert_eq!(rtc::unix_time(&mut p, &mut c), Err(acpm::Error::Silent));
}

#[test]
fn the_battery_is_read_and_never_written() {
    use battery::{read, Battery, Charging};
    let mut p = Phone::new();
    p.battery.extend([
        ((0x36, 0x00), vec![0, 0]), ((0x36, 0x3d), vec![0, 0]), ((0x36, 0x21), vec![0x43, 0x62]),
        ((0x36, 0x07), vec![0x80, 73]), ((0x36, 0x1b), vec![0x80, 27]),
        ((0x66, 0x62), vec![1, 18]), ((0x69, 0xb6), vec![0x40]), ((0x69, 0xb8), vec![0x31]),
    ]);
    p.w32(i2c::PORT, 0x49);
    p.w32(i2c::PORT + 0xc4, 1);
    assert_eq!(i2c::prepare(&mut p)[0], 0x49);
    assert!(p.get(i2c::PORT + 0xc4) == 0 && [0x2098, 0x209c, 0x20e4].iter().all(|g| p.get(0x1080_0000 + g) == 1 << 21));
    // Half of something in the queue from before is not taken for an answer.
    p.got.extend([1, 2, 3]);
    let good = Battery { percent: Some(73), temperature_mc: Some(27_500), charging: Charging::Charging };
    assert_eq!(read(&mut p), good);
    assert!(p.got.is_empty() && p.get(i2c::PORT + 0x20) == 0);
    let mut with = |chip: u8, reg: u8, bytes: [u8; 2]| {
        let was = p.battery.insert((chip, reg), bytes.to_vec());
        let b = read(&mut p);
        p.battery.insert((chip, reg), was.unwrap());
        b
    };
    let cold = (-1_280i16).to_le_bytes();
    assert_eq!(with(0x36, 0x1b, cold), Battery { temperature_mc: Some(-5_000), ..good });
    assert_eq!(with(0x66, 0x62, [1, 14]), Battery { temperature_mc: None, ..good }, "a firmware whose temperature is wrong");
    assert_eq!(with(0x66, 0x62, [2, 0]), good);
    assert_eq!(with(0x36, 0x07, [0, 101]), Battery { percent: None, ..good }, "not a percentage");
    // Not ready yet, no battery, another chip: nothing is believed of the gauge.
    let none = Battery { percent: None, temperature_mc: None, ..good };
    for (reg, bytes) in [(0x3d, [1, 0]), (0x3d, [2, 0]), (0x00, [1 << 3, 0]), (0x21, [0x43, 0x40])] {
        assert_eq!(with(0x36, reg, bytes), none, "{reg:x} {bytes:?}");
    }
    for (inputs, state, charging) in [
        (0, 1, Charging::Unplugged), (0x20, 2, Charging::Charging), (0x40, 4, Charging::Full), (0x40, 8, Charging::Paused),
    ] {
        p.battery.insert((0x69, 0xb6), vec![inputs]);
        p.battery.insert((0x69, 0xb8), vec![state]);
        assert_eq!(read(&mut p), Battery { charging, ..good });
    }
    // Nobody on the bus, and a bus that says nothing: unknown, and soon.
    for deaf in [false, true] {
        let mut p = Phone::new();
        p.deaf = deaf;
        assert_eq!(read(&mut p), Battery::default());
        assert!(p.us < 50_000, "{} us", p.us);
    }
}

#[test]
fn keys_read_as_pressed_when_their_pins_are_low() {
    let mut p = Phone::new();
    p.w32(keys::PINS + 0x84, 3);
    p.w32(keys::PINS + 0xa4, 4);
    keys::prepare(&mut p);
    let held = |p: &mut Phone| [keys::POWER, keys::VOLUME_DOWN, keys::VOLUME_UP].map(|k| keys::held(p, k));
    assert_eq!(held(&mut p), [false; 3]);
    p.w32(keys::PINS + 0x84, 2);
    assert_eq!(held(&mut p), [true, false, false]);
    p.w32(keys::PINS + 0x84, 1);
    p.w32(keys::PINS + 0xa4, 0);
    assert_eq!(held(&mut p), [false, true, true]);
}

// ---------- the loader ----------

/// A device tree as the Pixel's bootloader hands it over: addresses in two words, sizes in one.
fn tree(model: &str, ram: &[(u64, u32)], reserved: &[(u64, u32)]) -> Vec<u8> {
    let (mut s, mut names) = (Vec::new(), Vec::new());
    fn word(s: &mut Vec<u8>, v: u32) {
        s.extend(v.to_be_bytes());
    }
    fn padded(s: &mut Vec<u8>, b: &[u8]) {
        s.extend(b);
        s.resize(s.len().next_multiple_of(4), 0);
    }
    fn node(s: &mut Vec<u8>, name: &str) {
        word(s, 1);
        padded(s, &[name.as_bytes(), b"\0"].concat());
    }
    let mut prop = |s: &mut Vec<u8>, name: &str, value: &[u8]| {
        word(s, 3);
        word(s, value.len() as u32);
        word(s, names.len() as u32);
        names.extend([name.as_bytes(), b"\0"].concat());
        padded(s, value);
    };
    let reg = |list: &[(u64, u32)]| list.iter().flat_map(|&(a, n)| [&a.to_be_bytes()[..], &n.to_be_bytes()].concat()).collect::<Vec<u8>>();
    node(&mut s, "");
    prop(&mut s, "#address-cells", &2u32.to_be_bytes());
    prop(&mut s, "#size-cells", &1u32.to_be_bytes());
    prop(&mut s, "model", &[model.as_bytes(), b"\0"].concat());
    node(&mut s, "chosen");
    prop(&mut s, "bootargs", b"a=1 exynos_drm.panel_name=old b exynos_drm.panel_name=google-staea\0");
    prop(&mut s, "linux,initrd-start", &0x8600_0000u32.to_be_bytes());
    prop(&mut s, "linux,initrd-end", &0x8700_0000u32.to_be_bytes());
    word(&mut s, 2);
    node(&mut s, "memory@80000000");
    prop(&mut s, "device_type", b"memory\0");
    prop(&mut s, "reg", &reg(ram));
    word(&mut s, 2);
    node(&mut s, "reserved-memory");
    prop(&mut s, "#address-cells", &2u32.to_be_bytes());
    prop(&mut s, "#size-cells", &1u32.to_be_bytes());
    for r in reserved {
        node(&mut s, "one");
        prop(&mut s, "reg", &reg(&[*r]));
        word(&mut s, 2);
    }
    word(&mut s, 2);
    word(&mut s, 2);
    word(&mut s, 9);
    let (structure, strings) = (40 + 32, 40 + 32 + s.len() as u32);
    let mut d = Vec::new();
    for v in [0xd00d_feed, strings + names.len() as u32, structure, strings, 40, 17, 16, 0, names.len() as u32, s.len() as u32] {
        word(&mut d, v);
    }
    // One range in the list before the tree, and its end.
    d.extend([0x9000_0000u64, 0x6_0000, 0, 0].iter().flat_map(|v| v.to_be_bytes()));
    d.extend(s);
    d.extend(names);
    d
}

const RAM: [(u64, u32); 4] = [(0x8000_0000, 0x8000_0000), (0x8_8000_0000, 0x8000_0000), (0x9_0000_0000, 0x8000_0000), (0x9_8000_0000, 0x8000_0000)];

#[test]
fn the_loader_starts_only_where_its_memory_is_there_and_free() {
    let look = |d: &[u8]| {
        let f = fdt::facts(d)?;
        Some(memory::check(f.ram.all(), f.reserved.all().iter().copied()))
    };
    let d = tree("ZUMA PRO STALLION MP", &RAM, &[(0xb620_0000, 0x9e0_0000), (0xe000_0000, 0x380_0000), (0xc300_0000, 0x8_0000)]);
    let f = fdt::facts(&d).unwrap();
    assert_eq!((f.model, fdt::argument(f.bootargs, "exynos_drm.panel_name")), ("ZUMA PRO STALLION MP", Some("google-staea")));
    assert_eq!(f.ram.all().len(), 4);
    assert_eq!(f.reserved.all()[0], Span { start: 0x9000_0000, end: 0x9006_0000 });
    assert_eq!(f.reserved.all().len(), 4);
    assert_eq!(f.initrd, Some(Span { start: 0x8600_0000, end: 0x8700_0000 }));
    assert_eq!(look(&d), Some(Ok(())));
    // Every range of the list is looked at, to its last byte.
    for (name, need) in memory::USES {
        for at in [need.start, need.end - 1] {
            let taken = tree("", &RAM, &[(at, 1)]);
            assert_eq!(look(&taken), Some(Err(memory::Problem::Taken(name, Span { start: at, end: at + 1 }))));
        }
    }
    assert_eq!(look(&tree("", &RAM[..3], &[])), Some(Ok(())), "a phone with less memory is enough");
    assert_eq!(look(&tree("", &RAM[..2], &[])), Some(Err(memory::Problem::Missing("disk", 0x9_0000_0000))));
    assert!(look(&d[..d.len() - 200]).is_none(), "cut off");
    // Damaged ones are refused or read; never more than that.
    let mut dice = Dice(5);
    for _ in 0..20_000 {
        let mut bad = d.clone();
        for _ in 0..1 + dice.roll(4) {
            let at = dice.roll(bad.len());
            bad[at] = dice.roll(256) as u8;
        }
        look(&bad);
    }
}

#[test]
fn no_two_uses_of_the_memory_meet_and_all_who_name_it_agree() {
    let uses = memory::USES;
    for (i, a) in uses.iter().enumerate() {
        for b in &uses[..i] {
            assert!(!a.1.meets(&b.1), "{} and {}", a.0, b.0);
        }
    }
    assert!(memory::KERNEL.start <= memory::ROOT.start && memory::ROOT.end <= memory::KERNEL.end);
    const SUPERVISOR: &str = include_str!("../../../targets/pixel-10a/pixel_supervisor.h");
    const DEVICES: &str = include_str!("../../../targets/pixel-10a/pixel_devices.h");
    const BOARD: &str = include_str!("../../../targets/pixel-10a/board.dts");
    const KERNEL: &str = include_str!("../../../targets/pixel-10a/kernel.py");
    const LOADER: &str = include_str!("../../../targets/pixel-10a/loader/main.rs");
    const ADDRESSES: &str = include_str!("../../../platform/sel4/board/memory.h");
    const PAGES: &str = include_str!("../../../system/supervisor/supervisor.c");
    const RUNTIME: &str = include_str!("../../../runtime/open/timesync.rs");
    let number = |s: &str| {
        let s = s.trim().replace('_', "");
        match s.strip_prefix("0x") {
            Some(h) => u64::from_str_radix(h.trim_end_matches(|c: char| !c.is_ascii_hexdigit()), 16).unwrap(),
            None => s.trim_end_matches(|c: char| !c.is_ascii_digit()).parse().unwrap(),
        }
    };
    // The value after a name, in C or Rust.
    let value = |text: &str, name: &str| {
        let after = text.split(name).skip(1).find(|t| !t.starts_with(|c: char| c == '_' || c.is_alphanumeric())).unwrap_or_else(|| panic!("no {name}"));
        let after = after.trim_start_matches(|c: char| !c.is_ascii_digit());
        number(after.split(|c: char| c == ',' || c == ';' || c == '\n' || c == ' ' || c == ')').next().unwrap())
    };
    let c = |name: &str| value(SUPERVISOR, name);
    let span = |start: u64, bytes: u64| Span { start, end: start + bytes };
    assert_eq!(span(c("PIXEL_PICTURE"), c("PIXEL_PICTURE_BYTES")), memory::PICTURE);
    for n in 0..2 {
        assert_eq!(span(c("PIXEL_PANEL") + n * c("PIXEL_PANEL_STEP"), c("PIXEL_PANEL_BYTES")), memory::PANEL[n as usize]);
    }
    assert_eq!(span(c("PIXEL_POOL"), 4 << 29), memory::POOL);
    assert_eq!(span(c("PIXEL_DISK"), c("PIXEL_DISK_BYTES")), memory::DISK);
    assert_eq!(c("PIXEL_FRAME_IRQ"), dpu::START_IRQ as u64);
    assert_eq!(c("PIXEL_KEYS"), keys::PINS as u64);
    // The page with the time: where the loader writes it, the supervisor maps it and the Open Runtime reads it.
    let (page, seen_at) = (c("PIXEL_TIME"), value(RUNTIME, "OWN_CLOCK: *const [u64; 2]"));
    assert_eq!(memory::SHARED.start + value(LOADER, "TIME_PAGE: u64"), page + memory::FROM_QEMU);
    assert!(PAGES.contains(&format!("#ifdef VIOLET_PIXEL\n    // What the phone's own clock said, from the loader. Read-only.\n    {{OPEN_RT, {page:#010x}, {seen_at:#010x}, 0}},\n#endif")));
    assert!(LOADER.contains("*b\"OWNCLOCK\"") && RUNTIME.contains("*b\"OWNCLOCK\""));
    assert_eq!(value(ADDRESSES, "PIXEL_FROM_QEMU"), memory::FROM_QEMU);
    // The kernel's RAM and the processors' parts of the interrupt controller.
    let row = |s: &str| BOARD.lines().any(|l| l.contains(s));
    let ram = memory::KERNEL;
    assert!(row(&format!("reg = <0x0 {:#x} 0x0 {:#x}>;", ram.start, ram.bytes())));
    assert_eq!((value(KERNEL, "KERNEL_RAM"), KERNEL.contains(&format!("0x{:X})", ram.end))), (ram.start, true));
    let parts = (value(LOADER, "REDISTRIBUTORS: u32"), value(LOADER, "REDISTRIBUTOR: u32"));
    assert!(row(&format!("<0x0 {:#x} 0x0 {:#x}>;", parts.0, 8 * parts.1)));
    assert!(KERNEL.contains(&format!("[0x{:X} + n * {:#x} for n in range(CORES)]", parts.0, parts.1)));
    // Each page a driver uses is one the supervisor maps for that service, at the same address.
    let given: Vec<(String, u64, u64)> = DEVICES.lines().filter_map(|l| {
        let mut f = l.trim().strip_prefix('{')?.split(',').map(str::trim);
        Some((f.next()?.to_string(), number(f.next()?), number(f.next()?)))
    }).collect();
    assert!(given.len() == 7 && given.windows(2).all(|w| w[0].0 != w[1].0 || w[0].1 < w[1].1));
    let named = |name: &str| match name {
        "spi::PORT" => spi::PORT,
        "PINS" => touch_power::INTERRUPT.bank,
        "keys::PINS" => keys::PINS,
        "i2c::PORT" => i2c::PORT,
        "dpu::DECON" => dpu::DECON,
        "dpu::DPP" => dpu::DPP,
        "dpu::DSIM" => dpu::DSIM,
        other => panic!("{other}?"),
    } as u64;
    for (service, source) in [
        ("TOUCH", include_str!("../../../targets/pixel-10a/touch.rs")),
        ("POWER", include_str!("../../../targets/pixel-10a/power.rs")),
        ("DISPLAY", include_str!("../../../targets/pixel-10a/panel.rs")),
        ("AUDIO", include_str!("../../../targets/pixel-10a/audio.rs")),
    ] {
        let list = source.split("static PAGES").nth(1).unwrap().split("= [").nth(1).unwrap().split("];").next().unwrap();
        let mut uses: Vec<_> = list.split('(').skip(1).map(|p| {
            let mut p = p.split(')').next().unwrap().split(',');
            (named(p.next().unwrap().trim()), number(p.next().unwrap()))
        }).collect();
        let mut maps: Vec<_> = match service {
            "AUDIO" => vec![(c("PIXEL_KEYS"), c("PIXEL_AUDIO_KEYS"))],
            _ => given.iter().filter(|g| g.0 == service).map(|g| (g.1, g.2)).collect(),
        };
        uses.sort();
        maps.sort();
        assert_eq!(uses, maps, "{service}");
    }
}

#[test]
fn the_loaders_tables_map_what_they_are_asked_to_and_nothing_else() {
    const BLOCK: u64 = mmu::BLOCK;
    unsafe fn walk(root: u64, va: u64) -> Option<(u64, u64)> {
        let mut table = root;
        for shift in [39, 30] {
            let e = *((table + (va >> shift & 511) * 8) as *const u64);
            if e & 3 != 3 {
                return None;
            }
            table = e & 0xffff_ffff_f000;
        }
        let e = *((table + (va >> 21 & 511) * 8) as *const u64);
        (e & 3 == 1).then_some((e & 0xffff_ffe0_0000 | va & (BLOCK - 1), e))
    }
    let mut m: Box<mmu::Maps> = Box::new(mmu::Maps::new());
    let span = |start, end| Span { start, end };
    assert!(m.identity(span(0x8000_0000, 0x8185_0000), mmu::Kind::Code));
    assert!(m.identity(span(0x1000_0000, 0x2000_0000), mmu::Kind::Device));
    assert!(m.identity(span(0xfd3f_f000, 0xfd40_f000), mmu::Kind::Device));
    assert!(m.identity(span(0x8180_0000, 0x8200_0000), mmu::Kind::Cached));
    assert!(m.identity(memory::DISK, mmu::Kind::Cached));
    assert!(m.kernel(0xffff_ff80_a000_0000, 0xa000_0000, 0x26_0000));
    let roots = m.roots();
    let look = |va| unsafe { walk(roots[(va >> 63) as usize], va) };
    for va in [0x8000_0000, 0x8184_ffff, 0x1000_0000, 0x1fff_ffff, 0xfd3f_f000, 0xfd40_efff, 0x81ff_ffff, memory::DISK.start, memory::DISK.end - 1] {
        assert_eq!(look(va).map(|e| e.0), Some(va), "{va:x}");
    }
    for va in [0u64, 0x7fff_ffff, 0x8200_0000, 0x2000_0000, 0xfd1f_ffff, 0xfd60_0000, 0xb620_0000, memory::DISK.end, 0xffff_ff80_9fff_ffff, 0xffff_ff80_a040_0000] {
        assert_eq!(look(va), None, "{va:x}");
    }
    assert_eq!(look(0xffff_ff80_a025_1234).map(|e| e.0), Some(0xa025_1234));
    let kind = |va| look(va).map(|e| (e.1 >> 2 & 7, e.1 >> 53 & 3)).unwrap();
    assert_eq!((kind(0x8000_0000), kind(0x8180_0000)), ((4, 0), (4, 0)), "the image keeps running from a block it shares");
    assert_eq!((kind(0x81a0_0000), kind(0x1044_0000)), ((4, 3), (0, 3)), "nothing else runs");
    assert!(!m.kernel(0xffff_ff80_a010_0000, 0xa000_0000, 1), "not on a block's boundary");
    // Six gigabytes hold something at most; a seventh is refused, not written past the tables.
    let mut more = 0;
    while m.identity(span((64 + more) << 30, ((64 + more) << 30) + 1), mmu::Kind::Cached) {
        more += 1;
    }
    assert_eq!(more, 6 - 4);
    // Physical addresses and address space numbers as wide as the processor's.
    assert_eq!(mmu::tcr(0x22) >> 32 & 0x17, 0x12);
    assert_eq!(mmu::tcr(0x06) >> 32 & 0x17, 0x05);
}

#[test]
fn the_kernels_file_is_read_whole_or_not_at_all() {
    let mut d = vec![0u8; 64 + 2 * 56 + 16];
    d[..6].copy_from_slice(b"\x7fELF\x02\x01");
    d[18] = 183;
    let mut put = |at: usize, v: u64| d[at..at + 8].copy_from_slice(&v.to_le_bytes());
    put(24, 0xffff_ff80_a000_0000);
    put(32, 64);
    for (i, kind) in [(0, 1u64), (1, 0x6474_e551)] {
        let at = 64 + 56 * i;
        put(at, kind);
        for (o, v) in [(8, 176), (16, 0xffff_ff80_a000_0000), (24, 0xa000_0000), (32, 16), (40, 0x1000)] {
            put(at + o, v);
        }
    }
    d[54] = 56;
    d[56] = 2;
    let e = elf::Elf::new(&d).unwrap();
    let pieces: Vec<_> = e.pieces().collect();
    assert_eq!(e.entry, 0xffff_ff80_a000_0000);
    assert_eq!(pieces, [elf::Piece { offset: 176, va: 0xffff_ff80_a000_0000, pa: 0xa000_0000, file: 16, memory: 0x1000 }]);
    assert_eq!(e.bytes(&pieces[0]).len(), 16);
    let cut = &d[..d.len() - 1];
    assert_eq!(elf::Elf::new(cut).unwrap().pieces().count(), 0, "a piece that is not all there");
    d[18] = 62;
    assert!(elf::Elf::new(&d).is_none(), "another machine's");
}

// ---------- the disk ----------

#[test]
fn the_disk_keeps_the_installed_apps_and_the_data_apart() {
    let bytes = memory::DISK.bytes() as usize;
    let mut disk = vec![0u8; bytes]; // zero pages of the host: only what is touched takes memory
    let mut d = unsafe { ramdisk::Disk::over(disk.as_mut_ptr(), bytes / 512) };
    let place = d.data_offer();
    d.use_data(place);
    assert_eq!((place.first as usize + place.count as usize, d.app_sectors()), (bytes / 512, 128 << 11));
    let (apps, data) = (d.app_sectors(), d.data_sectors());
    let mut s = [0xaa; 512];
    d.app_write(0, &mut s).unwrap();
    d.app_write_run(apps - 2, &[0xab; 1024]).unwrap();
    d.data_write(0, &mut [0xda; 512]).unwrap();
    d.data_write_run(data - 2, &[0xdb; 1024]).unwrap();
    for index in 0..ramdisk::extent::SMALL_END {
        assert_eq!(d.read(index), Ok([0; 512]), "sector {index} is not theirs");
    }
    assert_eq!((d.app_read(0), d.app_read(apps - 1)), (Ok([0xaa; 512]), Ok([0xab; 512])));
    assert_eq!((d.data_read(0), d.data_read(data - 1)), (Ok([0xda; 512]), Ok([0xdb; 512])));
    assert!(d.app_write(apps, &mut s).is_err() && d.data_write(data, &mut s).is_err() && d.read(bytes / 512).is_err());
    assert!(d.app_read_run(apps - 1, &mut [0; 1024]).is_err() && d.data_read_run(usize::MAX, &mut [0; 512]).is_err());
    assert!(d.app_read_run(0, &mut [0; 100]).is_err(), "whole sectors");
}
