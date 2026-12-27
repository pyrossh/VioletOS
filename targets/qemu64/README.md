# qemu64: the QEMU target

VioletOS in QEMU runs on the ARM64 `virt` machine. `make qemu-image` builds the image, and `make emulator`, `make test-system`, `make test-ci` (in CI too) and the other `make test-*` suites with an emulator boot it.

It needs Rust with the target `aarch64-unknown-none` and the source of its standard library, which the apps' build compiles (`python3 targets/qemu64/toolchain.py` adds both).

A smaller bring-up image, with a first task of its own that ran Linux test programs, was here until December 2026.

## The VioletOS system in QEMU

[stack.py](stack.py) builds the system for this machine: `make qemu-image` (or `python3 tools/build_sel4.py qemu`) writes `build/sel4/qemu-aarch64`, and `make emulator` (`python3 tools/run.py VIEWER`) boots it with its emulated devices, fixtures and blobs. It is made of:

- the pinned seL4 17.0.0, built for the `ellis` device trees ([kernel/sel4/aarch64](../../kernel/sel4/aarch64/README.md)), and an entry stub, [stage.S](stage.S) and [entry.S](entry.S): QEMU starts the CPU at EL1, the stub turns the MMU on with boot page tables [image.py](image.py) generates and enters the kernel at its link address, with no seL4 elfloader and no Microkit ([build.py](build.py) `build_kernel`, `boot_image`), with the supervisor as the root task, entered at [root64.S](../../platform/sel4/loader/root64.S) with x0 = BootInfo and its stack at the top of its 3 MiB window;
- the services, Open Runtime and Sentinel from [image/packages/build.py](../../image/packages/build.py) for `aarch64-unknown-none`, linked with 4 KiB pages, each package's signed ABI word marked AArch64: the supervisor loads no other;
- C built with `-mgeneral-regs-only -mstrict-align` (the supervisor reads catalogs and keys in windows mapped as device memory);
- the open apps from [tools/build_initfs.py](../../tools/build_initfs.py), as [native apps](../../apps/lib/native/README.md), for ARMv8.0 (no LSE atomics, as the handset's Cortex-A53 needs).

`make test-system` builds a test image of it and checks it layer by layer (`targets/qemu/test_system.py`, whose head lists every check): the supervisor starts every service, Storage serves `/data` and makes its metadata's integrity record, the Open Runtime reads the installed apps and the policy manifests, unpacks `/apps`, seeds its random generator, starts Home as a 64-bit program, Home shows, the screen is drawn and the Sentinel answers; then Home opens [nativestd](../qemu/system-test-apps/nativestd/src/main.rs), which uses Rust's standard library as an app does (threads, locks, files, clocks, the heap, sockets, a TCP echo through the network bridge) and whose calls are answered within a few milliseconds while another app's sync of 192 KiB is with Storage (`Wait::Sync`); then [wxprobe](../qemu/system-test-apps/wxprobe/src/probe.rs), thirteen times, which each time does one thing the hardware, the kernel or the runtime must stop. `make test-ci` (`targets/qemu/test_open_apps.py`, two boots, about 20 s): Home's Settings icon opens Settings, Date & Time picks Tokyo, the Wi-Fi page scans, Agent Apps opens, Music starts, and after a restart Settings still has Tokyo. `make test-ladybird` (about 40 s) drives the browser: HTTP links, a linked style sheet, back, scrolling, a typed address and HTTPS. The layers:

| Layer | In QEMU |
| --- | --- |
| Kernel, supervisor, services, Sentinel, process manager, network and file bridges | run on four cores: the kernel is built for the board's four ([targets/board/qemu64.json](../board/qemu64.json) `cores`), the entry stub starts cores 1-3 with PSCI `CPU_ON` (QEMU's own, by HVC) after verified boot, each with its own redistributor's interrupts in Group 1, and `tools/run.py` gives QEMU `-smp` from `qemu64.json`; the Open Runtime asks the process manager (component 27) for its apps' memory |
| Open Runtime | starts, unpacks `/apps`, draws its screen, and sleeps on the supervisor's timekeeper like every service (`[open] event-driven: the timer works`): the kernel gives the EL0 physical timer to the timekeeper alone ([ellis-timer.patch](../../kernel/sel4/aarch64/README.md#why-the-physical-timer-is-given-per-thread)), so no app can read or program it. At idle Home, QEMU's CPU fell from 100% of a host core to 18.5%, the Open Runtime from about 21,000 loops a second at `asleep 0%` to 96 at `asleep 98%` (measured below) |
| Home, Settings, Music, Ladybird | checked by the release gate (tools/elf_check.py reads ELF64), loaded by the Open Runtime at a random `vma::Layout` place (the program, mapped memory, stack and clock page in their own bands above 4 GiB), and served by [syscall.rs](../../runtime/open/syscall.rs), with its policy and Violet Shield |

