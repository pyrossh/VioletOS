//! Touch's loop (events.rs) as each board has it, over a finger, a kernel and a clock that the
//! tests drive (test_events.py builds this once a board).
#![allow(static_mut_refs, dead_code)]
#[path = "../events.rs"]
mod events;
#[path = "../../../runtime/protocol.rs"]
mod protocol;
#[path = "../watchdog.rs"]
mod watchdog;

use events::{Ring, Touch};
use protocol::Message;
use std::collections::VecDeque;

const MS: u32 = 13_000;
const IRQ: u32 = 1 << 20;
const INJECT: u32 = 1 << 21;
const EACH_FINGER: bool = cfg!(any(fogona_board, pixel_board));
const EMULATOR: bool = cfg!(qemu_board);

/// What the controller reports.
#[derive(Clone, Debug, Default)]
struct Report {
    at: Option<(u32, u32)>,
    primary: u32,
    others: Vec<[u32; 2]>,
    /// The first finger left from here and `primary` is another.
    left: Option<(u32, u32)>,
}
fn finger(x: u32, y: u32) -> Report {
    Report { at: Some((x, y)), primary: 3, others: vec![[x | y << 16, 3 | 1 << 8 | 2 << 16]], left: None }
}

#[derive(Default)]
struct World {
    now: u32,
    ring: usize,
    broken: bool,
    /// Reports the interrupt told of and nobody read yet; the last one read.
    waiting: VecDeque<Report>,
    latest: Report,
    /// The line fires though nothing waits.
    storm: bool,
    /// What the emulator rang for: a touch, shared memory.
    rang: (bool, bool),
    log: Vec<String>,
}
static mut WORLD: Option<World> = None;
fn w() -> &'static mut World {
    // SAFETY: the tests run one at a time.
    unsafe { WORLD.get_or_insert_with(World::default) }
}
fn ring(word: usize) -> u32 {
    // SAFETY: the page `phone` made.
    unsafe { (w().ring as *const u32).add(word).read_volatile() }
}
fn log(what: impl Into<String>) {
    w().log.push(what.into())
}
/// What happened since the last look.
fn seen() -> Vec<String> {
    core::mem::take(&mut w().log)
}

/// A new phone: its touch process, and its watchdog's registers.
fn phone(broken: bool, given: bool) -> (Touch, &'static mut [u32; 64]) {
    let page = Box::leak(Box::new([0u32; 1024]));
    let registers = Box::leak(Box::new([0u32; 64]));
    registers[0] = 1;
    page[0] = if given { 0x3151_5249 } else { 0 };
    // What an earlier run of the process left.
    page[2] = 77;
    unsafe { WORLD = Some(World { ring: page.as_mut_ptr() as usize, broken, rang: (true, false), now: 5 * MS, ..World::default() }) };
    let touch = unsafe { Touch::start(Ring(page.as_mut_ptr()), registers.as_mut_ptr()) };
    (touch, registers)
}
fn words(m: Message) -> [u32; 14] {
    // SAFETY: protocol.rs says that it is these words.
    unsafe { core::mem::transmute(m) }
}
/// Sample `n` in the ring: x, y, flags, when.
fn sample(n: usize) -> [u32; 4] {
    std::array::from_fn(|i| ring(4 + 4 * (n % 64) + i))
}

// ---- The transport ----
#[no_mangle]
extern "C" fn ticks() -> u32 {
    w().now
}
#[no_mangle]
static ticks_per_ms: u32 = MS;
#[no_mangle]
extern "C" fn worker_signal(to: u32) {
    log(match to {
        10 => format!("wake Display at {}", ring(2)),
        12 => "wake memory".into(),
        _ => panic!("signalled {to}"),
    })
}
#[no_mangle]
extern "C" fn irq_ack(handler: u32) -> i32 {
    assert_eq!(handler, 9);
    log("ack");
    0
}
#[no_mangle]
extern "C" fn set_priority(thread: u32, priority: u32) -> i32 {
    log(format!("thread {thread} at {priority}"));
    0
}
#[no_mangle]
extern "C" fn ipc_call(_: u32, _: &mut Message) {
    unreachable!()
}
#[no_mangle]
extern "C" fn ipc_receive(_: u32, _: &mut Message) -> u32 {
    unreachable!()
}
#[no_mangle]
extern "C" fn ipc_reply(_: &mut Message) {
    unreachable!()
}

