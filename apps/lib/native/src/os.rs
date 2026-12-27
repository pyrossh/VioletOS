//! What a VioletOS app needs and the standard library's Hermit port has no
//! function for. Errors are the runtime's numbers, for
//! `std::io::Error::from_raw_os_error`.
use crate::call::call;
use crate::ops;
use core::ffi::{c_void, CStr};

fn check(result: i64) -> Result<u64, i32> {
    if (-4095..0).contains(&result) { Err(-result as i32) } else { Ok(result as u64) }
}

/// Map `bytes` of file or device `fd`, shared with whoever else maps it.
pub fn map_shared(fd: i32, bytes: usize) -> Result<*mut u8, i32> {
    let how = u64::from(ops::PROT_READ | ops::PROT_WRITE) | u64::from(ops::MAP_SHARED) << 32;
    check(unsafe { call(ops::MAP, fd as u32, bytes as u64, how, 0) }).map(|at| at as *mut u8)
}

/// A device's own request.
///
/// # Safety
/// `argument` is what the request takes: the device writes there.
pub unsafe fn ioctl(fd: i32, request: u32, argument: *mut c_void) -> Result<i32, i32> {
    check(unsafe { call(ops::IOCTL, fd as u32, request.into(), argument as u64, 0) }).map(|r| r as i32)
}

/// Open device `path`; a read or write of it that would wait says EAGAIN instead.
pub fn open_nonblocking(path: &CStr, read: bool, write: bool) -> Result<i32, i32> {
    let how = ops::OPEN_NONBLOCK
        | match (read, write) {
            (_, false) => 0,
            (false, true) => ops::OPEN_WRITE,
            (true, true) => ops::OPEN_READ_WRITE,
        };
    check(unsafe { call(ops::OPEN, how, path.as_ptr() as u64, 0, 0) }).map(|fd| fd as i32)
}

/// Whether `fd` has something to read, or gets it within `milliseconds`.
pub fn readable(fd: i32, milliseconds: u32) -> Result<bool, i32> {
    // `struct pollfd`: the descriptor, what is asked for (POLLIN), and the answer.
    #[repr(C)]
    struct Poll(i32, i16, i16);
    let mut one = Poll(fd, 1, 0);
    check(unsafe { call(ops::POLL, milliseconds, &raw mut one as u64, 1, 0) }).map(|n| n > 0)
}

/// Give a file or folder the name `to`, replacing a file that had it.
pub fn rename(from: &CStr, to: &CStr) -> Result<(), i32> {
    check(unsafe { call(ops::RENAME, 0, from.as_ptr() as u64, to.as_ptr() as u64, 0) }).map(|_| ())
}

/// Make open file `fd` `bytes` long.
pub fn set_len(fd: i32, bytes: u64) -> Result<(), i32> {
    check(unsafe { call(ops::TRUNCATE, fd as u32, bytes, 0, 0) }).map(|_| ())
}

/// This program's process id.
pub fn pid() -> u32 {
    unsafe { call(ops::PID, 0, 0, 0, 0) as u32 }
}
