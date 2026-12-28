//! The computer's side of USB access for the Moto G Pure (README.md): packages, files, the screen,
//! and what its drivers say of themselves. `make build/moto-package`.
//!
//! VIOLET_USB_PORT=BUS-PORT.PORT... chooses one phone when several are attached (moto-debug lists
//! them with VIOLET_USB_PORT=list).
//!
//! It ends with 0 when done, 1 failed, 2 not a command, 4 the phone refused; standard error then
//! says what to do on the phone.
use libusb::{pause, put, word, Error, Phone, Usb};
use push::{Fail, Push};
use std::cell::Cell;
use std::io::Read;
use std::process::ExitCode;
use std::time::{Duration, Instant};

mod display;
#[path = "../../../tools/usb/libusb.rs"]
mod libusb;
mod packages;
#[path = "../../../tools/usb/push.rs"]
mod push;
#[path = "../../../tools/usb/say.rs"]
#[allow(dead_code)]
mod say;

const USAGE: &str = "moto-package status | radio-state | stopwatch | provision-wpa2 | join-wifi | scan-wifi | reboot | reboot-bootloader | bt-state | audio-status | audio=HEX | camera-status | camera=HEX | display-status | camera-shot=FILE.pgm | camera-raw=FILE | open-log | open-run=PATH | open-push=NAME | data-push=RELPATH | bundle-push=NAME[:TITLE] | screenshot[=SCALE] | FILE.vpk | activate-radio SIGNATURE | activate-diagnostics SIGNATURE | diagnostics-status | diagnostics-recovery | confirm-diagnostics GENERATION";

// The worker's requests (process.rs).
const CAMERA_PICTURE: u8 = 0x42;
const CAMERA_STATUS: u8 = 0x43;
const CAMERA: u8 = 0x44;
const DISPLAY_STATUS: u8 = 0x46;
const INSTALL_WINDOW: u8 = 0x47;
const COMMIT: u8 = 0x49;
const FAULT: u8 = 0x4b;
const RUN: u8 = 0x4c;
const APPS_LOG: u8 = 0x4d;
const AUDIO: u8 = 0x4e;
const AUDIO_STATUS: u8 = 0x4f;
const RADIO_STATE: u8 = 0x53;
const WIFI_RESULT: u8 = 0x58;
const STOPWATCH: u8 = 0x64;
const RESTART: u8 = 0x65;
const SCAN: u8 = 0x69;
const NETWORK: u8 = 0x6a;
const NETWORK_KEY: u8 = 0x6b;
const JOIN: u8 = 0x6c;
const BOOTLOADER: u8 = 0x70;
const BLUETOOTH_STATE: u8 = 0x74;

type Done = Result<(), Fail>;
/// It failed, and standard error says so.
fn told(why: &str) -> Fail {
    eprintln!("{why}");
    Fail::Told(Error::IO)
}

