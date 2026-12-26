//! Consent.tla against Display as it ships (server.rs, trusted.rs and what they draw with), and
//! the Open Runtime's rules (sysui.rs `Consent` and `Heard`). What joins the two on the phone,
//! runtime/open/trusted_ui.rs, needs the whole runtime: its calls are written out in `Phone`.
use crate::protocol::*;
use crate::value::{s, t, Value};
use crate::Row;
use std::cell::RefCell;
use std::collections::BTreeSet;

#[path = "../../../system/compositor/blit.rs"]
pub mod blit;
#[path = "../../../system/compositor/display.rs"]
pub mod display;
#[path = "../../../system/compositor/planes.rs"]
pub mod planes;
#[path = "../../../system/compositor/scene.rs"]
pub mod scene;
#[path = "../../../system/compositor/server.rs"]
pub mod server;
#[path = "../../../runtime/open/sysui.rs"]
pub mod sysui;
#[path = "../../../system/compositor/trusted.rs"]
pub mod trusted;
#[path = "../../../system/compositor/ui.rs"]
pub mod ui;
use display::{CLASSIC_W, PIXELS, TAIL_WORDS};
use server::{vfsproto, Display};
use sysui::{Cap, Consent, Heard};

// ---- The board around Display ----

thread_local! {
    /// The glass. What is on it is not looked at, so all phones draw on the same.
    static GLASS: RefCell<&'static mut [u32]> = RefCell::new(vec![0; PIXELS + TAIL_WORDS].leak());
}
#[derive(Clone, Copy)]
struct Board {
    now: u64,
    /// Every look at the clock takes this long: a passcode check gets no further in its slice.
    slow: u64,
    finger: Option<(i32, i32)>,
    window: [u8; 512],
    /// Storage: the phone has a passcode.
    pin: bool,
}
impl display::Hardware for Board {
    fn classic_row(&mut self, _client: u32, _y: usize, out: &mut [u32; CLASSIC_W]) {
        out.fill(0);
    }
    fn scanout(&mut self) -> &mut [u32] {
        GLASS.with_borrow_mut(|g| {
            // SAFETY: one thread, and Display holds one scanout at a time.
            unsafe { std::slice::from_raw_parts_mut(g.as_mut_ptr(), g.len()) }
        })
    }
    fn ticks(&mut self) -> u32 {
        (self.now / 1000) as u32
    }
    fn ticks_per_ms(&mut self) -> u32 {
        1000
    }
}
impl server::Board for Board {
    fn now_ns(&mut self) -> u64 {
        self.now += self.slow;
        self.now
    }
    fn ring_next(&mut self) -> Option<(i32, i32, bool)> {
        None
    }
    fn ring_live(&mut self) -> bool {
        false
    }
    fn sample(&mut self) -> Option<(i32, i32, bool)> {
        Some(self.finger.map_or((0, 0, false), |(x, y)| (x, y, true)))
    }
    fn key_window(&mut self) -> &mut [u8] {
        &mut self.window
    }
    /// Storage (Vault.tla is about it): the request with a passcode opens /data, or none is set.
    fn key_send(&mut self, len: usize) -> u32 {
        let (r, _) = vfsproto::decode(&self.window, len).unwrap();
        let typed = r.op == vfsproto::UNLOCK && r.len as usize > vfsproto::ENTROPY;
        let state = if typed || !self.pin || r.op != vfsproto::UNLOCK { vfsproto::OPEN } else { vfsproto::LOCKED };
        let info = vfsproto::KeyInfo { state, pin_set: self.pin, iterations: 1, ..Default::default() };
        info.encode(&mut self.window[vfsproto::REPLY..vfsproto::REPLY + vfsproto::KEYINFO]);
        vfsproto::reply(&mut self.window, 0, 1, state, vfsproto::KEYINFO, false);
        OK
    }
    fn kdf_iterations(&mut self) -> u32 {
        1
    }
}

// ---- The phone ----

const POWERS: [(&str, u32); 3] = [("mic", Cap::MIC.0), ("camera", Cap::CAMERA.0), ("screen", trusted::CAP_SCREEN_APP)];
fn word(power: &str) -> u32 {
    POWERS.iter().find(|p| p.0 == power).unwrap().1
}
fn power(word: u32) -> Value {
    s(POWERS.iter().find(|p| p.1 == word).unwrap().0)
}

