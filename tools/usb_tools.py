#!/usr/bin/env python3
"""Build a USB tool of this checkout for the computer it runs on.

    python3 tools/usb_tools.py fogona-host        # into build/sel4/fogona/fogona-host
    python3 tools/usb_tools.py backup-host build/sel4/fogona-migration-backup/backup-host

It needs a Rust compiler and libusb (`brew install libusb pkg-config`).
"""
import argparse
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
SHARED = [ROOT / "tools/usb" / name for name in ("libusb.rs", "push.rs", "say.rs")]
PLAY, PURE = ROOT / "targets/moto-g-play-2024", ROOT / "services/usb-diagnostics/host"
# Each tool: its source, and where it goes unless told otherwise.
TOOLS = {
    "fogona-host": (PLAY / "fogona_host.rs", "build/sel4/fogona/fogona-host"),
    "backup-host": (PLAY / "backup_host.rs", "build/sel4/fogona-migration-backup/backup-host"),
    "diagnose-host": (PLAY / "diagnose_host.rs", None),
    "moto-package": (PURE / "moto_package.rs", "build/moto-package"),
    "moto-debug": (PURE / "moto_debug.rs", "build/moto-debug"),
}


class BuildError(Exception):
    pass


def sources(tool, root=ROOT):
    """All files whose change makes a built tool old."""
    source = TOOLS[tool][0]
    parts = [source.with_name(name) for name in ("packages.rs", "display.rs")] if tool == "moto-package" else []
    return [root / path.relative_to(ROOT) for path in (source, *parts, *SHARED)]


def rustc():
    from run_unit_tests import resolve_rustc
    try:
        return resolve_rustc()
    except SystemExit as error:
        raise BuildError(f"No Rust compiler for this computer: {error}")


def static_libusb(root=ROOT):
    """A libusb.a that was put beside this checkout, or in VIOLET_LIBUSB_DIR."""
    places = [Path(os.environ["VIOLET_LIBUSB_DIR"])] if os.environ.get("VIOLET_LIBUSB_DIR") else []
    places.append(root.parent / "toolchain/bottles/libusb/1.0.30")
    for tools in (root / "build/host-tools", root.parent / "VioletOS/build/host-tools"):
        # A worktree's Rust is a link into the checkout that has the tools.
        rustup = tools / "rustup"
        tools = rustup.resolve().parent if rustup.exists() else tools
        places += sorted(tools.glob("libusb-1.0*"), reverse=True)
    for place in places:
        for archive in (place / "lib/libusb-1.0.a", place / "libusb/.libs/libusb-1.0.a"):
            if archive.is_file():
                return archive
    return None


def libusb_flags(root=ROOT):
    """What the linker needs for libusb: that archive, or the installed library."""
    archive = static_libusb(root)
    if archive:
        frameworks = ["IOKit", "CoreFoundation", "Security"] if sys.platform == "darwin" else []
        return [str(archive), *(word for name in frameworks for word in ("-framework", name))]
    found = shutil.which("pkg-config") and subprocess.run(
        ["pkg-config", "--libs", "libusb-1.0"], capture_output=True, text=True)
    if not found or found.returncode:
        raise BuildError("libusb is missing. Install it: `brew install libusb pkg-config`.")
    return shlex.split(found.stdout)


def build(tool, out=None, *, session=None, options=None):
    """Build `tool`; `session` is the name of the one image it speaks with (reset, diagnose), and
    `options` what the compiler gets in place of libusb."""
    source, usual = TOOLS[tool]
    out = Path(out) if out else ROOT / usual
    out.parent.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    for name in ("FOGONA_RESET_PRODUCT", "FOGONA_DIAGNOSE_PRODUCT"):
        env.pop(name, None)
    if session:
        env["FOGONA_DIAGNOSE_PRODUCT" if tool == "diagnose-host" else "FOGONA_RESET_PRODUCT"] = session
    options = [f"-Clink-arg={flag}" for flag in libusb_flags()] if options is None else options
    done = subprocess.run([str(rustc()), "--edition=2021", "-O", "-Cdebuginfo=0", str(source), *options, "-o", str(out)], capture_output=True, text=True, env=env)
    if done.returncode:
        raise BuildError(f"Could not build {tool}:\n{done.stderr.strip()}")
    return out


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("tool", choices=[tool for tool in TOOLS if TOOLS[tool][1]])
    parser.add_argument("out", nargs="?", type=Path)
    arguments = parser.parse_args()
    try:
        print(build(arguments.tool, arguments.out))
    except BuildError as error:
        raise SystemExit(str(error))
