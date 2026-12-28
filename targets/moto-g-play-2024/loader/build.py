#!/usr/bin/env python3
"""Compiles the Moto G Play's loader and links it with what an image carries (payload.rs)."""
import os
from pathlib import Path
import struct
import subprocess
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.path.insert(0, str(REPO / "tools"))
import violet_build_cas as cas

TARGET = "aarch64-unknown-none"
# Each is between a label of this name and one with "_end" behind it, and empty if an image has none.
PARTS = (
    "kernel_elf", "root_bin", "initfs_cpio", "vrk_blob", "touch_fw_blob", "fg_fw_manifest_blob",
    "modem_blob", "audio_blob", "wlan_dsp_blob", "ipa_fw_blob", "rfs_fsg_blob", "wlan_board_blob", "wlan_regdb_blob",
    "speaker_parameters", "speaker_calibration", "speaker_music_0", "speaker_music_1",
    "gpu_sqe_blob", "gpu_zap_mdt_blob", "gpu_zap_b02_blob", "vk_probe", "vk_dynamic", "vk_neon", "vk_prism", "vk_moon", "vk_sunset",
    "fp_fpc_ta_blob", "fp_chipone_ta_blob",
)


def run(out, *args, **kw):
    subprocess.run([str(a) for a in args], cwd=out, check=True, **kw)


def assemble(out, cc, source, target, *flags):
    run(out, cc, "--target=aarch64-none-elf", "-mcpu=cortex-a53", "-mgeneral-regs-only", "-ffreestanding", *flags, "-c", source, "-o", target)


def compile(out, cc, rustc, options, root, cores):
    """The code. `options`: the names it has in `cfg!`. `root`: where the supervisor goes, its
    memory and its entry."""
    names = ("ROOT: u64", "ROOT_BYTES: u64", "ROOT_ENTRY: u64", "CORES: usize")
    layout = out / "loader-layout.rs"
    layout.write_text("".join(f"pub const {name} = {value:#x};\n" for name, value in zip(names, (*root, cores))))
    assemble(out, cc, HERE / "head.S", "loader-head.o")
    # se2.rs has what only the speakers' amplifiers need behind this name.
    cfgs = [f"--cfg={name}" for name in ("fogona_speaker", *options)]
    # Without translation every access must be aligned; this target's code always is.
    run(out, rustc, "--edition=2021", f"--target={TARGET}", "--crate-type=staticlib", "--crate-name=fogona_loader", "-Cpanic=abort",
        "-Copt-level=2", "-Ccodegen-units=1", "-Clto=fat", "-Ctarget-cpu=cortex-a53", *cfgs,
        *cas.rust_remap_flags(REPO, out, sysroot=cas.rust_sysroot(rustc)), HERE / "main.rs", "-o", "loader.a",
        env={**os.environ, "FOGONA_LAYOUT_RS": str(layout)})
    objects = ["loader-head.o", "loader.a"]
    if "fp_probe" in options:
        assemble(out, cc, HERE / "fp_probe.c", "loader-fp-probe.o", "-O2", "-Wall", "-Wextra", "-Werror", "-mstrict-align",
                 "-fno-builtin", "-fno-stack-protector", "-fno-pic")
        objects.append("loader-fp-probe.o")
    return objects


def link(out, cc, objects, parts):
    """The image with these files, by their labels, and the memory it needs from its start."""
    unknown = parts.keys() - set(PARTS)
    if unknown:
        raise ValueError(f"payload.rs does not know {sorted(unknown)}")
    lines = ['.section .payload,"a"']
    for name in PARTS:
        data = [f'.incbin "{Path(parts[name]).resolve()}"'] if name in parts else []
        lines += [".balign 16", f".global {name}, {name}_end", f"{name}:", *data, f"{name}_end:"]
    (out / "loader-payload.S").write_text("\n".join(lines) + "\n")
    assemble(out, cc, "loader-payload.S", "loader-payload.o")
    tool = lambda name: Path(cc).with_name(name)
    run(out, tool("ld.lld"), "--gc-sections", "-z", "max-page-size=4096", "-T", HERE / "link.ld", *objects, "loader-payload.o", "-o", "loader.elf")
    run(out, tool("llvm-objcopy"), "-O", "binary", "loader.elf", "Image")
    image = (out / "Image").read_bytes()
    if image[56:60] != b"ARM\x64":
        sys.exit("The loader's image has lost its header")
    return image, struct.unpack_from("<Q", image, 16)[0]
