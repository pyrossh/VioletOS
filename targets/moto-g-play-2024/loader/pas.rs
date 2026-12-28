//! The secure firmware checks and starts what runs on the other processors (Qualcomm's PAS), and
//! gives memory to them that nobody else reaches afterwards.
use super::console::{line, say};
use super::firmware::{Bundle, Processor};
use super::ipa::{Packed, BASE as IPA_BASE, UNIT as IPA_UNIT};
use super::machine::{barrier, clear, memory, put64, refusal, secure};
use super::wlan::IPA_MEMORY;

const ASK: u32 = 0xc200_0601;
pub const CHECK: u32 = 0x4200_0201;
pub const OPEN: u32 = 0x4200_0202;
pub const START: u32 = 0x4200_0205;
const GIVE: u32 = 0x4200_0c16;

/// Where the secure firmware reads what it is to check: a place for each processor, and one page
/// for who gets which memory.
pub const HEADERS: core::ops::Range<u64> = 0xc5a0_0000..0xc5a0_8000;
const GIFTS: u64 = 0xc5a0_3000;

fn header_of(of: &Processor) -> u64 {
    if of.name == "adsp" {
        0xc5a0_4000
    } else {
        HEADERS.start
    }
}

impl Processor {
    fn say(&self, what: &str, value: u64) {
        say(self.name);
        line(what, value);
    }
    /// Have its header checked, and its memory opened for the rest.
    pub fn prepare(&self, header: &[u8], span: u32) -> bool {
        self.say(": querying PAS ", self.unit as u64);
        let (error, there) = secure(ASK, 1, [CHECK as u64 & 0xffff | 0x0200_0000, 0, 0, 0]);
        if error != 0 || there != 1 {
            self.say(": PAS unavailable ", if error != 0 { error } else { there });
            return false;
        }
        let at = header_of(self);
        // SAFETY: the loader's own page for this.
        unsafe { memory(at, header.len()) }.copy_from_slice(header);
        self.say(": init image ", at);
        if let Some(error) = refusal(secure(CHECK, 0x82, [self.unit as u64, at, 0, 0])) {
            self.say(": init failed ", error);
            return false;
        }
        self.say(": memory setup ", span as u64);
        if let Some(error) = refusal(secure(OPEN, 3, [self.unit as u64, self.base as u64, span as u64, 0])) {
            self.say(": memory setup failed ", error);
            return false;
        }
        true
    }
    /// All of it is in place: check that too, and start it.
    pub fn start(&self, segments: usize) -> bool {
        self.say(": authenticating ", segments as u64);
        let error = refusal(secure(START, 1, [self.unit as u64, 0, 0, 0]));
        match error {
            Some(error) => self.say(": authentication failed ", error),
            None => self.say(": PAS accepted the image ", self.unit as u64),
        }
        error.is_none()
    }
    /// Load what the image has with it: how many segments.
    pub fn load(&'static self, image: &[u8]) -> Option<usize> {
        let Some(bundle) = Bundle::read(self, image) else {
            self.say(": invalid bundle ", image.len() as u64);
            return None;
        };
        if !self.prepare(bundle.header, bundle.span()) {
            return None;
        }
        // SAFETY: opened for this just now.
        bundle.place(unsafe { memory(self.base as u64, bundle.span() as usize) });
        Some(bundle.segments())
    }
}

const PHONE: u64 = 3;
const MODEM: u64 = 15;
/// Give memory to these from now on, and to nobody else.
fn give(from: u64, bytes: u64, to: &[u64]) -> (u64, u64) {
    clear(GIFTS, 512);
    let word = |i: u64, v: u64| put64((GIFTS + 8 * i) as usize, v);
    word(0, from);
    word(1, bytes);
    word(8, PHONE); // whose it is
    to.iter().enumerate().for_each(|(i, who)| word(16 + 3 * i as u64, 6 << 32 | who)); // to read and write
    let more = if to.len() > 1 { 32 } else { 24 };
    word(more, 4); // one owner
    word(more + 1, GIFTS + 128);
    word(more + 2, 24 * to.len() as u64);
    secure(GIVE, 0x1117, [GIFTS, 16, GIFTS + 64, GIFTS + 8 * more])
}
/// The modem's memory: what it keeps on the disk, which Radio reads for it, and 5 MiB of its own.
pub fn give_to_modem() -> bool {
    const FILES: (u64, u64) = (0xc5c0_1000, 0x20_0000);
    const OWN: (u64, u64) = (0xc600_0000, 0x50_0000);
    line("modem: requesting RMTFS memory with stock NAV permissions ", FILES.0);
    let answer = give(FILES.0, FILES.1, &[PHONE, MODEM, 0x2b]);
    line("modem: RMTFS assignment status ", answer.0);
    line("modem: RMTFS assignment result ", answer.1);
    if refusal(answer).is_some() {
        return false;
    }
    // The last time that it can be touched.
    clear(OWN.0, OWN.1 as usize);
    let answer = give(OWN.0, OWN.1, &[MODEM]);
    line("modem: MEMSHARE assignment status ", answer.0);
    line("modem: MEMSHARE assignment result ", answer.1);
    refusal(answer).is_none()
}

/// Start the modem's data path. What Radio is told of it (FgIpaHandoff's loader_diag): that there
/// was firmware, that it runs, how far this came, and the error.
pub fn start_ipa(packed: &[u8]) -> u32 {
    const THERE: u32 = 1 << 1;
    const RUNS: u32 = 1 << 2;
    let failed = |step: u32, error: u64| THERE | step << 4 | (error as u32) << 8;
    let Some(packed) = Packed::read(packed) else {
        line("ipa: missing blob ", packed.len() as u64);
        return failed(1, packed.len() as u64);
    };
    // Its header is checked outside of the memory it is about to get.
    let at = IPA_MEMORY.start;
    unsafe { memory(at, packed.header().len()) }.copy_from_slice(packed.header());
    let ask = |what: &str, call: u32, shape: u64, of: [u64; 4]| {
        let answer = secure(call, shape, of);
        line(what, answer.0 | answer.1 << 32);
        refusal(answer)
    };
    if let Some(error) = ask("ipa: PAS init_image ", CHECK, 0x82, [IPA_UNIT as u64, at, 0, 0]) {
        return failed(2, error);
    }
    if let Some(error) = ask("ipa: PAS mem_setup  ", OPEN, 3, [IPA_UNIT as u64, IPA_BASE as u64, packed.span as u64, 0]) {
        return failed(3, error);
    }
    for (to, bytes, from) in packed.segments() {
        // SAFETY: `read` checked that it is in the memory that is open now.
        let to = unsafe { memory(to as u64, bytes as usize) };
        let from = from.unwrap_or(&[]);
        to[..from.len()].copy_from_slice(from);
        to[from.len()..].fill(0);
    }
    barrier();
    if let Some(error) = ask("ipa: PAS auth_reset ", START, 1, [IPA_UNIT as u64, 0, 0, 0]) {
        return failed(5, error);
    }
    THERE | RUNS | 6 << 4
}
