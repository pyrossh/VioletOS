//! What a computer on the cable may ask of the running system (README "USB access"). Off is the
//! rule: whatever is not allowed here is refused, and so is everything but finding, checking and
//! restarting the phone until Display has said that USB access is on. Pure: the USB worker
//! (usb_device.rs) asks for every vendor request, the host tests ask too.

/// For TEST IMAGES ONLY (build.py VIOLET_TEST_USB_PROMPTS, refused in a release): a computer may
/// also see and answer the phone's own questions and its passcode pad, with USB access on; and
/// read why a start failed, before Display has said anything. The mark is how tools/ota_bundle.py
/// knows such an image, and does not sign it with the release key.
pub const TEST_IMAGE: bool = cfg!(usb_test_prompts);
const TEST_MARK: &str = "usb_test_mark VIOLETUSBTESTIMAGE\n";

/// Display's word in its status page (runtime/protocol.rs USB_WORD, USB_*). Every bit is a
/// permission, so a blank page or another value allows nothing.
pub const WORD: usize = 451;
pub const TAG: u32 = 0x5553_4200;
/// Turned on, and /data is open.
pub const ON: u32 = 1;
/// Not locked behind a passcode.
pub const UNLOCKED: u32 = 2;
/// No passcode pad and no question on the glass.
pub const CLEAR: u32 = 4;
/// Not set up yet: no passcode, /data open.
pub const SETUP: u32 = 8;
/// The word of the install control page that counts injected touches: the Open Runtime does not
/// take an update agreed to with one (trusted_ui.rs).
pub const TOUCHES: usize = 56;
/// Test images only: the word after it is the power key as held from the cable, and request 0x53
/// is what sets it (index 0), or makes the game's next GPU draw fail (index 1, gpu_fault.rs).
/// Everybody else's runtime does not read it.
pub const KEY: usize = 57;
pub const TEST_KEY: u32 = 0;
pub const TEST_GPU: u32 = 1;

/// Vendor requests to the phone and from it (bmRequestType).
pub const READ: u32 = 0xc0;
pub const WRITE: u32 = 0x40;
// Read: the status, the log, Wi-Fi's counters, the screen, an install's serials.
pub const STATUS: u32 = 0x51;
pub const LOG: u32 = 0x52;
pub const WIFI: u32 = 0x57;
pub const SCREEN: u32 = 0x55;
pub const INSTALLS: u32 = 0x48;
// Write: an install's commit, its data, its next block in bulk; the audio bench, a touch, the
// test images' key, the fingerprint service; and the two restarts.
pub const COMMIT: u32 = 0x49;
pub const DATA: u32 = 0x4a;
pub const BLOCK: u32 = 0x4b;
pub const AUDIO_BENCH: u32 = 0x4e;
pub const TOUCH: u32 = 0x54;
pub const TEST: u32 = 0x53;
pub const FINGER: u32 = 0x56;
pub const BOOTLOADER: u32 = 0x5e;
pub const RESTART: u32 = 0x5f;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Answer {
    Refuse,
    /// The short text below in place of the whole status.
    Health,
    Yes,
}

/// Display has said nothing (it has not started, or the system is stopping).
pub fn silent(word: u32) -> bool {
    word & 0xffff_ff00 != TAG
}
pub fn bits(word: u32) -> u32 {
    if silent(word) { 0 } else { word & 0xff }
}

/// The answer to one vendor request. `test`: in a test image.
pub fn may(kind: u32, request: u32, value: u32, word: u32, test: bool) -> Answer {
    let has = |bit: u32| bits(word) & bit != 0;
    let on = has(ON) && (has(UNLOCKED) || test);
    let glass = on && (has(CLEAR) || test);
    let setup = has(SETUP) && has(UNLOCKED);
    let ok = match (kind, request) {
        (READ, STATUS) => return if on { Answer::Yes } else { Answer::Health },
        (READ, LOG) => on || test && silent(word),
        (READ, WIFI) => on,
        (READ, SCREEN) => glass,
        // The Open Runtime asks again.
        (READ, INSTALLS) | (WRITE, COMMIT | DATA | BLOCK) => on || setup,
        // Holding the keys does the same.
        (WRITE, BOOTLOADER | RESTART) => true,
        (WRITE, AUDIO_BENCH) => on,
        (WRITE, TOUCH) => glass,
        (WRITE, TEST) => on && test,
        // 2, 6 and 7 say whose finger opens the phone.
        (WRITE, FINGER) => match value {
            2 | 6 | 7 => on && test,
            1 | 3..=5 | 8 | 9 => on,
            _ => false,
        },
        _ => false,
    };
    if ok { Answer::Yes } else { Answer::Refuse }
}

