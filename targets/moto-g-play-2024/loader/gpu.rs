//! The graphics chip (Adreno 610): its power and clocks, the program that Qualcomm signed, what it
//! reaches of memory, its microcode, and then a trial of all that the GPU service will ask of it: a
//! fence, a surface filled and copied, a triangle, and the triangle on the screen. The service goes
//! by what is written down here (`Told`). Every wait has an end, so that a chip that does not work
//! costs its pictures and never the start.
use super::adreno::{self, *};
use super::console::line;
use super::machine::{barrier, change, clear, frequency, get, memory, put, refusal, secure, ticks, until, wait_us, words};
use super::pas::{CHECK, OPEN as OPEN_MEMORY, START as START_PROGRAM};
use super::word::Shared;
use super::{payload, smmu};

/// What went wrong, and a register or a value that shows it.
type Fault = (u32, u32);
type Tried = Result<(), Fault>;

const CHIP: usize = 0x0590_0000;
const CLOCKS: usize = 0x0599_0000;

/// For the GPU service, which reads it in this order.
#[repr(C)]
struct Told {
    magic: Shared<u32>,
    chip: Shared<u32>,
    microcode: Shared<u32>,
    runs: Shared<u32>,
    fence: Shared<u32>,
    ring: Shared<u32>,
    draws_flat: Shared<u32>,
    fill_us: Shared<u32>,
    copy_us: Shared<u32>,
    processor_fill_us: Shared<u32>,
    processor_copy_us: Shared<u32>,
    draws: Shared<u32>,
    draw_us: Shared<u32>,
    /// The triangle in its middle and near its corners.
    pixels: [Shared<u32>; 4],
    error: Shared<u32>,
    detail: Shared<u32>,
}
const TOLD: u64 = 0xf103_f000;
const _: () = assert!(size_of::<Told>() == 19 * 4);
const MAGIC: u32 = 0x4750_5531; // "GPU1"

const KIND: u32 = 0x0601_0001;
const FENCE_VALUE: u32 = 0xcafe_0610;

/// Its memory (tables.rs `graphics`), beside the ring and the microcode.
const FENCE: u32 = READ_TO + 4;
/// Each step writes its number here: the first one here, the others as `Ring::finish` says.
const FIRST_DONE: u32 = READ_TO + 8;
const fn done(step: u32) -> [u32; 2] {
    let at = READ_TO + 8 * step;
    [at, at + 4]
}
const PROGRAMS: [u32; 2] = [0xf104_0000, 0xf104_0080];
const CORNERS: u32 = 0xf104_2000;
const SURFACES: [u32; 2] = [0xf120_0000, 0xf180_0000];
const SCREEN: u32 = 0x5c00_0000;
const WIDTH: u32 = 720;
const HEIGHT: u32 = 1600;
const LAST: u32 = (HEIGHT - 1) << 16 | (WIDTH - 1);
const ROW: u32 = WIDTH * 4 / 64;

fn read(register: u32) -> u32 {
    get(CHIP + 4 * register as usize)
}
fn write(register: u32, v: u32) {
    put(CHIP + 4 * register as usize, v)
}
const STATUS: u32 = 0x210;
const SCRATCH: u32 = 0x883;
const READ_AT: u32 = 0x806;
const WRITE_AT: u32 = 0x807;

/// Bring it up and try it, and write down how that went. Whether it works.
pub fn start() -> bool {
    clear(TOLD, 4096);
    // SAFETY: cells, in a page that is nothing else.
    let told = unsafe { &*(TOLD as *const Told) };
    let outcome = bring_up(told);
    if let Err((error, detail)) = outcome {
        told.error.set(error);
        told.detail.set(detail);
    }
    barrier();
    told.magic.set(MAGIC);
    barrier();
    match outcome {
        Ok(()) => line("gpu: stage1_3_ok  ", 1),
        Err((error, detail)) => {
            line("gpu: FAILED err   ", error as u64);
            line("gpu: FAILED det   ", detail as u64);
        }
    }
    outcome.is_ok()
}