The build refuses any program the release gate cannot read. **Verified boot** is [verify.c](verify.c): linked after the entry stub's page tables in the loader region, it runs with the MMU on before the kernel and checks the kernel and the supervisor's whole window, where [stage.S](stage.S) put them, against a boot manifest signed by a key the supervisor's build pins (the same `boot/loader/verified_lib.rs` over BearSSL as in the handsets' loaders), refusing a version below the rollback floor `tools/run.py` hands over at `tools/boot_manifest.py` `FLOOR_ADDRESS`; the `/apps` image is bound in a release or with `VIOLET_BOOT_BIND_APPS=1`. A refusal prints `VioletOS loader: boot refused, reason N` and nothing starts. The build fails unless `qemu64.bin` carries the manifest once and the check's code (`boot_manifest.check_loader`). `test_system.py` boots the image as built and three changed ones first: one byte of the kernel (reason 7), of the root task (8), and a floor above its version (5). The entry stub, its page tables and the check are the root of trust.

What an image lacks, `stack.py` writes to `missing-protections.json` and `test_system.py` prints as absent layers (never as passes; the test refuses an image without the file, and checks the Open Runtime's timer line against it). The default image lacks nothing in it:

- **The user timer is the timekeeper's alone.** The kernel keeps `KernelArmExportPTMRUser=OFF` and instead sets `CNTKCTL_EL1.EL0PTEN` only while a thread with `seL4_TCBFlag_ellisTimer` runs (`KernelEllisTimerGrant`, [kernel/sel4/aarch64](../../kernel/sel4/aarch64/README.md#why-the-physical-timer-is-given-per-thread)): the supervisor's root thread from boot and the timekeeper, which it flags (`vm.h` `vm_timer_grant`, `VM_USER_TIMER` 1, `VM_TIMER_EVERYONE` 0). So the timekeeper needs no guard thread, and the Open Runtime never gets IRQ 30 itself (if the timekeeper did not start it would poll, as before). `test_system.py` checks that an app's `CNTP_CTL_EL0` read and `CNTP_TVAL_EL0`/`CNTP_CTL_EL0` writes trap (SIGILL) and that its 100 ms sleep still ends on time. A kernel built without the grant has no user timer: `missing-protections.json` then lists it as absent and the Open Runtime polls. `stack.py` stops if the `gen_config.h` the supervisor compiles against disagrees with the kernel's `CMakeCache.txt` (`image.py` `user_timer`: exported, granted or none; a stale tree that disagrees would build a supervisor whose `cntp_*` writes trap or that never runs its timekeeper). [toolchain.py](toolchain.py) `--check` says which Rust targets are missing; without `--check` it adds them to a copy of the pinned toolchain under `build/rust-aarch64` (and, with `--ladybird`, to Ladybird's).

Idle measurement (November 28, 2026, Apple Silicon Mac, `python3 tools/run.py VIEWER` with a viewer that waits for `home: shown`, then 15 s, then samples `ps -o time=` of `qemu-system-aarch64` over 40 s, and keeps the Open Runtime's 30-second `stats:` lines):

| Image | QEMU CPU at idle Home | Open Runtime |
| --- | --- | --- |
| before (no user timer; the image built from this branch on November 27) | 100.3% of one core | `no timer: polling at priority 100`; 20,817 and 21,483 loops/s, `asleep 0%` |
| after (`ellis-timer.patch`, timekeeper on) | 18.5% of one core | `event-driven: the timer works; waiting for events at priority 150`; 340 then 96 loops/s, `asleep 94%` then `98%` |

## Limits

- An app's only capability is a badged endpoint, on which it makes its calls and through which the kernel delivers its faults, minted to send and grant-reply only (it cannot receive there or pass capabilities). The Open Runtime closes an app whose message names a thread that ended or waits in a saved call ([sender.rs](../../runtime/open/sender.rs)). `make test-system` tries both.
- Plain QEMU does not model caches, so no boot here can show that code pages are cache-synchronised where they must be.
- There is no hardware entropy source on this machine model, so the Open Runtime's seed is only as good as the timer's jitter.
- No device tree is passed to the kernel. The Moto G Pure's image (`make moto`, [targets/moto-g-pure](../moto-g-pure/README.md#boot-path)) reuses this target's boot page tables and the same kernel source built for the handset, with a loader of its own.

## Tests

`make test-unit` checks the image layout, the boot page tables and the kernel's patches in seconds ([test_image.py](test_image.py)). The boot itself is `make test-system`, run locally, and `make test-ci`.
