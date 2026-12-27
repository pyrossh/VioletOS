//! The C library's memory and string functions, for what is linked without one: the packages' C
//! libraries and the code compilers make for a copy, the supervisor, and the loaders, which run
//! before memory protection does. A byte at a time, so every address is aligned.
//!
//! `no_builtins`: otherwise the compiler sees that these loops are memcpy and calls it.
#![no_std]
#![no_builtins]
use core::ffi::c_void;
use core::ptr::{null, null_mut};

#[no_mangle]
unsafe extern "C" fn memcpy(to: *mut c_void, from: *const c_void, n: usize) -> *mut c_void {
    let (d, s) = (to as *mut u8, from as *const u8);
    let mut i = 0;
    while i < n {
        *d.add(i) = *s.add(i);
        i += 1;
    }
    to
}
#[no_mangle]
unsafe extern "C" fn memset(to: *mut c_void, byte: i32, n: usize) -> *mut c_void {
    let mut i = 0;
    while i < n {
        *(to as *mut u8).add(i) = byte as u8;
        i += 1;
    }
    to
}
#[no_mangle]
unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> i32 {
    let (a, b) = (a as *const u8, b as *const u8);
    let mut i = 0;
    while i < n {
        if *a.add(i) != *b.add(i) {
            return *a.add(i) as i32 - *b.add(i) as i32;
        }
        i += 1;
    }
    0
}
#[no_mangle]
unsafe extern "C" fn memchr(at: *const u8, byte: i32, n: usize) -> *const u8 {
    let mut i = 0;
    while i < n {
        if *at.add(i) == byte as u8 {
            return at.add(i);
        }
        i += 1;
    }
    null()
}
#[no_mangle]
unsafe extern "C" fn strlen(text: *const u8) -> usize {
    strnlen(text, usize::MAX)
}
#[no_mangle]
unsafe extern "C" fn strnlen(text: *const u8, most: usize) -> usize {
    let mut n = 0;
    while n < most && *text.add(n) != 0 {
        n += 1;
    }
    n
}
#[no_mangle]
unsafe extern "C" fn strcmp(a: *const u8, b: *const u8) -> i32 {
    let mut i = 0;
    while *a.add(i) != 0 && *a.add(i) == *b.add(i) {
        i += 1;
    }
    *a.add(i) as i32 - *b.add(i) as i32
}
#[no_mangle]
unsafe extern "C" fn strrchr(text: *mut u8, byte: i32) -> *mut u8 {
    let (mut at, mut found) = (text, null_mut());
    loop {
        if *at == byte as u8 {
            found = at;
        }
        if *at == 0 {
            return found;
        }
        at = at.add(1);
    }
}
