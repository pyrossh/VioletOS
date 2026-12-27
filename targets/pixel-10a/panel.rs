//! The Pixel 10a's screen for Display (services/display/process.rs): it draws in one picture, and
//! this brings the panel's buffers up to date with it, enlarged (scale.rs), one at each of the
//! panel's frames (flips.rs, dpu.rs).

#[path = "dpu.rs"]
mod dpu;
#[path = "flips.rs"]
mod flips;
#[path = "mapped.rs"]
mod mapped;
#[path = "memory.rs"]
mod memory;
#[path = "regs.rs"]
mod regs;
#[path = "scale.rs"]
mod scale;

use core::arch::asm;
use flips::{Flips, Work};
use mapped::Mapped;
use scale::{OUT_H, STRIDE};

/// Where the supervisor maps them for Display (pixel_supervisor.h, pixel_devices.h).
const PICTURE: *const u32 = 0x0800_0000 as *const u32;
const BUFFERS: [*mut u32; 2] = [0x1000_0000 as *mut u32, 0x1100_0000 as *mut u32];
static PAGES: [(u32, usize); 3] = [(dpu::DECON, 0x0c00_0000), (dpu::DPP, 0x0c00_1000), (dpu::DSIM, 0x0c00_2000)];
const _: () = assert!(memory::PANEL_STRIDE == 4 * STRIDE && memory::PANEL_H == OUT_H);

pub struct Panel {
    flips: Flips,
    /// The bootloader left the display running as expected. Otherwise nothing is touched.
    works: bool,
    /// The panel's frames interrupt us.
    told: bool,
}

/// To memory, where the display controller reads.
unsafe fn write_back(from: *const u32, pixels: usize) {
    let ctr: u64;
    asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags));
    let line = 4usize << (ctr >> 16 & 0xf);
    let (mut at, end) = (from as usize & !(line - 1), from as usize + 4 * pixels);
    while at < end {
        asm!("dc cvac, {}", in(reg) at, options(nostack, preserves_flags));
        at += line;
    }
    asm!("dsb sy", options(nostack, preserves_flags));
}

fn draw(w: &Work) {
    let (picture, out) = unsafe {
        (core::slice::from_raw_parts(PICTURE, scale::W * scale::H), core::slice::from_raw_parts_mut(BUFFERS[w.buffer], STRIDE * OUT_H))
    };
    if w.black {
        out.fill(0);
        unsafe { write_back(out.as_ptr(), out.len()) };
    }
    for (y0, y1) in w.rows() {
        scale::draw(picture, out, y0, y1);
        let (from, to) = scale::rows(y0, y1);
        unsafe { write_back(out[from * STRIDE..].as_ptr(), (to - from) * STRIDE) };
    }
}

impl Panel {
    pub fn start() -> Self {
        let mut r = Mapped(&PAGES);
        let works = dpu::picture(&mut r).is_ok();
        if works {
            dpu::run(&mut r);
        }
        let front = (dpu::shown(&mut r) as u64 == memory::PANEL[1].start) as usize;
        Self { flips: Flips::new(front), works, told: false }
    }
    pub fn changed(&mut self, y0: u32, y1: u32) {
        self.flips.changed(y0 as usize, y1 as usize);
    }
    /// A buffer waits for the panel's next frame.
    pub fn waiting(&self) -> bool {
        self.works && self.flips.waiting()
    }
    /// Show what was drawn, if the panel has a buffer free; `frame` asks again when it has.
    pub fn flush(&mut self) {
        if !self.works {
            return;
        }
        let mut r = Mapped(&PAGES);
        if self.flips.waiting() && dpu::taken(&mut r) {
            self.flips.taken();
        }
        if let Some(w) = self.flips.next() {
            draw(&w);
            dpu::tell(&mut r, true);
            self.told = true;
            dpu::show(&mut r, memory::PANEL[w.buffer].start as u32, 4 * STRIDE as u32);
            self.flips.given(&w);
        } else if self.told && !self.flips.waiting() {
            dpu::tell(&mut r, false);
            self.told = false;
        }
    }
    /// The frame interrupt: quiet again (`flush` comes after it).
    pub fn frame(&mut self) {
        dpu::started(&mut Mapped(&PAGES));
    }
    /// In percent; 0 is off. The answer: 1 the panel was told, 2 it was not.
    pub fn brightness(&mut self, percent: u32) -> u32 {
        self.flips.turn(percent != 0);
        if !self.works {
            return 2;
        }
        // Off, the picture is black, and an OLED's black gives no light. The level stays.
        if percent == 0 {
            return 1;
        }
        let level = (percent.min(100) * dpu::BRIGHTEST / 100).max(8);
        2 - dpu::brightness(&mut Mapped(&PAGES), level) as u32
    }
}
