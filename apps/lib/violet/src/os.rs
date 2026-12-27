//! The two things an app asks of a device that Rust's standard library has no
//! function for: its own requests, and its memory. A native app (built for
//! `aarch64-unknown-hermit`, which is lib/native) asks VioletOS itself; the
//! other builds go through the C library.
use std::ffi::c_void;
use std::io;
use std::os::fd::AsRawFd;

/// Request `request` of the device `file` is, with `argument`: 0 or more, or
/// the error.
///
/// # Safety
/// `argument` points to what the request takes: the device writes there.
pub(crate) unsafe fn ioctl(file: &impl AsRawFd, request: u32, argument: *mut c_void) -> io::Result<i32> {
    #[cfg(target_os = "hermit")]
    return violet_native::os::ioctl(file.as_raw_fd(), request, argument).map_err(io::Error::from_raw_os_error);
    #[cfg(not(target_os = "hermit"))]
    match libc::ioctl(file.as_raw_fd(), request as _, argument) {
        -1 => Err(io::Error::last_os_error()),
        r => Ok(r),
    }
}

/// `bytes` of the device `file` is, shared with it: this lasts as long as the process.
#[cfg(not(all(target_os = "macos", violet_mac_host)))]
pub(crate) fn map_shared(file: &impl AsRawFd, bytes: usize) -> io::Result<*mut u8> {
    #[cfg(target_os = "hermit")]
    return violet_native::os::map_shared(file.as_raw_fd(), bytes).map_err(io::Error::from_raw_os_error);
    #[cfg(not(target_os = "hermit"))]
    {
        let (rw, fd) = (libc::PROT_READ | libc::PROT_WRITE, file.as_raw_fd());
        let map = unsafe { libc::mmap(std::ptr::null_mut(), bytes, rw, libc::MAP_SHARED, fd, 0) };
        if map == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(map.cast()) }
    }
}