fn bring_up(told: &Told) -> Tried {
    let code = payload::graphics_microcode();
    if !(9..=0x1_0000).contains(&code.len()) {
        return Err((1, code.len() as u32));
    }
    // Its first word is not part of it, and its second one is its version.
    let version = u32::from_le_bytes([code[4], code[5], code[6], code[7]]);
    told.microcode.set(version);
    line("gpu: sqe_ver      ", version as u64);
    power()?;
    signed_program()?;
    smmu::graphics().map_err(|control| (0x401, control))?;

    // Is it there at all?
    const COUNTER: u32 = 0x1_f888;
    let before = read(COUNTER);
    wait_us(15);
    let counted = read(COUNTER).wrapping_sub(before);
    write(SCRATCH, KIND);
    let kept = read(SCRATCH);
    line("gpu: aon_delta    ", counted as u64);
    line("gpu: scratch_id   ", kept as u64);
    if counted == 0 || kept != KIND {
        return Err((0x501, kept));
    }
    told.chip.set(KIND);

    // RBBM_SW_RESET_CMD, then GBIF_HALT and RBBM_GBIF_HALT. The read is what makes each arrive.
    for (register, value, us) in [(0x43, 1, 100), (0x43, 0, 2), (0x3c45, 0, 0), (0x16, 0, 0)] {
        write(register, value);
        read(register);
        if us != 0 {
            wait_us(us);
        }
    }
    SETTINGS.iter().chain(&QUIET).for_each(|&(register, value)| write(register, value));
    clear(MICROCODE as u64, 0x1_0000);
    copy(MICROCODE, &code[4..]);
    clear(RING as u64, 4 * RING_WORDS as usize + 4096);
    adreno::START.iter().for_each(|&(register, value)| write(register, value));

    let mut ring = Ring(0);
    ring.fence(told)?;
    ring.flat(told)?;
    ring.triangle(told)?;
    if cfg!(fogona_turnip_qualify) {
        for trial in &TRIALS {
            if !ring.recorded(trial) {
                smmu::log_graphics_faults();
                told.runs.set(0);
                return Err((0x901, read(STATUS)));
            }
        }
        ring.tell(told);
    }
    if cfg!(fogona_vulkan) {
        games().ok_or((0x902, 0))?;
        clear(TOLD + 256, 44);
        line("vk: games ready  ", 4);
    }
    told.draws.set(1);
    Ok(())
}

/// A clock runs, or is told when to by the hardware.
fn runs(clock: usize) -> bool {
    get(clock) & (1 << 31 | 1 << 1) != 1 << 31
}
/// Turn it on.
fn clock(error: u32, at: usize) -> Tried {
    change(at, 1, 1);
    if until(5000, || runs(at)) {
        Ok(())
    } else {
        Err((error, get(at)))
    }
}
/// The same for those that do not say whether they run.
fn silent_clock(at: usize) {
    change(at, 1, 1);
    wait_us(10);
}
/// The power of a part of it, and where that shows.
fn supply(error: u32, at: usize, shown: usize) -> Tried {
    change(at, 1, 0);
    if until(10_000, || (get(shown) | get(at)) >> 31 != 0) {
        Ok(())
    } else {
        Err((error, get(shown)))
    }
}
/// Which source a clock has, and its divisor.
fn source(error: u32, at: usize, value: u32) -> Tried {
    put(at + 4, value);
    change(at, 1, 1);
    if until(5000, || get(at) & 1 == 0) {
        Ok(())
    } else {
        Err((error, get(at)))
    }
}
/// Its oscillator, at 640 MHz of which it gets the half.
fn oscillator() -> Tried {
    const SPEED: [(usize, u32); 2] = [(4, 0x21), (8, 0x5555)];
    let steady = if get(CLOCKS + 0x1c) >> 16 & 1 != 0 { 1 << 29 } else { 1 << 31 };
    // Steady is not enough: a reset that left it on may have left it at another speed.
    if get(CLOCKS) & steady == 0 || SPEED.iter().any(|&(at, v)| get(CLOCKS + at) != v) {
        for (at, v) in SPEED.into_iter().chain([(0x10, 0x0820_0800), (0x14, 0x0502_2001), (0x18, 0x10), (0x0c, 0x0100_0100)]) {
            put(CLOCKS + at, v);
        }
        change(CLOCKS, 1 << 1, 0);
        change(CLOCKS, 1 << 0, 0);
        put(CLOCKS + 0x28, 0);
        change(CLOCKS, 1 << 2, 1 << 2);
        change(CLOCKS, 1 << 1, 1 << 1);
        wait_us(1);
        put(CLOCKS + 0x28, 1);
        if !until(5000, || get(CLOCKS) & steady != 0) {
            return Err((0x205, get(CLOCKS)));
        }
    }
    change(CLOCKS + 0x0c, 1, 1);
    change(CLOCKS, 1, 1);
    Ok(())
}
fn power() -> Tried {
    // The phone's side first: without it nothing below answers.
    clock(0x101, 0x0143_6004)?;
    change(0x0147_9004, 3 << 15, 3 << 15);
    wait_us(10);
    clock(0x102, 0x0147_1154)?;
    change(0x0147_900c, 1 << 4, 1 << 4);
    until(2000, || runs(0x0143_6040));

    change(CLOCKS + 0x1060, 1, 1);
    change(CLOCKS + 0x1098, 0xff0, 0xff0);
    silent_clock(CLOCKS + 0x1004);
    supply(0x203, CLOCKS + 0x106c, CLOCKS + 0x106c)?;
    if get(CLOCKS + 0x1008) & 1 != 0 {
        put(CLOCKS + 0x1008, 0);
        wait_us(2);
    }
    supply(0x204, CLOCKS + 0x100c, CLOCKS + 0x1508)?;
    oscillator()?;
    source(0x206, CLOCKS + 0x1120, 0x505)?; // 200 MHz for what manages it
    source(0x207, CLOCKS + 0x101c, 0x101)?; // 320 MHz for itself
    [0x1078, 0x107c, 0x108c].into_iter().for_each(|at| silent_clock(CLOCKS + at));
    clock(0x208, CLOCKS + 0x109c)?;
    clock(0x209, CLOCKS + 0x1098)?;
    [0x10a4, 0x1054].into_iter().for_each(|at| silent_clock(CLOCKS + at));
    clock(0x20c, CLOCKS + 0x5000)?;
    // Its way to memory.
    clock(0x103, 0x0143_600c)?;
    silent_clock(0x0143_6018);
    line("gpu: pll0_mode    ", get(CLOCKS) as u64);
    line("gpu: cx/gx gdsc   ", (get(CLOCKS + 0x106c) as u64) << 32 | get(CLOCKS + 0x1508) as u64);
    Ok(())
}

