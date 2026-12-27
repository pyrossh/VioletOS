//! The Moto G Play's own rules: how fast its processor may run (cpu_clock.rs) and its GPU
//! (gpu_limits.rs), and what a computer on the cable gets for each request (usb_requests.rs; who
//! may ask at all, usb_rules.rs, is in tests/integration/scenarios/usb_access.rs).
#[path = "../../../../targets/moto-g-play-2024/cpu_clock.rs"]
mod cpu_clock;
#[path = "../../../../targets/moto-g-play-2024/gpu_limits.rs"]
mod gpu_limits;
#[path = "../../../../targets/moto-g-play-2024/shared.rs"]
mod shared;
#[path = "../../../../targets/moto-g-play-2024/usb_requests.rs"]
mod usb_requests;
#[allow(unused_imports)]
#[path = "../../../../targets/moto-g-play-2024/usb_rules.rs"]
mod usb_rules;

use crate::devices::{self, BASE};
use crate::sel4;
use shared::{Number, Shared, View};
use std::cell::RefCell;

// ---- What supervisor.rs has for them ----

const OSM_LITTLE: u64 = BASE;
const OSM_BIG: u64 = BASE + 0x1000;
const MDSS_VIG0: u64 = BASE + 0x2000;
const MDSS_DMA0: u64 = BASE + 0x3000;
const MDSS_CTL0: u64 = BASE + 0x4000;
const PAGE_VA: u64 = BASE + 0x5000;
const SURFACES_VA: u64 = BASE + (1 << 24);
const SCREEN_VA: u64 = BASE + (2 << 24);
const SCREEN_SECOND_VA: u64 = SCREEN_VA + (1 << 23);
const FRAMEBUFFER: u64 = 0x5c00_0000;
const SECOND_FRAMEBUFFER: u64 = 0x5c60_0000;
static DISPLAY_PAGE: View = View::NONE;
static FINGER_COMMAND: View = View::NONE;
static LOG: View = View::NONE;
static MDSS: View = View::NONE;
static MDSS_VIEW: View = View::NONE;
static SCREEN: View = View::NONE;
static SCREEN_SECOND: View = View::NONE;
static OPEN_SURFACES: Number = Number::ZERO;
static TEST_REWIRE: Number = Number::ZERO;
const TEST_REWIRE_NOW: u32 = 1 << 31;
struct Bench {
    audio_request: Shared<u32>,
    audio_serial: Shared<u32>,
}
fn wlan() -> Option<&'static Bench> {
    None
}
mod gpu_guard {
    pub static PAGE: super::View = super::View::NONE;
}
thread_local!(static PRINTED: RefCell<String> = RefCell::default());
fn print(line: &[u8]) {
    PRINTED.with_borrow_mut(|p| p.push_str(std::str::from_utf8(line).unwrap()));
}

// ---- The processor ----

