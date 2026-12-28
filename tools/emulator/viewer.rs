//! The guest's screen in a window of the host, its touches, its buttons and its sound. The guest
//! has all state; the two share its memory (tools/run.py).
//!
//!   viewer GUEST-RAM     writes the touch controller's reports to standard output
use card::Card;
use sdl::{Event, Failed, Sdl, Window};
use std::ffi::{c_int, c_void, CStr, OsStr};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU32, Ordering::*};

mod card;
mod sdl;
mod sound;

/// The phone's screen (the Moto G Pure's and the Play's), with square pixels.
const WIDTH: usize = 720;
const HEIGHT: usize = 1600;
const FRAME: usize = WIDTH * HEIGHT * 4;
/// Where things are in the guest's RAM, which begins at 0x40000000.
const FRAME_AT: usize = 0x3945_0000;
const SOUND_AT: usize = 0x0920_4000;
const POWER_AT: usize = 0x0900_0000;

// The Power fixture's page (targets/qemu/power.rs).
const POWER: usize = 0x2000 / 4;
/// Bit 0 wakes the guest from a suspend to idle.
const WAKE: usize = 13;
const POWER_HELD: usize = 17;
const POWER_PRESSES: usize = 18;

/// Behind the frame, what the guest changed in it (runtime/open/scanout.rs): a name, the first row,
/// the one after the last, a number, and the last number that the viewer copied.
const CHANGES: u32 = 0x5452_4944;

const TITLE: &CStr = c"VioletOS · seL4 on QEMU";
const TITLE_PLUGGED: &CStr = c"VioletOS · seL4 on QEMU · headphones in";

/// `bytes` of the guest's RAM, from `at` on. They stay to the end of the program.
fn guest(ram: &std::fs::File, at: usize, bytes: usize) -> std::io::Result<*mut u8> {
    extern "C" {
        fn mmap(at: *mut c_void, bytes: usize, may: c_int, how: c_int, file: c_int, offset: i64) -> *mut c_void;
    }
    // SAFETY: reads and writes (3) in a new place, shared (1); the kernel checks the rest.
    let there = unsafe { mmap(std::ptr::null_mut(), bytes, 3, 1, ram.as_raw_fd(), at as i64) };
    if there as isize == -1 { Err(std::io::Error::last_os_error()) } else { Ok(there.cast()) }
}
/// Its words.
fn words<const N: usize>(at: *mut u8) -> &'static [AtomicU32; N] {
    // SAFETY: `guest` mapped them, for good.
    unsafe { &*at.cast() }
}

/// The touch controller's report: the first contact at a place, pressed; or nothing any more.
fn report(place: Option<(i32, i32)>) -> [u8; 6] {
    place.map_or([0; 6], |(x, y)| [9, (x >> 4) as u8, (y >> 4) as u8, ((x & 15) << 4 | y & 15) as u8, 1, 1])
}
fn touch(place: Option<(i32, i32)>) -> Result<(), Failed> {
    let mut out = std::io::stdout().lock();
    out.write_all(&report(place)).and_then(|_| out.flush()).map_err(|_| Failed)
}

struct Viewer {
    _speaker: Option<sdl::Device>,
    window: Window,
    /// Ends after all that it made.
    sdl: Sdl,
    frame: *mut u8,
    changes: &'static [AtomicU32; 5],
    power: &'static [AtomicU32; 19],
    card: &'static Card,
    /// The finger is on the glass.
    held: bool,
    /// When the whole frame was last copied.
    whole: u32,
}
impl Viewer {
    fn title(&self) {
        self.window.name(if self.card.word(card::PLUGS).load(Relaxed) & 1 != 0 { TITLE_PLUGGED } else { TITLE });
    }
    /// Up and Down (or + and -) are the volume buttons, H plugs headphones in or out, and P is the
    /// power button: tap it to turn the screen off or on, hold it for the power sheet.
    fn key(&self, key: i32, down: bool) {
        let volume = match key {
            sdl::UP | 0x3d | 0x2b => 1,
            sdl::DOWN | 0x2d => 2,
            _ => 0,
        };
        let buttons = self.card.word(card::BUTTONS);
        if down { buttons.fetch_or(volume, Relaxed) } else { buttons.fetch_and(!volume, Relaxed) };
        if key == b'h' as i32 && down {
            self.card.word(card::PLUGS).fetch_xor(1, Relaxed);
            self.title();
        }
        if key == b'p' as i32 {
            self.power[POWER_HELD].store(down as u32, Relaxed);
            if down {
                self.power[POWER_PRESSES].fetch_add(1, Relaxed);
                self.power[WAKE].fetch_or(1, SeqCst);
            }
        }
    }
    /// Whether the window stays.
    fn events(&mut self) -> Result<bool, Failed> {
        let (width, height) = (WIDTH as i32, HEIGHT as i32);
        let mut stays = true;
        while let Some(event) = self.sdl.event() {
            match event {
                Event::Quit | Event::Key { key: sdl::ESCAPE, down: true } => stays = false,
                Event::Key { key, down } => self.key(key, down),
                // SDL gives places in the guest's pixels, also beside its picture.
                Event::Button { down: true, x, y } if (0..width).contains(&x) && (0..height).contains(&y) => {
                    touch(Some((x, y)))?;
                    self.held = true;
                }
                // The guest takes one report after the other as one finger that moves.
                Event::Motion { x, y } if self.held => touch(Some((x.clamp(0, width - 1), y.clamp(0, height - 1))))?,
                Event::Button { down: false, .. } | Event::FocusLost if self.held => {
                    touch(None)?;
                    self.held = false;
                }
                _ => {}
            }
        }
        Ok(stays)
    }
    /// The rows that the guest changed; and four times a second all of them, for programs that do
    /// not say what they change. Whether there was anything.
    fn copy(&mut self) -> Result<bool, Failed> {
        let now = self.sdl.now();
        let rows = if now.wrapping_sub(self.whole) >= 250 {
            self.whole = now;
            0..HEIGHT
        } else {
            let [magic, top, bottom, number, copied] = self.changes;
            let new = number.load(Acquire);
            if magic.load(Relaxed) != CHANGES || new == copied.load(Relaxed) {
                return Ok(false);
            }
            let rows = top.load(Relaxed) as usize..bottom.load(Relaxed) as usize;
            copied.store(new, Relaxed);
            rows
        };
        if rows.is_empty() || rows.end > HEIGHT {
            return Ok(false);
        }
        // SAFETY: the frame is a whole one. The guest may draw in it meanwhile, and then says so.
        unsafe { self.window.change(self.frame, WIDTH, rows.start, rows.end)? };
        Ok(true)
    }
    fn run(&mut self) -> Result<(), Failed> {
        let mut microphone = sound::Microphone::default();
        while self.events()? {
            microphone.turn(&self.sdl, self.card);
            if self.copy()? { self.window.show()? } else { self.sdl.sleep(2) }
        }
        Ok(())
    }
}

