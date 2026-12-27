//! malloc: dlmalloc, which Rust's own standard library uses where the system
//! has none, on memory from the Open Runtime, behind one lock.
use crate::call::call;
use crate::ops;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, Ordering::*};
use dlmalloc::{Allocator, Dlmalloc};

/// A lock threads sleep on: 0 free, 1 held, 2 held and wanted.
pub struct Lock(AtomicU32);

pub struct Held<'a>(&'a Lock);

impl Lock {
    pub const fn new() -> Lock {
        Lock(AtomicU32::new(0))
    }
    pub fn hold(&self) -> Held<'_> {
        if self.0.compare_exchange(0, 1, Acquire, Relaxed).is_err() {
            while self.0.swap(2, Acquire) != 0 {
                unsafe { call(ops::FUTEX_WAIT, 2, self.0.as_ptr() as u64, ops::FOREVER, 0) };
            }
        }
        Held(self)
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        if self.0 .0.swap(0, Release) == 2 {
            unsafe { call(ops::FUTEX_WAKE, 1, self.0 .0.as_ptr() as u64, 0, 0) };
        }
    }
}

struct Memory;

unsafe impl Allocator for Memory {
    fn alloc(&self, size: usize) -> (*mut u8, usize, u32) {
        let protection = u64::from(ops::PROT_READ | ops::PROT_WRITE) | u64::from(ops::MAP_MEMORY) << 32;
        let at = unsafe { call(ops::MAP, 0, size as u64, protection, 0) };
        if (-4095..=0).contains(&at) { (core::ptr::null_mut(), 0, 0) } else { (at as *mut u8, size, 0) }
    }
    fn remap(&self, _: *mut u8, _: usize, _: usize, _: bool) -> *mut u8 {
        core::ptr::null_mut()
    }
    fn free_part(&self, at: *mut u8, old: usize, new: usize) -> bool {
        self.free(at.wrapping_add(new), old - new)
    }
    fn free(&self, at: *mut u8, size: usize) -> bool {
        unsafe { call(ops::UNMAP, 0, at as u64, size as u64, 0) == 0 }
    }
    fn can_release_part(&self, _: u32) -> bool {
        true
    }
    fn allocates_zeros(&self) -> bool {
        true
    }
    fn page_size(&self) -> usize {
        4096
    }
}

struct Heap(UnsafeCell<Dlmalloc<Memory>>);
unsafe impl Sync for Heap {}
static HEAP: Heap = Heap(UnsafeCell::new(Dlmalloc::new_with_allocator(Memory)));
static LOCK: Lock = Lock::new();

fn with<R>(f: impl FnOnce(&mut Dlmalloc<Memory>) -> R) -> R {
    let _held = LOCK.hold();
    f(unsafe { &mut *HEAP.0.get() })
}

#[no_mangle]
pub unsafe extern "C" fn sys_malloc(size: usize, align: usize) -> *mut u8 {
    with(|h| unsafe { h.malloc(size, align) })
}
#[no_mangle]
unsafe extern "C" fn sys_realloc(at: *mut u8, size: usize, align: usize, new: usize) -> *mut u8 {
    with(|h| unsafe { h.realloc(at, size, align, new) })
}
#[no_mangle]
pub unsafe extern "C" fn sys_free(at: *mut u8, size: usize, align: usize) {
    with(|h| unsafe { h.free(at, size, align) })
}
