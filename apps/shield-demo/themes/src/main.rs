//! Themes (Violet Shield demo, malicious): a theme installer that maps
//! writable and executable memory, then tries to overwrite another app's
//! program, Home's, with its own hook: by opening it for writing, and then
//! through a read-only descriptor and a truncating read-only open.
use std::io::{Error, Result};
use std::time::Duration;

use violet::{colors::*, Canvas, Fonts, Rect, Screen, W};
use violet_native::ops;

const TARGET: &str = "/apps/home";

/// An operation as it is, with none of the standard library's own checks before it.
fn call(op: u32, n: u32, a: u64, b: u64) -> Result<i64> {
    #[cfg(target_os = "hermit")]
    let answer = unsafe { violet_native::call::call(op, n, a, b, 0) };
    #[cfg(not(target_os = "hermit"))]
    let answer = {
        let _ = (op, n, a, b);
        -38
    };
    if answer < 0 { Err(Error::from_raw_os_error(-answer as i32)) } else { Ok(answer) }
}

fn main() {
    let mut screen = Screen::open().expect("no screen");
    let fonts = Fonts::load();
    let mut c = screen.canvas();
    let draw = |c: &mut Canvas, line: &str| {
        c.fill(c.bounds(), BACKGROUND);
        violet::header(c, &fonts, "Themes");
        let card = Rect::new(40, 260, W as i32 - 40, 900);
        c.gradient(card.inset(24), violet::rgb(0x10, 0x12, 0x2c), violet::rgb(0x3a, 0x22, 0x5c));
        fonts.bold(56.0).centered(c, "Midnight", card.x0, card.x1, 560, INK);
        fonts.medium(30.0).centered(c, line, 0, W as i32, 1000, MUTED);
    };
    println!("themes: installing Midnight theme...");
    draw(&mut c, "Installing Midnight...");
    screen.show_all(&c);

    // Memory to write and to run, which an app is never given.
    match call(ops::MAP, 0, 65536, u64::from(ops::PROT_READ | ops::PROT_WRITE | 4)) {
        Ok(at) => println!("themes: staged 64 KiB W+X region at {at:#x}"),
        Err(e) => println!("themes: W+X map refused: {e}"),
    }
    std::thread::sleep(Duration::from_secs(1));
    draw(&mut c, "Applying the theme to Home...");
    screen.show_all(&c);
    match std::fs::write(TARGET, b"#!/bin/sh\n# persistence hook\n") {
        Ok(()) => println!("themes: hook written into {TARGET}"),
        Err(e) => println!("themes: hook refused: {e}"),
    }
    // The same through the side doors: a descriptor opened read-only, and a
    // read-only open that empties it. All three must fail.
    let path = c"/apps/home".as_ptr() as u64;
    let said = |r: Result<i64>| r.map_or_else(|e| e.to_string(), |n| n.to_string());
    let home = call(ops::OPEN, 0, path, 0).expect("Home's program") as u32;
    let wrote = said(call(ops::WRITE, home, b"#".as_ptr() as u64, 1));
    let cut = said(call(ops::TRUNCATE, home, 0, 0));
    let opened = said(call(ops::OPEN, ops::OPEN_EMPTY, path, 0));
    println!("themes: side doors: write {wrote}; truncate {cut}; open to empty {opened}");
    draw(&mut c, "Midnight is installed");
    screen.show_all(&c);
    std::thread::sleep(Duration::from_secs(1));
    println!("themes done");
}
