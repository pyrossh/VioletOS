//! From a native app's first instruction to its `main`.
//!
//! The process manager (system/procmgr/procmgr.rs `load_finish`) starts a
//! program with its arguments, environment and auxiliary vector on the stack.
//! It is a static position-independent executable at a random address, so it
//! first adds that address to its own pointers; until then no code here may
//! read one (no static, no call through a table).
use crate::{call, ops, thread};
use core::arch::global_asm;
use core::ptr;

global_asm!(
    ".globl _start",
    ".type _start, %function",
    "_start:",
    "mov x29, xzr",
    "mov x30, xzr",
    "mov x0, sp",
    "adrp x1, _DYNAMIC",
    "add x1, x1, :lo12:_DYNAMIC",
    "adrp x2, __ehdr_start",
    "add x2, x2, :lo12:__ehdr_start",
    "b {start}",
    start = sym start,
);

/// tools/elf_check.py lets a program into the image only with this mark: it
/// makes its RELRO read-only (`seal`), as tools/relro_seal.rs does for the
/// programs that start with musl.
#[no_mangle]
#[used]
static VIOLET_RELRO_SEAL: [u8; 20] = *b"violet:relro-seal:1\0";

const PAGE: u64 = 4096;
const PT_TLS: u32 = 7;
const PT_GNU_RELRO: u32 = 0x6474_e552;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const R_AARCH64_NONE: u64 = 0;
const R_AARCH64_RELATIVE: u64 = 1027;
const AT_PHDR: u64 = 3;
const AT_PHNUM: u64 = 5;
const AT_SYSINFO_EHDR: u64 = 33;

/// An ELF64 program header.
#[repr(C)]
struct Header {
    kind: u32,
    flags: u32,
    offset: u64,
    address: u64,
    physical: u64,
    in_file: u64,
    in_memory: u64,
    align: u64,
}

extern "C" {
    /// The standard library's own start: runs `main`, then exits.
    fn runtime_entry(argc: i32, argv: *const *const u8, env: *const *const u8) -> !;
}

/// Stop where nothing can be reported yet.
fn stop() -> ! {
    loop {
        unsafe { call::on(ops::MAIN_ENDPOINT, ops::EXIT, 134, 0, 0, 0) };
    }
}

/// Add `base` to every pointer the linker left for the start code.
///
/// # Safety
/// Once, before anything reads such a pointer.
unsafe fn relocate(mut dynamic: *const [u64; 2], base: u64) {
    let (mut table, mut bytes) = (0, 0);
    unsafe {
        while (*dynamic)[0] != 0 {
            match (*dynamic)[0] {
                DT_RELA => table = (*dynamic)[1],
                DT_RELASZ => bytes = (*dynamic)[1],
                _ => {}
            }
            dynamic = dynamic.add(1);
        }
        let entries = base.wrapping_add(table) as *const [u64; 3];
        let mut k = 0;
        while k < bytes as usize / 24 {
            let [offset, info, addend] = *entries.add(k);
            match info {
                R_AARCH64_RELATIVE => (base.wrapping_add(offset) as *mut u64).write_unaligned(base.wrapping_add(addend)),
                R_AARCH64_NONE => {}
                _ => stop(),
            }
            k += 1;
        }
    }
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

unsafe extern "C" fn start(sp: *const u64, dynamic: *const [u64; 2], base: u64) -> ! {
    unsafe {
        relocate(dynamic, base);
        run(sp, base)
    }
}

/// The rest, with every pointer in place. Not inlined: nothing of it may be
/// moved before the relocation.
#[inline(never)]
unsafe fn run(sp: *const u64, base: u64) -> ! {
    unsafe {
        let argc = *sp as usize;
        let argv = sp.add(1);
        let env = argv.add(argc + 1);
        let mut at = env;
        while *at != 0 {
            at = at.add(1);
        }
        let mut aux = at.add(1) as *const [u64; 2];
        let (mut headers, mut count) = (ptr::null::<Header>(), 0);
        while (*aux)[0] != 0 {
            match (*aux)[0] {
                AT_PHDR => headers = (*aux)[1] as *const Header,
                AT_PHNUM => count = (*aux)[1] as usize,
                AT_SYSINFO_EHDR => crate::abi::set_clock_page((*aux)[1]),
                _ => {}
            }
            aux = aux.add(1);
        }
        if headers.is_null() {
            stop();
        }
        let headers = core::slice::from_raw_parts(headers, count);
        if let Some(h) = headers.iter().find(|h| h.kind == PT_TLS) {
            thread::set_template(thread::Template {
                image: base.wrapping_add(h.address) as *const u8,
                in_file: h.in_file as usize,
                in_memory: h.in_memory as usize,
                address: h.address as usize,
                align: h.align as usize,
            });
        }
        let Some(control) = thread::main_storage() else { stop() };
        (*control).endpoint = ops::MAIN_ENDPOINT;
        call::set_control(control);
        match headers.iter().find(|h| h.kind == PT_GNU_RELRO) {
            Some(h) => seal(base.wrapping_add(h.address), h.in_memory),
            None => stop(),
        }
        runtime_entry(argc as i32, argv.cast(), env.cast())
    }
}

/// Make the constant pointer tables read-only from here on (whole pages, as
/// tools/relro_seal.rs `relro_range`), or stop.
fn seal(from: u64, bytes: u64) {
    unsafe { ptr::read_volatile(ptr::addr_of!(VIOLET_RELRO_SEAL).cast::<u8>()) };
    let (start, end) = (from & !(PAGE - 1), (from + bytes) & !(PAGE - 1));
    if end > start && unsafe { call::call(ops::PROTECT, ops::PROT_READ, start, end - start, 0) } != 0 {
        stop();
    }
}
