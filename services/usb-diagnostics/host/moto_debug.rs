//! What a Moto G Pure says of itself over USB, as one line of JSON for each phone.
//! `make build/moto-debug`. VIOLET_USB_PORT=list lists where phones are; one of those places in it
//! chooses that phone.
use libusb::{put, word, Phone, Usb};
use std::fmt::{Display, Write};
use std::process::ExitCode;

#[path = "../../../tools/usb/libusb.rs"]
mod libusb;

/// A JSON object. Everything in it is a number, or text that `text` or `hex` made.
struct Object(String);
impl Object {
    fn value(&mut self, name: &str, value: impl Display) {
        let comma = if self.0.is_empty() { '{' } else { ',' };
        let _ = write!(self.0, "{comma}\"{name}\":{value}");
    }
    fn words(&mut self, answer: &[u8], from: usize, names: &[&str]) {
        for (i, name) in names.iter().enumerate() {
            self.value(name, word(answer, from + i * 4));
        }
    }
    fn end(self) -> String {
        self.0 + "}"
    }
}
fn list(all: impl IntoIterator<Item = impl Display>) -> String {
    let all: Vec<_> = all.into_iter().map(|one| one.to_string()).collect();
    format!("[{}]", all.join(","))
}
/// Up to the first zero, with a question mark for all that is not a plain character.
fn text(bytes: &[u8]) -> String {
    let bytes = bytes.split(|&byte| byte == 0).next().unwrap_or(&[]);
    let plain = bytes.iter().map(|&byte| match byte {
        b'"' | b'\\' => format!("\\{}", byte as char),
        b' '..=b'~' => (byte as char).to_string(),
        _ => "?".into(),
    });
    format!("\"{}\"", plain.collect::<String>())
}
fn hex(bytes: &[u8]) -> String {
    format!("\"{}\"", bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>())
}

/// `N` bytes that begin with `magic`.
fn ask<const N: usize>(phone: &Phone, request: u8, page: u16, magic: &[u8]) -> Option<[u8; N]> {
    let mut answer = [0; N];
    (phone.read(request, 0, page, &mut answer, 1000) == Ok(N) && answer.starts_with(magic)).then_some(answer)
}
/// Fourteen words from each of up to ten pages.
fn pages(phone: &Phone, request: u8, magic: &[u8]) -> Vec<u32> {
    let pages = (0..10).map_while(|page| ask::<60>(phone, request, page, magic));
    pages.flat_map(|page| (0..14).map(move |i| word(&page, 4 + i * 4))).collect()
}

