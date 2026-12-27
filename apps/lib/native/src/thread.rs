//! Threads. Each has one mapping: a page that nothing may touch, its stack
//! above it, and at the top its control words and thread-local storage.
use crate::call::{self, call, Control};
use crate::heap::Lock;
use crate::ops;
use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering::*};

const PAGE: usize = 4096;
/// An app may have this many threads besides its first: more than the runtime
/// allows (runtime/open/mod.rs `spawn64`), which is what refuses one.
const MOST: usize = 256;

/// The program's thread-local variables as they start (PT_TLS).
pub struct Template {
    pub image: *const u8,
    pub in_file: usize,
    pub in_memory: usize,
    pub address: usize,
    pub align: usize,
}

struct Shared<T>(UnsafeCell<T>);
unsafe impl<T> Sync for Shared<T> {}

static TEMPLATE: Shared<Template> =
    Shared(UnsafeCell::new(Template { image: ptr::null(), in_file: 0, in_memory: 0, address: 0, align: 1 }));

/// # Safety
/// Once, before any thread but the first runs.
pub unsafe fn set_template(t: Template) {
    unsafe { *TEMPLATE.0.get() = t };
}

fn template() -> &'static Template {
    unsafe { &*TEMPLATE.0.get() }
}

impl Template {
    /// How far the variables are from the thread pointer: past the two control
    /// words, at the alignment the linker computed their places with (lld
    /// Symbols.cpp `getTlsTpOffset`, AArch64).
    fn offset(&self) -> usize {
        let words = size_of::<Control>();
        words + (self.address.wrapping_sub(words) & (self.align.max(1) - 1))
    }
    fn alignment(&self) -> usize {
        self.align.max(align_of::<Control>()).max(16)
    }
    /// Bytes a block takes, with room to align it.
    fn room(&self) -> usize {
        self.offset() + self.in_memory + self.alignment()
    }
    /// The highest aligned block that ends at or below `end`, filled. The
    /// memory is fresh, so what is not in the file is zero already.
    unsafe fn place(&self, end: usize) -> *mut Control {
        let at = (end - self.offset() - self.in_memory) & !(self.alignment() - 1);
        if self.in_file != 0 {
            unsafe { ptr::copy_nonoverlapping(self.image, (at + self.offset()) as *mut u8, self.in_file) };
        }
        at as *mut Control
    }
}

fn round(bytes: usize) -> usize {
    (bytes + PAGE - 1) & !(PAGE - 1)
}

/// Map `bytes` of zeroed memory, by endpoint `on` before the thread has its own.
unsafe fn map(on: Option<u64>, bytes: usize) -> Option<usize> {
    let protection = u64::from(ops::PROT_READ | ops::PROT_WRITE) | u64::from(ops::MAP_MEMORY) << 32;
    let at = unsafe {
        match on {
            Some(endpoint) => call::on(endpoint, ops::MAP, 0, bytes as u64, protection, 0),
            None => call(ops::MAP, 0, bytes as u64, protection, 0),
        }
    };
    (!(-4095..=0).contains(&at)).then_some(at as usize)
}

/// The first thread's control words and thread-local variables.
///
/// # Safety
/// Once, after `set_template`.
pub unsafe fn main_storage() -> Option<*mut Control> {
    let bytes = round(template().room());
    unsafe { map(Some(ops::MAIN_ENDPOINT), bytes).map(|at| template().place(at + bytes)) }
}

/// A thread that was started and not cleared away yet.
struct Record {
    /// A number of its own while it runs (so who joins it never waits for the
    /// next thread in this record); the runtime clears it and wakes who waits.
    running: AtomicU32,
    /// 0: this record is free.
    id: u32,
    at: usize,
    bytes: usize,
}

static RECORDS: Shared<[Record; MOST]> =
    Shared(UnsafeCell::new([const { Record { running: AtomicU32::new(0), id: 0, at: 0, bytes: 0 } }; MOST]));
static LOCK: Lock = Lock::new();
static NUMBER: AtomicU32 = AtomicU32::new(0);

fn with_records<R>(f: impl FnOnce(&mut [Record; MOST]) -> R) -> R {
    let _held = LOCK.hold();
    f(unsafe { &mut *RECORDS.0.get() })
}

impl Record {
    fn clear(&mut self) {
        unsafe { call(ops::UNMAP, 0, self.at as u64, self.bytes as u64, 0) };
        self.id = 0;
    }
}

/// What a new thread finds at its stack pointer.
#[repr(C, align(16))]
struct Begin {
    run: extern "C" fn(usize),
    argument: usize,
    control: *mut Control,
}

global_asm!(
    "violet_native_thread:",
    "mov x29, xzr",
    "mov x30, xzr",
    "b {run}",
    run = sym begin,
);
extern "C" {
    fn violet_native_thread();
}

unsafe extern "C" fn begin(b: *const Begin, endpoint: u64) -> ! {
    unsafe {
        (*(*b).control).endpoint = endpoint;
        call::set_control((*b).control);
        ((*b).run)((*b).argument);
        loop {
            call(ops::THREAD_EXIT, 0, 0, 0, 0);
        }
    }
}

/// Start `run(argument)` on a stack of `stack` bytes. Its id, or None if there
/// is no room for another thread.
pub fn spawn(run: extern "C" fn(usize), argument: usize, stack: usize) -> Option<u32> {
    with_records(|records| unsafe {
        // Threads that ended give their stacks back here, those nobody joins too.
        for r in records.iter_mut().filter(|r| r.id != 0 && r.running.load(Acquire) == 0) {
            r.clear();
        }
        let r = records.iter_mut().find(|r| r.id == 0)?;
        let bytes = PAGE + round(stack.max(4 * PAGE)) + round(template().room() + size_of::<Begin>());
        let at = map(None, bytes)?;
        let control = template().place(at + bytes);
        let sp = (control as usize - size_of::<Begin>()) & !15;
        (sp as *mut Begin).write(Begin { run, argument, control });
        r.running.store(NUMBER.fetch_add(1, Relaxed).wrapping_add(1).max(1), Release);
        let id = if call(ops::PROTECT, 0, at as u64, PAGE as u64, 0) == 0 {
            call(ops::SPAWN, 0, violet_native_thread as *const () as u64, sp as u64, r.running.as_ptr() as u64)
        } else {
            -1
        };
        if id <= 0 {
            call(ops::UNMAP, 0, at as u64, bytes as u64, 0);
            return None;
        }
        (r.id, r.at, r.bytes) = (id as u32, at, bytes);
        Some(id as u32)
    })
}

/// Wait until thread `id` ended. One not found ended before, and was cleared away.
pub fn join(id: u32) {
    loop {
        let running = with_records(|records| {
            let r = records.iter_mut().find(|r| r.id == id)?;
            let number = r.running.load(Acquire);
            if number != 0 {
                return Some((r.running.as_ptr() as u64, number));
            }
            r.clear();
            None
        });
        let Some((at, number)) = running else { return };
        unsafe { call(ops::FUTEX_WAIT, number, at, ops::FOREVER, 0) };
    }
}