// ---- A finger from the cable, as Touch's mailbox has it: 31 there is one, 30 down, then y and x ----

/// A finger held down when it may no longer touch: the same place, lifted.
pub fn lift(sample: u32, word: u32, test: bool) -> Option<u32> {
    (sample >> 30 == 3 && may(WRITE, TOUCH, 0, word, test) != Answer::Yes).then_some(sample & !(1 << 30))
}
/// Whether putting `next` in the mailbox after `last` is a touch of the cable's that the Open
/// Runtime has to hear of: anything sent, and the end of a finger held down, however it ends (a
/// lift, a bus reset, the cable gone).
pub fn touched(last: u32, next: u32, test: bool) -> bool {
    !test && (next >> 31 != 0 || last >> 30 == 3)
}

/// The worker's priority. Woken by the timekeeper it may preempt the services on core 0. Without
/// it the worker polls, and a yield shares the CPU only with threads of the same priority: it
/// keeps the supervisor's.
pub const fn priority(timekeeper: bool, polling: u32) -> u32 {
    if timekeeper { 160 } else { polling }
}

// ---- The control endpoint's transfers ----

/// What the controller answers a command with if it did not carry it out: its status, or that it
/// is still busy.
pub const COMMAND_FAILED: u32 = 0xf << 12 | 1 << 10;
/// The controller's commands (the host tests bring a model).
pub trait Commands {
    /// Give this endpoint a command with its three parameters; the command register afterwards.
    fn command(&mut self, endpoint: u32, command: u32, parameters: [u32; 3]) -> u32;
    /// Give it the time a transfer needs to end.
    fn settle(&mut self);
}
const START_TRANSFER: u32 = 6;
pub const END_TRANSFER: u32 = 8 | 1 << 11;
/// The resource a transfer has, in the answer to its start and in the command that ends it.
pub const fn resource(answer: u32) -> u32 {
    answer >> 16 & 0x7f
}
/// Endpoint 0's two halves, out (0) and in (1). Each has one transfer resource in the controller:
/// a start takes it and answers with its index, completion or an end gives it back, and a start
/// while it is taken is refused.
pub struct Control {
    pub resource: [u32; 2],
    pub active: [bool; 2],
    refused: u32,
}
impl Control {
    pub const NEW: Control = Control { resource: [0; 2], active: [false; 2], refused: 0 };
    pub fn end(&mut self, c: &mut impl Commands, endpoint: usize) {
        if !self.active[endpoint] {
            return;
        }
        // Index 0 is a transfer like any other (out has it). Left running, it keeps its
        // resource, and no request is answered from then on, also after the cable was out.
        c.command(endpoint as u32, END_TRANSFER | self.resource[endpoint] << 16, [0; 3]);
        c.settle();
        self.active[endpoint] = false;
    }
    /// Start the transfer that this block describes.
    pub fn start(&mut self, c: &mut impl Commands, endpoint: usize, block: u64) {
        let answer = c.command(endpoint as u32, START_TRANSFER, [(block >> 32) as u32, block as u32, 0]);
        self.active[endpoint] = answer & COMMAND_FAILED == 0;
        if self.active[endpoint] {
            self.resource[endpoint] = resource(answer);
        }
    }
    /// Asked every half second, after a try to wait for the next request when none is under way
    /// (`idle`): true once four tries in a row were refused. Then only a reset of the controller
    /// brings USB back.
    pub fn stuck(&mut self, idle: bool) -> bool {
        const REFUSALS: u32 = 4;
        if !idle || self.active[0] {
            self.refused = 0;
        } else {
            self.refused += 1;
            if self.refused >= REFUSALS {
                self.refused = 0;
                return true;
            }
        }
        false
    }
}
/// An answer shorter than what was asked ends with a packet that is not full. When its length
/// fills whole packets, an empty one has to follow, or the computer keeps waiting for the rest.
pub fn needs_empty(sent: u32, asked: u32) -> bool {
    sent != 0 && sent < asked && sent & 63 == 0
}

