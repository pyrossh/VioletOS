//! The loader's log: into the memory the bootloader keeps over a restart, where the kernel's
//! console goes on after it (kernel.patch, violet-pstore.c). Android shows it afterwards as
//! /sys/fs/pstore/console-ramoops-0.

const SIGNATURE: u32 = 0x4347_4244;
/// As much as the kernel's console takes (reset_trace.h).
pub const BYTES: u32 = 0xffc0 - 16;

pub struct Console {
    base: *mut u32,
    n: u32,
}

impl Console {
    /// `base` is 64 KiB of mapped device memory. What the last start left there is gone after this.
    pub unsafe fn start(base: *mut u32) -> Self {
        let c = Console { base, n: 0 };
        c.publish();
        c
    }
    fn publish(&self) {
        unsafe {
            self.base.add(1).write_volatile(self.n);
            self.base.add(2).write_volatile(self.n);
            self.base.write_volatile(SIGNATURE);
        }
    }
}

impl core::fmt::Write for Console {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let data = unsafe { (self.base as *mut u8).add(12) };
        for b in s.bytes() {
            if self.n == BYTES {
                break;
            }
            unsafe { data.add(self.n as usize).write_volatile(b) };
            self.n += 1;
        }
        self.publish();
        Ok(())
    }
}