// ---- The driver ----
#[no_mangle]
unsafe extern "C" fn touch_initialize(error: *mut u8) {
    if w().broken {
        let text = b"NO ANSWER";
        error.copy_from(text.as_ptr(), text.len());
    }
}
#[no_mangle]
extern "C" fn touch_irq_start() -> bool {
    log("start");
    true
}
#[no_mangle]
extern "C" fn touch_irq_stop() {
    log("stop")
}
#[no_mangle]
extern "C" fn touch_irq_take() -> bool {
    w().storm || !w().waiting.is_empty()
}
#[no_mangle]
extern "C" fn touch_irq_still_low() -> bool {
    false
}
#[no_mangle]
extern "C" fn touch_irq_dbl_mode() -> bool {
    true
}
#[no_mangle]
unsafe extern "C" fn touch_irq_take_signals(touch: *mut bool, shm: *mut bool) {
    (*touch, *shm) = w().rang;
    w().waiting.clear();
}
fn read_report() {
    if let Some(report) = w().waiting.pop_front() {
        w().latest = report;
    }
}
#[no_mangle]
unsafe extern "C" fn touch_sample(x: *mut u32, y: *mut u32, down: *mut bool) -> bool {
    if !EMULATOR {
        read_report();
    }
    *down = w().latest.at.is_some();
    (*x, *y) = w().latest.at.unwrap_or_default();
    true
}
#[allow(clippy::too_many_arguments)]
unsafe fn all(x: *mut u32, y: *mut u32, down: *mut bool, any: *mut bool, primary: *mut u32, count: *mut u32, list: *mut u32, most: u32) -> bool {
    let report = &w().latest;
    *down = report.at.is_some();
    (*x, *y) = report.at.unwrap_or_default();
    if !any.is_null() {
        *any = !report.others.is_empty();
        *primary = report.primary;
        *count = report.others.len() as u32;
        for (i, word) in report.others.iter().take(most as usize).flatten().enumerate() {
            *list.add(i) = *word;
        }
    }
    true
}
macro_rules! readers {
    ($($name:ident $what:literal;)*) => {$(
        #[no_mangle]
        unsafe extern "C" fn $name(x: *mut u32, y: *mut u32, down: *mut bool, any: *mut bool, primary: *mut u32, count: *mut u32, list: *mut u32, most: u32) -> bool {
            log($what);
            all(x, y, down, any, primary, count, list, most)
        }
    )*};
}
readers! {
    touch_sample_multi "ask the controller";
    touch_sample_multi_liveness "what is known";
    touch_sample_inject "what a test put in";
}
#[no_mangle]
unsafe extern "C" fn touch_sample_multi_irq(x: *mut u32, y: *mut u32, down: *mut bool, any: *mut bool, primary: *mut u32, up: *mut bool, up_x: *mut u32, up_y: *mut u32, count: *mut u32, list: *mut u32, most: u32) -> bool {
    read_report();
    if let Some(at) = w().latest.left {
        *up = true;
        (*up_x, *up_y) = at;
    }
    all(x, y, down, any, primary, count, list, most)
}

// ---- What the loop does ----
#[test]
fn it_starts_driven_by_interrupts_above_the_services() {
    let (_touch, registers) = phone(false, true);
    let priority = if EACH_FINGER { 151 } else { 150 };
    assert_eq!(seen(), ["start".to_string(), "ack".into(), format!("thread 11 at {priority}")]);
    assert_eq!((ring(1), ring(2), ring(3)), (0x4556_494c, 0, 0), "live, and nothing of the run before");
    if EACH_FINGER {
        assert_eq!([ring(260), ring(261), ring(262)], [0x3154_4d52, 0, 32]);
    }
    assert_eq!(registers[2], 0x1971, "the watchdog's time starts again");
}

#[test]
fn without_its_page_or_a_working_controller_it_answers_and_nothing_else() {
    let (mut touch, _) = phone(false, false);
    assert_eq!((seen(), ring(1)), (vec![], 0));
    w().latest = finger(100, 200);
    assert!(touch.turn(IRQ, 1).is_some(), "no interrupt is its own: that was a message");
    assert_eq!(words(touch.turn(0, 1).unwrap())[..3], [3, 100, 200]);
    assert_eq!(touch.turn(0, 0).unwrap().text(), [0; 40], "nothing is wrong");

    let (mut touch, _) = phone(true, true);
    w().latest = finger(100, 200);
    assert_eq!((seen(), ring(1)), (vec![], 0));
    assert_eq!(&touch.turn(0, 0).unwrap().text()[..10], b"NO ANSWER\0");
    assert_eq!(words(touch.turn(0, 1).unwrap()), [0; 14]);
    assert_eq!(words(touch.turn(0, 2).unwrap()), [0; 14]);
}

