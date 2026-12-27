//! Touch's loop: the controller's interrupts and what the others ask (process.rs of the touch
//! component, whichever board's driver is beside it).
//!
//! Interrupt-driven touch (docs/8ms-frame-pipeline-rfc.md): the supervisor binds the controller's
//! interrupt to this thread, maps a ring shared read-only with Display, and gives a capability
//! that signals Display (wiring.rs). Each report is read once, as it arrives, and Display
//! routes it (system/compositor/server.rs), waking the Open Runtime only for touches on its rows.
//! Where there is no interrupt, Display's samples do the same more slowly.
use crate::protocol::Message;
use crate::watchdog;
use core::sync::atomic::{fence, Ordering};

/// The capabilities the supervisor gave.
const ENDPOINT: u32 = 1;
const IRQ: u32 = 9;
const DISPLAY: u32 = 10;
const THREAD: u32 = 11;
#[cfg(not(any(moto_board, fogona_board, pixel_board)))]
const SHM_WAKE: u32 = 12;
/// Badges that are signals, not messages.
const IRQ_BADGE: u32 = 1 << 20;
#[cfg(fogona_board)]
const INJECT_BADGE: u32 = 1 << 21;
/// Above the services once interrupts drive it.
const EVENT_PRIORITY: u32 = if cfg!(any(fogona_board, pixel_board)) { 151 } else { 150 };

/// What is asked, in a message's first word; anything else is a plain sample.
const STATUS: u32 = 0;
const SAMPLE_MULTI: u32 = 2;

/// The fingers a sample tells of. Two words each: x | y << 16; id, held << 8, event << 16, pressure.
const FINGERS: usize = 6;

// The driver and the interrupt line.
extern "C" {
    fn touch_initialize(error: *mut u8);
    fn touch_irq_start() -> bool;
    fn touch_irq_take() -> bool;
    fn touch_irq_stop();
    // The transport.
    fn ticks() -> u32;
    static ticks_per_ms: u32;
    fn worker_signal(notification: u32);
    fn irq_ack(handler: u32) -> i32;
    fn set_priority(thread: u32, priority: u32) -> i32;
}

/// What a driver says of the finger, or fingers.
#[derive(Default)]
struct Sample {
    valid: bool,
    x: u32,
    y: u32,
    down: bool,
    any_down: bool,
    /// The finger that x, y and down are of.
    primary: u32,
    count: usize,
    fingers: [u32; 2 * FINGERS],
    /// The finger before it went up there, and this is another one.
    handoff: Option<(u32, u32)>,
}

