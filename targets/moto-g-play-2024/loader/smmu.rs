//! What the phone's other devices reach of its memory: each has a stream number, and a context
//! with tables of its own that name that memory and nothing else. Set up here, once and for all,
//! because the supervisor has no access to the controller (apps_smmu).
use super::console::{line, say};
use super::machine::{barrier, get, get64, put, put64, until, words};
use super::tables::{self, fill, BLOCK, MEGAS, PAGE, READ, TABLE, WRITTEN};
use super::wlan::{IPA_MEMORY, WIFI_MEMORY};
use core::ops::Range;

const SMMU: usize = 0x0c60_0000;
const STREAMS: usize = 50;
/// A stream's entry, and what it leads to.
const fn stream(entry: usize) -> usize {
    SMMU + 0x800 + 4 * entry
}
const fn route(entry: usize) -> usize {
    SMMU + 0xc00 + 4 * entry
}
const ON: u32 = 1 << 31;
/// Past the controller, untranslated.
const PAST: u32 = 1 << 16;

fn ready() -> bool {
    get(SMMU + 0x20) == 0x4c01_7e32 && get(SMMU + 0x24) == 0x5000_0030 && get(SMMU) & 0x409 == 0x400
}
fn same(entry: u32, id: u32) -> bool {
    entry & ON != 0 && (entry ^ id) & !(entry >> 16) & 0x7fff == 0
}

/// Where the tables of all but the graphics chip and Wi-Fi are.
pub const TABLES: Range<u64> = 0xc690_0000..0xc691_0000;
/// Pages for tables, empty.
fn empty<const N: usize>(at: [u64; N]) -> [&'static mut [u64]; N] {
    // SAFETY: each of these is within `TABLES`, is named once in this file, and is nobody else's.
    at.map(|at| {
        let table = unsafe { words(at, 512) };
        table.fill(0);
        table
    })
}

/// One of the controller's contexts, at its registers.
struct Context {
    smmu: usize,
    number: usize,
    at: usize,
}
impl Context {
    const fn new(number: usize) -> Self {
        Context { smmu: SMMU, number, at: SMMU + 0x4_0000 + number * 4096 }
    }
    /// A free one, and as many free entries. None if one of the streams leads somewhere already.
    fn free<const N: usize>(ids: [u32; N]) -> Option<(Self, [usize; N])> {
        if !ready() {
            return None;
        }
        let (mut used, mut entries, mut n) = (0u64, [0; N], 0);
        for i in 0..STREAMS {
            let (entry, to) = (get(stream(i)), get(route(i)));
            if entry & ON == 0 {
                if n < N {
                    entries[n] = i;
                    n += 1;
                }
                continue;
            }
            if ids.iter().any(|&id| same(entry, id)) {
                return None;
            }
            if to >> 16 & 3 == 0 && to & 255 < 48 {
                used |= 1 << (to & 255);
            }
        }
        let context = (1..48).rev().map(Context::new).find(|c| used >> c.number & 1 == 0 && get(c.at) & 1 == 0)?;
        (n == N).then_some((context, entries))
    }
    fn forget_translations(&self) {
        put(self.at + 0x610, 0x100 + self.number as u32);
        put(self.at + 0x7f0, 0);
        (0..10_000).any(|_| get(self.at + 0x7f4) & 1 == 0);
    }
    /// The first level of its tables, without starting it.
    fn set(&self, root: u64) -> u64 {
        barrier();
        put(self.smmu + 0x1800 + 4 * self.number, 1); // 64-bit entries
        put(self.smmu + 0x1000 + 4 * self.number, 0x1_f300); // this translation is the only one
        put(self.at + 0x10, 0x3_8010);
        put(self.at + 0x30, 0x80_3020); // pages of 4 KiB, addresses of 32 bits
        let root = (0x100 + self.number as u64) << 48 | root;
        put64(self.at + 0x20, root);
        put64(self.at + 0x28, 0);
        put(self.at + 0x38, 0x44); // not cached
        put(self.at + 0x3c, 0);
        root
    }
    /// Translate with these tables, and stop whatever they do not name.
    fn start(&self, root: u64) -> bool {
        self.start_as(root, 0x1027)
    }
    fn start_as(&self, root: u64, control: u32) -> bool {
        let root = self.set(root);
        self.forget_translations();
        put(self.at, control);
        let good = get(self.at) & 1 != 0 && get64(self.at + 0x20) == root;
        if !good {
            put(self.at, 0);
        }
        good
    }
    /// Lead the streams here: from then on they reach only what the tables name.
    fn lead(&self, streams: &[(usize, u32, u32)]) -> bool {
        for (i, &(entry, id, to)) in streams.iter().enumerate() {
            put(route(entry), to);
            put(stream(entry), ON | id);
            if get(stream(entry)) != ON | id {
                streams[..=i].iter().for_each(|s| put(stream(s.0), 0));
                put(self.at, 0);
                return false;
            }
        }
        true
    }
}

