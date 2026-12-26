# How a Violet app looks and works

Every app made here follows this. It is Violet's own look ("studio", the same as the Violet app on the Mac):
a white page of soft grey tiles, one black ink, and one round black key for the main action. Calm,
large and plain. Read it before you write the app; `apps/tally` follows it line by line.

The screen is 720 x 1600 px (2 px to a point). Sizes below are in px.

## The values

```rust
use violet::{rgb, Color};
const GROUND: Color = rgb(255, 255, 255);     // the page
const TILE: Color = rgb(240, 240, 240);       // every surface: rows, cards, buttons (black 6% on white)
const TILE_DOWN: Color = rgb(224, 224, 224);  // a tile pressed or chosen: one tone darker, never a colour
const INK: Color = rgb(0, 0, 0);              // all words that matter
const SOFT: Color = rgb(112, 112, 112);       // secondary words (black 56%)
const FAINT: Color = rgb(143, 143, 143);      // hints and units (black 44%)
const KEY: Color = rgb(0, 0, 0);              // the one round key; its label is GROUND
```

## Rules

- **One ink.** Black on white and grey. No other colours, no gradients, no shadows, no outlines. Status is
  said in words (and a tone), not in red or green.
- **Everything is a tile.** Surfaces are TILE with radius 46 (rows, cards) or 38 (buttons); tiles sit 2 px
  apart in a stack, or 16 px apart in a grid. Margins 40 on both sides, so tiles are 640 wide.
- **Type.** Words in the regular face (`fonts.regular(size)`); bold only for a title and a number that is the point of
  the screen. Body 32, secondary 24 (SOFT), row titles 40, the one big figure 120 (regular, INK). Text blends
  into whatever is under it: draw the tile first, then its words.
- **No Home button.** On Violet a swipe up from the bottom edge goes home from every app, so an app never draws
  "‹ Home" (do not call `violet::header`). The top is the title alone: 64 regular INK, 40 from the left, at y 176.
- **The home bar.** Every full draw ends with the small bar at the foot that says where the swipe starts: 96 x 4,
  centred, 12 from the bottom, rgb(179, 179, 179), radius 2 (`home_bar` below). Keep the bottom 112 px free of
  anything to tap or drag: a swipe up from there goes home.
- **One main action** is the round black key: a KEY circle, diameter 200, centred near the bottom (centre y
  about 1340), its label or symbol in GROUND at 64. Everything else is a grey tile button, 126 tall.
- **Rows** (lists, settings, results) are tiles 140 to 172 tall, text inset 40 from the tile's edge, the
  value or chevron at the right in SOFT.
- **Pressed.** On `TOUCH_DOWN` inside a tile, draw it as TILE_DOWN and `show` that part; act on `TOUCH_UP` inside the
  same tile, then draw it back. The key gets a slightly smaller circle (radius - 6) while pressed.

## What every app does

- **Keeps what matters** with `violet::store::Journal` (the count, the list, the settings), so it opens
  where it was.
- **Says what is there**: an empty list shows one line in SOFT saying what to do ("Tap + to add your first
  one"), never a blank screen.
- **Can be undone**: anything that throws away data (reset, delete, clear) either asks once ("Tap Reset
  again to clear") or offers Undo for a few seconds.
- **Answers every touch** at once: the pressed tile, and `violet::haptic("press")` for the main action.
- **Redraws everything on `focus_gained()`** (coming back from Home), and only what changed otherwise.
- **Big targets**: nothing to tap smaller than 120 px tall; text never below 24.

## Helpers to copy

```rust
use violet::{rgb, Canvas, Color, Face, Fonts, Rect};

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

/// The small bar at the foot where the swipe home starts; draw it last in every full draw.
fn home_bar(c: &mut Canvas) {
    c.round_rect(Rect::new(312, 1588, 408, 1592), 2.0, rgb(179, 179, 179));
}

/// A grey tile button; darker while pressed.
fn tile_button(c: &mut Canvas, face: &Face, r: Rect, label: &str, down: bool) {
    c.round_rect(r, 38.0, if down { TILE_DOWN } else { TILE });
    middle(c, face, r, label, INK);
}

/// The one round black key, for the main action; a little smaller while pressed.
fn round_key(c: &mut Canvas, face: &Face, cx: i32, cy: i32, label: &str, down: bool) {
    let r = Rect::new(cx - 100, cy - 100, cx + 100, cy + 100);
    c.fill(r, GROUND);
    c.circle(cx as f32, cy as f32, if down { 94.0 } else { 100.0 }, KEY);
    middle(c, face, r, label, GROUND);
}
```