/// The picture for the Dock from the bundle that this program is in: tools/run.py starts the
/// program itself, so macOS does not set it.
#[cfg(target_os = "macos")]
fn icon() {
    use std::ffi::c_char;
    use std::mem::transmute;
    use std::ptr::null_mut;
    type Id = *mut c_void;
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Id;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> Id;
        fn objc_autoreleasePoolPop(pool: Id);
    }
    // SAFETY: AppKit is linked, and each message has the form its method takes. Everything but the
    // image belongs to the pool, and the application keeps the image.
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let send = |to: Id, name: &CStr, with: Id, and: Id| {
            let send: unsafe extern "C" fn(Id, Id, Id, Id) -> Id = transmute(objc_msgSend as *const ());
            if to.is_null() { null_mut() } else { send(to, sel_registerName(name.as_ptr()), with, and) }
        };
        let (class, none) = (|name: &CStr| objc_getClass(name.as_ptr()), null_mut());
        let text = |text: &CStr| send(class(c"NSString"), c"stringWithUTF8String:", text.as_ptr().cast_mut().cast(), none);
        let bundle = send(class(c"NSBundle"), c"mainBundle", none, none);
        let name = send(bundle, c"objectForInfoDictionaryKey:", text(c"CFBundleIconFile"), none);
        let place = if name.is_null() { none } else { send(bundle, c"URLForResource:withExtension:", name, none) };
        if !place.is_null() {
            let image = send(send(class(c"NSImage"), c"alloc", none, none), c"initWithContentsOfURL:", place, none);
            if !image.is_null() {
                let app = send(class(c"NSApplication"), c"sharedApplication", none, none);
                send(app, c"setApplicationIconImage:", image, none);
                send(image, c"release", none, none);
            }
        }
        objc_autoreleasePoolPop(pool);
    }
}
#[cfg(not(target_os = "macos"))]
fn icon() {}

fn view(ram: &OsStr) -> Result<(), String> {
    let map = |ram: &OsStr| {
        let ram = std::fs::File::options().read(true).write(true).open(ram)?;
        Ok::<_, std::io::Error>((guest(&ram, FRAME_AT, FRAME + 4096)?, guest(&ram, SOUND_AT, card::BYTES)?, guest(&ram, POWER_AT, 0x4000)?))
    };
    let (frame, card, low) = map(ram).map_err(|error| format!("guest RAM: {error}"))?;
    // SAFETY: all of it was mapped, for good.
    let (changes, power, card) = unsafe { (words(frame.add(FRAME)), words::<19>(low.add(POWER * 4)), &*Box::leak(Box::new(Card::new(card)))) };
    power[POWER_HELD].store(0, Relaxed);
    let say = |_| format!("VioletOS display: {}", sdl::error());
    let sdl = Sdl::new().map_err(say)?;
    let speaker = sound::speaker(&sdl, card);
    let (width, height) = (WIDTH as i32, HEIGHT as i32);
    let window = Window::new(&sdl, TITLE, (width / 2, height / 2), (width, height), true).map_err(say)?;
    icon();
    let mut viewer = Viewer { _speaker: speaker, window, sdl, frame, changes, power, card, held: false, whole: 0 };
    viewer.title();
    viewer.run().map_err(say)
}
fn main() -> ExitCode {
    let words: Vec<_> = std::env::args_os().skip(1).collect();
    let [ram] = &words[..] else { return ExitCode::from(2) };
    match view(ram) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}