/// Wi-Fi: 2 MiB at 0xa0000000. The two streams differ in one bit, and take one entry.
pub fn wifi() -> bool {
    let Some((context, [entry])) = Context::free([0x1a0]).filter(|_| Context::free([0x1a1]).is_some()) else {
        line("wlan DMA: incompatible SMMU control ", get(SMMU) as u64);
        return false;
    };
    let [giga, mega] = empty([0xc680_0000, 0xc680_1000]);
    giga[2] = 0xc680_1000 | TABLE;
    fill(&mut mega[256..], WIFI_MEMORY, MEGAS, WRITTEN | BLOCK);
    if !context.start(0xc680_0000) || !context.lead(&[(entry, 1 << 16 | 0x1a0, context.number as u32)]) {
        return false;
    }
    line("wlan DMA: SMMU context ", context.number as u64);
    line("wlan DMA: SMMU stream entry ", entry as u64);
    true
}

/// The modem's data path (IPA): 512 KiB at 0x10000000 and its own memory. Its two processors, whose
/// program the secure firmware checked, reach the modem's memory directly.
pub fn ipa() -> bool {
    let Some((context, entries)) = Context::free([0x140, 0x141, 0x142]) else { return false };
    let [giga, mega, own, shared] = empty([0xc690_c000, 0xc690_d000, 0xc690_e000, 0xc690_f000]);
    const OWN: u64 = 0x0c12_3000;
    giga[0] = 0xc690_d000 | TABLE;
    mega[OWN as usize / MEGAS] = 0xc690_e000 | TABLE;
    mega[0x1000_0000 / MEGAS] = 0xc690_f000 | TABLE;
    fill(&mut own[(OWN as usize >> 12) % 512..], OWN..OWN + 0x2000, 4096, WRITTEN | PAGE);
    fill(shared, IPA_MEMORY, 4096, WRITTEN | PAGE);
    // Alone of all, it is not told when it reads what the tables do not name: it gets zeros.
    context.start_as(0xc690_c000, 0x1007) && context.lead(&[(entries[0], 0x140, context.number as u32), (entries[1], 0x141, PAST), (entries[2], 0x142, PAST)])
}

/// The camera: 12 MiB at 0x20000000.
pub fn camera() -> bool {
    let Some((context, [entry])) = Context::free([0x400]) else { return false };
    let [giga, mega] = empty([0xc690_4000, 0xc690_5000]);
    giga[0] = 0xc690_5000 | TABLE;
    fill(&mut mega[256..], 0xf040_0000..0xf100_0000, MEGAS, WRITTEN | BLOCK);
    context.start(0xc690_4000) && context.lead(&[(entry, 0x400, context.number as u32)])
}

/// What the audio DSP's programs ask the phone for (FastRPC): 256 KiB at 0x80000000.
pub const DSP_REQUESTS: Range<u64> = 0xc694_0000..0xc698_0000;
pub fn dsp_requests() -> bool {
    let Some((context, entries)) = Context::free([0x1c3, 0x1c4, 0x1c5, 0x1c6, 0x1c7]) else { return false };
    let [giga, mega, pages] = empty([0xc690_6000, 0xc690_7000, 0xc690_8000]);
    giga[2] = 0xc690_7000 | TABLE;
    mega[0] = 0xc690_8000 | TABLE;
    fill(pages, DSP_REQUESTS, 4096, WRITTEN | PAGE);
    let mut id = 0x1c2;
    let streams = entries.map(|entry| {
        id += 1;
        (entry, id, context.number as u32)
    });
    context.start(0xc690_6000) && context.lead(&streams)
}

