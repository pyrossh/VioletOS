//! The standard library's sockets (`std::net`) over the runtime's: the
//! `sys_*` functions `aarch64-unknown-hermit` has for them, in the numbers and
//! structures of `hermit-abi` (wire.rs turns those over).
use crate::call::call;
use crate::ops;
use crate::wire::{self, Address, Reply};
use core::ffi::{c_char, c_int, c_void, CStr};
use core::net::Ipv4Addr;

const EINTR: i32 = 4;
const EINVAL: i32 = 22;
const EOPNOTSUPP: i32 = 95;
const EAFNOSUPPORT: i32 = 97;

/// `hermit_abi::sockaddr`: bytes, by its length.
type Sockaddr = u8;

/// The address a caller gave, for the runtime.
unsafe fn given(address: *const Sockaddr, bytes: u32) -> Result<Address, i32> {
    if address.is_null() {
        return Err(-EINVAL);
    }
    let bytes = (bytes as usize).min(wire::SOCKADDR_IN6);
    wire::to_runtime(unsafe { core::slice::from_raw_parts(address, bytes) }).ok_or(-EAFNOSUPPORT)
}

/// Give the caller the address the runtime filled in, as much as it has room for.
unsafe fn give(own: &Address, address: *mut Sockaddr, bytes: *mut u32) {
    if address.is_null() || bytes.is_null() {
        return;
    }
    let (theirs, n) = wire::from_runtime(own);
    unsafe {
        core::ptr::copy_nonoverlapping(theirs.as_ptr(), address, n.min(*bytes as usize));
        *bytes = n as u32;
    }
}

#[no_mangle]
unsafe extern "C" fn sys_socket(family: c_int, kind: c_int, _protocol: c_int) -> c_int {
    let family = match u8::try_from(family) {
        Ok(wire::AF_INET) => ops::IPV4,
        Ok(wire::AF_INET6) => ops::IPV6,
        _ => return -EAFNOSUPPORT,
    };
    // (Streams, datagrams and "do not wait" have the runtime's numbers.)
    unsafe { call(ops::SOCKET, family, u64::from(kind as u32 & (ops::OPEN_NONBLOCK | 0xf)), 0, 0) as c_int }
}
#[no_mangle]
unsafe extern "C" fn sys_bind(fd: c_int, address: *const Sockaddr, bytes: u32) -> c_int {
    match unsafe { given(address, bytes) } {
        Ok(own) => unsafe { call(ops::BIND, fd as u32, own.as_ptr() as u64, 0, 0) as c_int },
        Err(e) => e,
    }
}
#[no_mangle]
unsafe extern "C" fn sys_connect(fd: c_int, address: *const Sockaddr, bytes: u32) -> c_int {
    match unsafe { given(address, bytes) } {
        Ok(own) => unsafe { call(ops::CONNECT, fd as u32, own.as_ptr() as u64, 0, 0) as c_int },
        Err(e) => e,
    }
}
#[no_mangle]
unsafe extern "C" fn sys_listen(fd: c_int, waiting: c_int) -> c_int {
    unsafe { call(ops::LISTEN, fd as u32, u64::from(waiting as u32), 0, 0) as c_int }
}

/// An operation that answers with an address too.
unsafe fn told(op: u32, fd: c_int, address: *mut Sockaddr, bytes: *mut u32) -> c_int {
    let mut own = wire::blank();
    let r = unsafe { call(op, fd as u32, own.as_mut_ptr() as u64, 0, 0) as c_int };
    if r >= 0 {
        unsafe { give(&own, address, bytes) };
    }
    r
}
#[no_mangle]
unsafe extern "C" fn sys_accept(fd: c_int, address: *mut Sockaddr, bytes: *mut u32) -> c_int {
    unsafe { told(ops::ACCEPT, fd, address, bytes) }
}
#[no_mangle]
unsafe extern "C" fn sys_getsockname(fd: c_int, address: *mut Sockaddr, bytes: *mut u32) -> c_int {
    unsafe { told(ops::LOCAL, fd, address, bytes) }
}
#[no_mangle]
unsafe extern "C" fn sys_getpeername(fd: c_int, address: *mut Sockaddr, bytes: *mut u32) -> c_int {
    unsafe { told(ops::PEER, fd, address, bytes) }
}