#[test]
fn the_processor_runs_as_fast_as_its_heat_allows() {
    let (little, big, sensors) = (devices::at(OSM_LITTLE), devices::at(OSM_BIG), devices::new());
    let step = |cluster: crate::registers::Registers| cluster.get(0x920);
    // Tenths of a degree, the big cores' four sensors at 6 and the little ones' at 12.
    let heat = |sensor: usize, tenths: i32| sensors.put(0xa0 + 4 * sensor, 1 << 21 | tenths as u32 & 0xfff);
    let look = |ms: u64| {
        sel4::with(|k| k.now += ms * 19_200);
        cpu_clock::guard();
    };
    for (cluster, table) in [(little, [16, 32, 52, 70, 84, 99, 99, 99]), (big, [16, 40, 60, 80, 100, 0, 7, 7])] {
        cluster.put(0, 1);
        table.into_iter().enumerate().for_each(|(i, multiplier)| cluster.put(0x110 + 0x20 * i, 0x40_0000 | multiplier));
    }
    // Nothing before both are mapped.
    look(1000);
    cpu_clock::SENSORS.open(sensors_va(sensors));
    cpu_clock::CLOCKS.open(OSM_LITTLE);
    assert_eq!((step(little), step(big)), (0, 0));
    for sensor in [6, 7, 8, 9, 12] {
        heat(sensor, 400);
    }
    cpu_clock::start();
    // The tables end where they repeat, or are 0.
    assert_eq!((step(little), step(big), cpu_clock::BIG.speed().mhz, cpu_clock::LITTLE.speed().mhz), (5, 4, 1920, 1900));
    // The hottest of the four; the middle of the table from 85 C, the lowest from 95 C, and back
    // up at 80 C and 75 C.
    for (tenths, expected) in [(849, 4), (850, 2), (751, 2), (750, 4), (950, 0), (801, 0), (800, 2), (949, 2), (960, 0), (750, 4), (-50, 4)] {
        heat(8, tenths);
        look(500);
        assert_eq!((step(big), step(little)), (expected, 5), "{tenths}");
    }
    heat(12, 850);
    look(499);
    assert_eq!(step(little), 5, "it looks twice a second");
    look(1);
    assert_eq!((step(little), step(big), cpu_clock::levels()), (3, 4, 1));
    // Somebody else moved it: put back.
    big.put(0x920, 1);
    heat(8, 400);
    look(500);
    assert_eq!(step(big), 4);
    assert!(PRINTED.take().contains("osm: little_set idx=0x5 vote=0x0 mhz=0x76c\n"));
    // One sensor that says nothing is no reading for the GPU's guard; for this one the others count.
    assert_eq!((cpu_clock::every_big_heat(), cpu_clock::big_heat()), ((true, 40_000), Some(40_000)));
    sensors.put(0xa0 + 4 * 7, 990);
    assert_eq!((cpu_clock::every_big_heat().0, cpu_clock::big_heat()), (false, Some(40_000)));
    heat(7, 1251);
    assert!(!cpu_clock::every_big_heat().0);
    heat(7, 0);
    assert!(!cpu_clock::every_big_heat().0);
    heat(15, -10);
    let gpu = cpu_clock::gpu_heat();
    assert_eq!((gpu.heat, gpu.reads), (Some(-1000), 1));
    sensors.put(0xa0 + 4 * 15, 0);
    assert_eq!((cpu_clock::gpu_heat().heat, cpu_clock::gpu_heat().reads), (None, 16));
    // A start while it is hot begins low.
    heat(9, 950);
    cpu_clock::start();
    assert_eq!((step(little), step(big)), (3, 0));
    // A clock that is off is not touched.
    big.put(0, 0);
    heat(9, 400);
    look(500);
    assert_eq!((step(big), cpu_clock::BIG.speed().mhz), (0, 0));
}
fn sensors_va(of: crate::registers::Registers) -> u64 {
    // SAFETY: `Registers` is its address.
    unsafe { std::mem::transmute::<_, usize>(of) as u64 - crate::memory::place(0) as u64 }
}

// ---- The GPU ----

mod gpu {
    use super::gpu_limits::*;
    use std::sync::atomic::Ordering::Relaxed;
    const HZ: u32 = 19_200_000;
    const MS: u64 = HZ as u64 / 1000;

    /// The ceiling, its page and what is read.
    struct Phone {
        c: Ceiling,
        page: Page,
        i: Input,
    }
    fn cold() -> Phone {
        let i = Input {
            now: HZ as u64, hz: HZ, healthy: true, valid: true, raw: 1, gpu: 45_000, cpu_valid: true, cpu: 50_000,
            battery: 33_000, supply: true, top: 2, period_us: 16_667, ..Input::default()
        };
        Phone { c: Ceiling::NEW, page: Default::default(), i }
    }
    /// At the top step: ten good seconds, then fifteen more.
    fn top() -> Phone {
        let mut p = cold();
        p.tick(500);
        p.run(26_000);
        assert_eq!(p.now(), (2, 0));
        p
    }
    impl Phone {
        fn update(&mut self) {
            self.c.update(&self.page, &self.i);
        }
        fn tick(&mut self, ms: u64) {
            self.i.now += MS * ms;
            self.i.battery_sequence = self.i.battery_sequence.wrapping_add(1);
            self.update();
        }
        fn run(&mut self, ms: u64) {
            (0..ms / 500).for_each(|_| self.tick(500));
        }
        fn word(&self, i: usize) -> u32 {
            self.page[i].load(Relaxed)
        }
        /// The step and why.
        fn now(&self) -> (u32, u32) {
            (self.word(LEVEL), self.word(WHY))
        }
        fn level(&self) -> u32 {
            self.word(LEVEL)
        }
        /// The step after so long.
        fn after(&mut self, ms: u64) -> u32 {
            self.run(ms);
            self.level()
        }
        /// Closed at the next look, for this.
        fn closes(&mut self, why: u32) {
            self.tick(500);
            assert!(self.level() == 0 && self.word(WHY) & why != 0, "{why}: {:?}", self.now());
        }
    }