struct Phone {
    display: Box<Display>,
    board: Board,
    // trusted_ui.rs's State, and what of mod.rs matters here
    consent: Consent,
    heard: Heard,
    /// Display's state word.
    word: u32,
    front: u32,
    sees: u32,
    asleep: bool,
    loaded: bool,
    /// The app in front, and the programs by process (from 1).
    fore: String,
    owners: Vec<String>,
    at: &'static str,
    /// The question to raise next (`Consent::tell`).
    want: Option<(u32, u32)>,
    goes: Option<u32>,
}
impl Phone {
    fn new(pin: bool) -> Phone {
        let mut p = Phone {
            display: Box::new(Display::new()),
            board: Board { now: 1_000_000_000, slow: 0, finger: None, window: [0; 512], pin },
            consent: Consent::default(),
            heard: Heard::default(),
            word: 0,
            front: 0,
            sees: 0,
            asleep: false,
            loaded: !pin,
            fore: String::new(),
            owners: vec!["notes".into(), "music".into()],
            at: "calls",
            want: None,
            goes: None,
        };
        // trusted_ui.rs `boot`, and the first pass with the open apps in front.
        p.call(Message::new(EXECUTE, SCREEN_SYNC, 0));
        p.sync(true);
        p
    }
    fn copy(&self) -> Phone {
        // SAFETY: Display is plain data. It runs without a heap, and what drops in it (a passcode
        // being checked) only wipes its own bytes.
        let display = unsafe {
            let mut b = Box::<Display>::new_uninit();
            std::ptr::copy_nonoverlapping(&*self.display, b.as_mut_ptr(), 1);
            b.assume_init()
        };
        Phone { display, consent: self.consent.clone(), heard: self.heard.clone(), fore: self.fore.clone(), owners: self.owners.clone(), ..*self }
    }
    fn runs(&self, app: &str) -> u32 {
        self.owners.iter().rposition(|o| o == app).map_or(0, |i| i as u32 + 1)
    }

    /// trusted_ui.rs `call`.
    fn call(&mut self, m: Message) -> Message {
        let r = self.display.call(&mut self.board, OPEN_COMPONENT, m);
        self.word = r.value;
        let at = |n: usize| u32::from_le_bytes(r.data[n..n + 4].try_into().unwrap());
        if m.key == SCREEN_SYNC && r.op == OK {
            self.heard.sync(r.arg, at(0));
        }
        if m.key == SCREEN_SYNC && r.op == OK && r.arg & EV_PROMPT_GONE != 0 && at(16) != 0 {
            self.consent.gone(at(16));
            if self.sees == at(16) {
                self.sees = 0;
            }
        }
        r
    }
    /// trusted_ui.rs `ui_heard` and `ui_events`.
    fn ui_heard(&mut self) {
        let (events, answered) = self.heard.take();
        if events & EV_ANSWER != 0 && self.sees == answered {
            self.sees = 0;
        } else if events & EV_ANSWER != 0 {
            self.consent.answered(answered, events & EV_ALLOW != 0);
        }
        self.loaded |= events & EV_OPENED != 0;
    }
    fn sync(&mut self, _ends: bool) {
        let app = (self.front != 0) as u32 * SYNC_APP;
        let mut m = Message::new(EXECUTE, SCREEN_SYNC, app | if self.asleep { SYNC_ASLEEP } else { SYNC_FOCUSED });
        m.tail[..4].copy_from_slice(&self.front.to_le_bytes());
        self.call(m);
        self.ui_heard();
        self.at = "calls";
    }
    fn prompt(&mut self, pid: u32, cap: u32) -> bool {
        let mut m = Message::new(EXECUTE, SCREEN_PROMPT, cap).with_arg(pid);
        m.put_text(b"NOTES");
        self.call(m).op == OK
    }
    /// The rest of a pass: what the next call is.
    fn then(&mut self) {
        self.at = match (self.goes, self.want) {
            (Some(_), _) => "back",
            (_, Some(_)) => "put",
            _ => "sync",
        }
    }
    /// Display's own pass, `ms` later.
    fn tick(&mut self, ms: u64) {
        self.board.now += ms * 1_000_000;
        self.display.tick(&mut self.board);
    }

