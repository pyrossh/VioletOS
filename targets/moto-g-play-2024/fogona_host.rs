//! The computer's side of USB access for the Moto G Play 2024 (README.md "USB access").
//! Build it with `python3 tools/usb_tools.py fogona-host`.
//!
//! With several phones, `--location 0x04100000` (or FOGONA_LOCATION) chooses one by the number that
//! macOS gives its place; `fogona-host list` shows them.
//!
//! It ends with 0 when done, 1 failed, 2 no phone, 3 several phones, 4 the phone refused; standard
//! error then says what to do on the phone.
use libusb::{number, pause, put, Error, Phone, Place, Usb};
use push::{Fail, Push};
use std::cell::Cell;
use std::ffi::OsString;
use std::process::ExitCode;
use std::time::{Duration, Instant};

#[path = "../../tools/usb/libusb.rs"]
mod libusb;
#[path = "../../tools/usb/push.rs"]
mod push;
#[path = "../../tools/usb/say.rs"]
#[allow(dead_code)]
mod say;

/// What the phone calls itself; an image that erases storage has a name for each session.
const PRODUCT: &str = match option_env!("FOGONA_RESET_PRODUCT") {
    Some(product) => product,
    None => "VioletOS Fogona",
};
const USAGE: &str = "[--location HEX] [list|status|wifi-health|log|all|touch X Y DOWN|power-key DOWN|gpu-fault MODE DELAY|fp ...|screenshot OUT|screenshot-full OUT|bundle-push=NAME[:TITLE] < FILE|data-push=RELPATH < FILE|mic-record|mic-stop|mic-play|reboot-bootloader|reboot]";
const FINGER_USAGE: &str = "[--location HEX] fp [wakeup|enrol|cancel|identify|stop|delete ID|clear|sleep|ids]";

// The worker's requests (usb_rules.rs).
const STATUS: u8 = 0x51;
const LOG: u8 = 0x52;
const WIFI: u8 = 0x57;
const SCREEN: u8 = 0x55;
const TOUCH: u8 = 0x54;
const TEST: u8 = 0x53;
const AUDIO: u8 = 0x4e;
const FINGER: u8 = 0x56;
const BOOTLOADER: u8 = 0x5e;
const RESTART: u8 = 0x5f;

/// What a command needs, as far as that tells why the phone refused it.
#[derive(Clone, Copy, PartialEq)]
enum Ask {
    Any,
    Glass,
    Fingers,
    Key,
    Bench,
}

struct Host<'u> {
    phone: Phone<'u>,
    ask: Cell<Ask>,
    /// How long it waited for a phone that starts, and how long it still will after its first
    /// health check, in ms.
    waited: Cell<u32>,
    more: Cell<u32>,
}
type Done = Result<(), Fail>;