    #[test]
    fn it_opens_step_by_step_and_heat_closes_it() {
        let mut p = cold();
        p.tick(500);
        assert_eq!(p.now(), (0, COOLING));
        assert_eq!([p.after(9500), p.after(500), p.after(15_000), p.after(500)], [0, 1, 1, 2]);
        // Two hours at the temperatures of a long game change nothing.
        (p.i.gpu, p.i.battery, p.i.cpu) = (58_400, 37_000, 70_000);
        assert_eq!((p.after(7_200_000), p.word(TRIPS)), (2, 0));
        // Warm: one step, after a second. A single reading is not warm.
        let mut p = top();
        let warm = [62_000, 61_900, 62_000, 62_000].map(|gpu| {
            p.i.gpu = gpu;
            p.after(500)
        });
        assert_eq!((warm, p.after(500), p.word(WHY) & WARM), ([2; 4], 1, WARM));
        p.i.gpu = 58_100;
        assert_eq!(p.after(60_000), 1);
        p.i.gpu = 58_000;
        assert_eq!(p.after(15_500), 2);
        let mut p = top();
        p.i.cpu = 80_000;
        assert_eq!(p.after(1500), 1);
        let mut p = top();
        p.i.battery = 41_000;
        assert_eq!(p.after(1500), 1);
        p.i.battery = 40_001;
        assert_eq!(p.after(60_000), 1);
        // Hot: at once, and only back when it is cool.
        let mut p = top();
        p.i.gpu = 64_999;
        assert_eq!(p.after(500), 2);
        p.i.gpu = 65_000;
        p.closes(HOT_GPU);
        p.i.gpu = 60_001;
        assert_eq!(p.after(60_000), 0);
        p.i.gpu = 60_000;
        assert_eq!(p.after(10_500), 1);
        let mut p = top();
        p.i.cpu = 85_000;
        p.closes(HOT_CPU);
        let mut p = top();
        p.i.battery = 43_000;
        p.closes(HOT_BATTERY);
        p.i.battery = 42_001;
        assert_eq!(p.after(120_000), 0);
        p.i.battery = 42_000;
        assert_eq!(p.after(10_500), 1);
    }
    #[test]
    fn a_reading_that_is_missing_or_impossible_closes_it() {
        let mut p = top();
        p.i.valid = false;
        p.closes(INVALID);
        p.i.valid = true;
        assert_eq!([p.after(10_000), p.after(1000)], [0, 1]);
        let cases: [(fn(&mut Input), u32); 8] = [
            (|i| i.healthy = false, INVALID),
            (|i| i.cpu_valid = false, CPU_MISSING),
            (|i| i.cpu = -204_800, CPU_MISSING),
            (|i| i.cpu = 0, CPU_MISSING),
            (|i| i.cpu = 125_001, CPU_MISSING),
            (|i| i.battery = 0, BATTERY_MISSING),
            (|i| i.battery = i32::MIN, BATTERY_MISSING), // gauge.rs: none
            (|i| i.rehearse = 20_000, HOT_GPU),
        ];
        for (change, why) in cases {
            let mut p = top();
            change(&mut p.i);
            p.closes(why);
            // The page has what the sensor said, whole.
            assert_eq!((p.word(4), p.word(SEQUENCE) & 1), (45_000, 0));
        }
        // Power stopped: its last word stays, its count does not move.
        let mut p = top();
        for _ in 0..20 {
            p.i.battery_sequence -= 1;
            p.tick(500);
            assert_eq!(p.level(), 2);
        }
        p.i.battery_sequence -= 1;
        p.closes(BATTERY_MISSING);
        assert_eq!(p.after(10_500), 1);
        // Nobody looked for a while.
        let mut p = top();
        p.tick(1501);
        assert_eq!((p.level(), p.word(WHY) & STALE), (0, STALE));
        // A counter that goes back, or another rate, is final.
        let mut p = top();
        p.i.now -= HZ as u64;
        p.update();
        assert_eq!((p.level(), p.word(WHY) & CLOCK, p.after(600_000)), (0, CLOCK, 0));
        for hz in [HZ / 2, 0] {
            let mut p = top();
            p.i.hz = hz;
            p.closes(CLOCK);
            p.i.hz = HZ;
            assert_eq!(p.after(600_000), 0);
        }
    }
    #[test]
    fn every_trip_and_every_step_down_waits_longer() {
        // Within ten minutes of the last the wait doubles, to 160 s.
        let mut p = top();
        for (n, wait) in [10, 20, 40, 80, 160, 160].into_iter().enumerate() {
            p.i.gpu = 66_000;
            assert_eq!((p.after(5000), p.word(TRIPS)), (0, n as u32 + 1));
            p.i.gpu = 50_000;
            assert_eq!([p.after(wait * 1000), p.after(500)], [0, 1], "{wait}");
        }
        // After ten cool minutes ten seconds again, for a missing reading too.
        p.run(600_000);
        for missing in [false, true] {
            (p.i.gpu, p.i.valid) = if missing { (50_000, false) } else { (66_000, true) };
            p.tick(500);
            (p.i.gpu, p.i.valid) = (50_000, true);
            assert_eq!([p.after(10_000), p.after(500)], [0, 1]);
            p.run(600_000);
        }
        // Warm at the top and cool below it: each return waits longer.
        let mut p = top();
        for back in [15, 30, 60, 120, 240, 240] {
            p.i.gpu = 62_500;
            assert_eq!(p.after(1500), 1);
            p.i.gpu = 57_000;
            assert_eq!([p.after(back * 1000), p.after(500)], [1, 2], "{back}");
        }
        p.run(660_000);
        p.i.gpu = 62_500;
        p.run(1500);
        p.i.gpu = 57_000;
        assert_eq!((p.after(15_500), p.word(TRIPS)), (2, 0));
        // Nor does an old wait lengthen the way back from a trip much later.
        for _ in 0..5 {
            p.i.gpu = 62_500;
            p.run(1500);
            p.i.gpu = 57_000;
            p.run(260_000);
        }
        p.run(600_000);
        p.i.gpu = 66_000;
        p.tick(500);
        p.i.gpu = 50_000;
        assert_eq!(p.after(26_500), 2);
        // Bouncing around the limit is one trip, and never opens.
        let mut p = top();
        for n in 0..500 {
            p.i.gpu = if n % 2 == 0 { 66_000 } else { 60_000 };
            assert_eq!(p.after(500), 0);
        }
        assert_eq!(p.word(TRIPS), 1);
    }
    #[test]
    fn the_supply_and_the_chips_grade_limit_it() {
        let mut p = top();
        p.i.supply = false;
        p.closes(NO_SUPPLY);
        // Heat is judged apart.
        p.i.supply = true;
        assert_eq!(p.after(500), 2);
        p.i.top = 1;
        assert_eq!((p.after(500), p.word(WHY) & GRADE), (1, GRADE));
        p.i.top = 0;
        assert_eq!(p.after(500), 0);
        for bin in 0..256 {
            assert_eq!(grade(bin), match bin { 0xeb => 2, 0xd8 | 0x9d | 0x7f => 1, _ => 0 });
        }
    }
    /// gpu_ceiling.rs checks that the GPU service reads the same words.
    #[test]
    fn the_page_as_the_gpu_service_reads_it() {
        let mut p = cold();
        (p.i.now, p.i.raw) = (HZ as u64 / 2, 0x20_01c2);
        p.run(26_500);
        let page = [106, 0x4743_4c31, 2, 0, 45_000, 0x20_01c2, 1, 518_400_000, 0, HZ, 16_667, 50_000, 1500, 33_000, 0, 1];
        assert_eq!(std::array::from_fn(|i| p.word(i)), page);
    }
    #[test]
    fn the_votes_are_held_while_the_gpu_needs_them() {
        let mut votes = Votes::NEW;
        let mut u = Use { now: HZ as u64, hz: HZ, release: true, acknowledged: true, ..Use::default() };
        let mut after = |ms: u64, u: &mut Use| {
            u.now += ms * MS;
            (votes.step(u), votes.request)
        };
        // Never asked for by itself.
        assert_eq!(after(5, &mut u), (false, false));
        (u.interest, u.acknowledged) = (true, false);
        assert_eq!(after(5, &mut u), (false, true));
        u.acknowledged = true;
        assert_eq!(after(5, &mut u), (true, true));
        // 30 s of quiet: the ceiling is closed first, half a second later they are let go.
        u.interest = false;
        assert_eq!([5, 29_990, 20, 490, 20].map(|ms| after(ms, &mut u)), [(true, true), (true, true), (false, true), (false, true), (false, false)]);
        u.interest = true;
        assert_eq!(after(5, &mut u), (true, true));
        // A clock that is still up, or moving, keeps them, whenever that is seen.
        u.interest = false;
        assert_eq!([5, 30_001].map(|ms| after(ms, &mut u)), [(true, true), (false, true)]);
        u.state = 0x10;
        assert_eq!([400, 60_000].map(|ms| after(ms, &mut u)), [(true, true); 2]);
        u.state = 0;
        assert_eq!([5, 30_001].map(|ms| after(ms, &mut u)), [(true, true), (false, true)]);
        u.interest = true;
        assert_eq!(after(5, &mut u), (true, true));
        // Without the option they stay.
        (u.interest, u.release) = (false, false);
        assert!((0..1000).all(|_| after(1000, &mut u) == (true, true)));
        u.acknowledged = false;
        assert_eq!(after(5, &mut u), (false, true));
        // Idle at the base it is left alone.
        assert!(!must_wake(0, 0) && !must_wake(0, 0x300));
        assert!([(1, 0), (0x10, 0), (0, 0x10), (0, 0x20), (0, 1)].iter().all(|(state, said)| must_wake(*state, *said)));
    }
}

