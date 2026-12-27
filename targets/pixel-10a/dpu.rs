//! The display as the bootloader leaves it: one display controller (DECON0) feeding the panel in
//! command mode from one picture in memory (DPP0's), at the panel's own pace. Clocks, power, the
//! link and the panel are the bootloader's and stay as they are: this only points the picture
//! somewhere else, lets frames go out, asks to be told of them, and sets the brightness.

use super::regs::Regs;

/// The three blocks of registers.
pub const DECON: u32 = 0x1947_0000;
pub const DPP: u32 = 0x1990_0000;
pub const DSIM: u32 = 0x1944_0000;
/// The power of the two parts of the chip they are in (DPUB, and DPUF0 for DPP).
#[allow(dead_code)] // the loader asks; the Display service starts only where it was on
pub const POWER: [u32; 2] = [0x1546_1d04, 0x1546_1d84];

const GLOBAL: u32 = DECON + 0x20;
/// Command mode, and the controller on (both of its switches).
const GLOBAL_ON: u32 = 1 << 8 | 0x3;
const FRAMES: u32 = DECON + 0x04;
const TRIGGER: u32 = DECON + 0x30;
const TRIGGER_ON: u32 = 1; // a frame at each of the panel's own signals
const TRIGGER_MASK: u32 = 1 << 4;
/// "Take the new registers at the next frame": all windows, their blending, and the controller.
const UPDATE: u32 = DECON + 0x50;
const UPDATE_ALL: u32 = 1 << 31 | 1 << 20 | 0x3fff;
const INT_ON: u32 = DECON + 0x60;
const INT_PENDING: u32 = DECON + 0x70;
const INT_ALL: u32 = 1;
const INT_START: u32 = 1 << 12;
const INT_DONE: u32 = 1 << 13;
/// The interrupt of a frame's start (a line of its own at the interrupt controller).
pub const START_IRQ: u32 = 275;

const DPP_FORMAT: u32 = DPP + 0x08;
/// The picture as it lies in memory: pixels from one row to the next, and rows.
const DPP_WIDTH: u32 = DPP + 0x10;
const DPP_HEIGHT: u32 = DPP + 0x14;
/// Where in it to start, and how much to show (rows << 16 | pixels).
const DPP_OFFSET: u32 = DPP + 0x18;
const DPP_SIZE: u32 = DPP + 0x1c;
const DPP_BASE: u32 = DPP + 0x40;
/// The same registers as the frame going out has them.
const LIVE: u32 = 0x400;

const LINK_FIFO: u32 = DSIM + 0x68;
const LINK_HEADER: u32 = DSIM + 0x58;
const LINK_PAYLOAD: u32 = DSIM + 0x5c;
const LINK_COMMAND: u32 = DSIM + 0x80;
const HEADER_FULL: u32 = 1 << 11;
const HEADER_EMPTY: u32 = 1 << 10;
const PAYLOAD_EMPTY: u32 = 1 << 8;
const HELD_FOR_FRAME: u32 = 1 << 16;

/// The picture the bootloader shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Picture {
    pub at: u32,
    pub stride: u32,
    pub width: u32,
    pub height: u32,
    /// The format register's bits 13:8: 0 ARGB, 4 XRGB, both with blue in the lowest byte.
    pub format: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The controller is not running in command mode (this value).
    Stopped(u32),
    /// The picture is not one this driver knows how to replace.
    Unknown(Picture),
}

/// What is on now. Only reads.
pub fn picture(r: &mut impl Regs) -> Result<Picture, Problem> {
    let global = r.r32(GLOBAL);
    if global & GLOBAL_ON != GLOBAL_ON {
        return Err(Problem::Stopped(global));
    }
    let size = r.r32(DPP_SIZE);
    let p = Picture {
        at: r.r32(DPP_BASE),
        stride: 4 * (r.r32(DPP_WIDTH) & 0xffff),
        width: size & 0x3fff,
        height: size >> 16 & 0x3fff,
        format: r.r32(DPP_FORMAT) >> 8 & 0x3f,
    };
    let sane = matches!(p.format, 0 | 4)
        && (64..=4096).contains(&p.width)
        && (64..=4096).contains(&p.height)
        && p.stride >= 4 * p.width
        && r.r32(DPP_HEIGHT) & 0xffff == p.height
        && p.at % 4 == 0
        && p.at >= 0x8000_0000
        && p.at as u64 + p.stride as u64 * p.height as u64 <= 1 << 32
        && r.r32(DPP_OFFSET) == 0;
    if sane {
        Ok(p)
    } else {
        Err(Problem::Unknown(p))
    }
}

/// Send a frame at each of the panel's signals (the bootloader leaves them held back).
pub fn run(r: &mut impl Regs) {
    r.set(TRIGGER, TRIGGER_MASK | TRIGGER_ON, TRIGGER_ON);
}

/// Show `at` instead, with rows `stride` bytes apart, from the next frame on; the size stays.
/// The pixels must be in memory already; their fourth byte says nothing (XRGB). `at` is a physical
/// address, as silo-phone gives them on a 10a: the bootloader leaves the display controller's own
/// translation off.
pub fn show(r: &mut impl Regs, at: u32, stride: u32) {
    r.set(DPP_FORMAT, 0x3f << 8, 4 << 8);
    r.w32(DPP_WIDTH, stride / 4);
    r.w32(DPP_BASE, at);
    r.set(UPDATE, UPDATE_ALL, UPDATE_ALL);
}

/// The address the frame going out is read from.
pub fn shown(r: &mut impl Regs) -> u32 {
    r.r32(DPP_BASE + LIVE)
}

/// Has the last `show` been taken (at the start of a frame)?
pub fn taken(r: &mut impl Regs) -> bool {
    r.r32(UPDATE) & UPDATE_ALL == 0
}

/// How many frames have gone out (wraps).
pub fn frames(r: &mut impl Regs) -> u32 {
    r.r32(FRAMES)
}

/// Ask to be told when a frame starts, or stop asking.
pub fn tell(r: &mut impl Regs, on: bool) {
    r.w32(INT_PENDING, INT_START | INT_DONE);
    r.w32(INT_ON, if on { INT_ALL | INT_START } else { 0 });
}

/// The interrupt came: was it a frame's start? Quiet again either way.
pub fn started(r: &mut impl Regs) -> bool {
    let pending = r.r32(INT_PENDING);
    r.w32(INT_PENDING, pending);
    pending & INT_START != 0
}

/// The panel's brightness, 0 to `BRIGHTEST` (the panel's own command 0x51). False: not sent.
/// The stock kernel's highest for this panel without its sunlight mode, and what it starts at.
pub const BRIGHTEST: u32 = 3826;
pub const START_BRIGHTNESS: u32 = 1870;
pub fn brightness(r: &mut impl Regs, level: u32) -> bool {
    // Commands held back for a frame's gap would wait for a signal nobody gives here.
    if r.r32(LINK_COMMAND) & HELD_FOR_FRAME != 0 || r.until(LINK_FIFO, 5, 2_000, |f| f & HEADER_FULL == 0).is_none() {
        return false;
    }
    let level = level.min(BRIGHTEST);
    r.w32(LINK_PAYLOAD, 0x51 | (level >> 8) << 8 | (level & 0xff) << 16);
    // A long write of three bytes.
    r.w32(LINK_HEADER, 0x39 | 3 << 8);
    r.until(LINK_FIFO, 5, 20_000, |f| f & (HEADER_EMPTY | PAYLOAD_EMPTY) == HEADER_EMPTY | PAYLOAD_EMPTY).is_some()
}