impl Host<'_> {
    /// One of the phone's texts, in parts; also what came before an error.
    fn text(&self, request: u8) -> (Vec<u8>, Result<(), Error>) {
        const PART: usize = 3584;
        let mut text = Vec::new();
        for part in (0..256).step_by(14) {
            let mut data = [0; PART];
            match self.phone.read(request, part, 0, &mut data, 1000) {
                Ok(n) => text.extend(&data[..n]),
                Err(error) => return (text, Err(error)),
            }
            if text.len() < (part as usize / 14 + 1) * PART {
                break;
            }
        }
        (text, Ok(()))
    }
    fn show(&self, request: u8) -> Done {
        let (text, result) = self.text(request);
        put(&text);
        Ok(result?)
    }
    /// Why the phone refused; nothing when it is not USB access (an image from before it, or one
    /// without the audio bench).
    fn why(&self) -> Option<&'static str> {
        let (text, result) = self.text(STATUS);
        result.ok()?;
        let value = |name| value(&text, name);
        let test = value("usb_test_image").unwrap_or(0) != 0;
        Some(match value("usb_access")? {
            2 if !test => say::LOCKED,
            0 if self.ask.get() != Ask::Key => say::OFF,
            0 if value("healthy").unwrap_or(0) != 0 => say::SET_UP,
            0 => say::STARTING,
            _ if self.ask.get() == Ask::Fingers && !test => say::FINGERS,
            _ if self.ask.get() == Ask::Glass && !test && value("usb_private").unwrap_or(0) != 0 => say::PRIVATE,
            _ if self.ask.get() == Ask::Bench => return None,
            _ => say::AGAIN,
        })
    }
    /// A phone that has just started cannot say yet that nobody has set it up (its /data is still
    /// closed) and refuses its first key: wait for its first health check and 10 s more, for at
    /// most a minute. Whether to try again.
    fn wait_for_start(&self) -> bool {
        let (waited, more) = (self.waited.get(), self.more.get());
        if waited >= 60_000 {
            return false;
        }
        let (text, result) = self.text(STATUS);
        let (Some(access), Some(healthy)) = (value(&text, "usb_access"), value(&text, "healthy")) else { return false };
        if result.is_err() || access == 2 || healthy != 0 && more == 0 {
            return false;
        }
        self.more.set(if healthy == 0 { 10_000 } else { more - 500 });
        if waited == 0 {
            eprintln!("Waiting for the phone to start…");
        }
        pause(Duration::from_millis(500));
        self.waited.set(waited + 500);
        true
    }

    /// The file is not there until every row has arrived. An older phone does not know the full
    /// size and answers with half a row: that is never made larger.
    fn screenshot(&self, to: &OsString, full: bool) -> Done {
        let (width, height, step) = if full { (720, 1600, 1) } else { (360, 800, 2) };
        let mut picture = format!("P6\n{width} {height}\n255\n").into_bytes();
        for row in 0..height {
            let mut pixels = vec![0; width * 3];
            let got = self.phone.read(SCREEN, (row * step) as u16, full as u16, &mut pixels, 1000)?;
            if got != pixels.len() {
                let old = if full && got == 1080 { "; phone needs full-resolution screenshot support" } else { "" };
                let command = if full { "screenshot-full" } else { "screenshot" };
                eprintln!("{command} row {}: received {got} bytes, expected {}{old}", row * step, pixels.len());
                return Err(Fail::Told(Error::IO));
            }
            picture.extend(pixels);
        }
        std::fs::write(to, picture).map_err(|error| {
            eprintln!("{}: {error}", to.display());
            Fail::Told(Error::IO)
        })?;
        eprintln!("Saved {width}x{height} screenshot to {}", to.display());
        Ok(())
    }

    /// A bundle or a file from standard input.
    fn push(&mut self, what: &str, is_data: bool) -> Done {
        let Some(to) = (if is_data { push::data(what) } else { push::bundle(what) }) else {
            eprintln!("{}", if is_data { "data-push=RELPATH < FILE (no leading / or ..)" } else { "bundle-push=NAME[:TITLE] < FILE.vbdl" });
            return Err(Fail::Usb(Error::INVALID));
        };
        let key = is_data && what.starts_with('.');
        if key {
            self.ask.set(Ask::Key);
        }
        let bulk = self.phone.claim();
        eprintln!("Sending over {} transfers", if bulk { "bulk" } else { "control" });
        let began = Instant::now();
        let mut push = Push { phone: &self.phone, to, bulk, ends_short: true, look: Duration::from_millis(1), sent: 0 };
        let mut input = std::io::stdin().lock();
        loop {
            let block = push::next_block(&mut input).map_err(|error| {
                eprintln!("standard input: {error}");
                Fail::Told(Error::IO)
            })?;
            if block.is_empty() && push.sent == 0 {
                eprintln!("{}: empty input", if is_data { "data-push" } else { "bundle-push" });
                return Err(Fail::Usb(Error::INVALID));
            }
            while let Err(fail) = push.block(&block) {
                if !(matches!(fail, Fail::Refused) && key && push.sent == 0 && self.wait_for_start()) {
                    if push.sent != 0 {
                        eprintln!();
                    }
                    return Err(fail);
                }
            }
            if block.is_empty() {
                break;
            }
            eprint!("\r{} KiB", push.sent >> 10);
        }
        let (sent, seconds) = (push.sent, began.elapsed().as_secs_f64());
        let speed = format!("({sent} bytes in {seconds:.1} s, {:.2} MB/s)", sent as f64 / seconds.max(1e-9) / 1e6);
        if key {
            println!("Phone publishing code committed.");
        } else if is_data {
            println!("\nSaved /{} {speed}.", push.to);
        } else {
            println!("\nInstalled bundle /apps/{} {speed}.", what.split(':').next().unwrap_or(what));
        }
        Ok(())
    }

    fn finger(&self, words: &[OsString]) -> Done {
        const COMMANDS: [&str; 9] = ["wakeup", "enrol", "cancel", "identify", "stop", "delete", "clear", "sleep", "ids"];
        let name = words[0].to_string_lossy();
        let command = COMMANDS.iter().position(|command| *command == name).map(|at| at as u16 + 1);
        let id = if name == "delete" { words.get(1).and_then(|id| number(id.to_str()?)) } else { Some(0) };
        let (Some(command), Some(id)) = (command, id) else { return usage(FINGER_USAGE) };
        if [2, 6, 7].contains(&command) {
            self.ask.set(Ask::Fingers);
        }
        self.phone.write(FINGER, command, id as u16, &[], 1000)?;
        eprintln!("Sent fp cmd={name} (op={command} arg={id})");
        Ok(())
    }

    /// One command, whose words are all there.
    fn run(&mut self, command: &str, words: &[OsString]) -> Done {
        let n = |at: usize| words.get(at).and_then(|word| number(word.to_str()?)).map(|n| n as u16);
        let sound = |arg, op| {
            self.ask.set(Ask::Bench);
            self.phone.write(AUDIO, arg, op, &[], 1000)
        };
        match (command, words.len()) {
            ("wifi-health", _) => self.show(WIFI)?,
            ("status", _) => {
                let (text, result) = self.text(STATUS);
                put(&text);
                result.map_err(Fail::Usb)?;
                let test = value(&text, "usb_test_image").unwrap_or(0) != 0;
                match value(&text, "usb_access") {
                    Some(0) => eprintln!("{}", say::OFF),
                    None | Some(1) => {}
                    Some(_) if test => {}
                    Some(_) => eprintln!("{}", say::LOCKED),
                }
            }
            ("log", _) => self.show(LOG)?,
            ("all", _) => {
                self.show(STATUS)?;
                let (text, result) = self.text(LOG);
                result?;
                put(b"\n=== Kernel/Loader Log ===\n");
                put(&text);
            }
            ("touch", 3..) => {
                let (Some(x), Some(y), Some(down)) = (n(0), n(1), n(2)) else { return usage(USAGE) };
                self.ask.set(Ask::Glass);
                self.phone.write(TOUCH, x & 0x7fff | ((down != 0) as u16) << 15, y, &[], 1000)?;
                eprintln!("Injected touch ({x}, {y}, down={})", (down != 0) as u8);
            }
            // Test images only (usb_rules.rs): the key down or up; or how the next draw fails
            // (gpu_fault.rs) and when, in tenths of a millisecond.
            ("power-key", 1..) => {
                let Some(down) = n(0) else { return usage(USAGE) };
                self.ask.set(Ask::Bench);
                self.phone.write(TEST, (down != 0) as u16, 0, &[], 1000)?;
            }
            ("gpu-fault", 2..) => {
                let (Some(how), Some(when)) = (n(0), n(1)) else { return usage(USAGE) };
                self.ask.set(Ask::Bench);
                self.phone.write(TEST, (how & 15) << 12 | when & 0xfff, 1, &[], 1000)?;
            }
            ("route-speaker", _) => sound(1, 0x400)?,
            ("route-auto", _) => sound(0, 0x400)?,
            ("mic-record", _) => sound(2, 0x600)?,
            ("mic-stop", _) => sound(0, 0x600)?,
            ("mic-play", _) => sound(0, 0x700)?,
            ("fp", 1..) => self.finger(words)?,
            ("screenshot" | "screenshot-full", 1..) => {
                self.ask.set(Ask::Glass);
                self.screenshot(&words[0], command == "screenshot-full")?;
            }
            ("reboot-bootloader", _) => {
                self.phone.write(BOOTLOADER, 0, 0, &[], 500)?;
                eprintln!("Sent reboot-bootloader (0x5e)");
            }
            ("reboot", _) => {
                self.phone.write(RESTART, 0, 0, &[], 500)?;
                eprintln!("Sent reboot (0x5f)");
            }
            _ => match (command.strip_prefix("bundle-push="), command.strip_prefix("data-push=")) {
                (Some(what), _) => self.push(what, false)?,
                (_, Some(what)) => self.push(what, true)?,
                _ => return usage(USAGE),
            },
        }
        Ok(())
    }
}
fn usage(text: &str) -> Done {
    eprintln!("Usage: fogona-host {text}");
    Err(Fail::Usb(Error::INVALID))
}