    fn step(&mut self, step: &Value) {
        let what = step.at(1);
        // (a check that does not end in this step finds no time)
        let ends = matches!(what, Value::Bool(true));
        self.board.slow = if ends || step.at(0).str() == "checked" { 0 } else { 5_000_000 };
        match step.at(0).str() {
            "ask" => {
                let (app, power) = (what.at(0).str(), what.at(1).str());
                let pid = self.runs(app);
                if power == "screen" {
                    // device.rs `sys_screenshot`, then trusted_ui.rs `request_screen_share`
                    let covered = sysui::Mode::from(self.word & SCREEN_MODE) != sysui::Mode::App;
                    if self.fore == app && !self.asleep && !covered && self.word & ST_LOCKED == 0 && self.sees == 0 && !self.consent.busy() && self.prompt(pid, word(power)) {
                        self.sees = pid;
                    }
                } else {
                    // trusted_ui.rs `request_consent`
                    let blocked = self.word & (ST_LOCKED | ST_ENTRY) != 0;
                    self.consent.request(pid, app, Cap(word(power)), self.front == pid, blocked);
                }
            }
            "front" => self.fore = what.str().into(),
            "install" => {
                // manifest.rs `finish_app_change`; the old program was stopped before
                self.consent.forget(what.str());
                self.owners.push(what.str().into());
                if self.fore == what.str() {
                    self.fore.clear();
                }
            }
            "off" => {
                // trusted_ui.rs `screen_off`
                (self.asleep, self.sees) = (true, 0);
                self.call(Message::new(EXECUTE, SCREEN_SYNC, SYNC_ASLEEP));
            }
            "on" => self.asleep = false,
            // trusted_ui.rs `ui_tick` as far as its next call to Display, then `ui_prompt`
            "pass" => {
                self.ui_heard();
                self.front = if self.asleep || self.fore.is_empty() { 0 } else { self.runs(&self.fore) };
                if let Some(pid) = self.consent.prompt.as_ref().map(|p| p.pid).filter(|p| *p != self.front) {
                    self.consent.cancel(pid);
                }
                if self.sees != 0 && self.sees != self.front {
                    self.at = "leave";
                } else {
                    (self.goes, self.want) = self.consent.tell();
                    self.then();
                }
            }
            "leave" => {
                let pid = std::mem::take(&mut self.sees);
                self.call(Message::new(EXECUTE, SCREEN_PROMPT, 0).with_arg(pid));
                (self.goes, self.want) = self.consent.tell();
                self.then();
            }
            "back" => {
                let pid = self.goes.take().unwrap();
                self.call(Message::new(EXECUTE, SCREEN_PROMPT, 0).with_arg(pid));
                self.then();
            }
            "put" => {
                let (pid, cap) = self.want.take().unwrap();
                let shown = self.prompt(pid, cap);
                self.consent.raised(shown);
                self.at = "sync";
            }
            "sync" => self.sync(ends),
            "later" => self.at = "calls",

            // The person, and Display's own time.
            "read" => {
                self.tick(1);
                self.tick(800);
            }
            "tap" => {
                self.board.slow = 5_000_000;
                self.tap(trusted::prompt_rect(if ends { trusted::ALLOW } else { trusted::DENY }));
            }
            "idle" => self.tick(trusted::AUTO_LOCK_NS / 1_000_000 + 1),
            "type" => {
                for key in [1, 2, 3, 4] {
                    self.display.ui.pass.key(key, self.board.now);
                }
                self.tick(1);
                self.tick(500);
                self.tap(trusted::pad_rect(11));
                assert!(self.display.ui.pass.busy(), "a check begins");
            }
            "checked" => self.tick(1),
            other => panic!("what is {other}?"),
        }
        self.board.slow = 0;
    }
    fn tap(&mut self, [x, y, w, h]: [u32; 4]) {
        self.board.finger = Some(((x + w / 2) as i32, (y + h / 2) as i32));
        self.tick(20);
        self.board.finger = None;
        self.tick(80);
    }

