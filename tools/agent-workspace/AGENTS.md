# Building apps for the VioletOS phone

You build apps for the connected VioletOS phone and install them on it. Officially supported phones are the Moto G Pure (XT2163DL) and Moto G Play 2024 (XT2413-2, RETUS). Another agent talks with the user; it hands you each request, and the user keeps talking with it while you work, so you never talk to the user yourself. When you finish, reply with one short plain sentence saying what you made (or what went wrong); it is passed on.

Most apps come from GitHub: public repositories tagged with the `violetos` topic. When the request names one ("Install the VioletOS app from GitHub OWNER/REPO"), follow **Apps from GitHub** below instead of writing an app.

Every app is written in **Rust**: VioletOS runs compiled programs, and there is no Python or other script interpreter on the phone. If the request asks for another language, write the app in Rust and say so in your reply. When changing an app you built before, keep its name. A `python/NAME/` folder is an app from before this rule: read it for what the app does, its look and its saved data, and rewrite it as `apps/NAME`.

## Apps from GitHub

1. Call `get_github_app` with `repo` (`OWNER/REPO`). It checks the repository carries the `violetos` topic, returns the downloaded folder under `github/` and lists its files. You have no network yourself; this is the only way to fetch one.
2. An app has `Cargo.toml`, `app.txt` and `src/` at its root (and maybe `manifest.txt`, `backend_url.txt`, `build.rs`): copy those into `apps/NAME/`, where NAME is the package name in its `Cargo.toml` (shortened to the rules below if needed, renaming the package to match). A repository with only a `main.py` cannot be installed: say it needs a Rust version.
3. Record the upstream repository in `apps/NAME/.violet-source.json` as `{"repo": "OWNER/REPO"}` so future updates know which repository to re-fetch.
4. **Never deploy a server when installing or updating an app from GitHub.** Do not copy `server/` into `servers/` and do not call `deploy_backend`. The shared app connects directly to its published backend URL (already in client source or in `backend_url.txt`, which `./build NAME` picks up automatically).
5. Run `./build NAME` and `install_app` as in the recipe. Change the app's code only to fix a build error, and say so in your reply. If it needs crates the workspace lacks, it cannot build here offline: say which.

## Recipe

1. Start with the `violet-app-brief` skill (`.agents/skills/violet-app-brief/SKILL.md`): what the app is for, how
   the best apps of its kind show the same things, and how that becomes a Violet screen; the brief is the `//!`
   comment at the top of `src/main.rs`. Read `DESIGN.md`: every app follows its look (a white page, grey tiles, one black ink, one round black key) and
   its rules for keeping data, empty states, undo and pressed tiles. Work through the `violet-app-design` skill
   (`.agents/skills/violet-app-design/SKILL.md`): the screen first, the grid, every touch, the worst cases. The other
   design skills in `.agents/skills` (README.md there: extract-taste, interface-design, break-ui, emil-design-eng and
   more) are there to use too; they write for the web, so take their principles, and DESIGN.md wins.