/// One value of the status, from the lines before the apps' log.
fn value(text: &[u8], name: &str) -> Option<u32> {
    let text = String::from_utf8_lossy(text);
    let text = text.split("--- open log ---").next()?;
    let line = text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))?;
    number(line.split_whitespace().next()?)
}

/// The one phone, for which it waits half a minute.
fn find(usb: &Usb, wanted: Option<u32>) -> Result<Phone<'_>, u8> {
    for _ in 0..300 {
        let devices = usb.devices();
        let there = devices.phones().map(|device| (device.place(), device));
        let mut found: Vec<(Place, Phone)> = there
            .filter(|(place, _)| wanted.is_none_or(|wanted| place.location == wanted))
            .filter_map(|(place, device)| Some((place, device.open_as(PRODUCT)?)))
            .collect();
        if found.len() > 1 {
            eprintln!("Multiple VioletOS Fogona devices connected; pass --location <hex>:");
            for (place, _) in &found {
                eprintln!("  location=0x{:08x} port={}", place.location, place.port);
            }
            return Err(3);
        }
        if let Some((place, phone)) = found.pop() {
            eprintln!("Connected: 'VioletOS Fogona' (1209:0001, location=0x{:08x}, port={})", place.location, place.port);
            return Ok(phone);
        }
        pause(Duration::from_millis(100));
    }
    match wanted {
        Some(wanted) => eprintln!("Timed out waiting for VioletOS fogona at location=0x{wanted:08x}"),
        None => eprintln!("Timed out waiting for VioletOS fogona (1209:0001)"),
    }
    Err(2)
}
/// Every phone there is.
fn list(usb: &Usb) -> u8 {
    let devices = usb.devices();
    let mut found = 2;
    for device in devices.phones().filter(|device| device.open_as(PRODUCT).is_some()) {
        let Place { location, port } = device.place();
        put(format!("VioletOS Fogona location=0x{location:08x} ({location}) port={port}\n").as_bytes());
        found = 0;
    }
    found
}

