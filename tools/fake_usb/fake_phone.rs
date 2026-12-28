//! A pretend phone in libusb's place, for tools/test_usb_access.py. It answers as the Moto G Play's
//! USB worker does, by the worker's own check (usb_rules.rs), or as the Moto G Pure's where the
//! tool needs it; the tools under test are the real ones.
//!
//!   FAKE_PRODUCT   "VioletOS Fogona" (default) or "VioletOS Diagnostics"
//!   FAKE_STATES    MS:WORD:HEALTHY,...: Display's word (hex) and the health flag from
//!                  each moment on, by the clock that the tool's own waiting moves
//!   FAKE_OLD       an image from before USB access: no such lines, and nothing asked
//!   FAKE_TEST      the status says it is a test image (VIOLET_TEST_USB_PROMPTS)
//!   FAKE_KEY       the phone has a publishing key already
//!   FAKE_SAME_KEY  and it is the one it is given
//!   FAKE_STALL     no status
//!   FAKE_OFF_AT    HEX or HEX:N: USB access goes off with the Nth request of that number
//!   FAKE_HALF      the screen in half its size only, whatever is asked
//!   FAKE_NO_BULK   control writes only
//!   FAKE_LOG       a file with one line for every request, and every block taken
use std::ffi::{c_char, c_int, c_uint, c_void};
use std::io::Write;
use std::ptr::{addr_of, null};
use std::sync::Mutex;

#[allow(dead_code, unused_imports)]
#[path = "../../targets/moto-g-play-2024/usb_rules.rs"]
mod rules;
use rules::{bits, may, Answer, Text, CLEAR, READ, SETUP, TAG, UNLOCKED, WRITE};

const IO: c_int = -1;
const INVALID_PARAMETER: c_int = -2;
const TIMEOUT: c_int = -7;
const PIPE: c_int = -9;

struct Phone {
    now_us: u64,
    /// USB access went off for good.
    off: bool,
    /// How many of the requests that FAKE_OFF_AT names there were.
    seen: usize,
    serial: u32,
    result: u32,
    landed: u32,
    key: Option<bool>,
}
static PHONE: Mutex<Phone> = Mutex::new(Phone { now_us: 0, off: false, seen: 0, serial: 0, result: 0, landed: 0, key: None });

fn env(name: &str) -> Option<String> {
    std::env::var(format!("FAKE_{name}")).ok().filter(|value| !value.is_empty())
}
fn has(name: &str) -> bool {
    env(name).is_some()
}
fn pure() -> bool {
    env("PRODUCT").is_some_and(|product| product == "VioletOS Diagnostics")
}
fn note(line: &str) {
    let file = env("LOG").and_then(|path| std::fs::OpenOptions::new().append(true).create(true).open(path).ok());
    if let Some(mut file) = file {
        let _ = writeln!(file, "{line}");
    }
}
/// The always-open requests of the Moto G Pure (services/usb-diagnostics/gate.rs, which has
/// its own tests); the rest as on the Play.
fn allowed(kind: u32, request: u32, value: u32, word: u32) -> bool {
    let bits = bits(word);
    if has("OLD") {
        return true;
    }
    if !pure() {
        return may(kind, request, value, word, false) != Answer::Refuse;
    }
    match (kind, request) {
        (READ, 0x46 | 0x62 | 0x64 | 0x6d) | (WRITE, 0x65 | 0x6e | 0x70) => true,
        _ if bits & 3 == 3 => request != 0x47 || bits & CLEAR != 0,
        (READ, 0x48) | (WRITE, 0x49..=0x4b) => bits & (SETUP | UNLOCKED) == SETUP | UNLOCKED,
        _ => false,
    }
}

