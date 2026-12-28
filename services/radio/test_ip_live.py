"""Radio's network and TLS client on the Internet (make test-moto-ip-live): local, not in CI.

libslirp is the Wi-Fi network they join; it and pkg-config come from Homebrew. BearSSL's
source is in build/sel4 after an image build.
"""
from pathlib import Path
import os
import shlex
import shutil
import subprocess

import build_ip

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "build/tests/radio-ip-live"
TLS = ROOT / "build/sel4/bearssl-0.6"
OUT.mkdir(parents=True, exist_ok=True)
rustc = os.environ.get("HOST_RUSTC") or shutil.which("rustc") or next((ROOT / "build").glob("*/rustup/toolchains/*/bin/rustc"))
subprocess.run(["make", "-s", "-C", TLS, "build/libbearssl.a"], check=True)
subprocess.run(["cc", "-O2", "-I", TLS / "inc", "-c", ROOT / "services/radio/tls.c", "-o", OUT / "tls.o"], check=True)
slirp = shlex.split(subprocess.check_output(["pkg-config", "--libs", "slirp"], text=True))
checks = "-Cdebug-assertions=on"
subprocess.run([rustc, "--edition=2021", "-O", checks, "--cfg", "live", *build_ip.flags(ROOT, rustc, "-O", checks),
                ROOT / "services/radio/ip/tests/live.rs", *(f"-Clink-arg={o}" for o in (OUT / "tls.o", TLS / "build/libbearssl.a", *slirp)),
                "-o", OUT / "live"], check=True)
subprocess.run([OUT / "live"], check=True, timeout=40)