fn main() -> ExitCode {
    libusb::end_with_the_reader();
    let mut words: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut wanted = std::env::var("FOGONA_LOCATION").ok().filter(|location| !location.is_empty());
    while let Some(first) = words.first().map(|word| word.to_string_lossy().into_owned()) {
        if first == "--location" && words.len() > 1 {
            wanted = Some(words[1].to_string_lossy().into_owned());
            words.drain(..2);
        } else if let Some(location) = first.strip_prefix("--location=") {
            wanted = Some(location.into());
            words.remove(0);
        } else {
            break;
        }
    }
    let wanted = match wanted.map(|location| number(&location).ok_or(location)).transpose() {
        Ok(wanted) => wanted,
        Err(location) => {
            eprintln!("Not a location: {location}. `fogona-host list` shows them.");
            return ExitCode::from(1);
        }
    };
    let command = if words.is_empty() { "status".into() } else { words.remove(0).to_string_lossy().into_owned() };
    let Ok(usb) = Usb::new() else { return ExitCode::from(1) };
    if command == "list" {
        return ExitCode::from(list(&usb));
    }
    let phone = match find(&usb, wanted) {
        Ok(phone) => phone,
        Err(code) => return ExitCode::from(code),
    };
    let mut host = Host { phone, ask: Cell::new(Ask::Any), waited: Cell::new(0), more: Cell::new(0) };
    let error = match host.run(&command, &words) {
        Ok(()) => return ExitCode::SUCCESS,
        // Nothing refuses `status`: that is a fault of the cable or the phone.
        Err(Fail::Refused) => match host.why() {
            Some(why) => {
                eprintln!("{why}");
                return ExitCode::from(say::REFUSED);
            }
            None => Error::REFUSED,
        },
        Err(Fail::Usb(error) | Fail::Told(error)) => error,
    };
    eprintln!("{command}: {error}");
    ExitCode::from(1)
}
