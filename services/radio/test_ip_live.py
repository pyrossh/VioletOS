"""Radio's network and TLS client on the Internet (make test-moto-ip-live): local, not in CI.

libslirp is the Wi-Fi network they join; it and pkg-config come from Homebrew.
"""
from pathlib import Path
import os
import shlex
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "services/crypto"))
import build_crypto
import build_ip

OUT = ROOT / "build/tests/radio-ip-live"
OUT.mkdir(parents=True, exist_ok=True)
rustc = os.environ.get("HOST_RUSTC") or shutil.which("rustc") or next((ROOT / "build").glob("*/rustup/toolchains/*/bin/rustc"))
slirp = shlex.split(subprocess.check_output(["pkg-config", "--libs", "slirp"], text=True))
options = ["-O", "-Cdebug-assertions=on"]
subprocess.run([rustc, "--edition=2021", *options, "--cfg", "live",
                *build_ip.flags(ROOT, rustc, *options), *build_crypto.flags(ROOT, rustc, *options),
                ROOT / "services/radio/ip/tests/live.rs", *(f"-Clink-arg={o}" for o in slirp), "-o", OUT / "live"], check=True)
subprocess.run([OUT / "live"], check=True, timeout=40)
