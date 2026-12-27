"""The QEMU kernel, and the image a system is started from.

    python3 targets/qemu64/build.py [--out DIR]     default build/sel4/qemu64

builds the kernel alone, which services/check_aarch64.py compiles the
supervisor's C against. The system is stack.py's, which links its image with
boot_image() here: qemu64.bin (one file QEMU loads at the start of RAM) and
qemu64.json (where to load it and where to start).
"""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(REPO / "targets/board"))
sys.path.insert(0, str(REPO / "tools"))
import violet_build_cas as cas
import violet_toolchain as tc
import board as boards
import image as layout


def find_rustc():
    rustc = tc.find_rustc(boards.RUST_TARGET, repo=REPO)
    if not rustc:
        sys.exit(f"Install Rust and run rustup target add {boards.RUST_TARGET}")
    return str(rustc)


def _llvm_sibling(cc, name):
    sib = Path(cc).with_name(name)
    if sib.is_file():
        return sib
    return tc.find_llvm_bin(name, repo=REPO) or sib


def symbols(nm, elf):
    table = {}
    for line in subprocess.check_output([nm, elf], text=True).splitlines():
        parts = line.split()
        if len(parts) == 3:
            table[parts[2]] = int(parts[0], 16)
    return table


def cores(board):
    """The cores the kernel is built for and the entry stub starts: the
    board's, or VIOLET_CORES (kernel/sel4/aarch64/build.py `cores`)."""
    return int(os.environ.get("VIOLET_CORES") or boards.number(board["cores"], "cores"))


def build_kernel(board, out):
    """The board's kernel (its delta-checked build); returns the CMake build directory."""
    spec = importlib.util.spec_from_file_location("violet_kernel64", REPO / board["kernel"]["build"])
    kernel_build = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(kernel_build)
    return kernel_build.build(out)


def kernel_tools(kernel):
    """(cc, libsel4 include flags) from the kernel build's own compile command for libsel4."""
    kernel = Path(kernel)
    tools_meta = kernel / "violet-kernel-tools.json"
    if tools_meta.is_file():
        data = json.loads(tools_meta.read_text())
        incs = data.get("incs", [])
        if incs and all(Path(a[2:]).is_dir() for a in incs):
            cc_p = Path(data["cc"])
            if not cc_p.is_file():
                cc_p = tc.find_llvm_bin("clang", repo=REPO) or cc_p
            return cc_p, incs
    ninja_bin = tc.find_ninja(repo=REPO) or "ninja"
    line = next(s for s in subprocess.check_output([ninja_bin, "-C", kernel, "-t", "commands", "sel4"], text=True).splitlines()
                if " -c " in s and s.endswith("/sel4_bootinfo.c"))
    args = shlex.split(line)
    incs = [a for a in args if a.startswith("-I") and ("libsel4" in a or "autoconf" in a or "gen_config" in a)]
    # seL4's toolchain file runs the compiler through ccache when it finds one.
    return Path(args[1] if Path(args[0]).name == "ccache" else args[0]), incs


def c_flags(cc, board):
    """Freestanding C for the board's CPU: no FP or SIMD registers in C (the kernel saves them lazily)."""
    return [cc, "--target=" + boards.CLANG_TRIPLE, "-mcpu=" + board["cpu"], "-mgeneral-regs-only", "-Oz", "-ffreestanding",
            "-fno-builtin", "-fno-stack-protector", "-fno-unwind-tables", "-fno-asynchronous-unwind-tables", "-fno-pic",
            "-ffunction-sections", "-fdata-sections", *cas.c_remap_flags(REPO)]


# The verifier's place in the loader region: after the stub's page and the
# five pages of boot page tables, with its bss and stack.
VERIFIER_OFFSET = 0x8000
VERIFIER_STACK = 0x8000


