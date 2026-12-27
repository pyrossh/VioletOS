//! The phone's registers in a service: only the pages the supervisor gave it (pixel_devices.h).

use super::regs::Regs;
use core::arch::asm;

/// (Physical page, where it is mapped.)
pub struct Mapped(pub &'static [(u32, usize)]);

impl Mapped {
    fn at(&self, pa: u32) -> *mut u32 {
        match self.0.iter().find(|p| p.0 == pa & !0xfff) {
            Some(&(_, va)) => (va + (pa & 0xfff) as usize) as *mut u32,
            None => panic!("not a page of this service"),
        }
    }
}

pub fn now() -> u64 {
    let v: u64;
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}
pub fn per_us() -> u64 {
    let hz: u64;
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) hz, options(nomem, nostack, preserves_flags)) };
    hz.div_ceil(1_000_000)
}

impl Regs for Mapped {
    fn r32(&mut self, pa: u32) -> u32 {
        unsafe { self.at(pa).read_volatile() }
    }
    fn w32(&mut self, pa: u32, value: u32) {
        unsafe {
            self.at(pa).write_volatile(value);
            asm!("dsb st", options(nostack, preserves_flags));
        }
    }
    fn us(&mut self, us: u32) {
        let (from, wait) = (now(), us as u64 * per_us());
        while now().wrapping_sub(from) < wait {
            core::hint::spin_loop();
        }
    }
}