// ---- The cable's requests ----

/// usb_device.rs as the requests see it: what the controller would do is written down.
mod usb_device {
    use super::usb_rules as rules;
    use std::cell::{Cell, RefCell};
    use std::sync::atomic::AtomicU32;
    pub const MOST: usize = 0xf00 - 256;
    pub enum Restart {
        No,
        Phone,
        Bootloader,
    }
    #[derive(Clone, Copy, PartialEq, Debug)]
    pub struct Incoming {
        pub request: u32,
        pub length: u32,
        pub at: u32,
    }
    #[derive(PartialEq, Debug, Default)]
    pub enum Does {
        #[default]
        Nothing,
        Refuses,
        Accepts,
        Sends(usize),
        Receives(Incoming),
    }
    thread_local! {
        /// Display's word now, and after the first look.
        pub static WORDS: Cell<[u32; 2]> = const { Cell::new([0; 2]) };
        pub static FINGERS: RefCell<Vec<u32>> = RefCell::default();
        static DATA: &'static mut [u8; MOST] = Box::leak(Box::new([0; MOST]));
        static INSTALL: &'static [AtomicU32; 1024] = Box::leak(Box::new([const { AtomicU32::new(0) }; 1024]));
    }
    pub fn allowed_now() -> u32 {
        let [now, next] = WORDS.get();
        WORDS.set([next; 2]);
        now
    }
    pub fn allows(kind: u32, request: u32, value: u32, word: u32) -> bool {
        rules::may(kind, request, value, word, rules::TEST_IMAGE) == rules::Answer::Yes
    }
    pub fn data() -> &'static mut [u8; MOST] {
        // SAFETY: one test looks at it at a time, as the worker does.
        DATA.with(|data| unsafe { &mut *(&raw const **data).cast_mut() })
    }
    pub fn install() -> Option<&'static [AtomicU32; 1024]> {
        Some(INSTALL.with(|i| *i))
    }
    pub fn finger(sample: u32) {
        FINGERS.with_borrow_mut(|f| f.push(sample));
    }
    pub struct Usb {
        pub asked: u32,
        pub finger_commands: u32,
        pub test_draws: u32,
        pub restart: Restart,
        pub does: Does,
        pub address: u32,
        pub configuration: u32,
        pub blocks: bool,
    }
    impl Usb {
        pub fn refuse(&mut self) {
            assert_eq!(self.does, Does::Nothing, "refused what it had begun");
            self.does = Does::Refuses;
        }
        pub fn accept(&mut self) {
            self.does = Does::Accepts;
        }
        pub fn send(&mut self, length: usize) {
            assert!(length <= MOST);
            self.does = Does::Sends(length);
        }
        pub fn receive(&mut self, incoming: Incoming) {
            self.does = Does::Receives(incoming);
        }
        pub fn expect_block(&mut self) -> bool {
            self.blocks
        }
        pub fn set_address(&mut self, address: u32) {
            self.address = address;
        }
        pub fn set_configuration(&mut self, configuration: u32) {
            self.configuration = configuration;
        }
    }
}
mod usb_status {
    pub fn wifi(out: &mut [u8]) -> usize {
        out.fill(b'w');
        out.len()
    }
    /// 600 bytes that say where they are.
    pub fn answer(_usb: &mut super::usb_device::Usb, out: &mut [u8; 8192], _allowed: u32) -> usize {
        out.iter_mut().take(600).enumerate().for_each(|(i, to)| *to = (i / 4) as u8);
        600
    }
}
mod cable {
    use super::usb_device::*;
    use super::usb_rules::{SCREEN, *};
    use super::*;
    use std::sync::atomic::Ordering::Relaxed;
    use std::sync::Mutex;