impl Phone {
    /// Display's word and the health flag.
    fn state(&self) -> (u32, bool) {
        let mut now = (0, false);
        for state in env("STATES").iter().flat_map(|states| states.split(',')) {
            let mut parts = state.split(':');
            let mut next = || parts.next().unwrap_or("");
            if next().parse::<u64>().map_or(true, |ms| ms * 1000 > self.now_us) {
                break;
            }
            now = (u32::from_str_radix(next(), 16).unwrap_or(0), next() == "1");
        }
        if self.off { (TAG | UNLOCKED | CLEAR, now.1) } else { now }
    }
    fn goes_off(&mut self, request: u32) {
        let Some(at) = env("OFF_AT") else { return };
        let (which, nth) = at.split_once(':').unwrap_or((&at, "1"));
        if u32::from_str_radix(which, 16) == Ok(request) {
            self.seen += 1;
            self.off |= Ok(self.seen) == nth.parse();
        }
    }
    fn status(&self, word: u32, healthy: bool) -> Vec<u8> {
        let mut out = [0; 4096];
        let mut t = Text::new(&mut out);
        if has("OLD") || may(READ, rules::STATUS, 0, word, false) == Answer::Yes {
            t.str(rules::TITLE);
            if !has("OLD") {
                rules::access(&mut t, word, healthy);
            }
            if has("OLD") || word & CLEAR != 0 {
                t.str("touch_down 0x0\ntouch_xy 0x10\n");
            }
            t.str("open_fault0 0x0\nlast_fault0 0x0\n--- open log ---\nusb_access 0x0\nhome: shown\n");
        } else {
            let battery = Some(rules::Battery { temperature: 0x1e, ..Default::default() });
            rules::Health { word, healthy, battery, ..Default::default() }.write(&mut t);
        }
        let n = t.len();
        let text = String::from_utf8(out[..n].to_vec()).unwrap();
        if has("TEST") { text.replacen("usb_test_image 0x0", "usb_test_image 0x1", 1) } else { text }.into_bytes()
    }
    /// The Open Runtime's rule (runtime/open/sysui.rs usb_install, which has its own tests).
    fn commit(&mut self, word: u32, commit: &[u8]) {
        let number = |at: usize| u32::from_le_bytes(commit[at..at + 4].try_into().unwrap());
        let (offset, bytes) = (number(0), number(4));
        let name = String::from_utf8_lossy(&commit[8..]);
        let name = name.trim_end_matches('\0');
        let (key, on) = (name.starts_with("data/.publish-"), has("OLD") || bits(word) & 3 == 3);
        let there = *self.key.get_or_insert_with(|| has("KEY"));
        let ok = on || key && bits(word) & SETUP != 0 && match (offset, bytes) {
            (65, 0) => true,
            (0, 65) => !there || has("SAME_KEY"),
            _ => false,
        };
        if ok && key && offset == 0 {
            self.key = Some(true);
        }
        self.serial += 1;
        self.result = if ok { 0 } else { 2 };
        note(&format!("{} {name} {offset}+{bytes} of {}", if ok { "taken" } else { "not taken" }, self.landed));
        self.landed = 0;
    }
    fn control(&mut self, kind: u32, request: u32, value: u32, index: u32, data: &mut [u8]) -> c_int {
        let (word, healthy) = self.state();
        let ok = allowed(kind, request, value, word);
        if request != rules::INSTALLS && request != rules::SCREEN {
            note(&format!("{kind:02x} {request:02x} {}", if ok { "yes" } else { "no" }));
        }
        if !ok || request == rules::STATUS && has("STALL") {
            return PIPE;
        }
        self.goes_off(request);
        if kind == READ {
            data.fill(0);
        }
        match (kind, request) {
            (READ, rules::INSTALLS) => {
                for (to, value) in data.chunks_exact_mut(4).zip([self.serial, self.serial, self.result]) {
                    to.copy_from_slice(&value.to_le_bytes());
                }
                return 12;
            }
            (READ, 0x46) if pure() => {
                let word = if has("OLD") { 0 } else { word };
                if index == 28 {
                    data[12..16].copy_from_slice(&word.to_le_bytes());
                }
                // gate.rs status_word: the rest are zeros unless it may see the screen.
                if index == 0 && word & 7 == 7 {
                    data[..4].copy_from_slice(b"VDS1");
                }
            }
            (READ, rules::STATUS | rules::LOG | rules::WIFI) if !pure() => {
                let all = match request {
                    rules::STATUS => self.status(word, healthy),
                    rules::LOG => b"kernel log\n".to_vec(),
                    _ => b"wifi_stage 0x6\n".to_vec(),
                };
                let part = all.get(value as usize * 256..).unwrap_or(&[]);
                let n = part.len().min(data.len());
                data[..n].copy_from_slice(&part[..n]);
                return n as c_int;
            }
            // A pixel says where it is on the glass.
            (READ, rules::SCREEN) if !pure() => {
                let step = if index == 1 && !has("HALF") { 1 } else { 2 };
                let n = data.len().min(720 / step * 3);
                for (x, pixel) in data[..n].chunks_mut(3).enumerate() {
                    let (x, y) = ((x * step) as u32, value);
                    pixel.copy_from_slice(&[x, y, x ^ y].map(|part| part as u8));
                }
                return n as c_int;
            }
            // No audio bench in this image.
            (WRITE, rules::AUDIO_BENCH) => return PIPE,
            (WRITE, rules::DATA) => self.landed += data.len() as u32,
            (WRITE, rules::COMMIT) => {
                // The worker asks again.
                let (late, _) = self.state();
                if allowed(WRITE, rules::COMMIT, 0, late) {
                    self.commit(late, data);
                }
            }
            _ => {}
        }
        data.len() as c_int
    }
}