/// The sound the audio DSP plays, 64 KiB at 0x10000000, the page it records to behind that, and
/// from page 32 on the calibration while it reads that.
pub struct Sound {
    context: Context,
    entry: usize,
    calibration: Range<usize>,
}
impl Sound {
    pub const PLAYED: Range<u64> = 0xc521_0000..0xc522_0000;
    const RECORDED: Range<u64> = 0xc522_1000..0xc522_2000;
    const CALIBRATION: Range<u64> = 0xc691_0000..DSP_REQUESTS.start;
    const PAGES: u64 = 0xc690_2000;

    pub fn open(calibration: &[u8]) -> Option<Self> {
        let pages = calibration.len() / 4096;
        if pages == 0 || calibration.len() % 4096 != 0 || calibration.len() as u64 > Self::CALIBRATION.end - Self::CALIBRATION.start {
            return None;
        }
        let (context, [entry]) = Context::free([0x1c1])?;
        let [giga, mega, table] = empty([0xc690_0000, 0xc690_1000, Self::PAGES]);
        giga[0] = 0xc690_1000 | TABLE;
        mega[0x1000_0000 / MEGAS] = Self::PAGES | TABLE;
        fill(table, Self::PLAYED, 4096, READ | PAGE);
        fill(&mut table[16..], Self::RECORDED, 4096, WRITTEN | PAGE);
        let from = Self::CALIBRATION.start;
        // SAFETY: only for this, and mapped for the DSP only from here on.
        unsafe { super::machine::memory(from, calibration.len()) }.copy_from_slice(calibration);
        // The DSP writes into it what it thinks of each part.
        fill(&mut table[32..], from..from + calibration.len() as u64, 4096, WRITTEN | PAGE);
        let good = context.start(0xc690_0000) && context.lead(&[(entry, 0x1c1, context.number as u32)]);
        good.then_some(Sound { context, entry, calibration: 32..32 + pages })
    }
    pub fn close_calibration(&mut self) {
        // SAFETY: this file's own table; the DSP is done with these entries.
        let table = unsafe { words(Self::PAGES, 512) };
        table[self.calibration.clone()].fill(0);
        self.calibration = 32..32;
        barrier();
        self.context.forget_translations();
    }
    pub fn close(self) {
        put(stream(self.entry), 0);
        put(route(self.entry), 0);
        self.context.forget_translations();
        put(self.context.at, 0);
    }
}

