//! Host tests for the Linux ABI pieces of the Open Runtime that have no
//! kernel calls: signal.rs (dispositions, masks, queues, timers, wait
//! statuses, the kill rule, "#!" lines) and elf.rs (the loader's header
//! checks, PT_INTERP). The rt_sigframe layout and the signal gate are
//! runtime/arch's, tested in runtime/arch/tests/host.rs. Run by `make test-unit`:
//!     rustc --edition=2021 --test -O runtime/open/tests/abi_host.rs -o build/tests/abi/host
#![allow(dead_code)]
extern crate alloc;

#[path = "../signal.rs"]
mod signal;
#[path = "../elf.rs"]
mod elf;
#[path = "../vma.rs"]
mod vma;
#[path = "../cmsg.rs"]
mod cmsg;
// The programs these tests read.
mod elf64;
use elf64::{file, Phdr, PT_INTERP, PT_LOAD, PT_PHDR};

use signal::*;

#[test]
fn dispositions_follow_linux() {
    let dfl = Action::default();
    let ign = Action { handler: SIG_IGN, ..dfl };
    let caught = Action { handler: 0x1000, ..dfl };
    assert_eq!(disposition(&dfl, SIGCHLD), Disposition::Ignore);
    assert_eq!(disposition(&dfl, 23), Disposition::Ignore); // SIGURG
    assert_eq!(disposition(&dfl, 28), Disposition::Ignore); // SIGWINCH
    assert_eq!(disposition(&dfl, SIGSEGV), Disposition::Terminate { core: true });
    assert_eq!(disposition(&dfl, 15), Disposition::Terminate { core: false });
    assert_eq!(disposition(&dfl, 34), Disposition::Terminate { core: false }); // real-time
    assert_eq!(disposition(&dfl, 20), Disposition::Stop);
    assert_eq!(disposition(&ign, 15), Disposition::Ignore);
    assert_eq!(disposition(&caught, 10), Disposition::Handle);
    // SIGKILL and SIGSTOP cannot be caught or ignored, whatever the table says.
    assert_eq!(disposition(&caught, SIGKILL), Disposition::Terminate { core: false });
    assert_eq!(disposition(&ign, SIGSTOP), Disposition::Stop);
}

#[test]
fn masks_never_hold_kill_or_stop() {
    assert_eq!(bit(1), 1);
    assert_eq!(bit(64), 1 << 63);
    assert_eq!(bit(0), 0);
    assert_eq!(bit(65), 0);
    let all = u64::MAX;
    assert_eq!(mask_change(0, 0, all).unwrap() & UNBLOCKABLE, 0);
    assert_eq!(mask_change(all & !UNBLOCKABLE, 1, bit(10)).unwrap(), all & !UNBLOCKABLE & !bit(10));
    assert_eq!(mask_change(bit(3), 2, bit(5)).unwrap(), bit(5));
    assert_eq!(mask_change(0, 3, 0), None);
    let a = Action { handler: 0x1000, mask: bit(12) | bit(SIGKILL), ..Default::default() };
    assert_eq!(handler_mask(bit(2), &a, 10), bit(2) | bit(12) | bit(10));
    let nodefer = Action { flags: SA_NODEFER, ..a };
    assert_eq!(handler_mask(0, &nodefer, 10), bit(12));
    let t: Thread<()> = Thread::new(u64::MAX);
    assert_eq!(t.blocked & UNBLOCKABLE, 0);
}

#[test]
fn queues_hold_standard_signals_once_and_faults_first() {
    let mut q = Vec::new();
    let i = |signo| Info { signo, ..Default::default() };
    assert!(queue(&mut q, i(10)));
    assert!(!queue(&mut q, i(10)), "a standard signal is pending at most once");
    assert!(queue(&mut q, i(40)));
    assert!(queue(&mut q, i(40)), "real-time signals queue");
    assert!(queue(&mut q, i(2)));
    assert!(queue(&mut q, i(SIGSEGV)));
    assert!(!queue(&mut q, i(0)) && !queue(&mut q, i(65)));
    assert_eq!(set_of(&q), bit(10) | bit(40) | bit(2) | bit(SIGSEGV));
    // A fault goes before lower numbers; then the lowest; blocked ones wait.
    assert_eq!(take(&mut q, u64::MAX).unwrap().signo, SIGSEGV);
    assert_eq!(take(&mut q, !bit(2)).unwrap().signo, 10);
    assert_eq!(take(&mut q, u64::MAX).unwrap().signo, 2);
    assert_eq!(take(&mut q, u64::MAX).unwrap().signo, 40);
    assert_eq!(take(&mut q, u64::MAX).unwrap().signo, 40);
    assert_eq!(take(&mut q, u64::MAX), None);
    for _ in 0..100 {
        queue(&mut q, i(50));
    }
    assert_eq!(q.len(), 64, "the queue is bounded");
}