// ---- Text ----

/// A text for the cable. What does not fit is left out.
pub struct Text<'a> {
    out: &'a mut [u8],
    len: usize,
}
impl Text<'_> {
    pub fn new(out: &mut [u8]) -> Text<'_> {
        Text { out, len: 0 }
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn room(&self) -> usize {
        self.out.len() - self.len
    }
    #[inline(never)]
    pub fn byte(&mut self, byte: u8) {
        if let Some(at) = self.out.get_mut(self.len) {
            *at = byte;
            self.len += 1;
        }
    }
    #[inline(never)]
    pub fn str(&mut self, text: &str) {
        for byte in text.bytes() {
            self.byte(byte);
        }
    }
    /// Text of others: what does not print is a point.
    pub fn plain(&mut self, text: impl Iterator<Item = u8>) {
        for byte in text {
            self.byte(if (0x20..0x7f).contains(&byte) { byte } else { b'.' });
        }
    }
    /// Without leading zeros.
    pub fn hex(&mut self, value: u64) {
        self.str("0x");
        for i in (0..(64 - value.leading_zeros()).div_ceil(4).max(1)).rev() {
            self.byte(b"0123456789abcdef"[(value >> (4 * i)) as usize & 15]);
        }
    }
    #[inline(never)]
    pub fn line(&mut self, key: &str, value: u64) {
        self.str(key);
        self.hex(value);
        self.byte(b'\n');
    }
    pub fn decimal(&mut self, value: u64) {
        let mut unit = 1;
        while value / unit >= 10 {
            unit *= 10;
        }
        while unit != 0 {
            self.byte(b'0' + (value / unit % 10) as u8);
            unit /= 10;
        }
    }
    pub fn signed(&mut self, value: i32) {
        if value < 0 {
            self.byte(b'-');
        }
        self.decimal(value.unsigned_abs() as u64);
    }
    /// A number of tenths, with its point.
    pub fn tenths(&mut self, value: i32) {
        if value < 0 {
            self.byte(b'-');
        }
        self.decimal(value.unsigned_abs() as u64 / 10);
        self.byte(b'.');
        self.byte(b'0' + (value.unsigned_abs() % 10) as u8);
    }
}
/// Consecutive words behind one (the first) that is odd while they change, 0 before the first
/// time: only whole.
pub fn whole<const N: usize>(word: impl Fn(usize) -> u32) -> Option<[u32; N]> {
    use core::sync::atomic::{fence, Ordering::Acquire};
    let sequence = word(0);
    fence(Acquire);
    if sequence == 0 || sequence & 1 != 0 {
        return None;
    }
    let values = core::array::from_fn(|i| word(1 + i));
    fence(Acquire);
    (word(0) == sequence).then_some(values)
}
/// `key value` lines, one after the other: nothing is kept on the worker's small stack.
macro_rules! lines {
    ($text:expr, $($key:literal $value:expr),* $(,)?) => { $( $text.line($key, $value as u64); )* };
}
pub(crate) use lines;

pub const TITLE: &str = "=== VioletOS AArch64 (fogona) ===\n";
/// The whole status has these four too. usb_access: 0 off, or not known before /data is open; 1
/// on; 2 on and waiting for the phone to be unlocked.
pub fn access(t: &mut Text, word: u32, healthy: bool) {
    let access = match bits(word) {
        b if b & ON == 0 => 0,
        b if b & UNLOCKED != 0 => 1,
        _ => 2,
    };
    lines!(t,
        "healthy      " healthy,
        "usb_access   " access,
        "usb_private  " (!silent(word) && word & CLEAR == 0),
        "usb_test_image " TEST_IMAGE);
    if TEST_IMAGE {
        t.str(TEST_MARK);
    }
}

