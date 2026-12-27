# Architecture module

What the Open Runtime knows about ARM64, and the two things it shares with the apps, in one place. It is pure `no_std` Rust with no kernel access, so `make test-unit` runs all of it on the host ([tests/host.rs](tests/host.rs), through [test_host.sh](test_host.sh)); it compiles for `aarch64-unknown-none` on the phone.

ARM64 is the only architecture. There is no `Abi` to choose from: the word is 64 bits, a program is ELF64 for AArch64, and user space ends at 2^47.

| Piece | What it holds |
| --- | --- |
| [mod.rs](mod.rs) | The kernel's thread context (36 words: `Context`) with the places of the program counter, stack pointer and arguments, and `start_context`, the registers a new thread enters with. |
| [native_ops.rs](native_ops.rs) | The whole protocol between an app and the Open Runtime: the label of a call, its 45 operations with their arguments, the errors, and what a program is told as it starts. The app's side ([apps/lib/native](../../apps/lib/native/README.md)) and the runtime's ([syscall.rs](../open/syscall.rs)) include the same file. |
| [clock.rs](clock.rs) | The clock page: the counter's frequency and the wall-clock base, which every app may read and none may change, so telling the time needs no call. The process manager writes it (`publish`), an app reads it (`read`), and a sequence number keeps a reader from taking half of an update. `counter` and `frequency` read the generic timer (`CNTVCT_EL0`, `CNTFRQ_EL0`). |

## Who uses it

- The Open Runtime, as `crate::process::arch` ([runtime/open/mod.rs](../open/mod.rs)). [sys.rs](../open/sys.rs) has the kernel interface: whole 64-bit message registers and a thread's whole context. The loader's rules for apps (ELF64, position-independent, no program interpreter, W^X) are [elf.rs](../open/elf.rs) `plan`, and the layout is [vma.rs](../open/vma.rs) `Layout`: sparse and all of it above 4 GiB.
- The process manager ([system/procmgr](../../system/procmgr/README.md)), which writes the clock page.
- Every app, through [apps/lib/native](../../apps/lib/native/README.md).

## Addresses in the services

The services, the supervisor and the drivers hold many device and window addresses in `u32`. That is correct only while every mapping of theirs stays below 4 GiB, which the board descriptions ([targets/board](../../targets/board/README.md)) keep. An app's addresses are always whole (`vma::Va`). seL4 has no 64 KiB frame on AArch64 (`seL4_ARM_LargePageObject` is 2 MiB), so `platform/sel4/board/memory.h` maps each window as consecutive frames of the largest size its length and alignment allow (`frame_size`).