#[test]
#[cfg(not(qemu_board))]
fn each_new_place_is_in_the_ring_before_display_wakes() {
    let (mut touch, _) = phone(false, true);
    seen();
    for (i, report) in [finger(100, 200), finger(101, 200), Report::default()].into_iter().enumerate() {
        w().now += MS;
        w().waiting.push_back(report.clone());
        assert!(touch.turn(IRQ, 0).is_none(), "a signal has no answer");
        assert_eq!(seen(), ["ack".to_string(), format!("wake Display at {}", i + 1)]);
        let [x, y, flags, at] = sample(i);
        assert_eq!(((x, y), flags & 1, at), (report.at.unwrap_or_default(), report.at.is_some() as u32, w().now));
        // The same again says nothing.
        w().waiting.push_back(report);
        touch.turn(IRQ, 0);
        assert_eq!(seen(), ["ack"]);
    }
    assert_eq!((ring(2), ring(3)), (3, 6));
    // Reports behind the first are read at once, and wake Display once.
    w().waiting.extend((0..3).map(|i| finger(300 + i, 7)));
    touch.turn(IRQ, 0);
    assert_eq!(seen(), ["ack", "wake Display at 6"]);
    // The 65th sample is where the first was.
    for x in 0..59 {
        w().waiting.push_back(finger(400 + x, 9));
        touch.turn(IRQ, 0);
    }
    assert_eq!((ring(2), sample(64)[0], sample(1)[0]), (65, 458, 101));
    // Asked, it says where the finger is.
    assert_eq!(words(touch.turn(0, 1).unwrap())[..3], [3, 458, 9]);
}

#[test]
#[cfg(any(fogona_board, pixel_board))]
fn a_report_of_all_fingers_is_in_the_ring_as_it_is_answered() {
    let (mut touch, _) = phone(false, true);
    seen();
    let two = Report { others: vec![[1, 2], [3, 4]], ..finger(5, 6) };
    w().waiting.push_back(two);
    touch.turn(IRQ, 0);
    let entry = |n: usize| -> [u32; 14] { std::array::from_fn(|i| ring(264 + 14 * (n % 32) + i)) };
    assert_eq!(ring(261), 1);
    assert_eq!(entry(0)[..7], [0b111 | 2 << 4 | 3 << 8, 5 | 6 << 16, 1, 2, 3, 4, 0]);
    seen();
    assert_eq!(words(touch.turn(0, 2).unwrap()), entry(0));
    assert_eq!(seen(), ["what is known"], "the controller is not asked while it reports by itself");
    // Another finger moves: the first one's place is not said again.
    w().waiting.push_back(Report { others: vec![[1, 2], [3, 5]], ..finger(5, 6) });
    touch.turn(IRQ, 0);
    assert_eq!((ring(2), ring(261), entry(1)[5]), (1, 2, 5));
    assert_eq!(seen(), ["ack", "wake Display at 1"]);
    // The first finger leaves and the other is now the one that is told of: up there, down here.
    w().waiting.push_back(Report { primary: 4, left: Some((5, 6)), ..finger(50, 60) });
    touch.turn(IRQ, 0);
    let flags = |down: u32, finger: u32| down | 0x82 | finger << 8;
    assert_eq!((sample(1)[..3].to_vec(), sample(2)[..3].to_vec()), (vec![5, 6, flags(0, 3)], vec![50, 60, flags(1, 4)]));
    // Six fingers are told of, however many there are.
    w().waiting.push_back(Report { others: vec![[8, 9]; 8], ..finger(1, 1) });
    touch.turn(IRQ, 0);
    assert_eq!((entry(3)[0] >> 4 & 15, entry(3)[13]), (6, 9));
}

#[test]
#[cfg(fogona_board)]
fn a_touch_that_a_test_puts_in_is_told_of_as_a_real_one() {
    let (mut touch, _) = phone(false, true);
    seen();
    w().latest = finger(9, 9);
    assert!(touch.turn(INJECT, 0).is_none());
    assert_eq!(seen(), ["what a test put in", "wake Display at 1"]);
}

