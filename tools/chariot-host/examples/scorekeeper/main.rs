//! Scorekeeper: one shared score, kept by the app's server.
use violet::device::TOUCH_DOWN;
use violet::{http, rgb, Canvas, Color, Face, Fonts, Rect, Screen};

const BASE: &str = env!("VIOLET_APP_BASE_URL");
const GROUND: Color = rgb(255, 255, 255);
const TILE: Color = rgb(240, 240, 240);
const INK: Color = rgb(0, 0, 0);
const SOFT: Color = rgb(112, 112, 112);
const POINT: Rect = Rect::new(60, 860, 660, 1040);
const REFRESH: Rect = Rect::new(60, 1110, 660, 1260);

fn button(c: &mut Canvas, face: &Face, r: Rect, label: &str) {
    c.round_rect(r, 38.0, TILE);
    face.centered(c, label, r.x0, r.x1, r.y0 + (r.height() + 28) / 2, INK);
}

fn draw(screen: &mut Screen, c: &mut Canvas, fonts: &Fonts, score: &str, message: &str) {
    c.fill(c.bounds(), GROUND);
    let title = fonts.regular(64.0);
    title.draw(c, "Scorekeeper", 40, 176 + title.ascent(), INK);
    fonts.regular(120.0).centered(c, score, 0, 720, 540, INK);
    fonts.regular(32.0).centered(c, message, 0, 720, 750, SOFT);
    button(c, &fonts.regular(40.0), POINT, "+1");
    button(c, &fonts.regular(40.0), REFRESH, "Refresh");
    c.round_rect(Rect::new(312, 1588, 408, 1592), 2.0, rgb(179, 179, 179));
    screen.show_all(c);
}

/// The score after adding a point, or as it stands.
fn fetch(adding: bool) -> Option<i64> {
    let answer = if adding { http::post(&format!("{BASE}/point"), &[], b"") } else { http::get(&format!("{BASE}/score"), &[]) };
    answer.ok().filter(|r| r.status == 200)?.text().trim().parse().ok()
}

fn main() {
    let mut screen = Screen::open().expect("no screen");
    let events = violet::events().expect("no events");
    let fonts = Fonts::load();
    let mut c = screen.canvas();
    let (mut score, mut message) = ("–".to_string(), "Tap Refresh to load the score.");
    draw(&mut screen, &mut c, &fonts, &score, message);
    for e in events {
        let adding = POINT.contains(e.x, e.y);
        if e.kind == TOUCH_DOWN && (adding || REFRESH.contains(e.x, e.y)) {
            message = if !violet::ask("net") {
                "Network permission denied."
            } else if let Some(now) = fetch(adding) {
                score = now.to_string();
                "Shared score"
            } else {
                "Couldn’t reach the score. Tap Refresh."
            };
        } else if !e.focus_gained() {
            continue;
        }
        draw(&mut screen, &mut c, &fonts, &score, message);
    }
}
