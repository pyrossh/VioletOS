#!/usr/bin/env python3
"""Build the vendored R4 SpeexDSP echo canceller for the Agent, a native app: ARM64 with no C library.

The musl headers only declare what the sources include; apps/open/agent/src/speex.h and echo.rs
have the memory, and Rust's compiler-builtins the arithmetic."""
from pathlib import Path
import argparse
import json
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
import violet_toolchain as tc

SOURCE = ROOT / "apps/open/agent/vendor/speexdsp"
UNITS = ("fftwrap", "mdf", "smallft")


def build(out):
    out = Path(out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    clang = tc.find_llvm_bin("clang", repo=ROOT)
    ar = tc.find_llvm_bin("llvm-ar", repo=ROOT)
    if clang is None or ar is None:
        raise SystemExit("speaker-aec needs the hermetic LLVM toolchain or Android NDK (clang and llvm-ar)")
    sysroot = tc.find_musl_sysroot(repo=ROOT)
    if sysroot is None:
        import build_musl
        build_musl.build_musl()
        sysroot = build_musl.Tree().sysroot
    if not (Path(sysroot) / "include/stdlib.h").is_file():
        raise SystemExit("speaker-aec needs the musl headers: python3 tools/build_musl.py")
    flags = ["--target=aarch64-unknown-none-elf", "-isystem", str(Path(sysroot) / "include"),
             "-include", str(ROOT / "apps/open/agent/src/speex.h"),
             "-march=armv8-a", "-mno-outline-atomics", "-O3", "-fPIC",
             "-fno-stack-protector", "-U_FORTIFY_SOURCE", "-DEXPORT=",
             "-DFLOATING_POINT", "-DUSE_SMALLFT",
             f"-ffile-prefix-map={ROOT}=/violet", f"-ffile-prefix-map={out}=/violet-out",
             "-I" + str(SOURCE / "include"), "-I" + str(SOURCE / "libspeexdsp")]
    objects = []
    for unit in UNITS:
        obj = out / (unit + ".o")
        subprocess.run([str(clang), *flags, "-c", str(SOURCE / "libspeexdsp" / (unit + ".c")), "-o", str(obj)], check=True)
        objects.append(obj)
    archive = out / "libspeexdsp.a"
    # Replace rather than append so no stale translation unit survives a recipe change.
    archive.unlink(missing_ok=True)
    subprocess.run([str(ar), "rcsD", str(archive), *map(str, objects)], check=True)
    print(json.dumps({"archive": str(archive), "target": "aarch64-unknown-none-elf",
                      "mode": "floating-point smallft", "units": list(UNITS)}))
    return archive


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-dir", type=Path, required=True)
    build(parser.parse_args().out_dir)


if __name__ == "__main__":
    main()