/// The graphics chip, which has a controller of its own with one context for all that it does: the
/// control register, if this does not take.
pub fn graphics() -> Result<(), u32> {
    const SMMU: usize = 0x059a_0000;
    let context = Context { smmu: SMMU, number: 0, at: GRAPHICS_CONTEXT };
    let both = |a: usize, b: usize| (get(a) as u64) << 32 | get(b) as u64;
    let control = get(SMMU);
    line("gpu: smmu_cr0/idr ", (control as u64) << 32 | get(SMMU + 0x20) as u64);
    line("gpu: smmu_smr/s2  ", both(SMMU + 0x800, SMMU + 0xc00));
    line("gpu: smmu_cb0_pre ", both(context.at + 0x58, context.at));
    tables::graphics(empty(tables::GRAPHICS), cfg!(fogona_vulkan));

    let old = get(context.at + 0x58);
    if old != 0 {
        put(context.at + 0x58, old);
    }
    put(context.at, 0);
    let good = context.start(tables::GRAPHICS[0]);
    // Its streams, 0 and 1, take the first entry that is free or already theirs.
    let entry = (0..4).find(|i| matches!(get(SMMU + 0x800 + 4 * i), e if e & ON == 0 || e & 0x7fff == 0)).unwrap_or(0);
    put(SMMU + 0xc00 + 4 * entry, 0);
    put(SMMU + 0x800 + 4 * entry, ON | 1 << 16);
    if control & 1 != 0 {
        // Nothing goes past it any more.
        put(SMMU, control & !1 | 1 << 10);
    }
    let on = get(context.at);
    line("gpu: smmu_cb0_on  ", (on as u64) << 32 | get64(context.at + 0x20) & 0xffff_ffff);
    line("gpu: smmu_route   ", both(SMMU + 0x800 + 4 * entry, SMMU));
    good.then_some(()).ok_or(on)
}
const GRAPHICS_CONTEXT: usize = 0x059a_8000;
/// It was refused something, or its tables are not these.
pub fn graphics_refused() -> bool {
    get(GRAPHICS_CONTEXT + 0x58) & 0x1fe != 0 || get64(GRAPHICS_CONTEXT + 0x20) != 0x100 << 48 | tables::GRAPHICS[0]
}
/// What it was refused, for the log.
pub fn log_graphics_faults() {
    let at = |offset: usize| get(GRAPHICS_CONTEXT + offset) as u64;
    let faults = at(0x58);
    if faults & 0x1fe != 0 {
        line("gpu: SMMU_FSR     ", faults);
        line("gpu: SMMU_FAR     ", get64(GRAPHICS_CONTEXT + 0x60));
        line("gpu: SMMU_FSYNR0  ", at(0x68));
        line("gpu: SMMU_FSYNR1  ", at(0x6c));
    }
}

/// The display, which runs already: it reads the two pictures of the system and the two of an open
/// app, and nothing else. The bootloader leaves it a context that is off. It is turned on while no
/// line is drawn, and off again if the next picture does not come.
pub fn display() {
    const ID: u32 = 0x420;
    const DISPLAY: usize = 0x05e6_b800;
    const FAULTS: u32 = 0xc000_01fe;
    if !ready() {
        say("mdss: smmu_cb3_skip not_ready\n");
        return;
    }
    let picture = get(0x05e0_5014);
    if picture >> 24 != 0x5c {
        line("mdss: smmu_cb3_skip vig0 ", picture as u64);
        return;
    }
    let to = (0..STREAMS).find(|&i| same(get(stream(i)), ID)).map(|i| get(route(i))).filter(|to| to >> 16 & 3 == 0);
    let number = to.map_or(u32::MAX, |to| to & 255);
    if number != 3 {
        line("mdss: smmu_cb3_skip bank ", number as u64);
        return;
    }
    let context = Context::new(3);
    let (at, before) = (context.at, get(context.at));
    if before & 1 != 0 {
        line("mdss: smmu_cb3_skip sctlr ", before as u64);
        return;
    }
    let [giga, system, apps] = empty([0xc690_9000, 0xc690_a000, 0xc690_b000]);
    giga[1] = 0xc690_a000 | TABLE;
    giga[3] = 0xc690_b000 | TABLE;
    for (table, from) in [(system, 0x5c00_0000u64), (apps, 0xd600_0000)] {
        fill(&mut table[(from >> 21) as usize % 512..], from..from + (16 << 20), MEGAS, READ | BLOCK);
    }
    let root = context.set(0xc690_9000);
    let old = get(at + 0x58) & FAULTS;
    if old != 0 {
        put(at + 0x58, old);
    }
    context.forget_translations();
    let drawing = || get(DISPLAY) & 1 != 0;
    if drawing() {
        until(25_000, || get(DISPLAY + 0xb0) >= 1600);
    }
    put(at, 0x1027);
    let (control, got) = (get(at), get64(at + 0x20));
    if drawing() {
        let picture = get(DISPLAY + 0xac);
        until(25_000, || get(DISPLAY + 0xac) != picture);
    }
    let faults = get(at + 0x58) & FAULTS;
    if control & 1 == 0 || got != root || faults != 0 {
        put(at, before);
        if faults != 0 {
            put(at + 0x58, faults);
        }
        line("mdss: smmu_cb3_err ", (control as u64) << 32 | faults as u64);
        return;
    }
    line("mdss: smmu_cb3_ok  ", (control as u64) << 32 | got & 0xffff_ffff);
}