/// A length the runtime takes: one call may move less than was asked for.
fn length(bytes: usize) -> u64 {
    bytes.min(i32::MAX as usize) as u64
}
#[no_mangle]
unsafe extern "C" fn sys_send(fd: c_int, from: *const c_void, bytes: usize, _flags: c_int) -> isize {
    unsafe { call(ops::SEND, fd as u32, from as u64, length(bytes), 0) as isize }
}
#[no_mangle]
unsafe extern "C" fn sys_sendto(fd: c_int, from: *const c_void, bytes: usize, flags: c_int, to: *const Sockaddr, to_bytes: u32) -> isize {
    if to.is_null() {
        return unsafe { sys_send(fd, from, bytes, flags) };
    }
    match unsafe { given(to, to_bytes) } {
        Ok(own) => unsafe { call(ops::SEND, fd as u32, from as u64, length(bytes), own.as_ptr() as u64) as isize },
        Err(e) => e as isize,
    }
}
#[no_mangle]
unsafe extern "C" fn sys_recvfrom(fd: c_int, to: *mut u8, bytes: usize, flags: c_int, address: *mut Sockaddr, address_bytes: *mut u32) -> isize {
    // The runtime cannot leave there what it has given: better none than lost.
    if flags & wire::MSG_PEEK != 0 {
        return -(EOPNOTSUPP as isize);
    }
    let mut own = wire::blank();
    let from = if address.is_null() { 0 } else { own.as_mut_ptr() as u64 };
    let r = unsafe { call(ops::RECEIVE, fd as u32, to as u64, length(bytes), from) as isize };
    if r >= 0 && from != 0 {
        unsafe { give(&own, address, address_bytes) };
    }
    r
}
#[no_mangle]
unsafe extern "C" fn sys_recv(fd: c_int, to: *mut u8, bytes: usize, flags: c_int) -> isize {
    unsafe { sys_recvfrom(fd, to, bytes, flags, core::ptr::null_mut(), core::ptr::null_mut()) }
}
#[no_mangle]
unsafe extern "C" fn sys_shutdown(fd: c_int, how: c_int) -> c_int {
    unsafe { call(ops::SHUTDOWN, fd as u32, u64::from(how as u32), 0, 0) as c_int }
}

/// The runtime keeps one option, how long a read waits; the rest are taken and
/// change nothing (no delay, for one, is how its connections always are).
#[no_mangle]
unsafe extern "C" fn sys_setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, bytes: u32) -> c_int {
    if level != wire::SOL_SOCKET || name != wire::SO_RCVTIMEO {
        return 0;
    }
    // A timeval: 64-bit seconds, 32-bit microseconds.
    if value.is_null() || bytes < 12 {
        return -EINVAL;
    }
    let (seconds, micros) = unsafe { (value.cast::<i64>().read_unaligned(), value.cast::<i32>().add(2).read_unaligned()) };
    let limit = [seconds, i64::from(micros)];
    unsafe { call(ops::PATIENCE, fd as u32, limit.as_ptr() as u64, 0, 0) as c_int }
}
#[no_mangle]
unsafe extern "C" fn sys_getsockopt(fd: c_int, level: c_int, name: c_int, value: *mut c_void, bytes: *mut u32) -> c_int {
    if value.is_null() || bytes.is_null() {
        return -EINVAL;
    }
    unsafe { core::ptr::write_bytes(value.cast::<u8>(), 0, *bytes as usize) };
    if level != wire::SOL_SOCKET || name != wire::SO_ERROR {
        return 0;
    }
    let mut error = 0u32;
    let r = unsafe { call(ops::FAILURE, fd as u32, &raw mut error as u64, 0, 0) as c_int };
    if r >= 0 && unsafe { *bytes } >= 4 {
        unsafe { value.cast::<u32>().write_unaligned(error) };
    }
    r
}

// ---- names ----

const EAI_AGAIN: c_int = 2;
const EAI_MEMORY: c_int = 6;
const EAI_NONAME: c_int = 8;

/// `hermit_abi::addrinfo`, with the address it points to behind it.
#[repr(C)]
struct Found {
    flags: i32,
    family: i32,
    kind: i32,
    protocol: i32,
    address_bytes: u32,
    canonical: *mut c_char,
    address: *mut Sockaddr,
    next: *mut Found,
    room: [u8; wire::SOCKADDR_IN],
}

