//! Host tests for elf.rs, the program loader's checks: which files are
//! programs, and where their parts go. Run by `make test-unit`:
//!     rustc --edition=2021 --test -O runtime/open/tests/elf_host.rs -o build/tests/elf/host
#![allow(dead_code)]
extern crate alloc;

#[path = "../elf.rs"]
mod elf;
#[path = "../vma.rs"]
mod vma;
// The programs these tests read.
mod elf64;
use elf64::{file, Phdr, PT_INTERP, PT_LOAD, PT_PHDR};

/// A program's code, as most of these tests have it.
const TEXT: Phdr = (PT_LOAD, 5, 0, 0x40_0000, 0x200, 0x200);

#[test]
fn a_program_is_planned_from_its_headers() {
    let data = (PT_LOAD, 6, 0x200, 0x41_0200, 0x40, 0x2000);
    let p = elf::plan(&file(2, 0x40_1234, &[TEXT, data], &[0u8; 0x300])).unwrap();
    assert!(!p.pie);
    assert_eq!((p.entry, p.phentsize, p.phnum, p.segs.len()), (0x40_1234, 56, 2, 2));
    assert_eq!(p.segs[1], elf::Seg { vaddr: 0x41_0200, offset: 0x200, filesz: 0x40, memsz: 0x2000, flags: 6 });
    assert_eq!(p.phdr_at(0), 0x40_0000 + 64, "headers found in the first segment");
    // PT_PHDR says where they are, in a position-independent program too.
    let pie = elf::plan(&file(3, 0x100, &[(PT_PHDR, 4, 64, 64, 112, 112), (PT_LOAD, 5, 0, 0, 0x200, 0x200)], &[0u8; 0x200])).unwrap();
    assert!(pie.pie);
    assert_eq!(pie.phdr_at(0x5555_0000_0000), 0x5555_0000_0040);
}

#[test]
fn a_plan_keeps_whole_addresses() {
    // Above 4 GiB: kept as it is, never cut to its low word.
    let high = file(2, 0x1_0000_0000, &[(PT_LOAD, 5, 0, 0x1_0000_0000, 0x200, 0x200)], &[0u8; 0x200]);
    assert_eq!(elf::plan(&high).unwrap().segs[0].vaddr, 0x1_0000_0000);
    let huge = file(3, 0, &[(PT_LOAD, 6, 0, 0, 0x100, 0x1_0000_0000)], &[0u8; 0x100]);
    assert_eq!(elf::plan(&huge).unwrap().segs[0].memsz, 0x1_0000_0000);
    // A PIE at any layout's base: its regions are 47-bit addresses in the
    // program band under the W^X rules; past the band it is refused.
    let pie = file(3, 0, &[(PT_LOAD, 5, 0, 0, 0x200, 0x200), (PT_LOAD, 6, 0x200, 0x1_0200, 0x40, 0x2000)], &[0u8; 0x300]);
    let plan = elf::plan(&pie).unwrap();
    for seed in [[0u8; 20], [0x55; 20], [0xff; 20]] {
        let l = vma::Layout::random(&seed);
        let vmas = elf::regions(&plan, l.pie_base, l.mmap_base).unwrap();
        assert_eq!(vmas[0], vma::Vma { start: l.pie_base, end: l.pie_base + 0x1000, prot: vma::PROT_READ | vma::PROT_EXEC });
        assert!(vmas.iter().all(|v| v.start >= 1 << 32 && v.end <= l.mmap_base) && !vma::mixed(&vmas));
        assert_eq!(elf::regions(&plan, l.mmap_base - 0x1000, l.mmap_base), Err("segment too high"));
    }
}

