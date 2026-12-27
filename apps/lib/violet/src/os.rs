//! What an app asks of VioletOS that Rust's standard library has no function for
//! in every build of it: a device's own requests and its memory, a file's new
//! name, this program's number. A native app (built for `aarch64-unknown-hermit`,
//! which is lib/native) asks VioletOS itself; the other builds go through the
//! standard library or the C library.
//!
//! In a native app `std::fs::rename` only ever fails and `std::process::id`
//! stops the program: use the ones here (tools/test_native_apps.py looks).
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

#[cfg(target_os = "hermit")]
fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    Ok(std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?)
}

/// Give a file or folder the name `to`, replacing a file that had it.
pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(target_os = "hermit")]
    return violet_native::os::rename(&c_path(from.as_ref())?, &c_path(to.as_ref())?).map_err(io::Error::from_raw_os_error);
    #[cfg(not(target_os = "hermit"))]
    std::fs::rename(from, to)
}

/// This program's process id.
pub fn pid() -> u32 {
    #[cfg(target_os = "hermit")]
    return violet_native::os::pid();
    #[cfg(not(target_os = "hermit"))]
    std::process::id()
}

/// Open a device to `read` or `write` it, or both; what would wait is `WouldBlock` instead.
pub fn open_nonblocking(path: &str, read: bool, write: bool) -> io::Result<File> {
    #[cfg(target_os = "hermit")]
    {
        use std::os::fd::FromRawFd;
        let fd = violet_native::os::open_nonblocking(&c_path(path.as_ref())?, read, write).map_err(io::Error::from_raw_os_error)?;
        // SAFETY: just opened, and nobody else's.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
    #[cfg(not(target_os = "hermit"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        File::options().read(read).write(write).custom_flags(libc::O_NONBLOCK).open(path)
    }
}

/// Whether `file` has something to read, or gets it within `milliseconds`.
pub fn readable(file: &impl AsRawFd, milliseconds: u32) -> io::Result<bool> {
    #[cfg(target_os = "hermit")]
    return violet_native::os::readable(file.as_raw_fd(), milliseconds).map_err(io::Error::from_raw_os_error);
    #[cfg(not(target_os = "hermit"))]
    {
        let mut one = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        match unsafe { libc::poll(&mut one, 1, milliseconds as i32) } {
            -1 => Err(io::Error::last_os_error()),
            n => Ok(n > 0),
        }
    }
}

/// The speaker, for 16-bit samples of one channel, `rate` a second; it stops while the app
/// is in the background.
pub fn speaker(rate: u32) -> io::Result<File> {
    let file = File::options().write(true).open("/dev/violet/audio")?;
    // AudioConfig: rate, channels, format (s16le), whether it plays on in the background.
    let mut config = [rate, 1, 1, 0];
    // SAFETY: the request takes these four words.
    unsafe { ioctl(&file, 0x5610, config.as_mut_ptr().cast()) }?;
    Ok(file)
}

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
