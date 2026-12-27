# Architecture module

What VioletOS knows about ARM64 and its Linux ABI, in one place: [mod.rs](mod.rs), the files beside it and the generated [linux.rs](linux.rs). It is pure `no_std` Rust with no kernel access, so `make test-unit` runs all of it on the host ([tests/host.rs](tests/host.rs), through [test_host.sh](test_host.sh)); it compiles for `aarch64-unknown-none` on the phone.

ARM64 is the only architecture. There is no `Abi` to choose from: the word is 64 bits, a program is ELF64 for AArch64, and user space ends at 2^47.

| Piece | What it holds |
| --- | --- |
| Constants and `Context` | The word, the ELF machine, the top of user space (`USER_TOP`), stack alignment, the frame sizes the kernel offers (`FRAME_BITS`: 4 KiB, 2 MiB, 1 GiB), the page-table levels (`TABLE_SPANS`), and the kernel's thread context (36 words: `Context`, `start_context`) with the places of the program counter, stack pointer, status register and thread pointer. |
| `decode_syscall`, `syscall_return` | A thread's Linux system call out of the kernel's unknown-syscall fault message, and the reply that returns from it. The number is x8, which needs the [kernel patch](../../kernel/sel4/aarch64/README.md#why-the-system-call-entry-is-patched). |
| `decode_vm_fault` | Read, write or execute, from ESR_EL1. |
| `map_frame` and the `Kernel` trait | Map one frame, creating the page tables the address still lacks, up to three. The kernel is behind a three-method trait; the tests supply a model of seL4's page tables. |
| `Elf` | An ELF64 static executable to a segment list. Refuses other architectures' programs, position-independent ones, writable-and-executable segments, segments outside user space (empty ones included, which are then never handed to a loader) and two segments that share a page, so a page-granular loader never merges protections. `Segment::page_span` is the checked page rounding a loader uses. (The bring-up target's loader; the Open Runtime's is `elf::plan`, below.) |
| `build_stack` | The initial stack: arguments and auxiliary vector. |
| `counter`, `counter_frequency` | The generic timer's virtual counter (`CNTVCT_EL0`). |
| `linux` | `CALLS`: the 156 Linux system calls the runtime has, each with its ARM64 number, the number the Open Runtime's dispatcher knows it by, and whether the arguments and structures are laid out alike on both sides (`Same`, 106 calls) or not (`Words`, 50). Generated from the kernel's own headers by [gen_linux.py](gen_linux.py). |
| `internal_call` | An ARM64 number to the dispatcher's, or None (ENOSYS) for a number the table lacks. |
| `enter64` | A program's call as the dispatcher takes it (below). |
| `native` | A native app's call ([native_ops.rs](native_ops.rs), the whole protocol) as the dispatcher takes it, and its answer in two words. Such an app is no Linux program ([apps/lib/native](../../apps/lib/native/README.md)). |
| `compat` | The structures whose layout differs: `stat` and `rusage` made from the dispatcher's, readers and writers for the ones the dispatcher handles in the app's layout itself (iovec, msghdr, the kernel `sigaction`, `stack_t`, `itimerval`, `sigevent`, a queued siginfo), and mmap's byte offset as pages. |
| `signal64` | The Linux `rt_sigframe` (siginfo, ucontext, sigcontext at 304, `__reserved` at 592 with `fpsimd_context`, `esr_context` for faults and the null record, then the {fp, lr} frame record), `place`/`encode`/`decode` (sigreturn keeps only NZCV of pstate, refuses a misaligned or kernel pc and a frame without its fpsimd record), the registers a handler enters with, and the signal gate's instruction words (q0-q31, FPSR and FPCR into the frame, `blr x3`, back, `rt_sigreturn`) with the fork helper after it. The tests decode the gate's store offsets against the frame. |
| `vdso64` | The apps' vDSO: an ELF64 shared object built at compile time (`IMAGE`: PT_LOAD, PT_DYNAMIC, a SysV hash table, `__kernel_clock_gettime` version `LINUX_2.6.39`), whose code reads CNTVCT_EL0 and the clock data before it (sequence, counter frequency, wall-clock base) and answers CLOCK_REALTIME, MONOTONIC, MONOTONIC_RAW, the two COARSE clocks and BOOTTIME exactly as the runtime's clock_gettime would (`ns`, `time`); any other clock, missing data or an update under way makes the real call (`svc #0`, x8 = 113). `publish` is the writer's side of the sequence. The process manager writes both into the trampoline window's last page, before the signal gate; AT_SYSINFO_EHDR points there. The tests parse it as musl's vdso.c and loader do and run the code natively on an ARM64 Mac. |

## The dispatcher's own numbers

A program makes ARM64 Linux calls and nothing else. The Open Runtime's dispatcher ([syscall.rs](../open/syscall.rs)), the policy and the Shield hooks know each call by a number of their own. It is the one 32-bit ARM Linux gives the call, because the dispatcher was written before the phone was 64-bit and its rules and tests are stated in those numbers; here it is an internal enumeration and nothing more. Only `linux::CALLS` connects the two, a raw number is never passed on (63 is a program's `read` and the dispatcher's `dup2`), and a program cannot use the inner ones.

`enter64` is the edge between the two:

- An app lives above 4 GiB, so its addresses do not fit 32-bit words. Each call comes with its arguments as the 64-bit registers held them (`wide`, moved with them where a call is rewritten), and the dispatcher reads every address and every length of app memory from there (syscall.rs `vargs`).
- The other arguments (file descriptors, flags, signals) are 32-bit words. A word that cannot name app memory, or is neither below 4 GiB nor a sign-extended int, becomes `NOWHERE`, an address in no app's regions: EFAULT, never cut to some low address. `memory_args` names each call's address and size arguments.
- 64-bit values the dispatcher takes as pairs of words (pread64, ftruncate, fallocate, fadvise64, mmap's byte offset as pages), and calls it makes another way (nanosleep as clock_nanosleep, getrlimit and setrlimit as prlimit64, gettimeofday as clock_gettime64), are rewritten here.
- Structures the dispatcher fills in (stat, timeval, sysinfo, rusage, statfs, tms) are converted after it ran (`After`); those it reads, or writes later (iovec, msghdr, sigaction, stack_t, argv, clone, timers, siginfo), it has in the app's layout itself (`WIDE_IN_DISPATCH`).
- On the way back (`widen`), x0 is the call's 32-bit result made 64-bit (an error sign-extended) or the whole address it answers (mmap, brk), and the thread keeps its other registers.

Nine calls of the table answer ENOSYS because nothing converts their structures yet (`unconverted` names them, and the runtime logs such a call by number): preadv, pwritev, pselect6, sync_file_range, get_robust_list, settimeofday, recvmmsg, sendmmsg and clone3.

## Who uses it

- The Open Runtime, as `crate::process::arch` ([runtime/open/mod.rs](../open/mod.rs)). [sys.rs](../open/sys.rs) has the kernel interface: whole 64-bit message registers (`receive64`, `reply64`, `send64`) and a thread's whole context (`tcb_read_context`, `tcb_write_context`). [abi64.rs](../open/abi64.rs) takes each call through `enter64` and its answer back, and has signal delivery (`deliver64`, `sigreturn64`) and fork (`fork_gate64`). The loader's rules for apps (ELF64, PIE, `PT_INTERP` naming only `/lib/ld-musl-aarch64.so.1`, W^X) are [elf.rs](../open/elf.rs) `plan`, and the layout is [vma.rs](../open/vma.rs) `Layout`: sparse, all of it above 4 GiB, with 22 to 28 random bits for each part and tens of TiB of room for mmap.
- The process manager ([system/procmgr](../../system/procmgr/README.md)), which writes the gate and the vDSO.
- The bring-up target ([targets/qemu64](../../targets/qemu64/README.md)), whose bootstrap task runs this code on a real seL4 kernel.

## Addresses in the services

The services, the supervisor and the drivers hold many device and window addresses in `u32`. That is correct only while every mapping of theirs stays below 4 GiB, which the board descriptions ([targets/board](../../targets/board/README.md)) keep. An app's addresses are always whole (`vma::Va`). seL4 has no 64 KiB frame on AArch64 (`seL4_ARM_LargePageObject` is 2 MiB), so `platform/sel4/board/memory.h` maps each window as consecutive frames of the largest size its length and alignment allow (`frame_size`).
