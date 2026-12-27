//! Memory that another program, the loader or a device writes at any time: every look is one
//! read, and every change one write.
use crate::memory::{place, Words};
use crate::registers::Registers;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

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

/// A page or a device that is mapped here only while the components stand. The USB worker and
/// the timekeeper look at it from threads of their own.
pub struct View(AtomicU64);
#[allow(dead_code)]
impl View {
    pub const NONE: View = View(AtomicU64::new(0));
    /// It is mapped, and the words before this are there.
    pub fn open(&self, va: u64) {
        self.0.store(va, Release);
    }
    pub fn close(&self) {
        self.0.store(0, Release);
    }
    fn va(&self) -> Option<u64> {
        let va = self.0.load(Acquire);
        (va != 0).then_some(va)
    }
    pub fn mapped(&self) -> bool {
        self.va().is_some()
    }
    pub fn words(&self) -> Option<Words> {
        self.va().map(Words::at)
    }
    pub fn registers(&self) -> Option<Registers> {
        // SAFETY: mapped, as `open` was told, until the thread that uses it is stopped.
        self.va().map(|va| unsafe { Registers::at(va) })
    }
    /// SAFETY: what is there has this layout.
    pub unsafe fn at<T>(&self) -> Option<&'static T> {
        self.va().map(|va| unsafe { &*(place(va) as *const T) })
    }
}

/// A number one thread writes and others read.
pub struct Number(AtomicU32);
#[allow(dead_code)]
impl Number {
    pub const ZERO: Number = Number(AtomicU32::new(0));
    pub fn get(&self) -> u32 {
        self.0.load(Relaxed)
    }
    pub fn set(&self, value: u32) {
        self.0.store(value, Relaxed);
    }
    /// One more. Only by the thread that writes it.
    pub fn count(&self) {
        self.set(self.get().wrapping_add(1));
    }
}