/// Qualcomm's small program that lets it leave the secure world: without that every access to its
/// registers ends the start. Then its translation may be ours.
fn signed_program() -> Tried {
    const UNIT: u64 = 13;
    const HEADER: u64 = 0xc5a0_8000;
    const PLACE: (u64, u64) = (0x5561_5000, 0x2000);
    const TRANSLATION: u32 = 0x4200_0c1b;
    let (header, program) = (payload::graphics_header(), payload::graphics_program());
    if !(1..=0x4000).contains(&header.len()) || !(1..=PLACE.1 as usize).contains(&program.len()) {
        return Err((0x301, (header.len() << 16 | program.len()) as u32));
    }
    let ask = |error: u32, call: u32, shape: u64, of: [u64; 4]| match refusal(secure(call, shape, of)) {
        Some(answer) => Err((error, answer as u32)),
        None => Ok(()),
    };
    // SAFETY: the loader's own page for this.
    unsafe { memory(HEADER, header.len()) }.copy_from_slice(header);
    ask(0x302, CHECK, 0x82, [UNIT, HEADER, 0, 0])?;
    ask(0x303, OPEN_MEMORY, 3, [UNIT, PLACE.0, PLACE.1, 0])?;
    clear(PLACE.0, PLACE.1 as usize);
    copy(PLACE.0 as u32, program);
    ask(0x304, START_PROGRAM, 1, [UNIT, 0, 0, 0])?;
    line("gpu: zap_pas_ok   ", UNIT);
    ask(0x305, TRANSLATION, 4, [0xffff_0000, 0xffff_ffff, 0xffff_ffff, 0xffff_ffff])?;
    line("gpu: smmu_aper_ok ", 0);
    Ok(())
}

fn copy(to: u32, from: &[u8]) {
    // SAFETY: each caller names a part of the chip's memory while the chip does not use it.
    unsafe { memory(to as u64, from.len()) }.copy_from_slice(from);
    barrier();
}