#[test]
fn ignoring_a_signal_discards_it() {
    let mut p: Proc<u32> = Proc::new(1);
    queue(&mut p.pending, Info { signo: 10, ..Default::default() });
    p.set_action(10, Action { handler: 0x1000, ..Default::default() });
    assert_eq!(p.pending.len(), 1);
    p.set_action(10, Action { handler: SIG_IGN, ..Default::default() });
    assert!(p.pending.is_empty());
    p.set_action(12, Action { handler: 0x2000, mask: u64::MAX, ..Default::default() });
    assert_eq!(p.action(12).mask & UNBLOCKABLE, 0);
    assert_eq!(p.action(0), Action::default());
    assert_eq!(p.action(99), Action::default());
}

#[test]
fn exec_and_fork_keep_what_linux_keeps() {
    let mut p: Proc<u32> = Proc::new(7);
    p.set_action(10, Action { handler: 0x1000, flags: SA_RESTART, ..Default::default() });
    p.set_action(13, Action { handler: SIG_IGN, ..Default::default() });
    p.timers.push(Timer { id: 0, at: 5, ..Default::default() });
    p.timers.push(Timer { id: ITIMER, at: 9, ..Default::default() });
    p.cloexec.push(3);
    p.children.push(Child { pid: 200, status: None, exit_signal: SIGCHLD });
    queue(&mut p.pending, Info { signo: 12, ..Default::default() });
    let child = p.fork_copy(100);
    assert_eq!(child.ppid, 100);
    assert_eq!(child.action(10).handler, 0x1000);
    assert!(child.pending.is_empty() && child.children.is_empty() && child.timers.is_empty());
    assert_eq!(child.cloexec, vec![3]);
    p.exec_reset();
    assert_eq!(p.action(10), Action::default(), "caught signals go back to the default");
    assert_eq!(p.action(13).handler, SIG_IGN, "ignored ones stay ignored");
    assert_eq!(p.timers.len(), 1);
    assert_eq!(p.timers[0].id, ITIMER, "the interval timer survives exec");
    assert_eq!(p.pending.len(), 1);
    assert_eq!(p.children.len(), 1);
    assert!(p.cloexec.is_empty());
}

#[test]
fn sigreturn_and_sigaltstack_change_the_alternate_stack_by_one_rule() {
    // A handler that edits uc_stack changes the thread's alternate stack on
    // return (Linux restore_altstack), by sigaltstack's own rules.
    let alt = AltStack { sp: 0x7000_0000, size: 0x4000, flags: 0 };
    let new = AltStack { sp: 0x6000_0000, size: 0x8000, flags: 0 };
    assert_eq!(alt_change(alt, 0xbe00_0000, 0x6000_0000, 0, 0x8000), Ok(new));
    assert_eq!(alt_change(alt, 0xbe00_0000, 0, SS_DISABLE, 0), Ok(AltStack::default()));
    // uc_stack as written (SS_ONSTACK reported): the same stack.
    assert_eq!(alt_change(alt, 0xbe00_0000, 0x7000_0000, SS_ONSTACK, 0x4000), Ok(alt));
    // Still on it: refused (sigreturn leaves it as it was).
    assert_eq!(alt_change(alt, 0x7000_1000, 0, SS_DISABLE, 0), Err(-1));
    assert_eq!(alt_change(alt, 0xbe00_0000, 0x6000_0000, 0, 256), Err(-12));
    assert_eq!(alt_change(alt, 0xbe00_0000, 0x6000_0000, 8, 0x8000), Err(-22));
    // Stacks lie above 4 GiB (vma::Layout); one that wraps is EFAULT.
    assert_eq!(alt_change(alt, 0xbe00_0000, 1 << 32, 0, 0x8000), Ok(AltStack { sp: 1 << 32, size: 0x8000, flags: 0 }));
    assert_eq!(alt_change(alt, 0xbe00_0000, u64::MAX - 0x100, 0, 0x8000), Err(-14));
}