def boot_image(out, board, kernel, root, root_entry, common, run, verify=None):
    """Write out/qemu64.bin and out/qemu64.json: the kernel, the root task's flat image `root`
    (linked at the board's root va, entered at `root_entry`) and the entry stub with its boot
    page tables, behind the stage that copies them to the start of RAM.

    `verify` (the system image, stack.py): verified boot. It is called as
    verify(kernel_image, root) and returns (the signed boot manifest for those
    exact bytes, the objects of verified_lib.rs and its crypto); the entry stub
    then runs verify.c with them before the kernel, and the build fails unless
    the image carries that manifest once and the check's code."""
    regions = board["memory"]["regions"]
    address = lambda name, key="pa": boards.number(regions[name][key], name)
    cc = Path(common[0])
    ld, objcopy = (_llvm_sibling(cc, n) for n in ("ld.lld", "llvm-objcopy"))
    root_va = address("root", "va")
    if len(root) > address("root", "size"):
        sys.exit(f"the root task is {len(root):#x} bytes, over its {address('root', 'size'):#x}-byte region")
    kernel_image, kernel_entry, kernel_va = layout.place_kernel((kernel / "kernel.elf").read_bytes(), address("kernel"), address("kernel", "size"))
    loader_pa = address("loader")
    tables_pa = loader_pa + layout.PAGE
    tables, lower, upper = layout.boot_tables(tables_pa, kernel_va, address("kernel"), address("kernel", "size"))
    distributor = boards.number(board["devices"]["gic_distributor"]["pa"], "gic")
    redistributor = boards.number(board["devices"]["gic_redistributor"]["pa"], "gic")
    defines = {"GICD_BASE": distributor, "GICR_IGROUPR0": redistributor + 0x10080, "TABLE_LOWER": lower, "TABLE_UPPER": upper,
               "CORES": cores(board),
               "ROOT_PA_START": address("root"), "ROOT_PA_END": address("root") + len(root),
               "ROOT_PV_OFFSET": address("root") - root_va, "ROOT_ENTRY": root_entry, "KERNEL_ENTRY": kernel_entry}
    verifier, verified = b"", None
    if verify is not None:
        verifier_pa = loader_pa + VERIFIER_OFFSET
        if tables_pa + len(tables) > verifier_pa:
            sys.exit("the boot page tables run into the verifier")
        manifest, objects = verify(kernel_image, root)
        (out / "boot-manifest.bin").write_bytes(manifest)
        (out / "verify-manifest.S").write_text('.section .rodata.manifest,"a"\n.balign 8\n.global boot_manifest,boot_manifest_end\n'
                                              'boot_manifest: .incbin "boot-manifest.bin"\nboot_manifest_end:\n')
        run(common + ["-c", out / "verify-manifest.S", "-o", "verify-manifest.o"])
        uart = boards.number(board["devices"]["uart"]["pa"], "uart")
        import boot_manifest
        places = {"UART_PA": uart, "FLOOR_PA": boot_manifest.FLOOR_ADDRESS, "KERNEL_PA": address("kernel"),
                  "KERNEL_SIGNED": len(kernel_image), "ROOT_PA": address("root"), "ROOT_SIGNED": len(root),
                  # The open apps' image, where tools/run.py loads it, and the most a bound manifest may cover there.
                  "APPS_PA": address("initfs"), "APPS_ROOM": address("initfs", "size")}
        run(common + [f"-D{name}={value:#x}" for name, value in places.items()] + ["-c", HERE / "verify.c", "-o", "verify.o"])
        (out / "verify.ld").write_text(f"ENTRY(verify64)\nSECTIONS {{ . = {verifier_pa:#x}; .text : {{ KEEP(*(.text.verify64)) *(.text*) }} "
                                       ".rodata : { *(.rodata*) } .data : { *(.data*) *(.got*) } .bss : { *(.bss*) *(COMMON) } "
                                       f". = ALIGN(16); . += {VERIFIER_STACK:#x}; verify_stack = .; verify_end = .; "
                                       "/DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) } }")
        run([ld, "--gc-sections", "-z", "max-page-size=4096", "-T", "verify.ld", "verify.o", "verify-manifest.o",
             "--start-group", *objects, "--end-group", "-o", "verify.elf"])
        run([objcopy, "-O", "binary", "verify.elf", "verify.bin"])
        marks = symbols(_llvm_sibling(cc, "llvm-nm"), out / "verify.elf")
        # Its bss and stack are in the image, zeroed: nothing it reads is left from before.
        verifier = (out / "verify.bin").read_bytes().ljust(marks["verify_end"] - verifier_pa, b"\0")
        if verifier_pa + len(verifier) > loader_pa + address("loader", "size"):
            sys.exit(f"the verifier ({len(verifier):#x} bytes with its stack) does not fit the loader region")
        defines.update(VERIFY_ENTRY=marks["verify64"], VERIFY_STACK=marks["verify_stack"])
        verified = {"manifest": manifest, "kernel": address("kernel"), "kernel_bytes": len(kernel_image),
                    "root": address("root"), "root_bytes": len(root)}
    run(common + [f"-D{name}={value:#x}" for name, value in defines.items()] + ["-c", HERE / "entry.S", "-o", "entry.o"])
    (out / "entry.ld").write_text(f"ENTRY(_start)\nSECTIONS {{ . = {loader_pa:#x}; .text : {{ *(.text*) }} /DISCARD/ : {{ *(.comment) *(.note*) }} }}")
    run([ld, "-T", "entry.ld", "entry.o", "-o", "entry.elf"])
    run([objcopy, "-O", "binary", "entry.elf", "entry.bin"])
    stub = (out / "entry.bin").read_bytes()
    if len(stub) > layout.PAGE or len(stub) + len(tables) > address("loader", "size"):
        sys.exit("the entry stub outgrew its page")
    base = boards.number(board["memory"]["ram"]["pa"], "ram")
    loader = stub.ljust(layout.PAGE, b"\0") + tables
    if verifier:
        loader = loader.ljust(VERIFIER_OFFSET, b"\0") + verifier
    blob = layout.assemble([(address("kernel"), kernel_image), (address("root"), root), (loader_pa, loader)], base)
    blob += bytes(-len(blob) % 8)
    # QEMU overwrites the start of RAM at reset (stage.S): load at the staging address, copy at start.
    staging = address("staging")
    run(common + [f"-DIMAGE_BASE={base:#x}", f"-DIMAGE_BYTES={len(blob):#x}", f"-DENTRY={loader_pa:#x}", "-c", HERE / "stage.S", "-o", "stage.o"])
    run([objcopy, "-O", "binary", "-j", ".text", "stage.o", "stage.bin"])
    stage = (out / "stage.bin").read_bytes()
    if len(stage) != layout.PAGE or len(stage) + len(blob) > address("staging", "size"):
        sys.exit("the staged image does not fit its region")
    (out / "qemu64.bin").write_bytes(stage + blob)
    # The cores the kernel and the stub start: QEMU must be given exactly these (tools/run.py).
    plan = {"board": board["name"], "image": "qemu64.bin", "load": staging, "entry": staging,
            "cores": cores(board)}
    if verified:
        import boot_manifest
        try:
            # The stub that dropped the check, or an image whose manifest is not the signed one, fails here.
            boot_manifest.check_loader(stage + blob, verified["manifest"])
        except ValueError as e:
            sys.exit(f"verified boot: {e}")
        # Where the signed images sit in qemu64.bin (test_system.py changes a byte of each).
        at = lambda pa: len(stage) + pa - base
        plan["verified"] = {"kernel": [at(verified["kernel"]), verified["kernel_bytes"]],
                            "root": [at(verified["root"]), verified["root_bytes"]],
                            "version": boot_manifest.parse(verified["manifest"]).version}
    (out / "qemu64.json").write_text(json.dumps(plan, indent=2) + "\n")
    return len(kernel_image)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", type=Path, default=REPO / "build/sel4/qemu64")
    build_kernel(boards.load("qemu64"), parser.parse_args().out)


if __name__ == "__main__":
    main()
