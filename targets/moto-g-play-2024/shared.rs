//! Memory that another program, the loader or a device writes at any time: every look is one
//! read, and every change one write.
use crate::memory::{place, Words};
use crate::registers::Registers;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

#[path = "word.rs"]
mod word;
pub use word::*;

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