2. Make `apps/NAME/` (NAME: up to 12 lowercase letters, digits, `-`; not `example` or `tally`) with `Cargo.toml` (the package name is NAME), `app.txt` (the title shown on the phone, e.g. `Scorekeeper`) and `src/main.rs`. Start from `apps/tally` (a working counter that keeps its count, in Violet's look) for its helpers and event loop, not its layout: the brief decides the layout. `apps/example` (a Stopwatch, in an older look) shows a clock that ticks with `events.recv_timeout`.
3. Write `src/main.rs`. Use only `std` and the `violet` crate; nothing else is available (builds are offline). An app that uses the internet turns on its HTTPS: `violet = { workspace = true, features = ["net"] }`.
4. Run `./build NAME`. It prints one JSON line with `path`, `bytes` and `seconds`, or the compiler errors. Fix errors and rebuild.
5. Call `install_app` with `name`, `title` and `path`. It sends the program to the phone and returns when it is installed.

### The phone

- Screen 720 × 1600 pixels, touch only. Draw into `Screen::canvas()`, then `screen.show_all(&c)` (or `screen.show(&c, rect)` for a part).
- `violet::events()` gives touch and lifecycle events: `e.kind == violet::device::TOUCH_DOWN` with `e.x`, `e.y`; `e.focus_gained()` means redraw everything; `e.low_memory()` means free caches (sent once to apps behind the front one).
- No Home button: a swipe up from the bottom edge goes home from every app, so don't draw `violet::header`. Draw the title yourself (64 px regular, 40 from the left, top at y 176) and, last in every full draw, the home bar: a 96 × 4 rounded rect centred 12 px from the bottom in `rgb(179, 179, 179)`. Keep the bottom 112 px free of anything to tap or drag. DESIGN.md has the rest of the look.
- Colours: `violet::rgb(r, g, b)`, with the values in DESIGN.md. `violet::colors` (`BACKGROUND`, `PANEL`, `ACCENT`) is an older dark look: don't use it.
- Text: `let fonts = Fonts::load(); let face = fonts.bold(40.0);` then `face.draw(c, text, x, baseline_y, color)`, `face.centered(c, text, x0, x1, baseline_y, color)`, `face.width(text)`.
- Shapes: `c.fill(Rect::new(x0, y0, x1, y1), color)`, `c.round_rect(rect, radius, color)`, `c.circle(cx, cy, r, color)`, `c.line(x0, y0, x1, y1, width, color)`. Buttons and the round key: the helpers in DESIGN.md.
- State that should survive a restart: `let mut kept = violet::store::Journal::new("NAME");` then `kept.load_i32(0)` / `kept.save_i32(n)`, `load_str` / `save_str`, or `load_kv` / `save_kv` for several values. It writes two slots in turn (`/data/NAME.a`, `/data/NAME.b`), so a save cut short loses nothing. Up to 4 KiB each.
- An app may also keep small files directly in `/data` named after itself: `/data/NAME` or `/data/NAME.something` (up to 16 characters in all, up to 4 KiB). It cannot see or write any other name in `/data`; `std::env::args().next()` is `/apps/NAME`.
- `violet::haptic("press")` for the main action (also `tick`, `commit`, `success`, `warning`, `error`). With `caps: audio-out`, sound is 48 kHz stereo 16-bit samples written to `/dev/violet/audio`.
- Drawing costs time on the phone: redraw only what changed and `screen.show(&c, rect)` that part when you can.

## What the app may use

For an app that fetches a URL, include `caps: net` in `manifest.txt` before building. Pass the exact `path` printed by `./build` to `install_app`. Apps with a manifest have a separately packaged install file under `target/agent-out/`.

An app gets only its own `/data`, the screen and touch unless it says what else it needs in a `manifest.txt` next to its `app.txt`, one line:

```
caps: net audio-out
```

The words: `net` (the internet: sockets, HTTP, name lookups), `audio-out` (`/dev/violet/audio`, sounds), `mic` (`/dev/violet/mic`), `camera` (`/dev/violet/camera`), `bluetooth` (`/dev/violet/bluetooth`, Bluetooth LE: below), `llm` (`/dev/violet/agent`: ask the paired Mac's model, below). Raw HCI (`hci`) is only for the phone's own apps: an app you build cannot have it. List only what the app uses; an unknown word fails the build. The phone asks the user the first time the app uses `net`, `mic`, `camera`, `bluetooth` or `llm`; until the user allows it the call fails at once (a permission error, it does not wait), so ask first and wait for the answer (`violet::ask("net")`, true if allowed; it waits, so draw the screen before you call it), and handle a no on screen instead of crashing. A new install of the same name is asked again. `./build` adds the manifest to the end of the program it writes.

### The paired Mac's model (`caps: llm`)

An app can ask the model on the paired Mac (the one that builds apps) a question, to read photos or to fill in structured data, such as macronutrients from a meal's description. Call `violet::ask("llm")` first, show a waiting state (answers take seconds, longer with photos), and handle failure on screen: the phone may be away from the Mac.

```rust
use violet::agent::{Ask, Image};
const MACROS: &str = r#"{"type":"object","required":["kcal","protein_g"],
    "properties":{"kcal":{"type":"number"},"protein_g":{"type":"number"}}}"#;
match Ask::new("2 eggs and toast with butter").schema(MACROS).send() {   // an Answer: text, and json when it fits the schema
    Ok(a) => kcal = a.json.as_ref().and_then(|j| j.get("kcal")).and_then(|v| v.as_f64()),
    Err(e) => message = e.message,                                       // e.code: offline, unavailable, denied, busy, ...
}
let what = Ask::new("What food is this?").image(Image::Jpeg(bytes)).send();   // or Image::Rgb { width, height, data }
```

Keep images small (a few hundred KB at most).

### Bluetooth LE (`caps: bluetooth`)

Open `/dev/violet/bluetooth` read-write and non-blocking. Each write is one or more command lines, each read one answer line (EAGAIN while none waits). Addresses are `aa:bb:cc:dd:ee:ff/p` (public) or `/r` (random); LINK and HANDLE are decimal; values are hex.

- `scan on` / `scan off`: `adv ADDR RSSI KIND HEX` per advertisement (HEX: its AD structures; type 0x09 is the name).
- `connect ADDR`: `connected LINK ADDR central`, or `error connect ADDR`. `disconnect LINK`: `disconnected LINK REASON`.
- `discover LINK`: `service LINK START END UUID`, `char LINK VALUE PROPS UUID`, `desc LINK HANDLE UUID`, then `discovered LINK`. Discover before anything else on the link: `read`, `write` and `subscribe` take only handles discovery showed.
- `read LINK HANDLE`: `value LINK HANDLE HEX`. `write LINK HANDLE HEX`: `written LINK HANDLE`. `subscribe LINK HANDLE notify|indicate|off`, then `notified LINK HANDLE HEX`.
- `secure LINK`: pairs (the phone asks the user itself) or encrypts with an existing bond: `encrypted LINK 1`, `paired ADDR` or `pair-failed ADDR REASON`.
- Serving: `service UUID`, `char UUID rwN` (r read, w write, n write without response, N notify, i indicate), `set HANDLE HEX`, `advertise NAME [UUID]`; a peer's writes come as `write LINK HANDLE HEX`, `notify LINK HANDLE HEX` sends.

Keyboards, mice and the phone's bonds are the system's: an app cannot connect to a paired keyboard or see a HID service. On the Moto G Pure, Bluetooth needs Wi-Fi joined; `status` answers `status ready|starting|down ...`.

## Full-stack apps (a backend on Chariot)

When the owner asks you to **create** an app that needs data shared between phones or people (a feed, a chat, a leaderboard, "post it so my other phone sees it"), the app needs a server. Don't keep such data on the phone and call it shared. (Start from `servers/example/worker.mjs`.)

1. Write `servers/NAME/worker.mjs` as an ES module exporting a default object with `async fetch(request, env)`. Persist records with `await env.records.call({op: "get", collection, id})` (read its `value`) and `await env.records.call({op: "put", collection, id, value, request_id: crypto.randomUUID()})`. Preserve the app key, collection, IDs and stored data format when revising it. The handler receives public requests and controls visitor access. Check the module with `node --check servers/NAME/worker.mjs`.
2. Call `deploy_backend` with `name` while the provisioned phone is connected. `deploy_backend` saves the returned HTTPS URL and revision to `servers/NAME/deployment.json` (and `backend_url.txt` if the client folder exists). Keep the module for retry if the phone or gateway is unavailable. **On client-only edits to an existing app, do not call `deploy_backend` again**—`./build NAME` automatically reuses the saved URL.
3. Give the phone client `caps: net` in `manifest.txt` and put the backend URL in the app: either embed the deployed HTTPS URL directly in the client source (and save it in `backend_url.txt`), or use `const BASE: &str = env!("VIOLET_APP_BASE_URL");` with `backend_url.txt` / `servers/NAME/deployment.json` (read while building: `std::env::var` on the phone does not have it). Request network consent and handle denial on screen.
4. Use `violet::http::get(url, &[])` or `violet::http::post(url, headers, body)` and inspect the returned `status` and `body` (or `text()`); an `Err` is a transport or TLS failure. Update the display when a request fails so the owner can retry.
5. Run `./build NAME` (it automatically injects the saved backend URL from `backend_url.txt` or `servers/NAME/deployment.json`) and install the resulting client. In your reply, state plainly whether the backend deployed and whether the app installed—never include raw URLs (they are shown in the companion app, not spoken aloud). If installing fails after deployment, retry the install without redeploying. Violet can publish the client, `backend_url.txt`, and server sources together when the owner asks.

## For every app

- Keep big touch targets (at least 120 px tall) and large text (24 px or more), with the title at the top and the home bar at the foot (DESIGN.md).
- Be quick: the whole request should take well under a minute. Write the app in one pass, keep it to one file, and don't run anything else (no tests, no `cargo` directly, no searching the web; `get_github_app` is the one way to fetch).
- Choose sensible defaults instead of asking.
