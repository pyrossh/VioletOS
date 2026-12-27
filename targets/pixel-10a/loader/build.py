"""Link the Pixel 10a's loader around its payload: one image the bootloader starts like Linux's.

build(out, cc, rustc, payload) -> bytes. `payload` maps the names in payload.S to files.
"""
import os
from pathlib import Path
import subprocess
import sys
import zlib

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.path.insert(0, str(REPO / "tools"))
import violet_build_cas as cas

# In the order of main.rs' NAMES. The apps come last, in two parts (link.ld).
PAYLOAD = ("kernel_elf", "root_bin", "root_key", "apps")
FIRST, FIRST_END = 0x400000, 0x17E0000
RUST_TARGET = "aarch64-unknown-none"


def build(out, cc, rustc, payload):
    cc = Path(cc)
    out.mkdir(parents=True, exist_ok=True)
    tool = lambda name: str(cc.with_name(name))

    def run(args, **kw):
        return subprocess.run([str(a) for a in args], cwd=out, check=True, **kw)

    room = FIRST_END - FIRST
    parts = [(".payload", Path(payload[name]).resolve(), 0, None) for name in PAYLOAD[:-1]]
    parts += [(".first", Path(payload["apps"]).resolve(), 0, room), (".second", Path(payload["apps"]).resolve(), room, None)]
    table, lines = [], []
    for i, (section, path, start, count) in enumerate(parts):
        data = path.read_bytes()[start:][:count]
        lines += [f'.section {section},"a"', ".balign 4096", f"part_{i}:"]
        if data:
            lines += [f'.incbin "{path}", {start}, {len(data)}']
        lines += [f"part_{i}_end:"]
        table += [f".quad part_{i}, part_{i}_end, {zlib.crc32(data):#x}"]
    lines += ['.section .data.payload,"aw"', ".balign 8", ".global payload", "payload:", *table]
    (out / "payload.S").write_text("\n".join(lines) + "\n")
    # The base level of the architecture: nothing newer is needed, and nothing newer is assumed.
    common = [cc, "--target=aarch64-none-elf", "-march=armv8-a", "-ffreestanding", "-fPIC", "-I", HERE]
    run([*common, "-c", HERE / "head.S", "-o", "head.o"])
    run([*common, "-c", "payload.S", "-o", "payload.o"])
    # Without translation every access must be aligned; this target's code always is.
    run([rustc, "--edition=2021", "--target=" + RUST_TARGET, "--crate-type=staticlib", "--crate-name=pixel_loader",
         "-Cpanic=abort", "-Copt-level=s", "-Ccodegen-units=1", "-Clto=fat", "-Crelocation-model=pie",
         *cas.rust_remap_flags(REPO, out, sysroot=cas.rust_sysroot(rustc)), HERE / "main.rs", "-o", "loader.a"], env=os.environ)
    run([tool("ld.lld"), "-pie", "--no-dynamic-linker", "--gc-sections", "-z", "norelro", "-z", "max-page-size=4096", "-T", HERE / "link.ld",
         "head.o", "payload.o", "loader.a", "-o", "loader.elf"])
    relocations = run([tool("llvm-readelf"), "-rW", "loader.elf"], capture_output=True, text=True).stdout
    kinds = {line.split()[2] for line in relocations.splitlines() if " R_AARCH64_" in line}
    if kinds - {"R_AARCH64_RELATIVE"}:
        sys.exit(f"The loader needs {kinds}; head.S applies only R_AARCH64_RELATIVE")
    run([tool("llvm-objcopy"), "-O", "binary", "loader.elf", "loader.bin"])
    image = (out / "loader.bin").read_bytes()
    if image[56:60] != b"ARM\x64":
        sys.exit("The loader's image has lost its header")
    return image
