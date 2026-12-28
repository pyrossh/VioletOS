//! The part of SDL2 that the viewer and the simulator (targets/mac-simulator) use.
use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr::{null, null_mut};

pub const VIDEO: u32 = 0x20;
pub const AUDIO: u32 = 0x10;
const CENTERED: c_int = 0x2fff_0000;
const RESIZABLE_AND_SHARP: u32 = 0x20 | 0x2000;
const WITH_THE_DISPLAY: u32 = 4;
const ARGB8888: u32 = 0x1636_2004;
const STREAMING: c_int = 1;
const S16: u16 = 0x8010;

#[repr(C)]
struct Rect {
    x: c_int,
    y: c_int,
    w: c_int,
    h: c_int,
}
#[repr(C)]
struct AudioSpec {
    frequency: c_int,
    format: u16,
    channels: u8,
    silence: u8,
    samples: u16,
    padding: u16,
    bytes: u32,
    callback: unsafe extern "C" fn(*mut c_void, *mut u8, c_int),
    context: *mut c_void,
}
extern "C" {
    fn SDL_Init(parts: u32) -> c_int;
    fn SDL_InitSubSystem(parts: u32) -> c_int;
    fn SDL_Quit();
    fn SDL_GetError() -> *const c_char;
    fn SDL_GetTicks() -> u32;
    fn SDL_Delay(ms: u32);
    fn SDL_PollEvent(event: *mut RawEvent) -> c_int;
    fn SDL_CreateWindow(title: *const c_char, x: c_int, y: c_int, w: c_int, h: c_int, flags: u32) -> *mut c_void;
    fn SDL_SetWindowTitle(window: *mut c_void, title: *const c_char);
    fn SDL_CreateRenderer(window: *mut c_void, driver: c_int, flags: u32) -> *mut c_void;
    fn SDL_RenderSetLogicalSize(renderer: *mut c_void, w: c_int, h: c_int) -> c_int;
    fn SDL_CreateTexture(renderer: *mut c_void, format: u32, access: c_int, w: c_int, h: c_int) -> *mut c_void;
    fn SDL_SetTextureScaleMode(texture: *mut c_void, mode: c_int) -> c_int;
    fn SDL_UpdateTexture(texture: *mut c_void, part: *const Rect, pixels: *const c_void, pitch: c_int) -> c_int;
    fn SDL_RenderClear(renderer: *mut c_void) -> c_int;
    fn SDL_RenderCopy(renderer: *mut c_void, texture: *mut c_void, from: *const Rect, to: *const Rect) -> c_int;
    fn SDL_RenderPresent(renderer: *mut c_void);
    fn SDL_OpenAudioDevice(name: *const c_char, capture: c_int, want: *const AudioSpec, got: *mut AudioSpec, changes: c_int) -> u32;
    fn SDL_PauseAudioDevice(device: u32, paused: c_int);
    fn SDL_CloseAudioDevice(device: u32);
}

/// SDL says why.
pub struct Failed;
pub fn error() -> String {
    // SAFETY: SDL keeps the text until its next call on this thread.
    unsafe { CStr::from_ptr(SDL_GetError()) }.to_string_lossy().into_owned()
}
fn checked(result: c_int) -> Result<(), Failed> {
    if result == 0 { Ok(()) } else { Err(Failed) }
}

pub struct Sdl;
impl Sdl {
    pub fn new() -> Result<Sdl, Failed> {
        // SAFETY: the first call into SDL, on the main thread.
        checked(unsafe { SDL_Init(VIDEO) }).map(|_| Sdl)
    }
    /// Milliseconds since it began.
    pub fn now(&self) -> u32 {
        // SAFETY: SDL runs.
        unsafe { SDL_GetTicks() }
    }
    pub fn sleep(&self, ms: u32) {
        // SAFETY: SDL runs.
        unsafe { SDL_Delay(ms) }
    }
    /// What happened to the window since the last one.
    pub fn event(&self) -> Option<Event> {
        let mut raw = RawEvent([0; 14]);
        // SAFETY: `raw` has the size of SDL's events.
        (unsafe { SDL_PollEvent(&mut raw) } != 0).then(|| raw.read())
    }
    /// Open and run a sound device, whose thread calls `turn` with `context` and samples to write
    /// (or, from a microphone, to read).
    ///
    /// # Safety
    /// `context` is what `turn` takes, until the device is closed.
    pub unsafe fn sound(
        &self, microphone: bool, frequency: i32, channels: u8, samples: u16, turn: unsafe extern "C" fn(*mut c_void, *mut u8, c_int),
        context: *mut c_void,
    ) -> Option<Device> {
        let want = AudioSpec { frequency, format: S16, channels, silence: 0, samples, padding: 0, bytes: 0, callback: turn, context };
        // SAFETY: `want` has SDL's layout; the rest is the caller's.
        let device = unsafe { SDL_OpenAudioDevice(null(), microphone as c_int, &want, null_mut(), 0) };
        (device != 0).then(|| {
            // SAFETY: the device is open.
            unsafe { SDL_PauseAudioDevice(device, 0) };
            Device(device)
        })
    }
    pub fn with_sound(&self) -> Result<(), Failed> {
        // SAFETY: SDL runs.
        checked(unsafe { SDL_InitSubSystem(AUDIO) })
    }
}
impl Drop for Sdl {
    fn drop(&mut self) {
        // SAFETY: the window and the devices are gone or closed by this.
        unsafe { SDL_Quit() }
    }
}
/// A sound device.
pub struct Device(u32);
impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: the device is open; its thread has ended when this returns.
        unsafe { SDL_CloseAudioDevice(self.0) }
    }
}

