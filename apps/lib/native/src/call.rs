//! One call to the Open Runtime: seL4_Call on this thread's endpoint, its
//! words in registers (runtime/arch/native_ops.rs).
use crate::ops;
use core::arch::asm;

/// seL4's number for Call, in x7.
const SEL4_CALL: i64 = -1;
/// seL4_MessageInfo: the label above bit 12, the length in the low bits.
const INFO: u64 = (ops::LABEL as u64) << 12 | 4;

/// The two words before a thread's thread-local storage, where TPIDR_EL0
/// points; the ELF ABI leaves both to the system.
#[repr(C)]
pub struct Control {
    /// The number of the last error (`sys_get_errno`).
    pub errno: i32,
    /// The capability this thread calls on.
    pub endpoint: u64,
}

pub fn control() -> *mut Control {
    let at: *mut Control;
    unsafe { asm!("mrs {}, tpidr_el0", out(reg) at, options(nomem, nostack, preserves_flags)) };
    at
}

/// Make `at` this thread's control words and what follows them its
/// thread-local storage.
///
/// # Safety
/// `at` is such a block, used by no other thread.
pub unsafe fn set_control(at: *mut Control) {
    unsafe { asm!("msr tpidr_el0, {}", in(reg) at, options(nostack, preserves_flags)) };
}

/// Operation `op` on endpoint `endpoint`: its result, by whole word. An error
/// is -4095..-1.
///
/// # Safety
/// The arguments are what the operation takes: it writes where they point.
pub unsafe fn on(endpoint: u64, op: u32, n: u32, a: u64, b: u64, c: u64) -> i64 {
    loop {
        let (result, again): (i64, u64);
        unsafe {
            asm!(
                "svc #0",
                inout("x0") endpoint => _,
                inout("x1") INFO => _,
                inout("x2") u64::from(op) | u64::from(n) << 32 => result,
                inout("x3") a => again,
                inout("x4") b => _,
                inout("x5") c => _,
                in("x7") SEL4_CALL,
                options(nostack),
            );
        }
        if again == 0 {
            return result;
        }
    }
}

/// The same for the thread that calls it.
///
/// # Safety
/// As `on`, and the thread's control words are set.
pub unsafe fn call(op: u32, n: u32, a: u64, b: u64, c: u64) -> i64 {
    let control = control();
    let result = unsafe { on((*control).endpoint, op, n, a, b, c) };
    if (-4095..0).contains(&result) {
        unsafe { (*control).errno = -result as i32 };
    }
    result
}

/// End the program.
pub fn exit(status: i32) -> ! {
    loop {
        unsafe { call(ops::EXIT, status as u32, 0, 0, 0) };
    }
}
