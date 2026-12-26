"""Cross-build the open apps' C library, musl for aarch64 Linux.

    python3 tools/build_musl.py      # build/open-toolchain/aarch64/sysroot

It is built for the ARMv8.0 baseline of the handsets' Cortex-A53: no LSE
atomics, as targets/qemu64/musl.py does. Downloads are pinned by SHA-256, as
for the rest of the build.
"""
from pathlib import Path
import hashlib
import os
import shutil
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from plain_path import plain
import violet_build_cas as cas
import violet_toolchain as tc

ROOT = Path(__file__).resolve().parents[1]
WORK = ROOT / "build/open-toolchain/aarch64"
MUSL = ("musl-1.2.5", "https://musl.libc.org/releases/musl-1.2.5.tar.gz",
        "a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4")
TRIPLE = "aarch64-linux-musl"
FLAGS = "--target=aarch64-linux-musl -march=armv8-a -mcpu=cortex-a53 -mno-outline-atomics"


class Tree:
    """Where the C library is built: its sources in `work`, the finished library in `sysroot`."""

    def __init__(self, work=WORK):
        self.work = work
        self.sysroot = work / "sysroot"

    def plain(self):
        """The same folders reached through a path without spaces
        (tools/plain_path.py), for the Makefiles and configure scripts that split them."""
        self.work.mkdir(parents=True, exist_ok=True)
        return Tree(plain(self.work))


def builtins():
    """The NDK's compiler runtime."""
    found = tc.find_builtins(repo=ROOT)
    if found is not None:
        return found
    return next(ndk_bin().parent.glob(f"lib/clang/*/lib/linux/{tc.BUILTINS}"))


def ndk_bin():
    d = tc.llvm_bin_dir(repo=ROOT)
    if d is not None:
        return d
    ndk = tc.ndk_root()
    bins = sorted(ndk.glob("toolchains/llvm/prebuilt/*/bin"))
    if bins:
        return bins[0]
    raise SystemExit("Install the hermetic toolchain or Android NDK (clang/llvm-ar not found)")


def _llvm_tool(name):
    found = tc.find_llvm_bin(name, repo=ROOT)
    if found is not None:
        return found
    return ndk_bin() / name


def _verified_hermetic_musl_sysroot():
    """Verify a prebuilt hermetic musl sysroot against MUSL version, source sha256, cflags and libc.a sha256."""
    sysroot = tc.find_musl_sysroot(repo=ROOT)
    if sysroot is None:
        return None
    manifest = tc.musl_sysroot_manifest(sysroot)
    ver = manifest.get("musl_version") or manifest.get("muslVersion") or ""
    if ver not in (MUSL[0], MUSL[0].split("-", 1)[-1]):
        return None
    src_sha = manifest.get("source_sha256") or manifest.get("sourceSha256")
    if src_sha and src_sha != MUSL[2]:
        return None
    cflags = manifest.get("cflags")
    if cflags and cflags.strip() != FLAGS:
        return None
    required = ("include", "lib/libc.a", "lib/crt1.o", "lib/rcrt1.o", "lib/Scrt1.o", "lib/crti.o", "lib/crtn.o")
    if not all((sysroot / rel).exists() for rel in required):
        return None
    expected_libc = manifest.get("libc_sha256") or manifest.get("libcSha256")
    if not expected_libc and isinstance(manifest.get("sha256"), dict):
        expected_libc = manifest["sha256"].get("lib/libc.a")
    if not expected_libc or cas.sha256_file(sysroot / "lib/libc.a") != expected_libc:
        return None
    return sysroot, expected_libc


def fetch(package, work=WORK):
    """The unpacked source of `package` under `work` (musl builds in tree)."""
    name, url, digest = package
    archive = ROOT / "build/downloads" / Path(url).name
    archive.parent.mkdir(parents=True, exist_ok=True)
    if not archive.exists():
        subprocess.run(["curl", "-fLsS", "--retry", "2", url, "-o", archive], check=True)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        archive.unlink()
        sys.exit(f"Unexpected download checksum for {name}")
    source = work / name
    if not source.is_dir():
        work.mkdir(parents=True, exist_ok=True)
        subprocess.run(["tar", "xf", archive, "-C", work], check=True)
    return source