#[test]
#[cfg(any(moto_board, qemu_board))]
fn one_finger_is_answered_as_a_list_of_one() {
    let (mut touch, _) = phone(false, true);
    w().latest = finger(5, 6);
    let answer = words(touch.turn(0, 2).unwrap());
    assert_eq!(answer[..5], [0b111 | 1 << 4, 5 | 6 << 16, 5 | 6 << 16, 1 << 8 | 2 << 16, 0]);
    w().latest = Report::default();
    assert_eq!(words(touch.turn(0, 2).unwrap())[..3], [1, 0, 0]);
}

#[test]
#[cfg(qemu_board)]
fn the_emulators_doorbell_wakes_whom_it_rings_for() {
    let (mut touch, _) = phone(false, true);
    seen();
    for (rang, woken) in [((true, false), vec!["ack", "wake Display at 0"]), ((false, true), vec!["ack", "wake memory"]), ((true, true), vec!["ack", "wake Display at 0", "wake memory"])] {
        w().rang = rang;
        w().waiting.push_back(finger(1, 1));
        assert!(touch.turn(IRQ, 0).is_none());
        assert_eq!(seen(), woken);
    }
    assert_eq!(ring(3), 3);
}

#[test]
fn a_line_that_fires_for_nothing_is_stopped_and_not_acknowledged() {
    let (mut touch, _) = phone(false, true);
    seen();
    let nothing = |touch: &mut Touch| {
        for _ in 0..2000 {
            w().now += 10 * MS;
            touch.turn(IRQ, 0);
        }
        assert_eq!(seen(), vec!["ack"; 2000]);
    };
    nothing(&mut touch);
    // One that tells of something, and the count begins again.
    w().waiting.push_back(finger(1, 1));
    touch.turn(IRQ, 0);
    seen();
    nothing(&mut touch);
    touch.turn(IRQ, 0);
    assert_eq!((seen(), ring(1)), (vec!["stop".to_string()], 0));
    // From now on it is asked, and asks the controller.
    w().latest = finger(5, 6);
    assert_eq!(words(touch.turn(0, 2).unwrap())[1], 5 | 6 << 16);
    assert_eq!(seen(), if EACH_FINGER { vec!["ask the controller"] } else { vec![] });
}

#[test]
#[cfg(not(qemu_board))]
fn a_storm_is_stopped_but_a_busy_finger_is_not() {
    let (mut touch, _) = phone(false, true);
    w().storm = true;
    // A thousand in each second, for five seconds.
    for i in 0..5 {
        w().now += 1001 * MS;
        for _ in 0..1000 {
            touch.turn(IRQ, 0);
        }
        assert_eq!(ring(1), 0x4556_494c, "second {i}");
    }
    seen();
    touch.turn(IRQ, 0);
    assert_eq!((seen(), ring(1)), (vec!["stop".to_string()], 0));
}

// ---- The watchdog ----
#[test]
fn it_is_kicked_by_requests_at_most_every_100_ms() {
    let (mut touch, registers) = phone(false, false);
    registers[2] = 0;
    w().now += 100 * MS - 1;
    touch.turn(0, 1);
    assert_eq!(registers[2], 0);
    w().now += 1;
    touch.turn(0, 1);
    assert_eq!(registers[2], 0x1971);
}

/// Only the Moto G Pure's supervisor has a heartbeat there.
#[test]
#[cfg(moto_board)]
fn it_is_kicked_while_the_supervisors_heart_beats() {
    let (mut touch, registers) = phone(false, true);
    let beat = |n: u32| unsafe { (w().ring as *mut u32).add(1023).write_volatile(n) };
    let mut second = |touch: &mut Touch| {
        registers[2] = 0;
        w().now = w().now.wrapping_add(1000 * MS);
        touch.turn(0, 1);
        registers[2] == 0x1971
    };
    assert!((0..100).all(|_| second(&mut touch)), "no heartbeat yet: the supervisor is starting");
    assert!((1..100).all(|n| {
        beat(n);
        second(&mut touch)
    }));
    // It stops: 30 seconds later the watchdog is left to run out.
    assert_eq!((0..100).take_while(|_| second(&mut touch)).count(), 29);
    assert!(!second(&mut touch));
    beat(100);
    assert!(second(&mut touch), "it lives after all");
}