type Setting = (u32, &'static [u32]);
enum Blit {
    Colour([u32; 4]),
    From(u32),
}

/// The ring of commands, and where the next one goes.
struct Ring(u32);
impl Ring {
    fn word(&mut self, v: u32) {
        unsafe { ((RING + 4 * self.0) as usize as *mut u32).write_volatile(v) };
        self.0 = (self.0 + 1) % RING_WORDS;
    }
    fn all(&mut self, of: &[u32]) {
        of.iter().for_each(|&v| self.word(v));
    }
    fn set(&mut self, register: u32, values: &[u32]) {
        self.word(pm4_pkt4(register, values.len() as u32));
        self.all(values);
    }
    fn settings(&mut self, of: &[Setting]) {
        of.iter().for_each(|(register, values)| self.set(*register, values));
    }
    fn ask(&mut self, what: u32, with: &[u32]) {
        self.word(pm4_pkt7(what, with.len() as u32));
        self.all(with);
    }

    /// It may read up to here now.
    fn go(&self) {
        barrier();
        write(WRITE_AT, self.0);
    }
    fn idle(&self) -> bool {
        // The lowest bit is its always-on part's.
        until(100_000, || read(READ_AT) == self.0 && read(STATUS) & !1 == 0)
    }
    fn failed(&self, error: u32) -> Fault {
        let status = read(STATUS);
        smmu::log_graphics_faults();
        (error, status)
    }
    fn go_and_wait(&self, error: u32) -> Tried {
        self.go();
        if self.idle() {
            Ok(())
        } else {
            Err(self.failed(error))
        }
    }
    /// The number at the end of what it is to do now, once all before that is in memory.
    fn stamp(&mut self, at: u32, step: u32) {
        self.ask(EVENT_WRITE, &[0x04, at, 0, step]);
    }
    /// Do all that is in the ring, as this step. How many microseconds it took.
    fn finish(&mut self, step: u32, error: u32) -> Result<u32, Fault> {
        let [drawn, all] = done(step);
        self.ask(EVENT_WRITE, &[0x1d, drawn, 0, step]);
        self.ask(WAIT_FOR_IDLE, &[]);
        self.stamp(all, step);
        let from = ticks();
        self.go();
        if !until(200_000, || get(all as usize) == step) || !self.idle() {
            return Err(self.failed(error));
        }
        Ok(us(ticks() - from))
    }
    fn tell(&self, told: &Told) {
        told.ring.set(read(READ_AT) << 16 | self.0 & 0xffff);
    }

    /// It takes commands, and writes to memory.
    fn fence(&mut self, told: &Told) -> Tried {
        self.all(&IDENTIFY);
        self.go_and_wait(0x601)?;
        self.all(&adreno::OPEN);
        self.go_and_wait(0x602)?;
        self.ask(MEM_WRITE, &[FENCE, 0, FENCE_VALUE]);
        self.ask(WAIT_MEM_WRITES, &[]);
        self.ask(WHERE_AM_I, &[READ_TO, 0]);
        self.stamp(FIRST_DONE, 1);
        self.go();
        if !until(100_000, || get(FIRST_DONE as usize) == 1) || !self.idle() {
            return Err(self.failed(0x603));
        }
        let (fence, at, told_at) = (get(FENCE as usize), read(READ_AT), get(READ_TO as usize));
        told.fence.set(fence);
        told.ring.set(at << 16 | self.0 & 0xffff);
        line("gpu: stage1_fence ", fence as u64);
        line("gpu: rptr/wptr    ", (told_at as u64) << 32 | told.ring.get() as u64);
        if fence != FENCE_VALUE || at != self.0 {
            return Err((0x604, fence));
        }
        told.runs.set(1);
        Ok(())
    }

    fn blit(&mut self, to: u32, what: Blit) {
        let (how, right, bottom) = match what {
            Blit::Colour(_) => (0xf0_3080, WIDTH - 1, HEIGHT - 1),
            Blit::From(_) => (0xf0_3000, (WIDTH - 1) << 8, (HEIGHT - 1) << 8), // in 256ths
        };
        self.set(0x8400, &[how, 0, right, 0, bottom, 0, LAST]); // GRAS_A2D_BLT_CNTL
        self.set(0x8c00, &[how, 0]); // RB_A2D_BLT_CNTL
        self.set(0xacc0, &[0xf180]); // SP_A2D_OUTPUT_INFO
        if let Blit::Colour(of) = what {
            self.set(0x8c2c, &of); // RB_A2D_CLEAR_COLOR_DW0
        }
        self.set(0x8c17, &[0x430, to, 0, ROW]); // RB_A2D_DEST_BUFFER_INFO
        if let Blit::From(from) = what {
            self.set(0xb4c0, &[0x50_0430, HEIGHT << 15 | WIDTH, from, 0, ROW << 9]); // TPL1_A2D_SRC_TEXTURE_INFO
            self.set(0xb4ca, &[0; 3]); // TPL1_A2D_SRC_FLAG_BASE
        }
        self.ask(BLIT, &[3]);
    }
    /// It fills a surface with a colour, and copies it.
    fn flat(&mut self, told: &Told) -> Tried {
        const COLOUR: u32 = 0xff7b_4bc4;
        // The corners and the middle.
        let samples = |of: u32| [0, WIDTH - 1, HEIGHT / 2 * WIDTH + WIDTH / 2, (HEIGHT - 1) * WIDTH, HEIGHT * WIDTH - 1].map(|i| (of + 4 * i) as usize);
        SURFACES.iter().flat_map(|&s| samples(s)).for_each(|at| put(at, 0xdead_beef));
        let wrong = |of: u32| samples(of).map(get).into_iter().find(|&v| v != COLOUR);

        self.all(&PREPARE);
        self.go_and_wait(0x701)?;
        self.blit(SURFACES[0], Blit::Colour([0x7b, 0x4b, 0xc4, 0xff]));
        told.fill_us.set(self.finish(2, 0x702)?);
        if let Some(v) = wrong(SURFACES[0]) {
            line("gpu: fill_bad_px  ", v as u64);
            return Err((0x703, v));
        }
        self.blit(SURFACES[1], Blit::From(SURFACES[0]));
        told.copy_us.set(self.finish(3, 0x704)?);
        self.tell(told);
        if let Some(v) = wrong(SURFACES[1]) {
            line("gpu: blit_bad_px  ", v as u64);
            return Err((0x705, v));
        }
        told.draws_flat.set(1);

        // The processor does the same, to compare.
        // SAFETY: the chip is idle, and the two do not overlap.
        let [first, second] = SURFACES.map(|s| unsafe { words(s as u64, (WIDTH * HEIGHT / 2) as usize) });
        let start = ticks();
        first.fill((COLOUR as u64) << 32 | COLOUR as u64);
        barrier();
        let filled = ticks();
        second.copy_from_slice(first);
        barrier();
        told.processor_fill_us.set(us(filled - start));
        told.processor_copy_us.set(us(ticks() - filled));
        let both = |a: &Shared<u32>, b: &Shared<u32>| (a.get() as u64) << 32 | b.get() as u64;
        line("gpu: fill_us(g/c) ", both(&told.fill_us, &told.processor_fill_us));
        line("gpu: blit_us(g/c) ", both(&told.copy_us, &told.processor_copy_us));
        Ok(())
    }

    /// It runs programs: a triangle of three colours, first in a surface and then on the screen.
    fn triangle(&mut self, told: &Told) -> Tried {
        clear(PROGRAMS[0] as u64, 256);
        for (to, of) in [(PROGRAMS[0], &AT_CORNERS[..]), (PROGRAMS[1], &AT_PIXELS), (CORNERS, &TRIANGLE)] {
            of.iter().enumerate().for_each(|(i, &v)| put(to as usize + 4 * i, v));
        }
        self.blit(SURFACES[0], Blit::Colour([0x14, 0x15, 0x1a, 0xff]));
        self.finish(4, 0x801)?;

        self.ask(SET_MARKER, &[1]); // what follows is drawn straight to memory
        self.ask(WAIT_FOR_IDLE, &[]);
        self.set(0xbb08, &[0xf_ffff]); // SP_UPDATE_CNTL
        self.ask(WAIT_FOR_IDLE, &[]);
        self.set(0x8e07, &[0x100_0001]); // RB_CCU_CNTL
        self.ask(SET_DRAW_STATE, &[1 << 18, 0, 0]);
        (0..3).for_each(|kind| self.ask(SET_AMBLE, &[0, 0, kind << 20]));
        self.ask(SKIP_IB2_ENABLE_GLOBAL, &[0]);
        self.ask(SKIP_IB2_ENABLE_LOCAL, &[1]);
        self.ask(SET_VISIBILITY_OVERRIDE, &[1]);
        self.settings(&FIXED);
        self.ask(WAIT_FOR_IDLE, &[]);
        self.settings(&UNUSED);
        self.settings(&SHADERS);
        self.ask(LOAD_STATE6_GEOM, &[0x62_0000, PROGRAMS[0], 0]);
        self.ask(LOAD_STATE6_FRAG, &[0x72_0000, PROGRAMS[1], 0]);
        self.settings(&FETCH);
        (1..32).for_each(|i| self.set(0xa010 + 4 * i, &[0; 4])); // the other VFD_VERTEX_BUFFERs
        self.settings(&RASTER);
        self.ask(DRAW_INDX_OFFSET, &[0x84, 1, 3]); // a list of triangles, once, three corners
        told.draw_us.set(self.finish(5, 0x802).inspect_err(|_| {
            line("gpu: 3d_int0      ", read(0x201) as u64);
            line("gpu: 3d_rp/wp     ", (read(READ_AT) as u64) << 16 | self.0 as u64 & 0xffff);
        })?);
        self.tell(told);

        let at = |x: u32, y: u32| get((SURFACES[0] + 4 * (y * WIDTH + x)) as usize);
        let around = at(10, 10);
        let pixels = [(360, 1000), (360, 260), (120, 1340), (600, 1340)].map(|(x, y)| at(x, y));
        let [middle, red, green, blue] = pixels;
        told.pixels.iter().zip(pixels).for_each(|(to, v)| to.set(v));
        line("gpu: 3d_us/bg     ", (told.draw_us.get() as u64) << 32 | around as u64);
        line("gpu: 3d_c/m800    ", (middle as u64) << 32 | at(360, 800) as u64);
        line("gpu: 3d_r/g       ", (red as u64) << 32 | green as u64);
        line("gpu: 3d_b         ", blue as u64);

        self.ask(SET_MARKER, &[12]);
        self.ask(WAIT_FOR_IDLE, &[]);
        self.blit(SCREEN, Blit::From(SURFACES[0]));
        // Whether the pixels are right says more than whether this one was in time.
        let _ = self.finish(6, 0);
        self.tell(told);

        // Of a pixel: how much it has of each colour.
        let parts = |v: u32| v.to_be_bytes();
        let [alpha, mixed @ ..] = parts(middle);
        let mostly = |v: u32, which: usize| parts(v)[1..].iter().enumerate().all(|(i, &c)| if i == which { c > 180 } else { c < 60 });
        let good = around == 0xff14_151a && alpha == 0xff && mixed.iter().all(|c| (0x35..=0x75).contains(c)) && mostly(red, 0) && mostly(green, 1) && mostly(blue, 2);
        if good {
            Ok(())
        } else {
            Err((0x803, middle))
        }
    }

    /// Commands that Mesa's driver recorded elsewhere, once each before anything else runs.
    fn recorded(&mut self, of: &Trial) -> bool {
        const MEMORY: (u32, usize) = (0xf2c0_0000, 0x2_4000);
        const PROGRAM: (u32, usize) = (0xf110_0000, 0x2_0000);
        let empty = || [PROGRAM, MEMORY].into_iter().for_each(|(at, bytes)| clear(at as u64, bytes));
        let image = (of.image)();
        if !self.idle() || smmu::graphics_refused() || image.len() != of.bytes {
            return false;
        }
        empty();
        let there = |at: u32| [PROGRAM, MEMORY].iter().any(|&(from, bytes)| at.wrapping_sub(from) < bytes as u32);
        if place(image, |at| there(at).then_some(at)).is_none() {
            return false;
        }
        let (result, all) = (MEMORY.0 + of.result, done(6)[1]);
        put(result as usize, 0xdead_beef);
        put(all as usize, 0);
        line("vk: dispatch     ", of.step as u64);
        self.ask(EVENT_WRITE, &[0x31]);
        self.ask(WAIT_FOR_IDLE, &[]);
        self.ask(INDIRECT_BUFFER, &[MEMORY.0 + of.commands.0, 0, of.commands.1]);
        self.ask(WAIT_FOR_IDLE, &[]);
        self.stamp(all, of.step);
        self.go();
        if !until(350_000, || get(all as usize) == of.step) || !self.idle() || smmu::graphics_refused() {
            return false;
        }
        let mut good = true;
        for &(i, wanted) in of.wanted {
            let v = get((result + 4 * i) as usize);
            line(of.what, (i as u64) << 32 | v as u64);
            good &= v == wanted;
        }
        empty();
        line("vk: passed       ", if good { of.step as u64 } else { 0 });
        good
    }
}

fn us(ticks: u64) -> u32 {
    (ticks * 1_000_000 / frequency()) as u32
}

/// Pairs of an address and what goes there. None if one of them does not belong there, or was
/// not kept.
fn place(image: &[u8], whereto: impl Fn(u32) -> Option<u32>) -> Option<()> {
    for pair in image.chunks_exact(8) {
        let [at, v] = [0, 4].map(|i| u32::from_le_bytes([pair[i], pair[i + 1], pair[i + 2], pair[i + 3]]));
        let at = whereto(at).filter(|_| at % 4 == 0)? as usize;
        put(at, v);
        if get(at) != v {
            return None;
        }
    }
    Some(())
}

struct Trial {
    image: fn() -> &'static [u8],
    bytes: usize,
    step: u32,
    /// Where its commands are, and how many words, and where its result goes.
    commands: (u32, u32),
    result: u32,
    what: &'static str,
    wanted: &'static [(u32, u32)],
}
const TRIALS: [Trial; 2] = [
    Trial { image: payload::recorded_sum, bytes: 6984, step: 7, commands: (0x1_4000, 692 / 4), result: 0xc000, what: "vk: compute      ", wanted: &[(0, 0xff33_66cc)] },
    Trial {
        image: payload::recorded_triangle,
        bytes: 11856,
        step: 8,
        commands: (0x1_8000, 992 / 4),
        result: 0x1_4000,
        what: "vk: rgba         ",
        wanted: &[(2 + 2 * 64, 0xff00_0000), (62 + 62 * 64, 0xff00_0000), (20 + 20 * 64, 0xff00_00ff), (44 + 20 * 64, 0xff00_ff00), (32 + 40 * 64, 0xffff_0000)],
    },
];

/// The four games' programs, which nobody writes afterwards, and what the memory of each begins
/// with: starting one again copies nothing of another's.
fn games() -> Option<()> {
    const PART: u32 = 0x2_0000;
    for (i, (game, bytes)) in (0..).zip([(payload::neon(), 24744), (payload::prism(), 23880), (payload::moon(), 30672), (payload::sunset(), 24088)]) {
        if game.len() != bytes {
            return None;
        }
        let (program, first) = (0xf110_0000 + i * PART, 0xf316_0000 + i * PART);
        [program, first].into_iter().for_each(|at| clear(at as u64, PART as usize));
        // Its commands and its memory are in two places while it runs. All else begins empty.
        place(game, |at| {
            let within = |from: u32, bytes: u32, to: u32| Some(at.wrapping_sub(from)).filter(|&o| o < bytes).map(|o| to + o);
            within(0xf110_0000, PART, program).or(within(0xf2c0_0000, 0xc000, first)).or(within(0xf2ca_0000, 0xc000, first + 0x1_0000))
        })?;
    }
    barrier();
    Some(())
}

/// Its programs: a corner is where it is said to be, and a pixel has the colour between them.
const AT_CORNERS: [u32; 8] = [0, 0x0300_0000, 0, 0, 0, 0, 0, 0];
const AT_PIXELS: [u32; 16] = [0x2000, 0x4730_8b04, 0, 0x500, 0, 0x0300_0000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
/// Where each corner is, and its colour: red above, green to the left and blue to the right.
const TRIANGLE: [u32; 24] = {
    const ONE: u32 = 0x3f80_0000;
    const MOST: u32 = 0x3f40_0000; // 0.75
    const NEGATIVE: u32 = 1 << 31;
    [
        0, NEGATIVE | MOST, 0, ONE, ONE, 0, 0, ONE,
        NEGATIVE | MOST, MOST, 0, ONE, 0, ONE, 0, ONE,
        MOST, MOST, 0, ONE, 0, 0, ONE, ONE,
    ]
};

const fn zeros(count: usize) -> &'static [u32] {
    &[0; 16].split_at(count).0
}
/// What it is always set to.
#[rustfmt::skip]
const FIXED: [Setting; 11] = [
    (0x8600, zeros(1)), (0x9600, zeros(1)), (0x9602, zeros(1)), (0x9e72, zeros(1)), (0xae00, zeros(1)), (0xae03, zeros(2)), (0xae0f, &[0x3f]),
    (0xb600, zeros(1)), (0xb605, &[0x44]), (0xbe00, &[0x80, 0]), (0xbe04, zeros(1)),
];
/// Nothing of depth, stencil, compression, other kinds of programs or their private memory.
#[rustfmt::skip]
const UNUSED: [Setting; 33] = [
    // GRAS_SU_DEPTH_*, RB_DEPTH_*, RB_STENCIL_*, RB_RESOLVE_GMEM_*, RB_*_FLAG_BUFFER, GRAS_LRZ_*
    (0x8094, zeros(1)), (0x8098, zeros(1)), (0x8872, zeros(6)), (0x8880, zeros(7)), (0x88d5, zeros(1)), (0x8900, zeros(6)),
    (0x8100, zeros(2)), (0x8103, zeros(5)), (0x8109, zeros(2)),
    // SP_HS_CONFIG, SP_DS_CONFIG, SP_GS_CONFIG, SP_CS_CONFIG, SP_HS_CONST_CONFIG and the two after it
    (0xa83b, zeros(1)), (0xa863, zeros(1)), (0xa894, zeros(1)), (0xa9bb, zeros(1)), (0xb801, zeros(3)),
    // SP_VS_* and SP_PS_*: conditions, private memory and stack
    (0xa801, zeros(1)), (0xa81e, zeros(4)), (0xa825, zeros(1)), (0xa981, zeros(1)), (0xa985, zeros(4)), (0xa9a8, zeros(2)),
    // SP_MODE_CNTL, SP_GFX_USIZE, SP_LB_PARAM_LIMIT, TPL1_* (one sample for each pixel)
    (0xab00, &[5]), (0xab20, zeros(1)), (0xb982, zeros(1)), (0xbb11, zeros(1)), (0xb180, zeros(4)), (0xb300, &[0, 4, 0, 0]), (0xb309, &[0xa2]),
    // The program for the corners: SP_VS_CNTL_0, _OUTPUT_CNTL and _OUTPUT, _VPC_DEST, its place,
    // SP_VS_CONFIG and _INSTR_SIZE, SP_VS_CONST_CONFIG
    (0xa800, &[0x10_0100]), (0xa802, &[2, 0xf00_0f04]), (0xa813, &[0x400]), (0xa81b, &[0, PROGRAMS[0], 0]), (0xa823, &[0x100, 1]), (0xb800, &[0x100]),
];
/// The program for the pixels: SP_PS_CNTL_0, its place, what it writes (SP_BLEND_CNTL to
/// SP_PS_OUTPUT), SP_PS_MRT, SP_PS_INITIAL_TEX_LOAD_CNTL, SP_PS_CONFIG and _INSTR_SIZE,
/// SP_PS_WAVE_CNTL, SP_REG_PROG_ID, SP_PS_CONST_CONFIG.
#[rustfmt::skip]
const SHADERS: [Setting; 9] = [
    (0xa980, &[0x8140_0100]), (0xa982, &[0, PROGRAMS[1], 0]), (0xa989, &[0, 0, 0xf, 0xfcfc_fc00, 1, 4]), (0xa996, &[0x30]), (0xa99e, zeros(1)),
    (0xab04, &[0x100, 1]), (0xb980, &[2]), (0xb983, &[0xfcfc_fcfc, 0xfcfc_fc00, 0xfcfc_fcfc, 0xfcfc_fcfc]), (0xbb10, &[0x100]),
];
/// How the corners are read: VFD_CNTL_0 to VFD_MODE_CNTL, then VFD_INDEX_OFFSET to the first
/// VFD_VERTEX_BUFFER.
const FETCH: [Setting; 2] = [
    (0xa000, &[0x202, 0xfcfc_fcfc, 0xfcfc_fcfc, 0xfcfc_fcfc, 0xfcfc_fcfc, 0xfcfc_fcfc, 0, 0, 0, 3]),
    (0xa00e, &[0, 0, CORNERS, 0, size_of_val(&TRIANGLE) as u32, 32]),
];
#[rustfmt::skip]
const RASTER: [Setting; 41] = [
    // VFD_FETCH_INSTR and VFD_DEST_CNTL: a place and a colour, four numbers each
    (0xa090, &[0x8820_0000, 0, 0x8820_0200, 0]), (0xa0d0, &[0xf, 0x4f]),
    // From the corners to the pixels: VPC_* and PC_*, eight numbers for each corner
    (0x9101, &[0xff_ff00]), (0x9104, &[0xff_ffff]), (0x9107, zeros(2)), (0x9200, zeros(16)), (0x9210, zeros(2)),
    (0x9212, &[0xffff_fff0, u32::MAX, u32::MAX, u32::MAX]), (0x9236, zeros(1)), (0x9300, zeros(1)),
    (0x9301, &[0xff_0408, 0, 0, 0xff01_ff04, 0, 0, 0]), (0x9311, &[0xff_ff00]), (0x9314, &[0xff_ffff]),
    (0x9806, zeros(1)), (0x9808, zeros(1)), (0x980a, zeros(1)), (0x9980, zeros(2)), (0x9b00, &[0, 8, 0, 0, 0]), (0x9b06, zeros(2)),
    // GRAS_*: 360 +- 360 and 800 +- 800 as floating point, all of the surface, both sides
    (0x8000, zeros(2)), (0x8005, &[1, 0]), (0x8010, &[0x43b4_0000, 0x43b4_0000, 0x4448_0000, 0x4448_0000, 0, 0x3f80_0000]), (0x8070, &[0, 0x3f80_0000]),
    (0x8090, zeros(1)), (0x8099, zeros(1)), (0x809b, zeros(1)), (0x80a0, &[2, 0xc0_0000, 0, 4]), (0x80af, zeros(1)),
    (0x80b0, &[0, LAST]), (0x80d0, &[0, LAST]), (0x80f0, &[0, LAST]), (0x8110, &[2]),
    // RB_*: four bytes for a pixel, all of them written, nothing mixed
    (0x8800, &[0xc0_0000, 0x10, 0, 4]), (0x8809, &[0x401, 0, 0, 1, 0xf, 0, 0, 0, 0x10]), (0x8818, zeros(7)), (0x8864, &[0, 0xffff_0000]),
    (0x8870, zeros(2)), (0x8890, zeros(1)), (0x8898, zeros(1)), (0x88f0, zeros(1)),
    // RB_MRT: the surface it draws to
    (0x8820, &[0x780, 0, 0x2030, ROW, WIDTH * HEIGHT * 4 / 64, SURFACES[0], 0, 0]),
];
