//! A device's registers where they are mapped, by the byte offsets its manual and Linux's drivers
//! give them. No other module's: the host tests what is written with it on plain memory.
#![allow(dead_code)]

#[derive(Clone, Copy)]
pub struct Registers(*mut u32);
impl Registers {
    /// SAFETY: the registers are mapped there for as long as this is used, and reading and
    /// writing them does no more than its user says.
    pub const unsafe fn at(va: u64) -> Self {
        #[cfg(sel4_traced)]
        return Registers(crate::memory::place(va) as *mut u32);
        #[cfg(not(sel4_traced))]
        Registers(va as *mut u32)
    }
    #[inline(always)]
    pub fn get(self, offset: usize) -> u32 {
        // SAFETY: as `at` was promised.
        unsafe { self.0.add(offset / 4).read_volatile() }
    }
    /// Write without waiting for it to arrive.
    #[inline(always)]
    pub fn put(self, offset: usize, value: u32) {
        // SAFETY: as above.
        unsafe { self.0.add(offset / 4).write_volatile(value) }
    }
    /// Write, and wait until it has arrived.
    #[inline(always)]
    pub fn write(self, offset: usize, value: u32) {
        self.put(offset, value);
        arrived();
    }
    /// Read before anything after this is read or written, memory the device writes too.
    #[inline(always)]
    pub fn read(self, offset: usize) -> u32 {
        let value = self.get(offset);
        arrived();
        value
    }
    /// Write once everything so far has arrived, memory the device reads too, and wait until
    /// this has.
    #[inline(always)]
    pub fn command(self, offset: usize, value: u32) {
        arrived();
        self.write(offset, value);
    }
    /// Write the bits of `mask` alone.
    pub fn change(self, offset: usize, mask: u32, value: u32) {
        self.write(offset, self.get(offset) & !mask | value);
    }
    pub fn set(self, offset: usize, bits: u32) {
        self.change(offset, 0, bits);
    }
    pub fn clear(self, offset: usize, bits: u32) {
        self.change(offset, bits, 0);
    }
}
/// Everything written so far has reached its device.
#[inline(always)]
pub fn arrived() {
    // SAFETY: a barrier.
    unsafe { core::arch::asm!("dsb sy", options(nostack, preserves_flags)) };
}
