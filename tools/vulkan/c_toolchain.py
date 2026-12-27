"""The C compiler and C library of the games in this folder, which are Linux programs.

VioletOS runs no Linux program: what these builders make does not start on it. They are kept for
the record of how the games were made; nothing else in the repository uses this file,
build_musl.py or relro_seal.rs.
"""
from pathlib import Path
import hashlib
import os
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))
import violet_build_cas as cas
import violet_toolchain as tc

TARGET = "aarch64-unknown-linux-musl"
C_FLAGS = ["--target=aarch64-linux-musl", "-march=armv8-a", "-mcpu=cortex-a53", "-mno-outline-atomics"]
# relro_seal.rs, built.
SEAL = ROOT / "build/open-toolchain/aarch64/relro-seal.o"


def relro_seal(out=None):
    """relro_seal.rs as an object for every static PIE's link (its
    .init_array entry makes PT_GNU_RELRO read-only before main), built with
    the apps' rustc when the source is newer than the object. An object with
    no .init_array entry seals nothing, so the build stops rather than link it."""
    source = HERE / "relro_seal.rs"
    rustc = tc.find_rustc(TARGET, repo=ROOT)
    if rustc is None:
        raise SystemExit(f"Install the Rust target first: rustup target add {TARGET}")
    rustc_ver = cas.tool_version(rustc, "-vV")
    rustc_sys = cas.rust_sysroot(rustc)
    key = hashlib.sha256("\0".join([
        "relro-seal-v1", TARGET, rustc_ver, cas.sha256_file(source),
    ]).encode()).hexdigest()[:16]
    cas_dir_p = cas.cas_dir(ROOT, "initfs")
    cas_obj = cas_dir_p / f"relro-{key}.o"
    cas_sha = cas_dir_p / f"relro-{key}.sha256"
    requested = Path(out or SEAL)
    if not tc.is_writable_dir(requested.parent):
        out = cas_obj if cas.cas_writable(cas_dir_p) else Path(tempfile.gettempdir()) / f"violet-relro-{key}.o"
    else:
        out = requested
    if cas_obj.is_file() and cas_sha.is_file() and cas.sha256_file(cas_obj) == cas_sha.read_text().strip():
        expected = cas_sha.read_text().strip()
        if not out.is_file() or cas.sha256_file(out) != expected:
            cas.apfs_clone_file(cas_obj, out)
        return out
    with cas.cas_lock(cas_obj.with_suffix(".lock")):
        if cas_obj.is_file() and cas_sha.is_file() and cas.sha256_file(cas_obj) == cas_sha.read_text().strip():
            cas.apfs_clone_file(cas_obj, out)
            return out
        out.parent.mkdir(parents=True, exist_ok=True)
        part = out.with_name(f"{out.name}.{os.getpid()}")
        subprocess.run([rustc, "--edition=2021", "--crate-type=lib", "--emit=obj", "-C", "opt-level=2",
                        "-C", "panic=abort", "-C", "relocation-model=pic", "-C", "codegen-units=1",
                        "--target", TARGET, *cas.rust_remap_flags(ROOT, sysroot=rustc_sys),
                        source, "-o", part], check=True)
        if not seals(part.read_bytes()):
            part.unlink()
            raise SystemExit(f"relro_seal.rs built for {TARGET} has no .init_array entry: "
                             "it would leave every program's RELRO writable.")
        part.replace(out)
        if cas.cas_writable(cas_dir_p):
            try:
                if out != cas_obj:
                    cas.apfs_clone_file(out, cas_obj)
                cas_sha.write_text(cas.sha256_file(out))
            except OSError:
                pass
    return out


def seals(obj):
    """Whether a relocatable object has a non-empty .init_array."""
    sys.path.insert(0, str(ROOT / "image/packages"))
    import violet_arch
    rows, names = violet_arch.sections(obj)
    strings = obj[rows[names][4]:rows[names][4] + rows[names][5]]
    return any(strings[r[0]:].split(b"\0")[0].startswith(b".init_array") and r[5] for r in rows)


def c_toolchain():
    """clang from the hermetic toolchain (or Android NDK) with the musl sysroot."""
    import build_musl
    clang = tc.find_llvm_bin("clang", repo=ROOT)
    if clang is None:
        raise SystemExit("Install the hermetic toolchain or Android NDK (clang not found)")
    sysroot = build_musl.Tree().sysroot
    if not (sysroot / "lib/libc.a").exists():
        hermetic_sysroot = tc.find_musl_sysroot(repo=ROOT)
        if hermetic_sysroot is not None:
            sysroot = hermetic_sysroot
        else:
            raise SystemExit("Build the musl sysroot first: python3 tools/vulkan/build_musl.py")
    builtins = tc.find_builtins(clang_bin=clang, repo=ROOT)
    if builtins is None:
        raise SystemExit(f"Missing compiler-rt builtins ({tc.BUILTINS})")
    flags = [*C_FLAGS, f"--sysroot={sysroot}", "-isystem", str(sysroot / "include")]
    # A static PIE: musl's self-relocating start file, no text relocations,
    # and its RELRO sealed read-only before main (relro_seal.rs).
    flags.append("-fPIE")
    link = ["-static-pie", "-Wl,-z,text", "-Wl,-z,relro", "-fuse-ld=lld", "-nostdlib", str(sysroot / "lib/rcrt1.o"),
            str(sysroot / "lib/crti.o"), str(relro_seal())]
    tail = [f"-L{sysroot / 'lib'}", "-lc", str(builtins), str(sysroot / "lib/crtn.o")]
    return clang, flags, link, tail
