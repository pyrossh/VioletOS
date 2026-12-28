//! One word of memory that something else writes too: the loader, another program or a device.
use core::cell::UnsafeCell;

#[repr(transparent)]
pub struct Shared<T>(UnsafeCell<T>);
// SAFETY: only `get` and `set` reach it, one volatile access each. What has to be seen together
// has a sequence number or a barrier where it is used.
unsafe impl<T: Copy> Sync for Shared<T> {}
#[allow(dead_code)]
impl<T: Copy> Shared<T> {
    #[inline(always)]
    pub fn get(&self) -> T {
        unsafe { self.0.get().read_volatile() }
    }
    #[inline(always)]
    pub fn set(&self, value: T) {
        unsafe { self.0.get().write_volatile(value) }
    }
}
/// Text in such memory: up to its first zero, or all of it.
#[allow(dead_code)]
pub fn characters(text: &[Shared<u8>]) -> impl Iterator<Item = u8> + '_ {
    text.iter().map(Shared::get).take_while(|c| *c != 0)
}