/// How often a question is asked, and how long an answer may take.
const ASKED: u16 = 3;
const PATIENCE_S: i64 = 5;

/// The address of `name`, from the runtime's resolver.
fn resolve(name: &[u8]) -> Result<[u8; 4], c_int> {
    let mut sockaddr = [0u8; wire::SOCKADDR_IN];
    (sockaddr[1], sockaddr[3]) = (wire::AF_INET, 53);
    sockaddr[4..8].copy_from_slice(&wire::RESOLVER);
    let resolver = wire::to_runtime(&sockaddr).ok_or(EAI_NONAME)?;
    let fd = unsafe { call(ops::SOCKET, ops::IPV4, u64::from(ops::DATAGRAMS), 0, 0) };
    if fd < 0 {
        return Err(EAI_AGAIN);
    }
    let fd = fd as u32;
    let limit = [PATIENCE_S, 0i64];
    let mut result = Err(EAI_AGAIN);
    unsafe { call(ops::PATIENCE, fd, limit.as_ptr() as u64, 0, 0) };
    'asked: for id in 1..=ASKED {
        let Some((q, n)) = wire::question(id, name) else {
            result = Err(EAI_NONAME);
            break;
        };
        if unsafe { call(ops::SEND, fd, q.as_ptr() as u64, n as u64, resolver.as_ptr() as u64) } < 0 {
            continue;
        }
        loop {
            let mut m = [0u8; wire::DNS_BYTES];
            let n = unsafe { call(ops::RECEIVE, fd, m.as_mut_ptr() as u64, m.len() as u64, 0) };
            if n == i64::from(-EINTR) {
                continue;
            }
            let Ok(n) = usize::try_from(n) else { break };
            match wire::reply(id, &m[..n.min(m.len())]) {
                Reply::Other => {}
                Reply::Address(a) => {
                    result = Ok(a);
                    break 'asked;
                }
                Reply::None { again } => {
                    result = Err(if again { EAI_AGAIN } else { EAI_NONAME });
                    break 'asked;
                }
            }
        }
    }
    unsafe { call(ops::CLOSE, fd, 0, 0, 0) };
    result
}

/// (Its one caller, `std::net`, asks for a host and keeps the port itself.)
#[no_mangle]
unsafe extern "C" fn sys_getaddrinfo(host: *const c_char, _service: *const c_char, hints: *const Found, out: *mut *mut Found) -> c_int {
    if host.is_null() {
        return EAI_NONAME;
    }
    let host = unsafe { CStr::from_ptr(host) }.to_bytes();
    let number = core::str::from_utf8(host).ok().and_then(|h| h.parse::<Ipv4Addr>().ok());
    let found = match number {
        Some(address) => Ok(address.octets()),
        None if host.eq_ignore_ascii_case(b"localhost") => Ok([127, 0, 0, 1]),
        None => resolve(host),
    };
    let address = match found {
        Ok(address) => address,
        Err(why) => return why,
    };
    let at = unsafe { crate::heap::sys_malloc(size_of::<Found>(), align_of::<Found>()) }.cast::<Found>();
    if at.is_null() {
        return EAI_MEMORY;
    }
    let mut room = [0; wire::SOCKADDR_IN];
    (room[0], room[1]) = (wire::SOCKADDR_IN as u8, wire::AF_INET);
    room[4..8].copy_from_slice(&address);
    let kind = if hints.is_null() { 0 } else { unsafe { (*hints).kind } };
    unsafe {
        at.write(Found {
            flags: 0,
            family: wire::AF_INET.into(),
            kind,
            protocol: 0,
            address_bytes: wire::SOCKADDR_IN as u32,
            canonical: core::ptr::null_mut(),
            address: core::ptr::null_mut(),
            next: core::ptr::null_mut(),
            room,
        });
        (*at).address = (&raw mut (*at).room).cast();
        out.write(at);
    }
    0
}
#[no_mangle]
unsafe extern "C" fn sys_freeaddrinfo(mut at: *mut Found) {
    while !at.is_null() {
        let next = unsafe { (*at).next };
        unsafe { crate::heap::sys_free(at.cast(), size_of::<Found>(), align_of::<Found>()) };
        at = next;
    }
}
