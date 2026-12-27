# seL4 kernel

seL4 schedules threads and enforces the memory mappings and communication rights that isolate VioletOS processes. VioletOS runs it as a 64-bit ARM (AArch64) kernel. [build.py](build.py) downloads seL4 17.0.0 by SHA-256; [aarch64/build.py](aarch64/build.py) adds the [board configuration](../../platform/sel4/board/) and builds one kernel for QEMU and one for the Moto G Pure. The Moto G Play 2024 builds the same archive with its own platform ([targets/moto-g-play-2024](../../targets/moto-g-play-2024/README.md)); this page and its checks are about the first two. Run `make test-isolation` to check that the UI cannot directly access the tested touch and storage regions.

## Assurance: what is and is not claimed

**VioletOS runs seL4's code, not a verified seL4.** The kernel built here matches no verified configuration, so none of seL4's proofs apply to it. That would be true even with no local patch, for these reasons:

- **The platform is not one the proofs cover.** `ellis` is a VioletOS board port: Cortex-A53 (ARMv8-A) cores with GICv3.
- **The configuration is not a verified one.** The kernel runs at EL1 on several cores. The verified AArch64 configurations run it at EL2 on one. `KernelVerificationBuild` is off and user level may read the virtual counter.
- **The compiler is not covered.** The kernel is built with clang from the Android NDK, and upstream has no binary verification for AArch64.
- **The source is changed.** The [list of changed and added files](aarch64/README.md#every-difference-from-upstream-checked-by-the-build) includes the system call entry and a board-specific capability that makes secure-monitor calls on the handset.

What VioletOS relies on instead is seL4's design (capabilities, and a small kernel whose source is the pinned upstream release plus the listed changes), the isolation tests, and the delta check described below. Treat a kernel bug as possible, as in any unverified kernel.

### The nearest verified configuration

The verified configuration closest to this kernel is upstream's `configs/AARCH64_imx8mm_verified.cmake`: the same architecture, the same core (Cortex-A53), the same interrupt controller family and floating-point context switching. Upstream's `CAVEATS.md` lists it among the platforms with a C-level functional correctness proof, says the integrity property holds for AArch64 with hypervisor extensions, and calls the confidentiality proofs in progress. VioletOS's kernel is not that configuration. It differs from it in every row of this table, in the compiler and in every source change:

| Option | AARCH64_imx8mm_verified.cmake | VioletOS | What the difference does to the proofs |
| --- | --- | --- | --- |
| `KernelPlatform` | imx8mm-evk | ellis | Another platform: none of the proof's platform assumptions were checked for it. |
| `KernelVerificationBuild` | ON | OFF | The build is not restricted to what the proofs cover. |
| `KernelArmHypervisorSupport` | ON | OFF | The verified AArch64 configurations run the kernel at EL2; this one runs at EL1, a configuration with no proof. |
| `KernelAllowSMCCalls` | ON | OFF | Upstream's general SMC forwarding is off. The handset kernel instead has the ellis Wi-Fi extension (four fixed secure-monitor calls behind one root cap, ellis-wifi.patch); the QEMU kernel makes no SMC (the build checks). |
| `KernelMaxNumBootinfoUntypedCaps` | 50 | 230 | A larger boot information array; the proofs are parametric in it, but this value was not checked. |
| `KernelNumDomains` | 16 | 1 | The proofs are set up to be robust to this number (upstream CAVEATS.md); no domain scheduling is used. |

The build stops if any option that file sets has another value than this table says, or if one of them matches after all. VioletOS also builds for more than one core, which no proof covers, and passes a few options the file leaves at upstream's default (`beyond` in [delta.json](aarch64/delta.json)). Options that neither sets take whatever default upstream gives each platform; they are not compared.

Getting any proof to apply would take a platform port accepted into the proofs, a build with the verified options, re-proving every changed function, and a model of the secure monitor that does not exist. None of that is planned here. The purpose of the list is narrower: to keep the unverified difference small, known, and unable to grow unnoticed.

## Every difference from upstream, checked by the build

[aarch64/delta.json](aarch64/delta.json) lists every upstream file the build changes, every file it adds, every source in this repository that enters the kernel (with its SHA-256), every option the build passes to the kernel's CMake with its value, how the configuration differs from the nearest verified one, and the only functions allowed to contain an SMC instruction. [aarch64/README.md](aarch64/README.md) shows them as tables. [delta.py](delta.py) enforces the list in four places:

- `make test-unit` ([test_delta64.py](aarch64/test_delta64.py), and [test_delta.py](test_delta.py) for the checks themselves): the patches, board files, build options (names and values), upstream pin and factory image pin in the repository match `delta.json`, every entry says why it is there, and the table above is the generated one. Changing any of them without updating the manifest fails CI. A constant option is compared by its value; one computed from the environment or the target is compared by the source text of its expression. When the pinned archive and a built kernel are present, the configuration comparison below runs here too.
- Every kernel build, before CMake runs: the prepared kernel tree is compared file by file with the pinned upstream archive. A changed or added file that is not listed, or a removed one, stops the build. So does a listed file with the wrong content: each changed file must be byte for byte the upstream file with its patch or script applied (the check applies them to a pristine copy and compares), and each added file must be its source in this repository. The handset's base device tree is the one exception in kind: it is decompiled from the factory boot image, which is not in the repository, so the build requires that image to have the SHA-256 `delta.json` records.
- Every kernel build, after CMake runs: the configured options are compared with the nearest verified configuration, read from the pinned archive, as described above.
- Every kernel build, after linking: `kernel.elf` is disassembled, and an SMC instruction anywhere but the listed stubs stops the build. The QEMU kernel contains none.

After a deliberate kernel change, edit `delta.json` in the same commit, run `python3 kernel/sel4/aarch64/build.py --update` to record the new source hashes, and paste the output of `--table` over the table here. If an old build directory fails the tree check, delete `build/sel4/<image>/upstream`.

## The kernel extension

On the handset, the connectivity chip's memory window and the hardware random number generator are reached through MediaTek's secure monitor, and only the kernel's privilege level may make that call. Upstream's own SMC capability exists only for hypervisor-mode kernels, and this kernel runs at EL1. So the call stays in the kernel, and everything else has moved out of it:

- **One capability type**, `ellis_wifi_cap`. The kernel creates one at boot, in the root task's `seL4_CapSMC` slot. Deriving it gives a null capability, so it cannot be copied or minted: only the [supervisor](../../system/supervisor/README.md) ever holds it.
- **Four operations with fixed monitor arguments** ([table.h](../../platform/sel4/board/wifi/table.h), [invoke.h](../../platform/sel4/board/wifi/invoke.h), [monitor.S](aarch64/monitor.S)): read one of four registers of region 25 or 29 through either of the monitor's two readers, perform one of the two programming steps of the one connectivity window (region 25, 7 MiB at 0x42000000, two fixed permission words), and fetch the monitor's four random words. A caller chooses among these; no value it passes reaches the monitor. Anything else is an illegal operation and reaches no monitor call. The same capability carries the handset's power operations, also with fixed arguments ([aarch64/README.md](aarch64/README.md)).
- **No policy in the kernel.** Whether the window is empty, already programmed or foreign, whether the secure region overlaps it, the order and read-back of the two programming steps, the fallback between readers and the check that the random words are not an error reply all run in the supervisor at user level ([radio_window.rs](../../targets/moto-g-pure/radio_window.rs) and [monitor.rs](../../targets/moto-g-pure/monitor.rs)). This is about 100 lines that used to run in kernel mode.
- On QEMU the stubs are C functions that report failure, so the QEMU kernel has no SMC instruction.

What this buys and what it does not: a supervisor that is wrong or compromised can still read those eight registers, program that one window with those permissions at a time the policy would not have, and draw random words. Apart from the power operations it cannot make any other secure-monitor call. The supervisor is the root task and holds every other authority in the system, so the kernel no longer trusts it with less than it already has; the earlier in-kernel policy protected against nothing the root task could not do otherwise. What remains in the kernel is unverified code in kernel mode, and while the monitor runs, interrupts are masked for as long as it takes.

`make test-unit` builds the kernel's invocation code for the host against a model of the monitor ([test_ellis_smc.c](../../targets/moto-g-pure/test_ellis_smc.c)): the kernel accepts exactly the listed operations and makes no monitor call for any other request. The supervisor's half meets 1,536 monitor states and requests in [its own tests](../../system/supervisor/tests/boards/pure.rs); before the C it replaces was deleted, both made the same monitor calls in the same order, with the same results, in all of them. On the phone, with this kernel, `scan-wifi` read both regions, prepared the window and completed a scan ([handset README](../../targets/moto-g-pure/README.md), image `c628671e…`).

Removing the extension altogether would mean making the calls once in the loader, before seL4 starts, and passing the results on. That was tried during bring-up and the monitor answered every read with all-ones at that point ([handset README](../../targets/moto-g-pure/README.md)); it would also end re-preparing the window after a Radio restart and turn the random number source into a single boot-time seed. It was not done.