    const ALL: u32 = TAG | ON | UNLOCKED | CLEAR;
    fn usb() -> Usb {
        Usb { asked: 0, finger_commands: 0, test_draws: 0, restart: Restart::No, does: Does::Nothing, address: 0, configuration: 0, blocks: false }
    }
    /// One request with Display's word then, and by the time it is answered.
    fn ask_while(words: [u32; 2], usb: &mut Usb, kind: u32, request: u32, value: u32, index: u32, length: u32) -> Does {
        WORDS.set(words);
        data().fill(0xa5);
        let [v, i, l] = [value, index, length].map(|w| (w as u16).to_le_bytes());
        usb.request([kind as u8, request as u8, v[0], v[1], i[0], i[1], l[0], l[1]]);
        std::mem::take(&mut usb.does)
    }
    fn ask(word: u32, kind: u32, request: u32, value: u32, index: u32, length: u32) -> Does {
        ask_while([word; 2], &mut usb(), kind, request, value, index, length)
    }
    use Does::*;

    #[test]
    fn what_every_device_answers() {
        // The descriptors: device, configuration, qualifier, languages, a text; cut to what was asked.
        for (value, length, sends, first) in [
            (0x100, 64, 18, [18, 1]), (0x200, 9, 9, [9, 2]), (0x200, 255, 25, [9, 2]), (0x600, 10, 10, [10, 6]),
            (0x300, 255, 4, [4, 3]), (0x301, 255, 18, [18, 3]), (0x302, 255, 32, [32, 3]), (0x303, 255, 26, [26, 3]),
        ] {
            assert_eq!((ask(0, 0x80, 6, value, 0, length), data()[..2].to_vec()), (Sends(sends), first.to_vec()), "{value:#x}");
        }
        ask(0, 0x80, 6, 0x301, 0, 255);
        assert_eq!(&data()[..18], b"\x12\x03V\0i\0o\0l\0e\0t\0O\0S\0");
        assert_eq!([0x304, 0x400, 0x700].map(|value| ask(0, 0x80, 6, value, 0, 255)), [Refuses, Refuses, Refuses]);
        assert_eq!((ask(0, 0x80, 0, 0, 0, 2), data()[..3].to_vec(), ask(0, 0x80, 0, 0, 0, 1)), (Sends(2), vec![1, 0, 0xa5], Refuses));
        let mut u = usb();
        assert_eq!([(5, 9), (9, 1), (11, 0), (3, 0)].map(|(request, value)| ask_while([0; 2], &mut u, 0, request, value, 0, 0)), [Accepts, Accepts, Accepts, Refuses]);
        assert_eq!((u.address, u.configuration), (9, 1));
        // A class's request is nobody's.
        assert_eq!(ask(ALL, 0x20, 6, 0x100, 0, 64), Refuses);
    }
    #[test]
    fn numbers_that_change_are_read_whole_or_not_at_all() {
        let page = [2, 7, 8, 9];
        assert_eq!(whole(|i| page[i]), Some([7, 8, 9]));
        // Never written, or being written.
        assert_eq!([0, 1, 3].map(|sequence| whole::<3>(|i| [sequence, 7, 8, 9][i])), [None; 3]);
        // Written meanwhile, at any time.
        for from in 1..5 {
            let looks = std::cell::Cell::new(0);
            let word = |i: usize| {
                looks.set(looks.get() + 1);
                if i == 0 && looks.get() > from { 4 } else { page[i] }
            };
            assert_eq!(whole::<3>(word), None, "{from}");
        }
    }
    #[test]
    fn a_text_is_read_in_pieces() {
        for (piece, length, sends) in [(0, 256, 256), (1, 256, 256), (2, 256, 88), (3, 256, 0), (0xffff, 256, 0), (0, 4096, 600), (1, 100, 100)] {
            assert_eq!(ask(ALL, READ, STATUS, piece, 0, length), Sends(sends), "{piece}");
            assert!(sends == 0 || data()[0] == (piece * 64) as u8 && data()[sends] == 0xa5);
        }
    }
    #[test]
    fn installs_take_only_what_fits() {
        let data = |at: u32, length| ask(ALL, WRITE, DATA, at & 0xffff, at >> 16, length);
        let receives = |request, at, length| Receives(Incoming { request, length, at });
        for (at, length) in [(0, 1), (0, 4096), (0xf000, 4096), (0x3000, 100)] {
            assert_eq!(data(at, length), receives(super::usb_rules::DATA, at, length));
        }
        // (The last one's end is 0 in 32 bits.)
        for (at, length) in [(0, 0), (0, 4097), (0x800, 4096), (0x1_0000, 1), (0xf001, 1), (0xffff_f000, 4096)] {
            assert_eq!(data(at, length), Refuses, "{at:#x} {length}");
        }
        // A commit: a file's offset, its length and its name.
        for (value, index, length, fits) in [(0, 0, 9, true), (0, 0, 200, true), (0, 0, 8, false), (0, 0, 201, false), (1, 0, 9, false), (0, 1, 9, false)] {
            assert_eq!(ask(ALL, WRITE, COMMIT, value, index, length), if fits { receives(COMMIT, 0, length) } else { Refuses });
        }
        let control = install().unwrap();
        (0..3).for_each(|i| control[i].store(0x0101_0101 * (i as u32 + 1), Relaxed));
        assert_eq!((ask(ALL, READ, INSTALLS, 0, 0, 10), super::usb_device::data()[..11].to_vec()), (Sends(10), vec![1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 0xa5]));
        // A block in bulk needs the endpoint, and nothing with it.
        for (blocks, length, does) in [(true, 0, Accepts), (false, 0, Refuses), (true, 1, Refuses)] {
            assert_eq!(ask_while([ALL; 2], &mut Usb { blocks, ..usb() }, WRITE, BLOCK, 0, 0, length), does);
        }
        // Nothing of it with USB access off.
        assert!([(READ, INSTALLS, 12), (WRITE, super::usb_rules::DATA, 64), (WRITE, COMMIT, 9), (WRITE, BLOCK, 0)].into_iter().all(|(kind, request, length)| ask(TAG, kind, request, 0, 0, length) == Refuses));
    }
    #[test]
    fn touches_and_restarts() {
        FINGERS.take();
        assert_eq!(ask(ALL, WRITE, TOUCH, 0x8000 | 719, 1599, 0), Accepts);
        assert_eq!(ask(ALL, WRITE, TOUCH, 719, 1599, 0), Accepts);
        assert_eq!(ask(ALL & !CLEAR, WRITE, TOUCH, 0x8000, 0, 0), Refuses);
        assert_eq!(FINGERS.take(), [3 << 30 | 1599 << 15 | 719, 2 << 30 | 1599 << 15 | 719]);
        // Holding the keys does the same.
        let mut u = usb();
        assert_eq!((ask_while([0; 2], &mut u, WRITE, BOOTLOADER, 0, 0, 0), matches!(u.restart, Restart::Bootloader)), (Accepts, true));
        assert_eq!((ask_while([0; 2], &mut u, WRITE, RESTART, 0, 0, 0), matches!(u.restart, Restart::Phone)), (Accepts, true));
        // The fingerprint service gets each command once.
        let page = devices::new();
        FINGER_COMMAND.open(sensors_va(page));
        for n in 1..3 {
            assert_eq!(ask_while([ALL; 2], &mut u, WRITE, FINGER, 3, 40 + n, 0), Accepts);
            assert_eq!([16, 17, 18].map(|i| page.get(4 * i)), [n, 3, 40 + n]);
        }
        FINGER_COMMAND.close();
        // The rest is for developers' images.
        assert_eq!([(WRITE, AUDIO_BENCH), (WRITE, TEST), (READ, WIFI), (READ, 0x77)].map(|(kind, request)| ask(ALL, kind, request, 0, 0, 0)), [Refuses, Refuses, Refuses, Refuses]);
    }