/// The status anyone may read: whether the phone works, and what to turn on. No log, no name or
/// number of this phone, no sensor and no address.
#[derive(Clone, Copy, Default)]
pub struct Health<'a> {
    pub word: u32,
    pub healthy: bool,
    pub previous: Option<Previous>,
    pub previous_usb: Option<PreviousUsb>,
    pub mark_attempts: u32,
    pub mark_result: u32,
    pub watchdog_on: u32,
    pub slot_trial: bool,
    pub battery: Option<Battery>,
    /// The big cores and the little ones, in thousandths of a degree.
    pub heat: Option<[i32; 2]>,
    /// A developer's image (gpu_rate_diag): the GPU, if its sensor answered.
    pub gpu_heat: Option<Option<i32>>,
    pub reboot_error: u32,
    pub wire_stage: u32,
    pub tk_ready: bool,
    pub usb_phase: u32,
    pub usb_reset: u32,
    pub usb_connect: u32,
    pub usb_setup: u32,
    pub usb_command_error: u32,
    pub usb_reinit: u64,
    pub started_mask: u32,
    pub generation: u32,
    pub check_line: u32,
    pub check_error: u32,
    pub stop_caller: u64,
    pub last_fault: u32,
    pub open_fault: u32,
    /// All six words of the last fault and of the Open Runtime's: in a test image only, and told
    /// only while Display is silent.
    pub faults: Option<[&'a [u32; 6]; 2]>,
}
/// Of the last start (trace.rs).
#[derive(Clone, Copy, Default)]
pub struct Previous {
    pub epoch: u32,
    pub usb: u32,
    pub stage: u32,
}
#[derive(Clone, Copy, Default)]
pub struct PreviousUsb {
    pub wire: u32,
    pub phase: u32,
    pub reset: u32,
    pub connect: u32,
    pub setup: u32,
    pub command_error: u32,
}
#[derive(Clone, Copy, Default)]
pub struct Battery {
    pub sample: u32,
    pub temperature: u32,
    pub current: u32,
}
impl Health<'_> {
    pub fn write(&self, t: &mut Text) {
        t.str(TITLE);
        if let Some(p) = &self.previous {
            lines!(t, "prev_epoch   " p.epoch, "prev_usb     " p.usb, "prev_stage   " p.stage);
        }
        if let Some(p) = &self.previous_usb {
            lines!(t,
                "prev_wire    " p.wire,
                "prev_usb_phase " p.phase,
                "prev_usb_reset " p.reset,
                "prev_usb_connect " p.connect,
                "prev_usb_setup " p.setup,
                "prev_usb_cmd_error " p.command_error);
        }
        lines!(t,
            "mark_attempts " self.mark_attempts,
            "mark_result " self.mark_result,
            "watchdog_on " self.watchdog_on,
            "slot_trial " self.slot_trial);
        if let Some(b) = &self.battery {
            lines!(t, "battery_sample " b.sample, "battery_temp " b.temperature, "battery_ma   " b.current);
        }
        if let Some([big, little]) = self.heat {
            lines!(t, "tsens_big_mc   " big as u32, "tsens_little_mc " little as u32);
        }
        if let Some(gpu) = self.gpu_heat {
            t.line("tsens_gpu_valid ", gpu.is_some() as u64);
            if let Some(gpu) = gpu {
                t.line("tsens_gpu_mc    ", gpu as u32 as u64);
            }
        }
        lines!(t,
            "reboot_error " self.reboot_error,
            "wire_stage   " self.wire_stage,
            "tk_ready     " self.tk_ready,
            "usb_phase    " self.usb_phase,
            "usb_reset    " self.usb_reset,
            "usb_connect  " self.usb_connect,
            "usb_setup    " self.usb_setup,
            "usb_cmd_error " self.usb_command_error,
            "usb_reinit   " self.usb_reinit,
            "started_mask " self.started_mask,
            "generation   " self.generation,
            "check_line   " self.check_line,
            "check_err    " self.check_error,
            "stop_caller  " self.stop_caller,
            "last_fault0  " self.last_fault,
            "open_fault0  " self.open_fault);
        if let (Some([last, open]), true) = (self.faults, silent(self.word)) {
            for i in 1..6 {
                for (key, words) in [("last_fault", last), ("open_fault", open)] {
                    t.str(key);
                    t.byte(b'0' + i as u8);
                    t.line("  ", words[i] as u64);
                }
            }
        }
        access(t, self.word, self.healthy);
    }
}
