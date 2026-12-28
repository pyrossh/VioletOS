//! The sound chip (WCD937x) hangs on two serial buses that belong to the audio DSP. It answers on
//! one of them, one register at a time.
use super::machine::{barrier, get, put, until, wait_us};

/// The bus the chip answers on. Its microphone is there too.
pub const ANSWERS: usize = 0x0a74_0000;

/// Every request has a number from 1 to 14, so that its answer is not taken for another's.
pub struct Chip(pub u32);
impl Chip {
    fn next(&mut self) -> u32 {
        self.0 = self.0 % 14 + 1;
        self.0
    }
    /// Device 15 is all that are on the bus.
    pub fn send(&mut self, bus: usize, device: u32, register: u32, value: u32) {
        let id = if device == 15 { 15 } else { self.next() };
        put(bus + 0x300, value << 24 | device << 20 | id << 16 | register);
        barrier();
        wait_us(250);
    }
    pub fn read(&mut self, register: u32) -> Option<u32> {
        let id = self.next();
        put(ANSWERS + 0x304, 1 << 24 | 1 << 20 | id << 16 | register);
        barrier();
        let mut value = None;
        until(2000, || {
            if get(ANSWERS + 0x30c) & 0x1f_0000 != 0 {
                let v = get(ANSWERS + 0x318);
                value = (v >> 8 & 15 == id).then_some(v & 255);
            }
            value.is_some()
        });
        value
    }
    /// Give the bits of `mask` a new value. None if the chip does not have it afterwards.
    pub fn change(&mut self, register: u32, mask: u32, value: u32) -> Option<()> {
        let old = self.read(register)?;
        let new = old & !mask | value & mask;
        if old != new {
            self.send(ANSWERS, 1, register, new);
            if (self.read(register)? ^ new) & mask != 0 {
                return None;
            }
        }
        Some(())
    }
}