#[test]
fn restart_rules() {
    assert!(restarts(3, SA_RESTART)); // read
    assert!(restarts(114, SA_RESTART)); // wait4
    assert!(restarts(240, SA_RESTART)); // futex
    assert!(!restarts(3, 0), "without SA_RESTART: EINTR");
    for never in [168, 336, 414, 142, 252, 346, 162, 265, 407, 179, 29, 177, 283] {
        assert!(!restarts(never, SA_RESTART), "{never} never restarts");
    }
}

#[test]
fn timers_fire_and_count_overruns() {
    let mut t = Timer { id: 0, at: 1000, every: 0, sig: SIGALRM, ..Default::default() };
    assert!(!t.expire(999));
    assert_eq!(t.left(400), 600);
    assert!(t.expire(1000));
    assert_eq!(t.at, 0, "a one-shot timer disarms");
    assert!(!t.expire(5000));
    assert_eq!(t.left(5000), 0);
    let ms = TIMER_MIN;
    let mut p = Timer { id: 1, at: 10 * ms, every: ms, ..Default::default() };
    assert!(p.expire(10 * ms + 50));
    assert_eq!((p.at, p.overrun), (11 * ms, 0));
    assert!(p.expire(14 * ms + 200));
    assert_eq!((p.at, p.overrun), (15 * ms, 3));
    assert_eq!(soonest(&[t, p], 0), Some(15 * ms));
    assert_eq!(soonest(&[t], 0), None);
    assert_eq!(free_id(&[p]), Some(0));
    let full: Vec<Timer> = (0..32).map(|id| Timer { id, ..Default::default() }).collect();
    assert_eq!(free_id(&full), None);
}

#[test]
fn wait_statuses_and_matching() {
    assert_eq!(exited(7), 0x700);
    assert_eq!(exited(-1), 0xff00);
    assert_eq!(signaled(SIGSEGV, true), 0x8b);
    assert_eq!(signaled(9, false), 9);
    assert_eq!(child_code(exited(3)), (CLD_EXITED, 3));
    assert_eq!(child_code(signaled(9, false)), (CLD_KILLED, 9));
    assert_eq!(child_code(signaled(11, true)), (CLD_DUMPED, 11));
    let kids = [Child { pid: 201, status: None, exit_signal: SIGCHLD }, Child { pid: 202, status: Some(0x100), exit_signal: SIGCHLD }];
    assert_eq!(wait_pick(&kids, -1, 100), Ok(Some(1)));
    assert_eq!(wait_pick(&kids, 201, 100), Ok(None));
    assert_eq!(wait_pick(&kids, 202, 100), Ok(Some(1)));
    assert_eq!(wait_pick(&kids, 0, 100), Ok(Some(1)));
    assert_eq!(wait_pick(&kids, -100, 100), Ok(Some(1)));
    assert_eq!(wait_pick(&kids, 300, 100), Err(()));
    assert_eq!(wait_pick(&kids, -55, 100), Err(()));
    assert_eq!(wait_pick(&[], -1, 100), Err(()));
}

#[test]
fn apps_signal_only_themselves_and_their_descendants() {
    assert!(may_signal(100, 100, &[]));
    assert!(may_signal(100, 300, &[200, 100]));
    assert!(!may_signal(100, 300, &[200, 1]));
    assert!(!may_signal(300, 100, &[1]), "a child may not signal its parent");
    assert!(!may_signal(100, 101, &[1]), "nor one app another");
}

#[test]
fn shebang_lines() {
    assert_eq!(shebang(b"\x7fELF"), None);
    assert_eq!(shebang(b"#!/bin/python3\nprint(1)"), Some(Ok(("/bin/python3", None))));
    assert_eq!(shebang(b"#! /bin/sh -e -x\n"), Some(Ok(("/bin/sh", Some("-e -x")))));
    assert_eq!(shebang(b"#!/bin/sh"), Some(Ok(("/bin/sh", None))));
    assert_eq!(shebang(b"#!\n"), Some(Err(())));
    let mut long = b"#!/".to_vec();
    long.extend(std::iter::repeat(b'a').take(300));
    assert_eq!(shebang(&long), Some(Err(())));
}

// ---- elf.rs ----

/// A program's code, as most of these tests have it.
const TEXT: Phdr = (PT_LOAD, 5, 0, 0x40_0000, 0x200, 0x200);

