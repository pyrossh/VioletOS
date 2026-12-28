"""The crate `crypto` (lib.rs) and the RustCrypto libraries under it, for a program that rustc builds here.

crates.json lists the libraries, with what is compiled of each; tools/crates.py downloads, checks and
compiles them. It is written from Cargo.toml, which says what to do for a newer one.
"""
import os
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE.parents[1] / "tools"), str(HERE.parents[1] / "image/packages")]
import crates
import violet_arch

# How a phone's programs have it: small. It is as fast as the C library (BearSSL) that VioletOS had before.
PHONE = ("--target=" + violet_arch.rust_target(), "-Cpanic=abort", "-Copt-level=z", "-Ccodegen-units=1")


def folders(repo, rustc, *options):
    options = options or PHONE
    libraries = crates.build(repo, rustc, crates.rows(HERE / "crates.json"), options)
    return crates.own(repo, rustc, "crypto", HERE / "lib.rs", libraries, options), libraries


def flags(repo, rustc, *options):
    """What to add to a rustc command for `extern crate crypto`: for a phone, or what `options` say ("-O" for this computer)."""
    own, libraries = folders(repo, rustc, *options)
    return ["--extern", f"crypto={own / 'libcrypto.rlib'}", "-L", f"dependency={own}", "-L", f"dependency={libraries}"]


def libraries(repo, rustc, *options):
    """What lib.rs itself is compiled with: for its tests."""
    folder = crates.build(repo, rustc, crates.rows(HERE / "crates.json"), options)
    return crates.externs(folder)


def files(repo, rustc, *options):
    """The same for a linker that rustc does not start."""
    return [file for folder in folders(repo, rustc, *options) for file in sorted(folder.glob("*.rlib"))]


if __name__ == "__main__":  # For a shell script's own rustc command
    print(*flags(HERE.parents[1], os.environ.get("HOST_RUSTC", "rustc"), "-O"))
