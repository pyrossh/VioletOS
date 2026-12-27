# Board descriptions

One JSON file per board says what is true of that machine: its CPU, where its RAM is, where the boot chain puts each image, and where each device's registers are and which process may reach them. [board.py](board.py) validates the files and generates Rust constants, a C header and the emulator command line from them.

| Board | What it is |
| --- | --- |
| [xt2163dl](xt2163dl.json) | The Moto G Pure handset (`make moto`). The check also compares its timer frequency with the kernel's. Its `cores` (8) is the count the kernel is built for ([SMP](../moto-g-pure/README.md#smp)). |
| [qemu64](qemu64.json) | QEMU `virt` with the handset's memory map, four cores: the default test target ([qemu64](../qemu64/README.md)). |

The Moto G Play 2024 has a device tree instead ([targets/moto-g-play-2024](../moto-g-play-2024/README.md)), and so does the experimental [Pixel 10a](../pixel-10a/README.md). Every board is ARM64, the only architecture VioletOS runs on: a file that says otherwise is refused.

```sh
python3 targets/board/board.py list
python3 targets/board/board.py check          # what make test-unit runs
python3 targets/board/board.py rust qemu64    # constants for a Rust crate
python3 targets/board/board.py c xt2163dl     # the same as a C header
python3 targets/board/board.py sync           # after changing what a board's supervisor.rs maps
```

## What is generated from a board file today, and what is only checked

**qemu64 is built from its board file.** Its load addresses, the bootstrap task's constants (`board.rs`), the interrupt controller address in the entry stub, the timer frequency and the QEMU command line all come from `qemu64.json`; no source file repeats them.

**The Supervisor's device windows, and the Moto G Pure's facts, are described and checked, not yet generated.** The Supervisor, the handset's loader and the drivers still state their own addresses. Until they take them from here, `make test-unit` keeps the two in step:

- Every device window the Supervisor maps must be in the board file with the same physical address, process, virtual address, frame size, extent and rights, and the reverse. The check does not read the Supervisor's source: it runs the board's supervisor on this machine over a kernel that keeps a record ([system/supervisor/build.py](../../system/supervisor/build.py) `record`), and takes the windows from what it asked for. Frames that follow one another in one process are one window with that many `frames`; a page every process but the Supervisor has alike is recorded once, with the owner `everyone`; memory the kernel hands out, which is nowhere in particular, is no window. Nine of the handset's devices are named (`storage`, `power`, `watchdog`, ...); the rest are listed under `supervisor_windows`, which `board.py sync` rewrites from the record.
- The root task's window, the framebuffer, the open apps' and camera's memory, the factory boot image's hash, the timer frequencies and the kernel's memory reservations are compared with the loader, the build scripts and the device trees that repeat them. A fact the check can no longer find in the code is an error, not a pass.

So adding a board still means editing the Supervisor: generating its device tables from these files is the remaining step. Each real board also needs its own drivers; a description does not provide them.

## Rules the validator enforces

Ranges are page aligned and non-empty; image regions lie wholly inside RAM and do not overlap each other or an exclusive device; the kernel's RAM ranges are ordered and inside RAM; a device listed as absent is not also described; every window says its rights (`"r"` or `"rw"`) and a named device's windows fit the device; and every process maps its device windows below 4 GiB, so a driver may hold such an address in 32 bits.

What ARM64 means to the compilers (`CLANG_TRIPLE`, `RUST_TARGET`, `APP_RUST_TARGET`) stands once, in board.py. The package builder reads it through [image/packages/violet_arch.py](../../image/packages/violet_arch.py), which stops a build that asks for another architecture (`VIOLET_ARCH` may only be unset or `aarch64`).