// ---- libusb ----

#[allow(clashing_extern_declarations)]
#[path = "../usb/libusb.rs"]
mod libusb;
use libusb::{ConfigDescriptor, DeviceDescriptor, EndpointDescriptor, Interface, InterfaceDescriptor};
struct Constant<T>(T);
// SAFETY: nobody writes them.
unsafe impl<T> Sync for Constant<T> {}
/// The one phone: a device and its handle are this address.
static DEVICE: u8 = 0;
static DEVICES: Constant<[*const u8; 2]> = Constant([addr_of!(DEVICE), null()]);
static BULK: Constant<EndpointDescriptor> =
    Constant(EndpointDescriptor { length: 7, kind: 5, address: 1, attributes: 2, packet: 512, others: [0; 3], extra: null(), extra_length: 0 });
const fn setting(endpoints: u8) -> Constant<InterfaceDescriptor> {
    let endpoint = addr_of!(BULK.0);
    Constant(InterfaceDescriptor {
        length: 9, kind: 4, number: 0, setting: 0, endpoints, class: [0xff, 0, 0], name: 0, endpoint, extra: null(), extra_length: 0,
    })
}
const fn configuration(interface: *const Interface) -> Constant<ConfigDescriptor> {
    Constant(ConfigDescriptor {
        length: 9, kind: 2, total: 25, interfaces: 1, value: 1, name: 0, attributes: 0xc0, power: 250, interface, extra: null(), extra_length: 0,
    })
}
static SETTINGS: [Constant<InterfaceDescriptor>; 2] = [setting(0), setting(1)];
static INTERFACES: [Constant<Interface>; 2] =
    [Constant(Interface { settings: addr_of!(SETTINGS[0].0), count: 1 }), Constant(Interface { settings: addr_of!(SETTINGS[1].0), count: 1 })];
static CONFIGURATIONS: [Constant<ConfigDescriptor>; 2] = [configuration(addr_of!(INTERFACES[0].0)), configuration(addr_of!(INTERFACES[1].0))];