struct Host<'u> {
    phone: Phone<'u>,
    /// The request that the phone refused last.
    refused: Cell<u8>,
}
impl Host<'_> {
    fn fail(&self, request: u8, address: u32, error: Error) -> Fail {
        self.refused.set(request);
        if error == Error::REFUSED { Fail::Refused } else { told(&format!("USB request {request:02x} at {address}: {error}")) }
    }
    /// All of `data`, from `address` on.
    fn read(&self, request: u8, address: u32, data: &mut [u8]) -> Done {
        match self.phone.read(request, address as u16, (address >> 16) as u16, data, 3000) {
            Ok(n) if n == data.len() => Ok(()),
            Ok(_) => Err(self.fail(request, address, Error::IO)),
            Err(error) => Err(self.fail(request, address, error)),
        }
    }
    fn write(&self, request: u8, address: u32, data: &[u8]) -> Done {
        self.phone.write(request, address as u16, (address >> 16) as u16, data, 3000).map_err(|error| self.fail(request, address, error))
    }
    /// 64 bytes each, which the worker numbers in the request's index.
    fn pages(&self, request: u8, first: u16, count: u16) -> Result<Vec<u8>, Fail> {
        let mut all = vec![0; count as usize * 64];
        for (i, page) in all.chunks_mut(64).enumerate() {
            self.read(request, (first as u32 + i as u32) << 16, page)?;
        }
        Ok(all)
    }
    /// Display's word of what the cable may do now (its status page, word 451;
    /// runtime/protocol.rs USB_WORD); nothing when the refusal is something else, or the image is
    /// older.
    fn why(&self, key: bool, glass: bool) -> Option<&'static str> {
        let mut page = [0; 64];
        if self.phone.read(DISPLAY_STATUS, 0, 28, &mut page, 3000) != Ok(64) {
            return None;
        }
        let may = word(&page, 12);
        match may & 7 {
            _ if may >> 8 != 0x55_53_42 => None,
            may if may & 1 == 0 => Some(if key { say::SET_UP } else { say::OFF }),
            may if may & 2 == 0 => Some(say::LOCKED),
            may if may & 4 == 0 && glass => Some(say::PRIVATE),
            _ => None,
        }
    }

    /// Radio's progress words 5-15; word 10 is its stage (70-73: rejoining Wi-Fi; 74: gave up,
    /// left for a fresh scan and join).
    fn radio_state(&self) -> Done {
        let mut state = [0; 52];
        self.read(RADIO_STATE, 0, &mut state)?;
        is(&state, b"VRD2", OTHER_FORM)?;
        let words = |from: usize, to: usize| (from..to).map(|i| format!(" {:08x}", word(&state, i * 4))).collect::<String>();
        println!("Radio stage {}; words 5-9{}, 8-9{}, 11-15{}", word(&state, 28), words(1, 4), words(5, 7), words(8, 13));
        Ok(())
    }
    fn stopwatch(&self) -> Done {
        let mut state = [0; 8];
        self.read(STOPWATCH, 0, &mut state)?;
        is(&state, b"VSW1", OTHER_FORM)?;
        println!("Saved stopwatch: {}.{} seconds", word(&state, 4) / 10, word(&state, 4) % 10);
        Ok(())
    }
    /// From standard input: a number for the attempt (4 bytes), the network name's length, the
    /// name (32), its key (32), and the time (4).
    fn network(&self) -> Done {
        let mut record = Vec::with_capacity(74);
        let read = std::io::stdin().lock().take(74).read_to_end(&mut record);
        let good = read.is_ok() && record.len() == 73 && (1..=32).contains(&record[4]) && word(&record, 0) != 0;
        let done = if good {
            let (attempt, name) = (word(&record, 0), 5 + record[4] as usize);
            self.write(NETWORK, attempt, &record[5..name]).and_then(|_| self.write(NETWORK_KEY, attempt, &record[37..73]))
        } else {
            Err(told("provision-wpa2 < RECORD (73 bytes, from moto-relay or moto-wifi-profile)"))
        };
        record.fill(0);
        std::hint::black_box(&record);
        done
    }
    fn join(&self) -> Done {
        let attempt = token();
        self.write(JOIN, attempt, &[])?;
        let wait = std::env::var("MOTO_WIFI_WAIT").ok().and_then(|wait| wait.parse().ok()).unwrap_or(85);
        let until = Instant::now() + Duration::from_secs(wait);
        while Instant::now() < until {
            let mut result = [0; 44];
            self.read(WIFI_RESULT, 0, &mut result)?;
            match (word(&result, 0) == attempt, word(&result, 4)) {
                (false, _) | (true, 0) => pause(Duration::from_millis(250)),
                (true, 1) => {
                    let id = result[8..].split(|&byte| byte == 0).next().unwrap_or(&[]);
                    println!("Moto HTTPS UUID: {}", String::from_utf8_lossy(id));
                    return Ok(());
                }
                (true, step) => return Err(told(&format!("Moto Wi-Fi step failed ({step})"))),
            }
        }
        Err(told("Timed out waiting for the handset Wi-Fi result"))
    }
    /// Radio's Bluetooth words (targets/moto-g-pure/bt.rs), then the first bytes the controller
    /// sent.
    fn bluetooth(&self) -> Done {
        let (page, extra) = (self.pages(BLUETOOTH_STATE, 0, 1)?, self.pages(BLUETOOTH_STATE, 1, 1)?);
        let w = |i: usize| word(&page, i * 4);
        let state = ["off", "starting", "on", "failed"].get(w(1) as usize).unwrap_or(&"?");
        println!("magic {:08x} state {state} error {:08x} address {:04x}{:08x} version {:08x} {:08x}", w(0), w(2), w(13), w(12), w(14), w(15));
        println!("commands {}/{} events {}/{} dropped {}; stp rx {} tx {} bad {}", w(5), w(4), w(7), w(6), w(8), w(9), w(10), w(11));
        let total = word(&extra, 0).min(1024) as usize;
        let bytes = self.pages(BLUETOOTH_STATE, 8, total.div_ceil(64) as u16)?;
        for line in bytes[..total].chunks(32) {
            let line: Vec<_> = line.iter().map(|byte| format!("{byte:02x}")).collect();
            println!("{}", line.join(" "));
        }
        Ok(())
    }
    /// A process's status words, one on a line. An older image has fewer pages, of which it
    /// answers `sure`.
    fn status_words(&self, request: u8, sure: u16) -> Done {
        for page in 0..6 {
            match self.pages(request, page, 1) {
                Ok(words) => (0..16).for_each(|i| println!("{:2} {:08x}", page as usize * 16 + i, word(&words, i * 4))),
                Err(_) if page >= sure => break,
                Err(fail) => return Err(fail),
            }
        }
        Ok(())
    }
    fn ask(&self, request: u8, name: &str, value: &str) -> Done {
        let value = u32::from_str_radix(value.trim_start_matches("0x"), 16).map_err(|_| told(&format!("Not a hexadecimal number: {value}")))?;
        self.write(request, value, &[])?;
        println!("{name} request {value:08x} sent.");
        Ok(())
    }
    /// The camera's 160 x 90 grey picture of a recent frame, or all 64 KiB of its window.
    fn camera(&self, to: &str, picture: bool) -> Done {
        const GREY: usize = 160 * 90;
        let window = self.pages(CAMERA_PICTURE, 0, if picture { GREY.div_ceil(64) as u16 } else { 1024 })?;
        let file = if picture { [b"P5\n160 90\n255\n", &window[..GREY]].concat() } else { window };
        std::fs::write(to, file).map_err(|error| told(&format!("{to}: {error}")))?;
        println!("Wrote {to}");
        Ok(())
    }
    /// The Open Runtime's log: 4 KiB that it writes round and round, after their name and how much
    /// it ever wrote. And how it started, or ended.
    fn log(&self) -> Done {
        let log = self.pages(APPS_LOG, 0, 64).and_then(|ring| {
            is(&ring, b"OLOG", "The Open Runtime has not started.")?;
            let (head, text) = (word(&ring, 4) as usize, &ring[8..]);
            let start = if head > text.len() { head % text.len() } else { 0 };
            put(&[&text[start..], &text[..start]].concat()[..head.min(text.len())]);
            Ok(())
        });
        let mut fault = [0; 56];
        if self.phone.read(FAULT, 0, 0, &mut fault, 3000) == Ok(56) {
            let w = |i: usize| word(&fault, i * 4);
            if fault.starts_with(b"FALT") {
                println!("Open Runtime fault: label {}, words {:08x} {:08x} {:08x} {:08x}", w(1), w(2), w(3), w(4), w(5));
            }
            let started = w(8) == u32::from_le_bytes(*b"OPEN");
            let loader = if started { "OPEN" } else { "refused" };
            eprintln!("Open Runtime setup: stage {}, slots {:#x}, loader {loader}, image {} bytes", w(6), w(7), w(9));
            if !started {
                eprintln!("First reservation in the window: {:#010x}, {:#x} bytes; ramdisk {:#010x}-{:#010x}", w(10), w(11), w(12), w(13));
            }
        }
        log
    }

    /// Something from standard input.
    fn push(&mut self, command: &str, what: &str) -> Done {
        let to = match command {
            "bundle-push" => push::bundle(what),
            "data-push" => push::data(what),
            _ => (1..=31).contains(&what.len()).then(|| what.to_string()),
        };
        let mut input = std::io::stdin().lock();
        let mut next = || push::next_block(&mut input).map_err(|error| told(&format!("standard input: {error}")));
        let mut block = next()?;
        let Some(to) = to.filter(|_| !block.is_empty()) else {
            return Err(told("bundle-push=NAME[:TITLE] | data-push=RELPATH | open-push=NAME < FILE (not empty)"));
        };
        let bulk = self.phone.claim();
        let look = Duration::from_micros(if bulk { 300 } else { 2000 });
        let mut push = Push { phone: &self.phone, to, bulk, ends_short: false, look, sent: 0 };
        loop {
            push.block(&block).inspect_err(|_| {
                self.refused.set(COMMIT);
                if push.sent != 0 {
                    eprintln!();
                }
            })?;
            if block.is_empty() {
                break;
            }
            eprint!("\r{} KiB", push.sent >> 10);
            block = next()?;
        }
        let sent = push.sent;
        match command {
            "bundle-push" => println!("\nInstalled bundle /apps/{} ({sent} bytes) to userdata.", what.split(':').next().unwrap_or(what)),
            "data-push" => println!("\nSaved /{} ({sent} bytes) to /data.", push.to),
            _ => println!("\nInstalled /apps/{what} ({sent} bytes) until the next restart."),
        }
        Ok(())
    }
    fn open(&self, what: &str) -> Done {
        if !(1..=40).contains(&what.len()) {
            return Err(told("open-run=PATH (at most 40 characters)"));
        }
        self.write(RUN, 0, what.as_bytes())?;
        println!("Asked the Open Runtime to start {what}.");
        Ok(())
    }
    /// The screen, made smaller by `scale`, as a picture on standard output. It comes in strips,
    /// through the window that installs use.
    fn screenshot(&self, scale: usize) -> Done {
        const ABOUT: usize = 32;
        let (width, height) = (720 / scale, 1600 / scale);
        let mut picture = Vec::with_capacity(width * height * 3);
        for strip in 0.. {
            let left = width * height * 3 - picture.len();
            if left == 0 {
                break;
            }
            let shot = token();
            self.write(RUN, 0, format!("@shot {strip} {scale} {shot}").as_bytes())?;
            let mut looks = 0;
            let about = loop {
                let about = self.pages(INSTALL_WINDOW, 0, 1)?;
                if about.starts_with(b"SHOT") && word(&about, 4) == shot {
                    break about;
                }
                looks += 1;
                if looks == 2000 {
                    return Err(told("The Open Runtime did not answer the screenshot request"));
                }
                pause(Duration::from_millis(1));
            };
            let bytes = (word(&about, 28) as usize).saturating_mul(width * 2);
            if bytes == 0 || bytes > 65536 - ABOUT || bytes / 2 * 3 > left {
                return Err(told("The Open Runtime answered with a strip of another size"));
            }
            let rest = self.pages(INSTALL_WINDOW, 1, ((ABOUT + bytes).div_ceil(64) - 1) as u16)?;
            for pixel in [about, rest].concat()[ABOUT..][..bytes].chunks(2) {
                let pixel = u16::from_le_bytes([pixel[0], pixel[1]]);
                picture.extend([(pixel >> 11) << 3, (pixel >> 5 & 63) << 2, (pixel & 31) << 3].map(|part| part as u8));
            }
        }
        put(format!("P6\n{width} {height}\n255\n").as_bytes());
        put(&picture);
        Ok(())
    }
    fn plain(&self, request: u8, said: &str) -> Done {
        self.write(request, 0, &[])?;
        println!("{said}");
        Ok(())
    }

    fn run(&mut self, command: &str, value: Option<&str>) -> Done {
        match (command, value) {
            ("status", None) => self.status().map(|_| ()),
            ("radio-state", None) => self.radio_state(),
            ("stopwatch", None) => self.stopwatch(),
            ("provision-wpa2", None) => self.network(),
            ("join-wifi", None) => self.join(),
            ("scan-wifi", None) => self.plain(SCAN, "Scan requested. Read the result with moto-debug."),
            ("reboot", None) => self.plain(RESTART, "Reboot requested. Verify USB reconnect and check the active catalog."),
            ("reboot-bootloader", None) => {
                self.plain(BOOTLOADER, "Fastboot reboot requested. Wait for the bootloader with fastboot devices.")
            }
            ("bt-state", None) => self.bluetooth(),
            ("audio-status", None) => self.status_words(AUDIO_STATUS, 4),
            ("camera-status", None) => self.status_words(CAMERA_STATUS, 6),
            ("audio", Some(value)) => self.ask(AUDIO, "Audio", value),
            ("camera", Some(value)) => self.ask(CAMERA, "Camera", value),
            ("camera-shot", Some(to)) => self.camera(to, true),
            ("camera-raw", Some(to)) => self.camera(to, false),
            ("display-status", None) => self.display(),
            ("open-log", None) => self.log(),
            ("open-run", Some(what)) => self.open(what),
            ("bundle-push" | "data-push" | "open-push", Some(what)) => self.push(command, what),
            ("screenshot", _) => {
                let scale = value.and_then(|scale| scale.parse().ok()).filter(|scale| (1..=8).contains(scale));
                self.screenshot(scale.unwrap_or(2))
            }
            ("diagnostics-status", None) => self.diagnostics(),
            ("diagnostics-recovery", None) => self.last_failure(),
            _ => self.stage(&match value {
                Some(value) => format!("{command}={value}"),
                None => command.into(),
            }),
        }
    }
}
const OTHER_FORM: &str = "The phone's answer has another form (another version of its system?)";
/// The answer begins with its name; otherwise what that means.
fn is(answer: &[u8], name: &[u8; 4], otherwise: &str) -> Done {
    if answer.starts_with(name) { Ok(()) } else { Err(told(otherwise)) }
}
/// A number to know an answer by; never 0.
fn token() -> u32 {
    use std::hash::{BuildHasher, Hasher, RandomState};
    (RandomState::new().build_hasher().finish() as u32 & 0x7fff_ffff).max(1)
}

