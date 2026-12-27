#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Build the Pixel 10a emulator, an app for a Mac with Apple silicon: build/pixel-emulator, and in it `start`.

    python3 targets/pixel-10a/emulator/build.py [--out DIR]

The first run fetches QEMU (184 MB, checked against its SHA-256) and builds it with this folder's model of the phone in
it. Later runs build only what changed, in the model or in VioletOS. What the emulated phone has saved (DIR/data) stays,
and the app may be open meanwhile: it is the new one at its next start. README.md here says what it can do.
"""
import argparse
import hashlib
import importlib.util
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.path.insert(0, str(REPO / "tools"))
import violet_build_cas as cas
import violet_toolchain as tc

APP = "VioletOS Pixel 10a.app"
QEMU = "qemu-11.2.0"
QEMU_SHA256 = "baae6eac4a6dbeffaff194e23f0fe7f72514480071bb2d0f0e9b70c3b4aaded5"
# What this phone needs of it, and nothing more from the network than the archive.
QEMU_OPTIONS = ("--target-list=aarch64-softmmu", "--without-default-features", "--without-default-devices",
                "--enable-tcg", "--enable-hvf", "--enable-cocoa", "--enable-pixman", "--enable-fdt=internal",
                "-Ddtc:static-build=true", "-Ddtc:tests=false", "--disable-docs", "--disable-werror", "--disable-download",
                "--cc=/usr/bin/clang", "--objcc=/usr/bin/clang")
# The program before QEMU's own build puts its icon and signature on it: the app has its own.
PROGRAM = "qemu-system-aarch64"


def run(*words, **more):
    return subprocess.run([str(w) for w in words], check=True, **more)


def renew(to, data, mode=0o644):
    """A new file moved into place, never the old one changed: macOS stops a program whose file changes under it."""
    to.parent.mkdir(parents=True, exist_ok=True)
    new = to.with_name(to.name + ".new")
    new.write_bytes(data)
    new.chmod(mode)
    new.replace(to)


def module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    loaded = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(loaded)
    return loaded


PINNED = module("violet_kernel_build", REPO / "kernel/sel4/build.py")  # the sources every target is built from


def prepare(work):
    """The tools for both builds, on PATH where they look for them."""
    if sys.platform != "darwin" or platform.machine() != "arm64":
        sys.exit("The emulator is an app for a Mac with Apple silicon.")
    if sys.version_info < (3, 12):
        sys.exit(f"QEMU's build needs Python 3.12 or later, and this is {platform.python_version()}.")
    ninja = tc.find_ninja(repo=REPO)
    libraries = shutil.which("pkg-config") and subprocess.run(["pkg-config", "--exists", "glib-2.0", "pixman-1"]).returncode == 0
    if not ninja or not libraries:
        sys.exit("QEMU's build needs some of Homebrew's packages: brew install glib pixman pkgconf ninja")
    ndk = Path.home() / "Library/Android/sdk/ndk" / tc.NDK_VERSION
    if ndk.is_dir():
        os.environ["ANDROID_NDK_HOME"] = str(ndk)  # the one the repository pins, whichever this Mac uses for Android
    dtc = tc.find_dtc(repo=REPO)
    if dtc is None:
        # Not installed: its source is there for libfdt, and this is a place the repository looks in.
        PINNED.fetch_shared()
        run("make", "-s", "-C", PINNED.BUILD / PINNED.DTC[0], "V=1", "NO_PYTHON=1", "NO_YAML=1", "WARNINGS=", "dtc")
        dtc = tc.find_dtc(repo=REPO)
    os.environ["PATH"] = os.pathsep.join([str(dtc.parent), os.environ["PATH"], str(ninja.parent)])
    if shutil.which("ccache") and subprocess.run(["ccache", "--version"], capture_output=True).returncode:
        # The kernel's CMake sends every compile through it, also through one that does not start (after a Homebrew
        # update). A stand-in, in the place CMake looks in before PATH.
        renew(work / "tools/ccache", b'#!/bin/sh\nexec "$@"\n', 0o755)
        os.environ["CMAKE_PROGRAM_PATH"] = str(work / "tools")


def qemu(work):
    """QEMU with the phone in it. It starts from the archive at the first run, and when the patch or the options change."""
    source, built = work / QEMU, work / "qemu-build"
    patch = HERE / "qemu" / f"{QEMU}.patch"
    mark = work / "qemu.key"
    key = hashlib.sha256(" ".join((QEMU_SHA256, *QEMU_OPTIONS)).encode() + patch.read_bytes()).hexdigest()
    if not (mark.is_file() and mark.read_text() == key):
        print(f"{QEMU}: fetching and unpacking", flush=True)
        archive = cas.download(f"https://download.qemu.org/{QEMU}.tar.xz", QEMU_SHA256, work / f"{QEMU}.tar.xz")
        for old in (source, built):
            shutil.rmtree(old, ignore_errors=True)
        # Without the firmware for other machines, which is four fifths of it.
        run("tar", "-xJf", archive, "-C", work, "--exclude", f"{QEMU}/roms/*")
        run("patch", "-p1", "-s", "-i", patch, cwd=source)
        PINNED.source(PINNED.DTC, source / "subprojects/dtc")  # its archive has all it needs but this
        mark.write_text(key)
    for name in ("pixel10a.c", "pixel10a.h", "pixel10a-app.c", "pixel10a-sound.m"):
        there, data = source / "hw/arm" / name, (HERE / "qemu" / name).read_bytes()
        if not there.is_file() or there.read_bytes() != data:
            there.write_bytes(data)
    if not (built / "build.ninja").is_file():
        built.mkdir(exist_ok=True)
        run(source / "configure", *QEMU_OPTIONS, f"--python={sys.executable}", cwd=built)
    run("ninja", "-C", built, f"{PROGRAM}-unsigned")
    return built / f"{PROGRAM}-unsigned"


def violetos(work):
    """VioletOS for this phone: the repository's files as they are now, with violetos.patch on a copy of them."""
    tree, image = work / "tree", work / "image"
    if tree.is_dir():
        (tree / "build").unlink(missing_ok=True)  # a link to the repository's, which stays
        shutil.rmtree(tree)
    listed = run("git", "-C", REPO, "ls-files", "-z", "--cached", "--others", "--exclude-standard", capture_output=True)
    for name in filter(None, listed.stdout.decode().split("\0")):
        if (REPO / name).is_file():
            (tree / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(REPO / name, tree / name)
    (tree / "build").symlink_to(REPO / "build")
    if subprocess.run(["patch", "-p1", "-s", "-i", str(HERE / "violetos.patch")], cwd=tree).returncode:
        sys.exit(f"violetos.patch no longer fits these sources: what did not fit is in {tree} (*.rej), and README.md "
                 "says how to renew it.")
    # The clock an image starts at: the last commit's time, as in a checkout. The copy has no history.
    stamp = run("git", "-C", REPO, "log", "-1", "--format=%ct", capture_output=True).stdout.decode().strip()
    os.environ.setdefault("VIOLET_BUILD_EPOCH", stamp)
    os.environ.setdefault("VIOLET_OPEN_SKIP", "")  # every app: here is a network, and room
    image.mkdir(parents=True, exist_ok=True)
    module("pixel_build", REPO / "targets/pixel-10a/build.py").build_apps(image / "initfs.cpio")
    run(sys.executable, tree / "targets/pixel-10a/build.py", "--out", image, "--skip-apps", cwd=tree)
    return image / "boot.img"


def assemble(out, program, image):
    app = out / APP
    files = app / "Contents/Resources"
    tree = run("dtc", "-q", "-I", "dts", "-O", "dtb", HERE / "phone.dts", capture_output=True).stdout
    renew(app / "Contents/Info.plist", (HERE / "Info.plist").read_bytes())
    renew(app / "Contents/MacOS" / PROGRAM, program.read_bytes(), 0o755)
    renew(files / "violetos.img", image.read_bytes())
    renew(files / "phone.dtb", tree)
    renew(files / "start.py", (HERE / "start.py").read_bytes())
    for name in ("net_relay.py", "emulator_push.py", "emulator/VioletOS.icns"):
        renew(files / Path(name).name, (REPO / "tools" / name).read_bytes())
    run("codesign", "--force", "--sign", "-", "--entitlements", HERE / "entitlements.plist", app)
    renew(out / "start", (HERE / "start.sh").read_bytes(), 0o755)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out", type=Path, default=REPO / "build/pixel-emulator")
    out = ap.parse_args().out.resolve()
    work = out / "work"
    work.mkdir(parents=True, exist_ok=True)
    prepare(work)
    assemble(out, qemu(work), violetos(work))
    print(f"{out / 'start'} opens it")


if __name__ == "__main__":
    main()