#[test]
fn a_program_is_planned_from_its_headers() {
    let data = (PT_LOAD, 6, 0x200, 0x41_0200, 0x40, 0x2000);
    let p = elf::plan(&file(2, 0x40_1234, &[TEXT, data], &[0u8; 0x300])).unwrap();
    assert!(!p.pie && !p.interp && !p.mixed_pages());
    assert_eq!((p.entry, p.phentsize, p.phnum, p.segs.len()), (0x40_1234, 56, 2, 2));
    assert_eq!(p.segs[1], elf::Seg { vaddr: 0x41_0200, offset: 0x200, filesz: 0x40, memsz: 0x2000, flags: 6 });
    assert_eq!(p.span(), (0x40_0000, 0x41_3000));
    assert_eq!(p.phdr_at(0), 0x40_0000 + 64, "headers found in the first segment");
    // PT_PHDR says where they are, in a position-independent program too.
    let pie = elf::plan(&file(3, 0x100, &[(PT_PHDR, 4, 64, 64, 112, 112), (PT_LOAD, 5, 0, 0, 0x200, 0x200)], &[0u8; 0x200])).unwrap();
    assert!(pie.pie && !pie.interp && pie.loader_ok());
    assert_eq!(pie.phdr_at(0x5555_0000_0000), 0x5555_0000_0040);
    // Dynamically linked against musl's loader: not a loader itself.
    let p = elf::plan(&dynamic_program()).unwrap();
    assert!(p.pie && p.interp && !p.loader_ok());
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
    for seed in [[0u8; 24], [0x55; 24], [0xff; 24]] {
        let l = vma::Layout::random(&seed);
        let mut vmas = Vec::new();
        for s in &plan.segs {
            elf::region(&mut vmas, s, l.pie_base, l.mmap_base).unwrap();
        }
        assert_eq!(vmas[0], vma::Vma { start: l.pie_base, end: l.pie_base + 0x1000, prot: vma::PROT_READ | vma::PROT_EXEC });
        assert!(vmas.iter().all(|v| v.start >= 1 << 32 && v.end <= l.mmap_base) && !vma::mixed(&vmas));
        assert_eq!(elf::region(&mut vmas, &plan.segs[1], l.mmap_base - 0x1000, l.mmap_base), Err("segment too high"));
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
    // Code and data on one 4 KiB page: the headers are fine, the loader refuses it.
    let mixed = file(2, 0, &[TEXT, (PT_LOAD, 6, 0x200, 0x40_0200, 0x10, 0x10)], &[0u8; 0x210]);
    assert!(elf::plan(&mixed).unwrap().mixed_pages());
}

#[test]
fn only_musls_loader_may_be_the_interpreter() {
    let at = 64 + 2 * 56;
    let named = |name: &[u8]| {
        let mut tail = name.to_vec();
        let n = tail.len() as u64;
        tail.resize(0x200, 0);
        elf::plan(&file(3, 0, &[(PT_INTERP, 4, at, 0, n, n), TEXT], &tail))
    };
    assert_eq!(elf::LOADER, "/lib/ld-musl-aarch64.so.1");
    assert!(named(b"/lib/ld-musl-aarch64.so.1\0").is_ok_and(|p| p.interp));
    for (name, why) in [
        (&b"/lib/ld-linux-aarch64.so.1\0"[..], "glibc's loader"),
        (b"/system/bin/linker64\0", "Android's linker"),
        (b"/lib/ld-musl-armhf.so.1\0", "the 32-bit loader"),
        (b"/lib/ld-musl-aarch64.so.1", "not NUL-terminated"),
        (b"/lib/ld-musl-aarch64.so.1x\0", "a longer name"),
        (b"/tmp/ld-musl-aarch64.so.1\0", "an app-written copy elsewhere"),
        (b"lib/ld-musl-aarch64.so.1\0", "a relative path"),
    ] {
        assert!(named(name).unwrap_err().contains("unsupported loader"), "{why}");
    }
    // Pointing outside the file, or twice.
    let mut tail = b"/lib/ld-musl-aarch64.so.1\0".to_vec();
    let n = tail.len() as u64;
    tail.resize(0x200, 0);
    assert!(elf::plan(&file(3, 0, &[(PT_INTERP, 4, u64::MAX - 0xf, 0, n, n), TEXT], &tail)).is_err());
    assert!(elf::plan(&file(3, 0, &[(PT_INTERP, 4, at, 0, u64::MAX, u64::MAX), TEXT], &tail)).is_err());
    let twice = (PT_INTERP, 4, at + 56, 0, n, n);
    assert!(elf::plan(&file(3, 0, &[twice, TEXT, (PT_PHDR, 4, 64, 64, 168, 168)], &tail)).is_ok(), "once is fine there");
    assert!(elf::plan(&file(3, 0, &[twice, twice, TEXT], &tail)).is_err());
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
    let base = dynamic_program();
    assert!(elf::plan(&base).is_ok_and(|p| p.interp));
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
            let _ = (p.span(), p.phdr_at(next().into()));
        }
    }
}

