"""The CPU architecture of every VioletOS image, component and app: 64-bit ARM (AArch64).

targets/board/board.py says what that means for the compilers. The package
builder takes its Rust target from rust_target() and reads its linked
components with sections(); clang_flags() is the architecture's part of the
flags for freestanding C.

There is nothing to choose. VIOLET_ARCH may be unset, empty or aarch64;
check() stops a build that asks for anything else, so an old script that
still sets aarch32 is told so instead of getting a 64-bit image.
"""
import os
from pathlib import Path
import struct
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "targets/board"))
from board import ARCH, CLANG_TRIPLE, RUST_TARGET  # noqa: E402


def check(environ=None):
    """ARCH, unless VIOLET_ARCH asks for another architecture: that stops the build."""
    name = (os.environ if environ is None else environ).get("VIOLET_ARCH") or ARCH
    if name != ARCH:
        raise SystemExit(f"VIOLET_ARCH={name}: VioletOS is built for 64-bit ARM ({ARCH}) only; unset VIOLET_ARCH")
    return ARCH


def rust_target():
    return RUST_TARGET


def clang_flags():
    """The architecture part of the C compiler flags for freestanding code: no
    FP or SIMD registers in C (the kernel saves them lazily)."""
    return ["--target=" + CLANG_TRIPLE, "-mcpu=cortex-a53", "-mgeneral-regs-only"]


def sections(data):
    """Section headers of an ELF64 file as (name offset, type, flags, address, file offset, size),
    with the index of the section-name string table: the fields the package builder reads."""
    if data[:4] != b"\x7fELF" or data[4:6] != b"\x02\x01":
        raise ValueError("not a little-endian ELF64 file")
    off, = struct.unpack_from("<Q", data, 40)
    size, count, names = struct.unpack_from("<3H", data, 58)
    return [struct.unpack_from("<IIQQQQ", data, off + i * size) for i in range(count)], names
