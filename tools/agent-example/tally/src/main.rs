//! Tally: a counter that keeps its count. The working example of Violet's look (DESIGN.md): a
//! white page, grey tiles, one black ink, one round black key for the main action.
use violet::device::{TOUCH_DOWN, TOUCH_UP};
use violet::store::Journal;
use violet::{rgb, Canvas, Color, Face, Fonts, Rect, Screen};

const GROUND: Color = rgb(255, 255, 255);
const TILE: Color = rgb(240, 240, 240);
const TILE_DOWN: Color = rgb(224, 224, 224);
const INK: Color = rgb(0, 0, 0);
const SOFT: Color = rgb(112, 112, 112);
const FAINT: Color = rgb(143, 143, 143);
const KEY: Color = rgb(0, 0, 0);

const CARD: Rect = Rect::new(40, 300, 680, 860); // the count, on one tile
const KEY_AT: (i32, i32) = (360, 1080); // the round key: +1
const UNDO: Rect = Rect::new(40, 1260, 356, 1386); // tile buttons under it
const RESET: Rect = Rect::new(364, 1260, 680, 1386);
const KEYS: Rect = Rect::new(0, 900, 720, 1400);

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Key,
    Undo,
    Reset,
}

/// What is at x, y.
fn part(x: i32, y: i32) -> Option<Part> {
    let (dx, dy) = (x - KEY_AT.0, y - KEY_AT.1);
    if dx * dx + dy * dy <= 100 * 100 {
        Some(Part::Key)
    } else if UNDO.contains(x, y) {
        Some(Part::Undo)
    } else if RESET.contains(x, y) {
        Some(Part::Reset)
    } else {
        None
    }
}

struct Tally {
    count: u32,
    history: Vec<u32>,
    pressed: Option<Part>,
    confirm: bool, // Reset asks once before it clears
    kept: Journal,
}

impl Tally {
    fn load() -> Tally {
        let mut kept = Journal::new("tally");
        let mut numbers: Vec<u32> = kept.load_str("0").split(' ').filter_map(|n| n.parse().ok()).collect();
        let count = numbers.pop().unwrap_or(0);
        Tally { count, history: numbers, pressed: None, confirm: false, kept }
    }

    /// The last 20 counts, for Undo, then the count.
    fn keep(&mut self) {
        let old = self.history.len().saturating_sub(20);
        self.history.drain(..old);
        let line: Vec<String> = self.history.iter().chain([&self.count]).map(u32::to_string).collect();
        self.kept.save_str(&line.join(" "));
    }

    fn act(&mut self, part: Part) {
        let confirmed = std::mem::take(&mut self.confirm);
        match part {
            Part::Key => {
                self.history.push(self.count);
                self.count = self.count.saturating_add(1);
                violet::haptic("press");
            }
            Part::Undo => self.count = self.history.pop().unwrap_or(self.count),
            Part::Reset if confirmed => {
                self.history.push(self.count);
                self.count = 0;
            }
            Part::Reset => self.confirm = true,
        }
        self.keep();
    }
}

/// `text` centred in `r`.
fn middle(c: &mut Canvas, face: &Face, r: Rect, text: &str, color: Color) {
    let base = r.y0 + (r.height() + face.size() as i32 * 7 / 10) / 2; // capitals and digits are 0.7 of the size
    face.centered(c, text, r.x0, r.x1, base, color);
}

/// The top in Violet's look: the page and the title. No Home button: a swipe up from the bottom goes home.
fn studio_header(c: &mut Canvas, fonts: &Fonts, title: &str) {
    c.fill(c.bounds(), GROUND);
    let face = fonts.regular(64.0);
    face.draw(c, title, 40, 176 + face.ascent(), INK);
}

/// The small bar at the foot where the swipe home starts; the last thing in every full draw.
fn home_bar(c: &mut Canvas) {
    c.round_rect(Rect::new(312, 1588, 408, 1592), 2.0, rgb(179, 179, 179));
}

fn tile_button(c: &mut Canvas, face: &Face, r: Rect, label: &str, down: bool, ink: Color) {
    c.round_rect(r, 38.0, if down { TILE_DOWN } else { TILE });
    middle(c, face, r, label, ink);
}

fn round_key(c: &mut Canvas, face: &Face, at: (i32, i32), label: &str, down: bool) {
    let r = Rect::new(at.0 - 100, at.1 - 100, at.0 + 100, at.1 + 100);
    c.fill(r, GROUND);
    c.circle(at.0 as f32, at.1 as f32, if down { 94.0 } else { 100.0 }, KEY);
    middle(c, face, r, label, GROUND);
}

fn draw_card(c: &mut Canvas, fonts: &Fonts, t: &Tally) {
    c.round_rect(CARD, 46.0, TILE);
    let line = |y: i32, h: i32| Rect::new(CARD.x0, CARD.y0 + y, CARD.x1, CARD.y0 + y + h);
    middle(c, &fonts.regular(32.0), line(90, 40), "Count", SOFT);
    middle(c, &fonts.regular(120.0), line(200, 150), &t.count.to_string(), INK);
    let hint = match t.count {
        0 => "Tap the key to add one".to_string(),
        1 => "1 tap so far".to_string(),
        n => format!("{n} taps so far"),
    };
    middle(c, &fonts.regular(24.0), line(450, 30), &hint, FAINT);
}

fn draw_keys(c: &mut Canvas, fonts: &Fonts, t: &Tally) {
    round_key(c, &fonts.regular(64.0), KEY_AT, "+1", t.pressed == Some(Part::Key));
    let label = fonts.regular(40.0);
    tile_button(c, &label, UNDO, "Undo", t.pressed == Some(Part::Undo), if t.history.is_empty() { FAINT } else { INK });
    let (face, text) = if t.confirm { (fonts.regular(32.0), "Tap again to clear") } else { (label, "Reset") };
    tile_button(c, &face, RESET, text, t.pressed == Some(Part::Reset), INK);
}

fn main() {
    let mut screen = Screen::open().expect("no screen");
    let events = violet::events().expect("no events");
    let fonts = Fonts::load();
    let mut c = screen.canvas();
    let mut t = Tally::load();
    println!("tally: started with count {}", t.count);
    let draw = |c: &mut Canvas, t: &Tally| {
        studio_header(c, &fonts, "Tally");
        draw_card(c, &fonts, t);
        draw_keys(c, &fonts, t);
        home_bar(c);
    };
    draw(&mut c, &t);
    screen.show_all(&c);
    for e in events {
        if e.focus_gained() {
            (t.pressed, t.confirm) = (None, false);
            draw(&mut c, &t);
            screen.show_all(&c);
        } else if e.kind == TOUCH_DOWN {
            t.pressed = part(e.x, e.y);
            if t.pressed.is_some() {
                draw_keys(&mut c, &fonts, &t);
                screen.show(&c, KEYS);
            }
        } else if e.kind == TOUCH_UP {
            let Some(was) = t.pressed.take() else { continue };
            if part(e.x, e.y) == Some(was) {
                t.act(was);
            }
            draw_card(&mut c, &fonts, &t);
            draw_keys(&mut c, &fonts, &t);
            screen.show_all(&c);
        }
    }
}