/// A window with one picture in it.
pub struct Window {
    window: *mut c_void,
    renderer: *mut c_void,
    texture: *mut c_void,
}
impl Window {
    /// `size` on the desktop, and a picture of `width` by `height`, whose pixels are blended where
    /// the window is not as large.
    pub fn new(_: &Sdl, title: &CStr, size: (i32, i32), (width, height): (i32, i32), blended: bool) -> Result<Window, Failed> {
        let some = |made: *mut c_void| if made.is_null() { Err(Failed) } else { Ok(made) };
        // SAFETY: SDL runs, and gets what it made.
        unsafe {
            let window = some(SDL_CreateWindow(title.as_ptr(), CENTERED, CENTERED, size.0, size.1, RESIZABLE_AND_SHARP))?;
            // Pictures follow the display's refresh rather than a fixed delay, where they can.
            let renderer = some(SDL_CreateRenderer(window, -1, WITH_THE_DISPLAY)).or_else(|_| some(SDL_CreateRenderer(window, -1, 0)))?;
            checked(SDL_RenderSetLogicalSize(renderer, width, height))?;
            let texture = some(SDL_CreateTexture(renderer, ARGB8888, STREAMING, width, height))?;
            checked(SDL_SetTextureScaleMode(texture, blended as c_int))?;
            Ok(Window { window, renderer, texture })
        }
    }
    pub fn name(&self, title: &CStr) {
        // SAFETY: the window is open.
        unsafe { SDL_SetWindowTitle(self.window, title.as_ptr()) }
    }
    /// Rows `top..bottom` of the picture changed.
    ///
    /// # Safety
    /// `picture` is a whole one, with `width` pixels of 4 bytes in a row.
    pub unsafe fn change(&self, picture: *const u8, width: usize, top: usize, bottom: usize) -> Result<(), Failed> {
        let (pitch, rows) = (width * 4, Rect { x: 0, y: top as c_int, w: width as c_int, h: (bottom - top) as c_int });
        // SAFETY: the rows are within the picture.
        checked(unsafe { SDL_UpdateTexture(self.texture, &rows, picture.add(top * pitch).cast(), pitch as c_int) })
    }
    /// Waits for the display.
    pub fn show(&self) -> Result<(), Failed> {
        // SAFETY: the window is open.
        unsafe {
            checked(SDL_RenderClear(self.renderer))?;
            checked(SDL_RenderCopy(self.renderer, self.texture, null(), null()))?;
            SDL_RenderPresent(self.renderer);
        }
        Ok(())
    }
}

pub enum Event {
    Quit,
    /// A key by its number (letters by theirs), when it goes down or up; not what a held key
    /// repeats.
    Key { key: i32, down: bool },
    /// The left button.
    Button { down: bool, x: i32, y: i32 },
    Motion { x: i32, y: i32 },
    FocusLost,
    Other,
}
pub const ESCAPE: i32 = 27;
pub const UP: i32 = 0x4000_0052;
pub const DOWN: i32 = 0x4000_0051;
/// SDL's own event: 56 bytes, whose form its first word names.
#[repr(C, align(8))]
struct RawEvent([u32; 14]);
impl RawEvent {
    fn read(&self) -> Event {
        let (kind, words) = (self.0[0], &self.0);
        let (byte, place) = (|at: usize| words[at / 4].to_le_bytes()[at % 4], |at: usize| (words[at] as i32, words[at + 1] as i32));
        match kind {
            0x100 => Event::Quit,
            // The window; its event 13.
            0x200 if byte(12) == 13 => Event::FocusLost,
            0x300 | 0x301 if byte(13) == 0 => Event::Key { key: words[5] as i32, down: kind == 0x300 },
            0x400 => Event::Motion { x: place(5).0, y: place(5).1 },
            0x401 | 0x402 if byte(16) == 1 => Event::Button { down: kind == 0x401, x: place(5).0, y: place(5).1 },
            _ => Event::Other,
        }
    }
}
