//! The simulator's screens: a clock, a stopwatch, a page about the system, and the way off.
use std::ffi::{c_char, c_long, CStr};
use std::time::{Duration, Instant};

pub const WIDTH: usize = 240;
pub const HEIGHT: usize = 400;
const INK: u32 = 0xffee_eaf8;
const MUTED: u32 = 0xffc1_b8cf;
const ACCENT: u32 = 0xffd1_b0fe;
const GROUND: u32 = 0xff19_1620;
const PANEL: u32 = 0xff30_2a39;
/// The system's font: its characters, then five columns of seven dots for each.
const GLYPHS: &str = include_str!("../../src/glyphs.h");

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Home,
    Stopwatch,
    System,
    PowerOff,
}
pub struct Screen {
    pub pixels: Vec<u32>,
    alphabet: &'static str,
    columns: Vec<u8>,
    page: Page,
    /// The stopwatch: what it had when it last stopped, and since when it runs.
    before: Duration,
    since: Option<Instant>,
}
impl Screen {
    pub fn new() -> Screen {
        let (_, text) = GLYPHS.split_once('"').expect("the alphabet");
        let (alphabet, text) = text.split_once('"').expect("its end");
        let (_, text) = text.split_once('=').expect("the dots");
        let columns = text.split(|c: char| !c.is_ascii_digit()).filter_map(|column| column.parse().ok()).collect();
        Screen { pixels: vec![GROUND; WIDTH * HEIGHT], alphabet, columns, page: Page::Home, before: Duration::ZERO, since: None }
    }
    fn fill(&mut self, x: usize, y: usize, width: usize, height: usize, color: u32) {
        for row in self.pixels.chunks_exact_mut(WIDTH).skip(y).take(height) {
            row[x.min(WIDTH)..(x + width).min(WIDTH)].fill(color);
        }
    }
    fn label(&mut self, x: usize, y: usize, text: &str, scale: usize, color: u32) {
        for (i, c) in text.chars().enumerate() {
            let Some(glyph) = self.alphabet.find(c) else { continue };
            for dot in 0..5 * 7 {
                let (column, row) = (dot / 7, dot % 7);
                if self.columns[glyph * 5 + column] & 1 << row != 0 {
                    self.fill(x + (i * 6 + column) * scale, y + row * scale, scale, scale, color);
                }
            }
        }
    }
    fn button(&mut self, y: usize, text: &str) {
        self.fill(14, y, 212, 50, PANEL);
        self.label(26, y + 18, text, 2, INK);
    }
    pub fn draw(&mut self) {
        self.pixels.fill(GROUND);
        self.label(14, 20, "VIOLET OS", 1, ACCENT);
        self.fill(14, 42, 212, 1, PANEL);
        match self.page {
            Page::Home => {
                self.label(14, 76, &clock(c"%H:%M"), 6, INK);
                self.label(15, 134, &clock(c"%Y-%m-%d"), 2, MUTED);
                self.button(206, "STOPWATCH");
                self.button(266, "SYSTEM");
                self.button(335, "POWER OFF");
            }
            Page::Stopwatch => {
                let tenths = (self.before + self.since.map_or(Duration::ZERO, |since| since.elapsed())).as_millis() / 100;
                self.label(14, 68, "STOPWATCH", 3, INK);
                self.label(14, 139, &format!("{:02}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10), 4, ACCENT);
                self.button(206, if self.since.is_some() { "PAUSE" } else { "START" });
                self.button(266, "RESET");
                self.button(335, "HOME");
            }
            Page::System => {
                self.label(14, 68, "SYSTEM", 3, INK);
                self.label(14, 138, "RUNTIME", 1, MUTED);
                self.label(14, 158, "SIMULATOR", 2, INK);
                self.label(14, 206, "INTERFACE", 1, MUTED);
                self.label(14, 226, "VIOLET 0.1", 2, INK);
                self.button(335, "HOME");
            }
            Page::PowerOff => {
                self.label(14, 68, "POWER OFF", 3, INK);
                self.button(206, "SHUT DOWN");
                self.button(266, "CANCEL");
            }
        }
    }
    /// A press at a place; whether the phone stays on.
    pub fn press(&mut self, x: i32, y: i32) -> bool {
        let button = [206, 266, 335].iter().position(|top| (14..226).contains(&x) && (*top..top + 50).contains(&y));
        match (self.page, button) {
            (Page::PowerOff, Some(0)) => return false,
            (Page::PowerOff, Some(1)) => self.page = Page::Home,
            (Page::Home, Some(0)) => self.page = Page::Stopwatch,
            (Page::Home, Some(1)) => self.page = Page::System,
            (Page::Home, Some(_)) => self.page = Page::PowerOff,
            (Page::Stopwatch, Some(0)) => match self.since.take() {
                Some(since) => self.before += since.elapsed(),
                None => self.since = Some(Instant::now()),
            },
            (Page::Stopwatch, Some(1)) => (self.before, self.since) = (Duration::ZERO, None),
            (Page::Stopwatch | Page::System, Some(2)) => self.page = Page::Home,
            _ => {}
        }
        true
    }
}

/// The computer's own time, in strftime's `form`.
fn clock(form: &CStr) -> String {
    /// C's `struct tm`: nine numbers, then the zone.
    #[repr(C)]
    #[derive(Default)]
    struct Time([i32; 9], [usize; 3]);
    extern "C" {
        fn time(at: *mut c_long) -> c_long;
        fn localtime_r(at: *const c_long, time: *mut Time) -> *mut Time;
        fn strftime(out: *mut c_char, room: usize, form: *const c_char, time: *const Time) -> usize;
    }
    let (mut now, mut parts, mut out) = (0, Time::default(), [0u8; 32]);
    // SAFETY: each writes within what it gets; the text ends in a zero, or is empty.
    let length = unsafe {
        time(&mut now);
        localtime_r(&now, &mut parts);
        strftime(out.as_mut_ptr().cast(), out.len(), form.as_ptr(), &parts)
    };
    String::from_utf8_lossy(&out[..length]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_buttons_lead_through_every_page() {
        let mut screen = Screen::new();
        let mut press = |y| screen.press(100, y).then(|| (screen.page as u8, screen.since.is_some()));
        // Home, the stopwatch started, stopped, started and reset, home, the system, home.
        let went: Vec<_> = [100, 210, 210, 210, 210, 270, 340, 270, 210, 340].map(&mut press).into_iter().flatten().collect();
        assert_eq!(went, [0, 1, 1, 1, 1, 1, 0, 2, 2, 0].into_iter().zip([false, false, true, false, true, false, false, false, false, false]).collect::<Vec<_>>());
        // Off is asked twice, and can be taken back.
        assert_eq!([340, 270, 340, 210].map(press), [Some((3, false)), Some((0, false)), Some((3, false)), None]);
        assert!(screen.press(13, 210) && screen.press(226, 210) && !screen.press(14, 255));
    }
    #[test]
    fn a_letter_has_its_dots() {
        let mut screen = Screen::new();
        screen.fill(0, 0, WIDTH, HEIGHT, 0);
        // The last column is beyond the edge.
        screen.label(WIDTH - 4, 1, "L", 1, 7);
        let rows: Vec<Vec<u32>> = (0..9).map(|y| screen.pixels[(y + 1) * WIDTH - 4..][..4].to_vec()).collect();
        assert_eq!(rows[0], [0; 4]);
        assert!(rows[1..7].iter().all(|row| *row == [7, 0, 0, 0]));
        assert_eq!((&rows[7][..], &rows[8][..]), (&[7; 4][..], &[0; 4][..]));
    }
}