fn tell(phone: &Phone) -> Option<String> {
    let first: [u8; 32] = ask(phone, 0x51, 0, b"VDB1")?;
    let mut out = Object(String::new());
    out.words(&first, 4, &["counter_ms", "battery_mv", "wifi_ack_primary", "wifi_ack_secondary", "firmware_check", "probe_status", "probe_ack"]);
    if let Some(runtime) = ask::<60>(phone, 0x52, 0, b"") {
        out.words(&runtime, 0, &["generation", "focus_id", "last_fault_id", "runtime_ready", "disk_ready"]);
        out.value("startup_status", text(&runtime[20..]));
    }
    if let Some(history) = ask::<8>(phone, 0x56, 0, b"VBH1") {
        out.words(&history, 4, &["previous_boot_stage"]);
    }
    loader(phone, &mut out);
    slot(phone, &mut out);
    cores(phone, &mut out);
    let notes = pages(phone, 0x5c, b"VCR");
    if !notes.is_empty() {
        // Sixteen blocks of eight words, core n at n (boot/loader/loader64.S SMP_NOTES).
        out.value("smp_notes", list(notes.iter().take(128).map(|note| format!("\"{note:08x}\""))));
    }
    reservations(&pages(phone, 0x5d, b"VRS"), &mut out);
    radio(phone, &mut out);
    Some(out.end())
}
/// The word size, the exception level the loader began at, the last fault, and the system version
/// that verified boot accepted.
fn loader(phone: &Phone, out: &mut Object) {
    let mut about = [0; 56];
    let Ok(n @ (52 | 56)) = phone.read(0x59, 0, 0, &mut about, 1000) else { return };
    if !about.starts_with(b"VAR1") {
        return;
    }
    let tagged = |at: usize, tag: u32| if word(&about, at) >> 16 == tag { word(&about, at) & 0xffff } else { 0 };
    out.value("word_bits", word(&about, 4));
    out.value("entry_el", tagged(8, 0x454c) & 0xff);
    out.value("last_fault", list((3..9).map(|i| word(&about, i * 4))));
    if n == 56 {
        out.value("verified_boot_version", tagged(52, 0x5642));
    }
    if about[36] != 0 {
        out.value("boot_disk", text(&about[36..52]));
    }
}
/// The mark on the slot it started from (hooks.rs mark_slot).
fn slot(phone: &Phone, out: &mut Object) {
    let Some(mark) = ask::<64>(phone, 0x5a, 0, b"VSL1") else { return };
    let mut about = Object(String::new());
    let running = match word(&mark, 4) {
        0x534c_0001 => "_a",
        0x534c_0002 => "_b",
        other if other >> 16 != 0x534c => "unknown",
        _ => "?",
    };
    about.value("running_slot", text(running.as_bytes()));
    about.words(&mark, 8, &["status", "attempts", "wrote", "slot"]);
    about.value("record_before", hex(&mark[24..56]));
    about.value("slots_after", hex(&mark[56..]));
    out.value("slot_mark", about.end());
}
/// The answers to CPU_ON, which cores came up, and their steps (four bits each: a probe image's
/// larger ones are in `smp_notes`).
fn cores(phone: &Phone, out: &mut Object) {
    let Some(cores) = ask::<60>(phone, 0x5b, 0, b"VCO1") else { return };
    let (up, steps) = (word(&cores, 36), word(&cores, 40));
    let mut about = Object(String::new());
    about.value("cpu_on", list((0..8).map(|n| word(&cores, 4 + 4 * n) as i32)));
    about.value("up", list((0..8).map(|n| up >> n & 1)));
    about.value("mmu", list((8..16).map(|n| up >> n & 1)));
    about.value("step", list((0..8).map(|n| steps >> (4 * n) & 15)));
    about.value("exception", list((0..8).map(|n| u16::from_le_bytes([cores[44 + 2 * n], cores[45 + 2 * n]]))));
    out.value("cores", about.end());
}
/// The live memory reservations: "RSV1", how many, then each one's base, size and name.
fn reservations(words: &[u32], out: &mut Object) {
    let [0x3156_5352, count, all @ ..] = words else { return };
    let each = all.chunks_exact(3).take(*count as usize).take(42);
    let each = each.map(|one| format!("[\"{:08x}\",\"{:08x}\",{}]", one[0], one[1], text(&one[2].to_le_bytes())));
    let mut about = Object(String::new());
    about.value("count", count);
    about.value("list", list(each));
    out.value("reservations", about.end());
}
fn radio(phone: &Phone, out: &mut Object) {
    let mut state = [0; 52];
    let whole = match phone.read(0x53, 0, 0, &mut state, 1000) {
        Ok(20) if state.starts_with(b"VRD1") => false,
        Ok(52) if state.starts_with(b"VRD2") => true,
        _ => return,
    };
    out.words(&state, 4, &["firmware_bytes_staged", "chip_id", "clock_status", "rail_ack"]);
    if !whole {
        return;
    }
    out.words(&state, 20, &["rom_mailbox", "memory_policy", "scan_stage", "scan_result", "beacons_or_responses", "channels_completed", "rf_profile", "radio_cleanup"]);
    if let Some(hardware) = ask::<64>(phone, 0x55, 0, b"VRG1") {
        out.words(&hardware, 4, &[
            "initial_domain_control", "initial_spm_config", "initial_power_ack_a", "initial_power_ack_b", "initial_bus_protection",
            "connectivity_hw_version", "connectivity_fw_version", "wmt_command", "wmt_reply_header", "wmt_reply_status",
            "dma_tx", "dma_control", "dma_device_index", "wlan_event", "wlan_result",
        ]);
    }
    if let Some(name) = (word(&state, 32) == 43).then(|| ask::<37>(phone, 0x54, 0, b"VSN1")).flatten().filter(|name| name[4] <= 32) {
        out.value("first_ssid", text(&name[5..5 + name[4] as usize]));
    }
    // The first answers had no count behind the two regions.
    let mut memory = [0; 40];
    let Ok(n @ (36 | 40)) = phone.read(0x57, 0, 0, &mut memory, 1000) else { return };
    if !memory.starts_with(b"MPU1") {
        return;
    }
    if n == 40 {
        out.words(&memory, 36, &["wifi_memory_checks"]);
    }
    for (region, at) in [("mpu_region_25", 4), ("mpu_region_29", 20)] {
        let mut about = Object(String::new());
        about.words(&memory, at, &["start_page", "end_page", "permissions_low", "permissions_high"]);
        out.value(region, about.end());
    }
}

fn main() -> ExitCode {
    libusb::end_with_the_reader();
    let usb = match Usb::new() {
        Ok(usb) => usb,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let port = std::env::var("VIOLET_USB_PORT").ok().filter(|port| !port.is_empty());
    let (devices, mut found) = (usb.devices(), false);
    for device in devices.phones() {
        let at = device.place().port;
        if port.as_deref() == Some("list") {
            found |= put(format!("{at}\n").as_bytes());
        } else if port.as_ref().is_none_or(|port| *port == at) {
            match device.open() {
                Err(error) => eprintln!("{error}"),
                Ok(phone) if phone.product() != b"VioletOS Diagnostics" => {}
                Ok(phone) => match tell(&phone) {
                    Some(line) => found |= put((line + "\n").as_bytes()),
                    None => eprintln!("Invalid USB status reply"),
                },
            }
        }
    }
    if !found {
        eprintln!("No VioletOS diagnostic device responded.");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json() {
        assert_eq!(text(b"a \"b\" \\ \x07\xffc\0d"), r#""a \"b\" \\ ??c""#);
        let mut out = Object(String::new());
        out.words(&[1, 0, 0, 0, 255, 255, 255, 255], 0, &["a", "b"]);
        out.value("c", list([1, 2]));
        assert_eq!(out.end(), r#"{"a":1,"b":4294967295,"c":[1,2]}"#);
    }
    #[test]
    fn reserved_memory() {
        let mut out = Object(String::new());
        reservations(&[0x3156_5352, 2, 0x4000_0000, 0x1000, u32::from_le_bytes(*b"boot"), 0x5000_0000, 0x20, u32::from_le_bytes(*b"a\"\0z"), 7], &mut out);
        assert_eq!(out.0, r#"{"reservations":{"count":2,"list":[["40000000","00001000","boot"],["50000000","00000020","a\""]]}"#);
    }
}