    /// The state as the model names it (Shown and Known in ConsentTable.tla).
    fn seen(&self) -> [Value; 2] {
        let mut p = self.copy();
        let q = |pid: u32, cap: u32| t([Value::Int(pid.into()), power(cap)]);
        let up = p.display.ui.prompt.map_or(t([]), |a| q(a.pid, a.cap));
        p.board.slow = 5_000_000;
        let state = p.display.state(&mut p.board);
        // What waits for the next SYNC: a copy of the phone collects it.
        let mut m = Message::new(EXECUTE, SCREEN_SYNC, SYNC_FOCUSED | SYNC_APP);
        m.tail[..4].copy_from_slice(&p.display.ui.prompt.map_or(0, |a| a.pid).to_le_bytes());
        let r = p.display.call(&mut p.board, OPEN_COMPONENT, m);
        let at = |n: usize| i64::from(u32::from_le_bytes(r.data[n..n + 4].try_into().unwrap()));
        let mail = if r.arg & EV_ANSWER != 0 { t([Value::Int(at(0)), Value::Bool(r.arg & EV_ALLOW != 0)]) } else { t([]) };
        let is = |bit: u32| Value::Bool(state & bit != 0);
        let shown = t([up, mail, Value::Int(if r.arg & EV_PROMPT_GONE != 0 { at(16) } else { 0 }), Value::Bool(r.arg & EV_OPENED != 0), is(ST_LOCKED), is(ST_OPENED), is(ST_CHECKING), is(ST_SCREEN_SHARE)]);

        let prompt = self.consent.prompt.as_ref().map(|a| q(a.pid, a.cap.0));
        let asked = {
            // busy without a question here: one is still in Display (or about to be taken back)
            let mut c = self.consent.clone();
            c.prompt = None;
            c.busy() || self.goes.is_some()
        };
        let known = t([s(self.at), prompt.unwrap_or(t([])), Value::Bool(asked), Value::Int(self.sees.into()), Value::Bool(self.loaded)]);
        [shown, known]
    }
    fn kept(&self, app: &str, power: &str) -> Value {
        s(match self.consent.decided(app, Cap(word(power))) {
            None => "?",
            Some(true) => "yes",
            Some(false) => "no",
        })
    }
    fn is(&self, shown: &Value, known: &Value, why: &Value, before: &Option<(usize, Value)>) {
        let [is_shown, is_known] = self.seen();
        let (kept, known) = known.list().split_last().unwrap();
        assert_eq!((is_shown.list(), is_known.list()), (shown.list(), known), "{why:?} after {before:?}");
        for k in kept.list() {
            assert_eq!(self.kept(k.at(0).str(), k.at(1).str()), *k.at(2), "{k:?}: {why:?} after {before:?}");
        }
    }
}

pub fn play(rows: &[Row]) -> usize {
    let first = &rows[0].state[0];
    let new = Phone::new(first.at(4).bool());
    let mut phones: Vec<Option<Phone>> = Vec::with_capacity(rows.len());
    // A phone is a few hundred kilobytes: it goes once the last state after it is reached.
    let mut last = vec![0; rows.len()];
    for (i, row) in rows.iter().enumerate() {
        if let Some((before, _)) = &row.from {
            last[*before] = i;
        }
    }
    let (mut steps, mut kinds) = (0, BTreeSet::new());
    for (i, row) in rows.iter().enumerate() {
        let phone = match &row.from {
            None => new.copy(),
            Some((before, step)) => {
                let mut p = phones[*before].as_ref().unwrap().copy();
                p.step(step);
                if last[*before] == i {
                    phones[*before] = None;
                }
                p
            }
        };
        phone.is(&row.state[0], &row.state[1], &s("here"), &row.from);
        for does in &row.does {
            let [step, shown, known] = does.list() else { panic!("{does:?}") };
            let mut p = phone.copy();
            p.step(step);
            p.is(shown, known, step, &row.from);
            kinds.insert(step.at(0).str().to_owned());
            steps += 1;
        }
        phones.push((last[i] > i).then_some(phone));
    }
    assert!(kinds.len() >= 12, "only {kinds:?}");
    steps
}