/// A dynamically linked program that names musl's loader.
fn dynamic_program() -> Vec<u8> {
    let mut path = elf::LOADER.as_bytes().to_vec();
    path.push(0);
    let n = path.len() as u64;
    path.resize(0x200, 0);
    file(3, 0x10000, &[(PT_INTERP, 4, 64 + 2 * 56, 0, n, n), (PT_LOAD, 5, 0, 0x10000, 0x200, 0x200)], &path)
}

/// musl's libc.so (the loader) as an image build makes it (tools/build_initfs.py):
/// the shipped dry run (elf::check, what execve and the loader use) must take it.
#[test]
fn the_shipped_loader_passes_the_wx_rules() {
    let Ok(data) = std::fs::read("build/open-toolchain/aarch64/musl-shared/lib/libc.so") else {
        eprintln!("skipping: musl's libc.so has not been built (a dynamically linked app's image build makes it)");
        return;
    };
    let p = elf::plan(&data).expect("the loader's headers");
    assert!(p.loader_ok());
    for seed in 0..64u8 {
        let layout = vma::Layout::random(&[seed; 24]);
        elf::check(&dynamic_program(), Some(&data), &layout).expect("libc.so as the loader");
    }
}

/// execve's dry run refuses, before the caller is torn down, every image
/// the loader would refuse after: code sharing a 64 KiB page with data
/// (which elf::plan alone lets through), a segment above the program area,
/// a missing or bad loader.
#[test]
fn the_dry_run_finds_what_the_loader_refuses() {
    let layout = vma::Layout::fixed();
    let text = (PT_LOAD, 5, 0, 0x10000, 0x200, 0x200);
    let elf_file = |kind: u16, phdrs: &[Phdr]| file(kind, 0x10000, phdrs, &[0u8; 0x200]);
    let ok = elf_file(2, &[text, (PT_LOAD, 6, 0x100, 0x20000, 0x40, 0x2000)]);
    assert_eq!(elf::check(&ok, None, &layout), Ok(()));
    // Data in the same 64 KiB page as the code, not the same 4 KiB page.
    let mixed = elf_file(2, &[text, (PT_LOAD, 6, 0x100, 0x18100, 0x40, 0x2000)]);
    assert!(elf::plan(&mixed).is_ok(), "the headers alone are fine");
    assert_eq!(elf::check(&mixed, None, &layout), Err("code shares a 64 KiB page with data"));
    // Data in the code's own 4 KiB page.
    assert!(elf::check(&elf_file(2, &[text, (PT_LOAD, 6, 0x100, 0x10100, 0x40, 0x100)]), None, &layout).is_err());
    // Past the program area (the mmap area starts at MMAP_BASE).
    let high = elf_file(2, &[(PT_LOAD, 5, 0, vma::MMAP_BASE - 0x1000, 0x200, 0x2000)]);
    assert_eq!(elf::check(&high, None, &layout), Err("segment too high"));
    // A dynamically linked program needs a loader that keeps the rules too.
    let prog = dynamic_program();
    assert_eq!(elf::check(&prog, None, &layout), Err(elf::NO_LOADER));
    let ld_text = (PT_LOAD, 5, 0, 0, 0x200, 0x200);
    let ld = elf_file(3, &[ld_text, (PT_LOAD, 6, 0x100, 0x10000, 0x40, 0x1000)]);
    assert_eq!(elf::check(&prog, Some(&ld), &layout), Ok(()));
    let ld_mixed = elf_file(3, &[ld_text, (PT_LOAD, 6, 0x100, 0x8000, 0x40, 0x1000)]);
    assert!(elf::check(&prog, Some(&ld_mixed), &layout).is_err());
    assert_eq!(elf::check(&prog, Some(&prog), &layout), Err(elf::NOT_LOADER), "a loader with an interpreter");
}

