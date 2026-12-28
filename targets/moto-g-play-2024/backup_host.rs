//! Copies the 500 MiB partition that the read-only backup image shows (backup.rs) to standard
//! output. Build it with `python3 tools/usb_tools.py backup-host OUT`.
use libusb::{pause, put, Error, Phone, Usb};
use std::io::IsTerminal;
use std::process::ExitCode;
use std::time::Duration;

#[path = "../../tools/usb/libusb.rs"]
mod libusb;

const BLOCKS: u32 = 500 * 256;

fn find(usb: &Usb) -> Option<Phone<'_>> {
    (0..300).find_map(|_| {
        let phone = usb.devices().phones().find_map(|device| device.open_as("VioletOS Fogona Backup"));
        if phone.is_none() {
            pause(Duration::from_millis(100));
        }
        phone
    })
}
fn main() -> ExitCode {
    let words: Vec<_> = std::env::args_os().skip(1).collect();
    let restart = words == ["reboot"];
    if !restart && !words.is_empty() {
        eprintln!("usage: backup-host [reboot]");
        return ExitCode::from(2);
    }
    if !restart && std::io::stdout().is_terminal() {
        eprintln!("Redirect stdout to a private backup file.");
        return ExitCode::from(2);
    }
    let Ok(usb) = Usb::new() else { return ExitCode::FAILURE };
    let Some(phone) = find(&usb) else {
        eprintln!("Backup image unavailable");
        return ExitCode::FAILURE;
    };
    if restart {
        return if phone.write(0x5f, 0, 0, &[], 1000).is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    for block in 0..BLOCKS {
        let mut data = [0; 4096];
        let why = match phone.read(0x60, block as u16, (block >> 16) as u16, &mut data, 5000) {
            Ok(4096) if put(&data) => None,
            Ok(4096) => Some("the file could not be written".to_string()),
            Ok(n) => Some(format!("{n} of 4096 bytes came")),
            Err(error @ Error(_)) => Some(error.to_string()),
        };
        if let Some(why) = why {
            eprintln!("Backup stopped at block {block} ({why})");
            return ExitCode::FAILURE;
        }
        if block != 0 && block % 8192 == 0 {
            eprintln!("{} MiB read", block / 256);
        }
    }
    ExitCode::SUCCESS
}
