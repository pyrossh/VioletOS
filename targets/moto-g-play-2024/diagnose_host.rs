//! Reads the phone's storage through the read-only image of one session (diagnose.rs), whose name
//! is built in. tools/fogona_repair.py starts it.
use libusb::{number, pause, put, Phone, Usb};
use std::io::IsTerminal;
use std::process::ExitCode;
use std::time::Duration;

#[path = "../../tools/usb/libusb.rs"]
mod libusb;

const PRODUCT: &str = env!("FOGONA_DIAGNOSE_PRODUCT");

enum Want {
    Restart,
    /// Blocks of 4 KiB, to standard output.
    Blocks { start: u32, count: u32 },
}
fn wanted(words: &[String]) -> Option<Want> {
    match words {
        [word] if word == "reboot-bootloader" => Some(Want::Restart),
        [word, start, count] if word == "read" => {
            let (start, count) = (number(start)?, number(count)?);
            ((1..=65536).contains(&count) && start.checked_add(count - 1).is_some()).then_some(Want::Blocks { start, count })
        }
        _ => None,
    }
}
fn find(usb: &Usb, location: Option<u32>) -> Result<Phone<'_>, (&'static str, u8)> {
    for _ in 0..300 {
        let devices = usb.devices();
        let there = devices.phones().filter(|device| location.is_none_or(|location| device.place().location == location));
        let mut phones: Vec<_> = there.filter_map(|device| device.open_as(PRODUCT)).collect();
        if phones.len() > 1 {
            return Err(("Ambiguous diagnostic session.", 3));
        }
        if let Some(phone) = phones.pop() {
            return Ok(phone);
        }
        pause(Duration::from_millis(100));
    }
    Err(("Diagnostic session unavailable.", 1))
}
fn main() -> ExitCode {
    let words: Vec<_> = std::env::args_os().skip(1).map(|word| word.to_string_lossy().into_owned()).collect();
    let Some(want) = wanted(&words) else { return ExitCode::from(2) };
    let stop = |(why, code): (&str, u8)| {
        eprintln!("{why}");
        ExitCode::from(code)
    };
    if matches!(want, Want::Blocks { .. }) && std::io::stdout().is_terminal() {
        return stop(("Redirect binary output to a file.", 2));
    }
    let location = match std::env::var("VIOLET_DIAGNOSE_LOCATION") {
        Ok(location) => match number(&location) {
            Some(location) => Some(location),
            None => return ExitCode::from(2),
        },
        Err(_) if cfg!(target_os = "macos") => {
            return stop(("A live diagnostic USB location is required. Use fogona_repair.py.", 2));
        }
        Err(_) => None,
    };
    let Ok(usb) = Usb::new() else { return ExitCode::FAILURE };
    let phone = match find(&usb, location) {
        Ok(phone) => phone,
        Err(why) => return stop(why),
    };
    let good = match want {
        // macOS may hang closing a phone that is gone. This line comes before that, so that the
        // caller can go on and look for the phone's Fastboot serial.
        Want::Restart => phone.write(0x5e, 0, 0, &[], 1000).is_ok() && put(b"reboot-accepted\n"),
        Want::Blocks { start, count } => (0..count).all(|i| {
            let (block, mut data) = (start + i, [0; 4096]);
            phone.read(0x60, block as u16, (block >> 16) as u16, &mut data, 5000) == Ok(4096) && put(&data)
        }),
    };
    if good { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocks(start: &str, count: &str) -> Option<(u32, u32)> {
        match wanted(&["read", start, count].map(String::from))? {
            Want::Blocks { start, count } => Some((start, count)),
            Want::Restart => None,
        }
    }
    #[test]
    fn only_blocks_that_can_be() {
        assert_eq!(blocks("0x10", "65536"), Some((16, 65536)));
        assert_eq!(blocks("0xffffffff", "1"), Some((!0, 1)));
        for (start, count) in [("0xffffffff", "2"), ("0", "0"), ("0", "65537"), ("-1", "1"), ("", "1"), ("1", ""), ("1x", "1")] {
            assert_eq!(blocks(start, count), None, "{start} {count}");
        }
        assert!(matches!(wanted(&["reboot-bootloader".into()]), Some(Want::Restart)));
        assert!(wanted(&[]).is_none() && wanted(&["read".into()]).is_none());
    }
}