/// A timer of a few microseconds must not keep the runtime awake: periods
/// and first expiries are at least TIMER_MIN, a timer that somehow has a
/// shorter one still moves on by TIMER_MIN, and the run loop is never asked
/// to look again sooner than TIMER_MIN from now.
#[test]
fn timers_have_a_floor() {
    assert_eq!(timer_ns(0), 0);
    assert_eq!(timer_ns(1), TIMER_MIN);
    assert_eq!(timer_ns(1000), TIMER_MIN);
    assert_eq!(timer_ns(5 * TIMER_MIN), 5 * TIMER_MIN);
    // A 1 us periodic timer (as setitimer(1us, 1us) asked before the clamp).
    let mut t = Timer { id: ITIMER, at: 100, every: 1000, sig: SIGALRM, ..Default::default() };
    let mut now = 100;
    let mut fired = 0;
    for _ in 0..1000 {
        if t.expire(now) {
            fired += 1;
        }
        assert!(t.at >= now + TIMER_MIN || t.at > now, "re-armed in the past");
        now += 1000; // the loop spinning every microsecond
    }
    // 1 ms of spinning: at most a couple of expiries, not a thousand.
    assert!(fired <= 2, "fired {fired} times in 1 ms");
    // Overdue timers do not make the loop spin either.
    let late = Timer { id: 0, at: 5, every: 0, ..Default::default() };
    assert_eq!(soonest(&[late], 1_000_000_000), Some(1_000_000_000 + TIMER_MIN));
}

/// A SIGSEGV handler that returns to the same fault: rt_sigreturn (which
/// ends every handler) must not reset the fault count, other calls do.
#[test]
fn sigreturn_does_not_reset_the_fault_count() {
    assert!(!fault_reset(173));
    assert!(fault_reset(4));
    assert!(fault_reset(162));
    let mut t: Thread<()> = Thread::new(0);
    let mut rounds = 0;
    // fault -> handler -> rt_sigreturn -> the same fault, as syscall() and fault_signal count them.
    while t.faults <= FAULT_LIMIT {
        t.faults += 1; // fault_signal
        if fault_reset(173) {
            t.faults = 0; // syscall() at the gate's rt_sigreturn
        }
        rounds += 1;
        assert!(rounds < 10 * FAULT_LIMIT, "the re-fault loop never ends");
    }
    assert_eq!(rounds, FAULT_LIMIT + 1);
}

#[test]
fn alignment_faults_are_told_apart() {
    // ESR_EL1 of a data abort from EL0: DFSC in the low six bits; WnR (bit 6)
    // and the exception class above it do not matter.
    assert!(alignment_fault(0x21));
    assert!(alignment_fault(0x9200_0061));
    assert!(!alignment_fault(0x9200_0006)); // translation fault, level 2
    assert!(!alignment_fault(0x9200_0047)); // translation fault, level 3, a write
    assert!(!alignment_fault(0x9200_004f)); // permission fault, level 3
    assert!(!alignment_fault(0x9200_0001)); // address size fault
    assert!(!alignment_fault(0x9200_0011)); // tag check fault
}

#[test]
fn zombies_and_children_are_capped() {
    let mut kids = Vec::new();
    while room_for_child(&kids) {
        kids.push(Child { pid: 100 + kids.len() as u32, status: Some(0), exit_signal: SIGCHLD });
        assert!(kids.len() <= 1000, "children are never capped");
    }
    assert_eq!(kids.len(), MAX_CHILDREN);
    // Reaping one makes room again.
    let k = wait_pick(&kids, -1, 1).unwrap().unwrap();
    kids.remove(k);
    assert!(room_for_child(&kids));
}

/// Violet Shield sees the program that runs, never argv[0].
#[test]
fn shield_sees_the_real_program() {
    let s = |v: &[&str]| v.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    assert_eq!(exec_line("/tmp/payload", &s(&["/apps/home"])), "/tmp/payload");
    assert_eq!(exec_line("/tmp/payload", &s(&["/apps/home", "-x"])), "/tmp/payload -x");
    // A script: execve has put the interpreter first and the script after it.
    assert_eq!(exec_line("/bin/python3", &s(&["/bin/python3", "/tmp/s.py", "a"])), "/bin/python3 /tmp/s.py a");
}
