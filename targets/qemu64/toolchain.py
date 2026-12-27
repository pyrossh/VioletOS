"""The Rust the build needs, in this tree's build/.

    python3 targets/qemu64/toolchain.py --check      say what is missing; downloads nothing
    python3 targets/qemu64/toolchain.py              add what is missing

The components (supervisor libraries, services, Open Runtime) need
aarch64-unknown-none; the open apps, Ladybird among them, need
aarch64-unknown-linux-musl; the native apps (apps/lib/native) need the standard
library's source, which their build compiles. All come with the pinned Rust
(tools/violet_toolchain.py PINNED_RUST) in build/rust-aarch64/rustup: copied
from the main checkout when this tree is a worktree of one that has it (an APFS
clone, so it costs no space), otherwise installed there by rustup from
static.rust-lang.org. A toolchain anywhere else is never changed.
tools/build_initfs.py and targets/qemu64/stack.py find it through
build/*/rustup/toolchains/*/bin/rustc.
"""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools"))
from violet_toolchain import PINNED_RUST  # noqa: E402

TOOLCHAIN = f"{PINNED_RUST}-aarch64-apple-darwin"
TARGETS = ["aarch64-unknown-none", "aarch64-unknown-linux-musl"]
SOURCE = "rust-src"
HOME = Path("build/rust-aarch64/rustup")


def main_checkout():
    """The checkout this tree is a worktree of, or None when it is no worktree."""
    common = subprocess.run(["git", "rev-parse", "--git-common-dir"], cwd=REPO, capture_output=True, text=True).stdout.strip()
    main = (REPO / common).resolve().parent if common else REPO
    return None if main == REPO else main


def missing(toolchain):
    lib = toolchain / "lib/rustlib"
    return [t for t in TARGETS if not (lib / t).is_dir()] + ([] if (lib / "src/rust/library/std").is_dir() else [SOURCE])


def rustup(*args):
    program = shutil.which("rustup") or sys.exit("No rustup found: install it (https://rustup.rs), or set PATH to one")
    subprocess.run([program, *args], env=dict(os.environ, RUSTUP_HOME=str(REPO / HOME)), check=True)


def copy(source, toolchain):
    print(f"copying {source} to {toolchain}")
    toolchain.parent.mkdir(parents=True, exist_ok=True)
    # macOS's own cp clones (-c); a GNU cp first on PATH does not know the flag.
    if sys.platform != "darwin" or subprocess.run(["/bin/cp", "-Rc", source, toolchain]).returncode:
        shutil.rmtree(toolchain, ignore_errors=True)
        shutil.copytree(source, toolchain, symlinks=True)
    (REPO / HOME / "settings.toml").write_text(f'version = "12"\ndefault_toolchain = "{TOOLCHAIN}"\n')


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="report only")
    args = parser.parse_args()
    toolchain = REPO / HOME / "toolchains" / TOOLCHAIN
    if args.check:
        need = missing(toolchain) if (toolchain / "bin/rustc").exists() else ["the toolchain"]
        print(f"{toolchain}: " + (f"missing {', '.join(need)}" if need else f"has {', '.join([*TARGETS, SOURCE])}"))
        sys.exit(1 if need else 0)
    if not (toolchain / "bin/rustc").exists():
        main = main_checkout()
        source = main and main / HOME / "toolchains" / TOOLCHAIN
        if source and (source / "bin/rustc").exists():
            copy(source, toolchain)
        else:
            rustup("toolchain", "install", PINNED_RUST, "--profile", "minimal", "--no-self-update")
    need = missing(toolchain)
    if targets := [t for t in need if t != SOURCE]:
        rustup("target", "add", "--toolchain", TOOLCHAIN, *targets)
    if SOURCE in need:
        rustup("component", "add", "--toolchain", TOOLCHAIN, SOURCE)
    if left := missing(toolchain):
        sys.exit(f"{toolchain}: rustup did not install {', '.join(left)}")
    print(f"{toolchain}: has {', '.join([*TARGETS, SOURCE])}")


if __name__ == "__main__":
    main()