fn find(usb: &Usb) -> Option<Phone<'_>> {
    let port = std::env::var("VIOLET_USB_PORT").ok().filter(|port| !port.is_empty() && port != "list");
    let devices = usb.devices();
    let there = devices.phones().filter(|device| port.as_ref().is_none_or(|port| device.place().port == *port));
    let mut phones: Vec<_> = there.filter_map(|device| device.open_as("VioletOS Diagnostics")).collect();
    phones.pop().filter(|_| phones.is_empty())
}

fn main() -> ExitCode {
    libusb::end_with_the_reader();
    let words: Vec<String> = std::env::args_os().skip(1).map(|word| word.to_string_lossy().into_owned()).collect();
    let words: Vec<&str> = words.iter().map(|word| &word[..]).collect();
    let (command, value) = match words[..] {
        [first] if first != "--help" => first.split_once('=').map_or((first, None), |(command, value)| (command, Some(value))),
        [command @ ("activate-radio" | "activate-diagnostics" | "confirm-diagnostics"), value] => (command, Some(value)),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let Ok(usb) = Usb::new() else { return ExitCode::from(1) };
    let Some(phone) = find(&usb) else {
        eprintln!("Connect one VioletOS handset with USB diagnostics.");
        return ExitCode::from(1);
    };
    let mut host = Host { phone, refused: Cell::new(0) };
    let done = match (command, words.len()) {
        ("activate-radio", 2) => host.activate(7, words[1]),
        ("activate-diagnostics", 2) => host.activate(21, words[1]),
        ("confirm-diagnostics", 2) => host.confirm(words[1]),
        _ => host.run(command, value),
    };
    match done {
        Ok(()) => return ExitCode::SUCCESS,
        Err(Fail::Refused) => {
            let key = command == "data-push" && value.is_some_and(|to| to.starts_with(".publish-"));
            if let Some(why) = host.why(key, ["screenshot", "display-status"].contains(&command)) {
                eprintln!("{why}");
                return ExitCode::from(say::REFUSED);
            }
            eprintln!("The phone refused USB request {:02x}", host.refused.get());
        }
        Err(Fail::Usb(error)) => eprintln!("{command}: {error}"),
        Err(Fail::Told(_)) => {}
    }
    ExitCode::from(1)
}