/// Each finger on its own (the Moto G Play 2024 and the Pixel 10a).
#[cfg(any(fogona_board, pixel_board))]
mod driver {
    use super::{Sample, FINGERS};
    use core::ptr::null_mut;
    macro_rules! drivers {
        ($($(#[$a:meta])* $name:ident($($more:ident),*);)*) => {
            extern "C" {
                $($(#[$a])* fn $name(x: *mut u32, y: *mut u32, down: *mut bool, any_down: *mut bool, primary: *mut u32,
                    $($more: drivers!(@ $more),)* count: *mut u32, fingers: *mut u32, most: u32) -> bool;)*
            }
        };
        (@ up) => { *mut bool };
        (@ $at:ident) => { *mut u32 };
    }
    drivers! {
        touch_sample_multi();
        touch_sample_multi_liveness();
        touch_sample_multi_irq(up, up_x, up_y);
        #[cfg(fogona_board)]
        touch_sample_inject();
    }
    extern "C" {
        fn touch_sample(x: *mut u32, y: *mut u32, down: *mut bool) -> bool;
        fn touch_irq_still_low() -> bool;
    }
    #[derive(Clone, Copy, PartialEq)]
    pub enum Read {
        /// The controller is asked.
        Poll,
        /// The interrupt drives it: what is known, looking after a line that hangs.
        Known,
        /// The report an interrupt told of.
        Report,
        /// The report a test put in.
        #[cfg(fogona_board)]
        Injected,
    }
    pub fn fingers(read: Read) -> Sample {
        let mut s = Sample::default();
        let (mut count, mut up, mut at) = (0, false, (0, 0));
        // SAFETY: the driver writes through the pointers it is given and keeps none.
        unsafe {
            let (x, y, down, any, primary) = (&mut s.x, &mut s.y, &mut s.down, &mut s.any_down, &mut s.primary);
            let (list, most) = (s.fingers.as_mut_ptr(), FINGERS as u32);
            s.valid = match read {
                Read::Poll => touch_sample_multi(x, y, down, any, primary, &mut count, list, most),
                Read::Known => touch_sample_multi_liveness(x, y, down, any, primary, &mut count, list, most),
                Read::Report => touch_sample_multi_irq(x, y, down, any, primary, &mut up, &mut at.0, &mut at.1, &mut count, list, most),
                #[cfg(fogona_board)]
                Read::Injected => touch_sample_inject(x, y, down, any, primary, &mut count, list, most),
            };
        }
        s.count = (count as usize).min(FINGERS);
        s.handoff = up.then_some(at);
        s
    }
    /// One finger, for a plain sample.
    pub fn finger(driven: bool) -> Sample {
        let mut s = Sample::default();
        // SAFETY: as above; no pointer, nothing wanted.
        unsafe {
            s.valid = if driven {
                touch_sample_multi_liveness(&mut s.x, &mut s.y, &mut s.down, null_mut(), null_mut(), null_mut(), null_mut(), 0)
            } else {
                touch_sample(&mut s.x, &mut s.y, &mut s.down)
            };
        }
        s
    }
    pub fn line_low() -> bool {
        // SAFETY: reads the line.
        unsafe { touch_irq_still_low() }
    }
}

/// One finger (the Moto G Pure and the emulator).
#[cfg(not(any(fogona_board, pixel_board)))]
mod driver {
    use super::Sample;
    extern "C" {
        fn touch_sample(x: *mut u32, y: *mut u32, down: *mut bool) -> bool;
    }
    pub fn finger(_driven: bool) -> Sample {
        let mut s = Sample::default();
        // SAFETY: the driver writes through the pointers it is given and keeps none.
        s.valid = unsafe { touch_sample(&mut s.x, &mut s.y, &mut s.down) };
        s
    }
    #[cfg(not(moto_board))]
    pub fn doorbell() -> bool {
        extern "C" {
            fn touch_irq_dbl_mode() -> bool;
        }
        // SAFETY: reads the host's word.
        unsafe { touch_irq_dbl_mode() }
    }
    /// Whether the emulator rang for a touch, and for shared memory.
    #[cfg(not(moto_board))]
    pub fn rung() -> (bool, bool) {
        extern "C" {
            fn touch_irq_take_signals(touch: *mut bool, shm: *mut bool);
        }
        let (mut touch, mut shm) = (false, false);
        // SAFETY: as `finger`.
        unsafe { touch_irq_take_signals(&mut touch, &mut shm) };
        (touch, shm)
    }
}

/// The page shared with Display (services/display/process.rs reads it):
///   0 the supervisor's mark, 1 LIVE while interrupts drive it, 2 samples written, 3 interrupts,
///   4.. the last 64 samples: x, y, flags, the counter's low word when it was latched;
///   260 MULTI_MAGIC, 261 reports written, 262 how many it holds, 264.. the last 32 reports, each
///   as SAMPLE_MULTI answers it; 1023 the supervisor's heartbeat (the Moto G Pure's supervisor.rs).
pub struct Ring(pub *mut u32);
const GIVEN: u32 = 0x3151_5249; // "IRQ1"
const LIVE: u32 = 0x4556_494c; // "LIVE"
const SAMPLES: u32 = 64;
#[cfg(any(fogona_board, pixel_board))]
mod multi {
    pub const MAGIC: u32 = 0x3154_4d52; // "RMT1"
    pub const HEAD: usize = 260;
    pub const DATA: usize = 264;
    pub const REPORTS: u32 = 32;
}
#[cfg(moto_board)]
const HEARTBEAT: usize = 1023;

impl Ring {
    fn get(&self, word: usize) -> u32 {
        // SAFETY: the supervisor mapped the page before this process began; words are below 1024.
        unsafe { self.0.add(word).read_volatile() }
    }
    fn set(&self, word: usize, value: u32) {
        // SAFETY: as above.
        unsafe { self.0.add(word).write_volatile(value) }
    }
    /// The entry's words first, then the count that shows it.
    fn push(&self, count: usize, first: usize, entries: u32, entry: &[u32]) {
        let n = self.get(count);
        for (i, word) in entry.iter().enumerate() {
            self.set(first + entry.len() * (n % entries) as usize + i, *word);
        }
        fence(Ordering::SeqCst);
        self.set(count, n.wrapping_add(1));
    }
    /// flags: down, any_down << 1, primary's number << 8 with bit 7 where fingers have numbers.
    fn sample(&self, x: u32, y: u32, flags: u32, at: u32) {
        self.push(2, 4, SAMPLES, &[x, y, flags, at]);
    }
}

/// x and y in one word.
fn place(x: u32, y: u32) -> u32 {
    x & 0xffff | y << 16
}
/// A sample of all fingers, as it is answered and as the ring holds it.
fn report(s: &Sample) -> [u32; 14] {
    let mut words = [0; 14];
    words[0] = s.valid as u32 | (s.down as u32) << 1 | (s.any_down as u32) << 2 | (s.count as u32 & 15) << 4 | (s.primary & 15) << 8;
    words[1] = place(s.x, s.y);
    words[2..2 + 2 * s.count].copy_from_slice(&s.fingers[..2 * s.count]);
    words
}
fn message(words: [u32; 14]) -> Message {
    let mut m = Message::new(words[0], words[1], words[2]).with_arg(words[3]);
    let mut text = [0; 40];
    for (bytes, word) in text.chunks_exact_mut(4).zip(&words[4..]) {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
    m.put_text(&text);
    m
}

pub struct Touch {
    ring: Ring,
    /// What is wrong with the controller, if anything: text up to a zero.
    error: [u8; 40],
    /// Interrupts drive it.
    driven: bool,
    /// Interrupts in a row that told of nothing, and all of them since `window_start`.
    idle: u32,
    #[cfg(any(moto_board, fogona_board, pixel_board))]
    window: (u32, u32),
    /// What the ring was last told, for only changes go there.
    #[cfg(any(moto_board, fogona_board, pixel_board))]
    last: (bool, u32, u32),
    #[cfg(any(fogona_board, pixel_board))]
    last_primary: u32,
    #[cfg(any(fogona_board, pixel_board))]
    last_report: Option<[u32; 14]>,
}

impl Touch {
    /// # Safety
    /// `ring` is the page shared with Display and `watchdog` TOPRGU's registers, mapped for good;
    /// the capabilities are in place, and nothing else is Touch.
    pub unsafe fn start(ring: Ring, watchdog: *mut u32) -> Self {
        let mut error = [0; 40];
        watchdog::attach(watchdog);
        touch_initialize(error.as_mut_ptr());
        let given = error[0] == 0 && ring.get(0) == GIVEN;
        // The supervisor's mark says that the page is there, and with it the heartbeat: from now
        // on the watchdog is kicked only while that moves (watchdog.rs).
        #[cfg(moto_board)]
        if given {
            watchdog::gate_on(ring.0.add(HEARTBEAT));
        }
        #[cfg(not(any(moto_board, fogona_board, pixel_board)))]
        let given = given && driver::doorbell();
        let driven = given && touch_irq_start() && irq_ack(IRQ) == 0;
        if driven {
            ring.set(2, 0);
            ring.set(3, 0);
            #[cfg(any(fogona_board, pixel_board))]
            for (i, word) in [multi::MAGIC, 0, multi::REPORTS, 0].into_iter().enumerate() {
                ring.set(multi::HEAD + i, word);
            }
            fence(Ordering::SeqCst);
            ring.set(1, LIVE);
            set_priority(THREAD, EVENT_PRIORITY);
        }
        Touch {
            ring,
            error,
            driven,
            idle: 0,
            #[cfg(any(moto_board, fogona_board, pixel_board))]
            window: (0, ticks()),
            #[cfg(any(moto_board, fogona_board, pixel_board))]
            last: (false, !0, !0),
            #[cfg(any(fogona_board, pixel_board))]
            last_primary: 0,
            #[cfg(any(fogona_board, pixel_board))]
            last_report: None,
        }
    }

    /// Serve one message or signal; the answer to a message.
    pub fn turn(&mut self, badge: u32, asked: u32) -> Option<Message> {
        watchdog::progress();
        let mut signal = false;
        if self.driven && badge & IRQ_BADGE != 0 {
            signal = true;
            self.interrupt();
        }
        #[cfg(fogona_board)]
        if self.driven && badge & INJECT_BADGE != 0 {
            signal = true;
            let s = driver::fingers(driver::Read::Injected);
            // SAFETY: the clock, and the capability to wake Display.
            if s.valid && self.tell(&s, unsafe { ticks() }) {
                unsafe { worker_signal(DISPLAY) };
            }
        }
        (!signal).then(|| self.answer(asked))
    }

    /// The line fires for nothing: 2,000 times in a row, or more than 1,000 times in a second (the
    /// controller reports at most a few hundred times). Stop it, and the Open Runtime polls again.
    /// The interrupt stays unacknowledged, so that a shared pin that is stuck cannot storm.
    fn stop(&mut self) {
        // SAFETY: the line is this process's.
        unsafe { touch_irq_stop() };
        self.ring.set(1, 0);
        self.driven = false;
    }

    /// The emulator's doorbell: it says what it rings for.
    #[cfg(not(any(moto_board, fogona_board, pixel_board)))]
    fn interrupt(&mut self) {
        self.ring.set(3, self.ring.get(3).wrapping_add(1));
        // SAFETY: the line, and the capabilities to wake Display and the shared memory's reader.
        unsafe {
            if !touch_irq_take() {
                self.idle += 1;
                if self.idle > 2000 {
                    self.stop();
                } else {
                    irq_ack(IRQ);
                }
                return;
            }
            self.idle = 0;
            touch_irq_take();
            let (touch, shm) = driver::rung();
            irq_ack(IRQ);
            if touch {
                worker_signal(DISPLAY);
            }
            if shm {
                worker_signal(SHM_WAKE);
            }
        }
    }

    #[cfg(any(moto_board, fogona_board, pixel_board))]
    fn interrupt(&mut self) {
        // SAFETY: the clock, the line, and the capability to wake Display.
        unsafe {
            // When the finger was there, before the controller is read.
            let at = ticks();
            self.ring.set(3, self.ring.get(3).wrapping_add(1));
            if ticks().wrapping_sub(self.window.1) > ticks_per_ms.wrapping_mul(1000) {
                self.window = (0, ticks());
            }
            let mine = touch_irq_take();
            self.window.0 += mine as u32;
            let storm = self.window.0 > 1000;
            if !mine || storm {
                self.idle += 1;
                if self.idle > 2000 || storm {
                    self.stop();
                } else {
                    irq_ack(IRQ);
                }
                return;
            }
            self.idle = 0;
            let mut told = false;
            // More reports may be waiting behind the first.
            let mut round = 0;
            while round < ROUNDS && (round == 0 || touch_irq_take() || self.waiting()) {
                let s = Self::latest();
                if s.valid {
                    told |= self.tell(&s, if round == 0 { at } else { ticks() });
                }
                round += 1;
            }
            irq_ack(IRQ);
            if told {
                worker_signal(DISPLAY);
            }
        }
    }

    /// Put a sample in the ring, if it says something new.
    #[cfg(moto_board)]
    fn tell(&mut self, s: &Sample, at: u32) -> bool {
        let new = s.down != self.last.0 || s.down && (s.x, s.y) != (self.last.1, self.last.2);
        if new {
            self.ring.sample(s.x, s.y, s.down as u32, at);
            self.last = (s.down, s.x, s.y);
        }
        new
    }
    #[cfg(moto_board)]
    fn latest() -> Sample {
        driver::finger(true)
    }
    #[cfg(moto_board)]
    fn waiting(&self) -> bool {
        false
    }

    #[cfg(any(fogona_board, pixel_board))]
    fn tell(&mut self, s: &Sample, at: u32) -> bool {
        let flags = |down: bool, primary: u32| down as u32 | (s.any_down as u32) << 1 | 0x80 | (primary & 15) << 8;
        let mut told = false;
        if let Some((x, y)) = s.handoff {
            self.ring.sample(x, y, flags(false, self.last_primary), at);
        }
        if s.handoff.is_some() || s.down != self.last.0 || s.down && (s.x, s.y) != (self.last.1, self.last.2) {
            self.ring.sample(s.x, s.y, flags(s.down, s.primary), at);
            self.last = (s.down, s.x, s.y);
            self.last_primary = s.primary;
            told = true;
        }
        let words = report(s);
        if self.last_report != Some(words) {
            self.ring.push(multi::HEAD + 1, multi::DATA, multi::REPORTS, &words);
            self.last_report = Some(words);
            told = true;
        }
        told
    }
    #[cfg(any(fogona_board, pixel_board))]
    fn latest() -> Sample {
        driver::fingers(driver::Read::Report)
    }
    #[cfg(any(fogona_board, pixel_board))]
    fn waiting(&self) -> bool {
        driver::line_low()
    }

    fn answer(&self, asked: u32) -> Message {
        let works = self.error[0] == 0;
        match asked {
            // OK, and in its text what is wrong, if anything.
            STATUS => {
                let mut m = Message::default();
                m.put_text(self.error.split(|b| *b == 0).next().unwrap_or(&[]));
                m
            }
            SAMPLE_MULTI => {
                #[cfg(any(fogona_board, pixel_board))]
                let s = if works { driver::fingers(if self.driven { driver::Read::Known } else { driver::Read::Poll }) } else { Sample::default() };
                #[cfg(not(any(fogona_board, pixel_board)))]
                let s = {
                    let mut s = if works { driver::finger(self.driven) } else { Sample::default() };
                    s.any_down = s.down;
                    if s.valid && s.down {
                        s.count = 1;
                        s.fingers[..2].copy_from_slice(&[place(s.x, s.y), 1 << 8 | 2 << 16]);
                    }
                    s
                };
                message(report(&s))
            }
            _ => {
                let s = if works { driver::finger(self.driven) } else { Sample::default() };
                Message::new(s.valid as u32 | (s.down as u32) << 1, s.x, s.y)
            }
        }
    }
}
/// The most reports read for one interrupt.
#[cfg(any(moto_board, fogona_board, pixel_board))]
const ROUNDS: u32 = if cfg!(moto_board) { 4 } else { 8 };

pub fn touch_task() -> ! {
    // SAFETY: the supervisor mapped both pages before this process began (supervisor.rs).
    let mut touch = unsafe { Touch::start(Ring(0x0900_7000 as *mut u32), 0x0900_5000 as *mut u32) };
    loop {
        let (badge, m) = Message::receive(ENDPOINT);
        if let Some(answer) = touch.turn(badge, m.op) {
            answer.reply();
        }
    }
}