def build_musl(tree=None):
    t_orig = tree or Tree()
    prebuilt = _verified_hermetic_musl_sysroot()
    if prebuilt is not None:
        sysroot_src, libc_sha = prebuilt
        hermetic_key = hashlib.sha256("\0".join([
            "hermetic-musl-v1", TRIPLE, FLAGS, MUSL[2], libc_sha,
        ]).encode()).hexdigest()[:16]
        stamp = t_orig.sysroot / ".violet-musl-key"
        libc_dst = t_orig.sysroot / "lib/libc.a"
        if stamp.is_file() and stamp.read_text() == hermetic_key and libc_dst.is_file() and cas.sha256_file(libc_dst) == libc_sha:
            print("musl sysroot (hermetic cached):", t_orig.sysroot)
            return
        t_orig.work.mkdir(parents=True, exist_ok=True)
        with cas.cas_lock(t_orig.work / ".musl-clone.lock"):
            if stamp.is_file() and stamp.read_text() == hermetic_key and libc_dst.is_file() and cas.sha256_file(libc_dst) == libc_sha:
                print("musl sysroot (hermetic cached):", t_orig.sysroot)
                return
            cas.apfs_clone_tree(sysroot_src.resolve(), t_orig.sysroot)
            if sys.platform == "darwin":
                subprocess.run(["/bin/chmod", "-R", "u+w", str(t_orig.sysroot)], check=False)
            stamp.write_text(hermetic_key)
        print("musl sysroot (hermetic):", t_orig.sysroot)
        return
    t = t_orig.plain()
    clang = plain(_llvm_tool("clang"))
    ar = plain(_llvm_tool("llvm-ar"))
    ranlib = plain(_llvm_tool("llvm-ranlib"))
    archive = ROOT / "build/downloads" / Path(MUSL[1]).name
    if not archive.exists():
        fetch(MUSL, t.work)
    key = hashlib.sha256("\0".join([
        "musl-v1", TRIPLE, FLAGS, cas.sha256_file(archive),
        cas.tool_version(clang, "--version"), cas.sha256_file(__file__),
    ]).encode()).hexdigest()[:16]
    cas_sysroot = cas.cas_dir(ROOT, "musl", key, "sysroot")
    cas_sha = cas.cas_dir(ROOT, "musl", key) / "manifest.json"
    if cas_sha.is_file() and (cas_sysroot / "lib/libc.a").is_file():
        import json
        meta = json.loads(cas_sha.read_text())
        if cas.sha256_file(cas_sysroot / "lib/libc.a") == meta.get("libc"):
            if not (t_orig.sysroot / ".violet-musl-key").is_file() or (t_orig.sysroot / ".violet-musl-key").read_text() != key:
                cas.apfs_clone_tree(cas_sysroot, t_orig.sysroot)
                (t_orig.sysroot / ".violet-musl-key").write_text(key)
            print("musl sysroot (cached):", t_orig.sysroot)
            return
    with cas.cas_lock(cas_sysroot.parent / ".lock"):
        if cas_sha.is_file() and (cas_sysroot / "lib/libc.a").is_file():
            cas.apfs_clone_tree(cas_sysroot, t_orig.sysroot)
            (t_orig.sysroot / ".violet-musl-key").write_text(key)
            print("musl sysroot (cached):", t_orig.sysroot)
            return
        source = fetch(MUSL, t.work)
        env = dict(os.environ, CC=f"{clang} {FLAGS}", AR=str(ar), RANLIB=str(ranlib))
        subprocess.run(["./configure", "--prefix=/", f"--target={TRIPLE}", "--disable-shared"],
                       cwd=source, env=env, check=True, stdout=subprocess.DEVNULL)
        subprocess.run(["make", f"-j{os.cpu_count()}", f"AR={env['AR']}", f"RANLIB={env['RANLIB']}"],
                       cwd=source, check=True, stdout=subprocess.DEVNULL)
        subprocess.run(["make", f"DESTDIR={t.sysroot}", "install"], cwd=source, check=True, stdout=subprocess.DEVNULL)
        if cas.cas_writable(cas_sysroot.parent):
            try:
                cas.apfs_clone_tree(t_orig.sysroot, cas_sysroot)
                import json
                cas_sha.write_text(json.dumps({"libc": cas.sha256_file(cas_sysroot / "lib/libc.a")}))
            except OSError:
                pass
        (t_orig.sysroot / ".violet-musl-key").write_text(key)
        print("musl sysroot:", t_orig.sysroot)


if __name__ == "__main__":
    if sys.argv[1:] not in ([], ["musl"]):
        sys.exit(__doc__)
    build_musl()