/// The tool waits (libusb.rs `pause`).
#[no_mangle]
pub extern "C" fn fake_usleep(us: c_uint) -> c_int {
    PHONE.lock().unwrap().now_us += us as u64;
    0
}
#[no_mangle]
pub unsafe extern "C" fn libusb_control_transfer(
    _: *const u8, kind: u8, request: u8, value: u16, index: u16, data: *mut u8, length: u16, _timeout: c_uint,
) -> c_int {
    let data = if length == 0 { &mut [] } else { std::slice::from_raw_parts_mut(data, length as usize) };
    PHONE.lock().unwrap().control(kind as u32, request as u32, value as u32, index as u32, data)
}
#[no_mangle]
pub unsafe extern "C" fn libusb_bulk_transfer(_: *const u8, _endpoint: u8, _data: *mut u8, n: c_int, sent: *mut c_int, _timeout: c_uint) -> c_int {
    PHONE.lock().unwrap().landed += n as u32;
    *sent = n;
    0
}
#[no_mangle]
pub unsafe extern "C" fn libusb_init(context: *mut *mut c_void) -> c_int {
    *context = std::ptr::null_mut();
    0
}
#[no_mangle]
pub extern "C" fn libusb_exit(_: *mut c_void) {}
#[no_mangle]
pub unsafe extern "C" fn libusb_get_device_list(_: *mut c_void, list: *mut *const *const u8) -> isize {
    *list = DEVICES.0.as_ptr();
    1
}
#[no_mangle]
pub extern "C" fn libusb_free_device_list(_: *const *const u8, _: c_int) {}
#[no_mangle]
pub unsafe extern "C" fn libusb_get_device_descriptor(_: *const u8, out: *mut DeviceDescriptor) -> c_int {
    *out = DeviceDescriptor { vendor: 0x1209, product: 1, product_name: 2, ..Default::default() };
    0
}
#[no_mangle]
pub extern "C" fn libusb_get_bus_number(_: *const u8) -> u8 {
    4
}
#[no_mangle]
pub unsafe extern "C" fn libusb_get_port_numbers(_: *const u8, ports: *mut u8, _: c_int) -> c_int {
    *ports = 1;
    1
}
#[no_mangle]
pub unsafe extern "C" fn libusb_open(device: *const u8, handle: *mut *const u8) -> c_int {
    *handle = device;
    0
}
#[no_mangle]
pub extern "C" fn libusb_close(_: *const u8) {}
#[no_mangle]
pub extern "C" fn libusb_get_device(handle: *const u8) -> *const u8 {
    handle
}
#[no_mangle]
pub unsafe extern "C" fn libusb_get_string_descriptor_ascii(_: *const u8, _: u8, out: *mut u8, room: c_int) -> c_int {
    let name: &[u8] = if pure() { b"VioletOS Diagnostics\0" } else { b"VioletOS Fogona\0" };
    let n = name.len().min(room as usize);
    out.copy_from_nonoverlapping(name.as_ptr(), n);
    name.len() as c_int - 1
}
#[no_mangle]
pub unsafe extern "C" fn libusb_get_configuration(_: *const u8, configuration: *mut c_int) -> c_int {
    *configuration = 1;
    0
}
#[no_mangle]
pub extern "C" fn libusb_set_configuration(_: *const u8, _: c_int) -> c_int {
    0
}
#[no_mangle]
pub unsafe extern "C" fn libusb_get_active_config_descriptor(_: *const u8, out: *mut *const ConfigDescriptor) -> c_int {
    *out = &CONFIGURATIONS[!has("NO_BULK") as usize].0;
    0
}
#[no_mangle]
pub extern "C" fn libusb_free_config_descriptor(_: *const ConfigDescriptor) {}
#[no_mangle]
pub extern "C" fn libusb_claim_interface(_: *const u8, _: c_int) -> c_int {
    0
}
#[no_mangle]
pub extern "C" fn libusb_release_interface(_: *const u8, _: c_int) -> c_int {
    0
}
#[no_mangle]
pub extern "C" fn libusb_error_name(error: c_int) -> *const c_char {
    match error {
        PIPE => c"LIBUSB_ERROR_PIPE",
        TIMEOUT => c"LIBUSB_ERROR_TIMEOUT",
        IO => c"LIBUSB_ERROR_IO",
        INVALID_PARAMETER => c"LIBUSB_ERROR_INVALID_PARAM",
        _ => c"LIBUSB_ERROR",
    }
    .as_ptr()
}