    // ---- The screen ----

    static GLASS: Mutex<()> = Mutex::new(());
    fn row(y: u32, index: u32, length: u32) -> Does {
        ask(ALL, READ, SCREEN, y, index, length)
    }
    /// A row of one colour at this address of the supervisor's.
    fn paint(va: u64, y: u64, pixel: u32) {
        let at = devices::at(va + y * 720 * 4);
        (0..720).for_each(|x| at.put(4 * x, pixel));
    }
    /// The colour of every pixel that was sent.
    fn seen() -> [u8; 3] {
        let pixels = data()[..2160].chunks(3).collect::<Vec<_>>();
        assert!(pixels.iter().all(|p| *p == pixels[0]));
        pixels[0].try_into().unwrap()
    }
    #[test]
    fn the_glass_row_by_row() {
        let _one = GLASS.lock().unwrap_or_else(|e| e.into_inner());
        let whole = devices::at(SCREEN_VA);
        for y in [3, 1599] {
            (0..720).for_each(|x| whole.put(4 * (y * 720 + x), 0xff00_0000 | (x as u32 & 255) << 16 | (y as u32 & 255) << 8 | (x ^ y) as u32 & 255));
        }
        // Nothing to show yet: an empty row.
        assert_eq!(row(3, 1, 2160), Sends(0));
        super::SCREEN.open(SCREEN_VA);
        assert_eq!((row(1599, 1, 2160), data()[719 * 3..2163].to_vec()), (Sends(2160), vec![719u32 as u8, 1599u32 as u8, (719u32 ^ 1599) as u8, 0xa5, 0xa5, 0xa5]));
        // Every second column, as older versions of the tool ask.
        assert_eq!((row(3, 0, 2160), data()[3..6].to_vec(), data()[1080]), (Sends(1080), vec![2, 3, 1], 0xa5));
        assert_eq!([row(0, 2, 2160), row(0, 1, 1080), row(1600, 1, 2160)], [Refuses, Refuses, Sends(0)]);

        // Who may see it. Display changes its word before it draws the pad or a question: a row
        // that was read across such a change is not sent, and not left lying there.
        for bits in 0..7 {
            assert_eq!((ask(TAG | bits, READ, SCREEN, 3, 1, 2160), data()[0]), (Refuses, 0xa5));
        }
        assert_eq!(ask_while([ALL, ALL & !CLEAR], &mut usb(), READ, SCREEN, 1599, 1, 2160), Refuses);
        assert!(data()[..2160].iter().all(|byte| *byte == 0));

        // With the display's second pipe: an app's surface, and the system's over it.
        let (app, header, control, status) = (devices::at(MDSS_VIG0), devices::at(MDSS_DMA0), devices::at(MDSS_CTL0), devices::at(PAGE_VA));
        MDSS.open(MDSS_VIG0);
        MDSS_VIEW.open(MDSS_DMA0);
        DISPLAY_PAGE.open(PAGE_VA);
        super::OPEN_SURFACES.set(3);
        paint(SCREEN_VA, 5, 0x80a0_b0c0);
        for surface in [0x600, 0x60_0600, 0xb0_0600] {
            paint(SURFACES_VA + surface, 5, 0xff11_2233);
            app.put(0x14, 0xd600_0000 + surface as u32);
            app.put(0x10, 0);
            (header.put(0x10, 0), header.put(0x0c, 1600 << 16), header.put(0x14, FRAMEBUFFER as u32));
            // Both are shown: Display says so, or the controller.
            for (says, on) in [(128, 0), (0, 1)] {
                status.put(8, says);
                control.put(0xfc, on);
                assert_eq!((row(5, 1, 2160), seen()), (Sends(2160), [89, 105, 122]));
            }
            // The app alone.
            (status.put(8, 0), control.put(0xfc, 0));
            assert_eq!((row(5, 1, 2160), seen()), (Sends(2160), [0x11, 0x22, 0x33]));
            paint(SURFACES_VA + surface, 5, 0);
        }
        // Only where the header is; its rows are counted from its own top.
        control.put(0xfc, 1);
        app.put(0x14, 0xd600_0600);
        paint(SURFACES_VA + 0x600, 9, 0xff00_0011);
        paint(SURFACES_VA + 0x600, 10, 0xff00_0022);
        paint(SCREEN_VA, 0, 0xff00_0033);
        (header.put(0x10, 10 << 16), header.put(0x0c, 1 << 16));
        assert_eq!((row(9, 1, 2160), seen()[2], row(10, 1, 2160), seen()[2]), (Sends(2160), 0x11, Sends(2160), 0x22 + 0x11));
        // A header at an address that is not the system's is not read.
        header.put(0x14, 0x7000_0000);
        assert_eq!((row(10, 1, 2160), seen()[2]), (Sends(2160), 0x22));
        // Above the app's first row the system's shows, from its other buffer where that is on.
        (app.put(0x10, 6 << 16), header.put(0x14, SECOND_FRAMEBUFFER as u32));
        paint(SCREEN_SECOND_VA, 5, 0xff00_0044);
        assert_eq!((row(5, 1, 2160), seen()), (Sends(2160), [0xa0, 0xb0, 0xc0]));
        super::SCREEN_SECOND.open(SCREEN_SECOND_VA);
        assert_eq!((row(5, 1, 2160), seen()[2]), (Sends(2160), 0x44));
        app.put(0x14, SECOND_FRAMEBUFFER as u32);
        assert_eq!((row(5, 1, 2160), seen()[2]), (Sends(2160), 0x44));
        for view in [&super::SCREEN, &super::SCREEN_SECOND, &MDSS, &MDSS_VIEW, &DISPLAY_PAGE] {
            view.close();
        }
    }
}
