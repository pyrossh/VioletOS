//! Sketch Feed: draw one stroke and post it; the newest one is there for every phone.
use violet::device::{TOUCH_DOWN, TOUCH_MOVE, TOUCH_UP};
use violet::{http, rgb, Canvas, Color, Face, Fonts, Rect, Screen};

const BASE: &str = env!("VIOLET_APP_BASE_URL");
const GROUND: Color = rgb(255, 255, 255);
const TILE: Color = rgb(240, 240, 240);
const INK: Color = rgb(0, 0, 0);
const SOFT: Color = rgb(112, 112, 112);
const PAPER: Rect = Rect::new(40, 320, 680, 960);
const POST: Rect = Rect::new(40, 1040, 340, 1190);
const LATEST: Rect = Rect::new(380, 1040, 680, 1190);
const MOST_POINTS: usize = 300;

type Stroke = Vec<(i32, i32)>;

fn button(c: &mut Canvas, face: &Face, r: Rect, label: &str) {
    c.round_rect(r, 38.0, TILE);
    face.centered(c, label, r.x0, r.x1, r.y0 + (r.height() + 28) / 2, INK);
}

fn segment(c: &mut Canvas, a: (i32, i32), b: (i32, i32)) {
    c.line(a.0 as f32, a.1 as f32, b.0 as f32, b.1 as f32, 6.0, INK);
}

fn draw(screen: &mut Screen, c: &mut Canvas, fonts: &Fonts, stroke: &Stroke, message: &str) {
    c.fill(c.bounds(), GROUND);
    let title = fonts.regular(64.0);
    title.draw(c, "Sketch Feed", 40, 176 + title.ascent(), INK);
    c.fill(PAPER, TILE);
    if let Some(&(x, y)) = stroke.first() {
        c.circle(x as f32, y as f32, 3.0, INK);
    }
    for pair in stroke.windows(2) {
        segment(c, pair[0], pair[1]);
    }
    button(c, &fonts.regular(40.0), POST, "Post");
    button(c, &fonts.regular(40.0), LATEST, "Latest");
    fonts.regular(32.0).draw(c, message, 40, 1312, SOFT);
    c.round_rect(Rect::new(312, 1588, 408, 1592), 2.0, rgb(179, 179, 179));
    screen.show_all(c);
}

fn post(stroke: &Stroke) -> Option<()> {
    let body = stroke.iter().map(|(x, y)| format!("{x},{y}")).collect::<Vec<_>>().join(";");
    let answer = http::post(&format!("{BASE}/items"), &[("Content-Type", "text/plain")], body.as_bytes()).ok()?;
    (answer.status == 201).then_some(())
}

/// The newest stroke, empty if there is none yet; None if it cannot be had or does not fit the paper.
fn latest() -> Option<Stroke> {
    let answer = http::get(&format!("{BASE}/items.txt"), &[]).ok().filter(|r| r.status == 200)?.text();
    let Some(first) = answer.lines().next() else { return Some(Stroke::new()) };
    let point = |p: &str| {
        let (x, y) = p.split_once(',')?;
        let (x, y) = (x.parse().ok()?, y.parse().ok()?);
        PAPER.contains(x, y).then_some((x, y))
    };
    first.split(';').map(point).collect::<Option<Stroke>>().filter(|s| s.len() <= MOST_POINTS)
}

fn main() {
    let mut screen = Screen::open().expect("no screen");
    let events = violet::events().expect("no events");
    let fonts = Fonts::load();
    let mut c = screen.canvas();
    let (mut stroke, mut drawing, mut message) = (Stroke::new(), false, "Draw one stroke, then post.");
    draw(&mut screen, &mut c, &fonts, &stroke, message);
    for e in events {
        let at = (e.x, e.y);
        match e.kind {
            TOUCH_DOWN if PAPER.contains(e.x, e.y) => {
                (stroke, drawing) = (vec![at], true);
                c.fill(PAPER, TILE);
                c.circle(e.x as f32, e.y as f32, 3.0, INK);
                screen.show(&c, PAPER);
            }
            TOUCH_MOVE if drawing && PAPER.contains(e.x, e.y) && stroke.len() < MOST_POINTS => {
                let last = stroke[stroke.len() - 1];
                stroke.push(at);
                segment(&mut c, last, at);
                screen.show(&c, Rect::new(last.0.min(e.x) - 4, last.1.min(e.y) - 4, last.0.max(e.x) + 5, last.1.max(e.y) + 5));
            }
            TOUCH_UP => drawing = false,
            TOUCH_DOWN if POST.contains(e.x, e.y) || LATEST.contains(e.x, e.y) => {
                let failed = "Couldn’t share this sketch. Try again.";
                message = if !violet::ask("net") {
                    "Network permission denied."
                } else if LATEST.contains(e.x, e.y) {
                    match latest() {
                        Some(found) => {
                            stroke = found;
                            if stroke.is_empty() { "No sketches yet." } else { "Latest sketch" }
                        }
                        None => failed,
                    }
                } else if stroke.is_empty() {
                    "Draw a stroke first."
                } else if post(&stroke).is_some() {
                    "Posted."
                } else {
                    failed
                };
                draw(&mut screen, &mut c, &fonts, &stroke, message);
            }
            _ if e.focus_gained() => {
                drawing = false;
                draw(&mut screen, &mut c, &fonts, &stroke, message);
            }
            _ => {}
        }
    }
}