#[test]
fn bad_headers_are_refused() {
    let ok = file(2, 0x40_0000, &[TEXT], &[0u8; 0x200]);
    assert!(elf::plan(&ok).is_ok());
    let why = |f: &[u8]| elf::plan(f).unwrap_err();
    let patch = |at: usize, bytes: &[u8]| {
        let mut f = ok.clone();
        f[at..at + bytes.len()].copy_from_slice(bytes);
        elf::plan(&f).unwrap_err()
    };
    assert_eq!(why(&ok[..60]), "not a 64-bit little-endian ELF file", "cut short");
    assert_eq!(patch(4, &[1]), "not a 64-bit little-endian ELF file", "a 32-bit one");
    assert_eq!(patch(5, &[2]), "not a 64-bit little-endian ELF file", "a big-endian one");
    assert_eq!(patch(18, &[62]), "not an AArch64 executable", "x86-64");
    assert_eq!(patch(18, &[40]), "not an AArch64 executable", "32-bit ARM");
    assert_eq!(patch(16, &[1]), "not an executable", "ET_REL");
    assert_eq!(patch(56, &[200]), "bad program headers", "more than the file holds");
    assert_eq!(patch(32, &u64::MAX.to_le_bytes()), "bad program headers", "phoff overflows");
    let one = |h: Phdr, tail: usize| why(&file(2, 0, &[h], &vec![0u8; tail]));
    assert_eq!(one((PT_LOAD, 7, 0, 0x40_0000, 0x200, 0x200), 0x200), "a segment is writable and executable");
    assert_eq!(one((PT_LOAD, 5, 0x100, 0x40_0000, u64::MAX - 0x80, u64::MAX - 0x80), 0), "bad segment", "offset + filesz overflows");
    assert_eq!(one((PT_LOAD, 5, 0, 0x40_0000, 0x300, 0x200), 0x400), "bad segment", "filesz > memsz");
    assert_eq!(one((PT_LOAD, 6, 0, vma::USER_TOP - 0x1000, 0x10, 0x2000), 0x10), "segment too high", "past user space");
    assert_eq!(one((PT_LOAD, 6, 0, u64::MAX - 0xfff, 0x10, 0x2000), 0x10), "segment too high", "its end wraps");
    assert_eq!(one((PT_PHDR, 4, 64, 64, 56, 56), 0), "no loadable segments");
    let many: Vec<Phdr> = (0..17u64).map(|i| (PT_LOAD, 4, 0, i << 16, 0x10, 0x10)).collect();
    assert_eq!(why(&file(2, 0, &many, &[0u8; 0x10])), "too many segments");
    assert!(elf::plan(&file(2, 0, &many[..16], &[0u8; 0x10])).is_ok());
}

/// A program that names a loader to start in its place is not one of ours,
/// whichever loader it is and wherever the name lies.
#[test]
fn a_program_that_needs_a_loader_is_refused() {
    let named = |name: &[u8], at: u64, len: u64| {
        let mut tail = name.to_vec();
        tail.resize(0x200, 0);
        elf::plan(&file(3, 0, &[(PT_INTERP, 4, at, 0, len, len), TEXT], &tail)).map(|_| ())
    };
    let at = 64 + 2 * 56;
    for name in [&b"/lib/ld-musl-aarch64.so.1\0"[..], b"/lib/ld-linux-aarch64.so.1\0", b"/system/bin/linker64\0", b""] {
        assert_eq!(named(name, at, name.len() as u64), Err("it needs a dynamic loader, which VioletOS does not have"));
    }
    assert!(named(b"/lib/ld.so\0", u64::MAX - 0xf, 11).is_err() && named(b"/lib/ld.so\0", at, u64::MAX).is_err());
}

#[test]
fn random_bytes_never_panic() {
    // The loader parses app files inside the runtime: no input may crash it.
    let mut seed = 0x9e37_79b9u32;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let base = file(3, 0x10000, &[(PT_PHDR, 4, 64, 64, 112, 112), (PT_LOAD, 5, 0, 0x10000, 0x200, 0x200)], &[0u8; 0x200]);
    assert!(elf::plan(&base).is_ok());
    for _ in 0..20000 {
        let mut f = base.clone();
        for _ in 0..1 + next() % 8 {
            let at = next() as usize % f.len();
            f[at] = next() as u8;
        }
        let len = next() as usize % (f.len() + 1);
        let _ = elf::plan(&f[..len]);
        let _ = elf::plan(&f);
        if let Ok(p) = elf::plan(&f) {
            let _ = (p.phdr_at(next().into()), elf::regions(&p, next().into(), vma::MMAP_BASE));
        }
    }
}

/// What the headers alone do not show, found before any memory is touched:
/// code sharing a 64 KiB page with data, and a segment above the program area.
#[test]
fn the_regions_find_what_the_headers_do_not() {
    let regions = |phdrs: &[Phdr]| {
        let plan = elf::plan(&file(2, 0x10000, phdrs, &[0u8; 0x200])).expect("the headers alone are fine");
        elf::regions(&plan, 0, vma::MMAP_BASE).map(|v| v.len())
    };
    let text = (PT_LOAD, 5, 0, 0x10000, 0x200, 0x200);
    assert_eq!(regions(&[text, (PT_LOAD, 6, 0x100, 0x20000, 0x40, 0x2000)]), Ok(2));
    let shared = Err("code shares a 64 KiB page with data");
    // Data in the same 64 KiB page as the code, not the same 4 KiB page.
    assert_eq!(regions(&[text, (PT_LOAD, 6, 0x100, 0x18100, 0x40, 0x2000)]), shared);
    // Data in the code's own 4 KiB page.
    assert_eq!(regions(&[text, (PT_LOAD, 6, 0x100, 0x10100, 0x40, 0x100)]), shared);
    // Past the program area (what a program maps starts at MMAP_BASE).
    assert_eq!(regions(&[(PT_LOAD, 5, 0, vma::MMAP_BASE - 0x1000, 0x200, 0x2000)]), Err("segment too high"));
}
