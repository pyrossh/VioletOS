"""The pinned upstream sources VioletOS is built from: seL4, dtc's libfdt, BearSSL,
and for the handsets' Wi-Fi hostap and lwIP.

Each is downloaded once, checked against its SHA-256 and unpacked under
build/sel4. The kernel itself is built by aarch64/build.py (QEMU and the
Moto G Pure) and by targets/moto-g-play-2024/build.py.
"""
import fcntl
import hashlib
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT/"tools"))
import violet_toolchain as tc
BUILD = ROOT / "build/sel4"
KERNEL = ("seL4-17.0.0", "https://codeload.github.com/seL4/seL4/tar.gz/refs/tags/17.0.0",
          "cda7844ba516ba8920ba1f24ec8ab98302f0527007c1ec0cfe294aa46443b0fe")
DTC = ("dtc-1.7.2", "https://codeload.github.com/dgibson/dtc/tar.gz/refs/tags/v1.7.2",
       "8f1486962f093f28a2f79f01c1fd82f144ef640ceabe555536d43362212ceb7c")
BEARSSL = ("bearssl-0.6", "https://bearssl.org/bearssl-0.6.tar.gz",
           "6705bba1714961b41a728dfc5debbe348d2966c117649392f8c8139efc83ff14")
HOSTAP = ("wpa_supplicant-2.11", "https://w1.fi/releases/wpa_supplicant-2.11.tar.gz",
          "912ea06f74e30a8e36fbb68064d6cdff218d8d591db0fc5d75dee6c81ac7fc0a")
LWIP = ("lwip-STABLE-2_2_1_RELEASE", "https://codeload.github.com/lwip-tcpip/lwip/tar.gz/refs/tags/STABLE-2_2_1_RELEASE",
        "ce0b7461c0ad9602c376f0bf07c5eb7253b48c7bf66f011c6bf3e2a96731c539")

def ensure_archive(package):
    name, url, digest = package
    cache = BUILD / "downloads"
    cache.mkdir(parents=True, exist_ok=True)
    archive = cache / (name + ".tar.gz")
    with (cache / ".lock").open("a+") as lf:
        fcntl.flock(lf, fcntl.LOCK_EX)
        if not archive.exists():
            with tempfile.TemporaryDirectory(dir=cache) as tmp:
                download = Path(tmp) / "download"
                subprocess.run(["curl", "-fLsS", "--retry", "2", url, "-o", download], check=True)
                if hashlib.sha256(download.read_bytes()).hexdigest() != digest:
                    sys.exit("Unexpected download checksum for " + name)
                download.replace(archive)
        if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
            sys.exit("Invalid cached archive: " + str(archive))
    return archive

def source(package, destination):
    name, url, digest = package
    if destination.is_dir():
        return
    archive = ensure_archive(package)
    destination.parent.mkdir(parents=True, exist_ok=True)
    with (destination.parent / f".unpack-{name}.lock").open("a+") as lf:
        fcntl.flock(lf, fcntl.LOCK_EX)
        if destination.is_dir():
            return
        with tempfile.TemporaryDirectory(dir=destination.parent) as tmp:
            subprocess.run(["tar", "xf", archive, "-C", tmp], check=True)
            (Path(tmp) / name).rename(destination)

def fetch_shared(radio=False):
    """The pinned sources every target compiles against (dtc's libfdt, BearSSL);
    with `radio`, also those of a handset's Radio service (hostap, lwIP)."""
    BUILD.mkdir(parents=True,exist_ok=True)
    with (BUILD / ".shared.lock").open("a+") as lf:
        fcntl.flock(lf, fcntl.LOCK_EX)
        for package in (DTC, BEARSSL, *((HOSTAP, LWIP) if radio else ())):
            source(package, BUILD / package[0])

def update(path, data):
    if not path.exists() or path.read_bytes()!=data:
        path.write_bytes(data)

def _kernel_python():
    venv_py = ROOT / "build/sel4/venv/bin/python3"
    if venv_py.exists():
        return venv_py
    for cand in (tc.toolchain_bin("python3", repo=ROOT), tc.toolchain_bin("python3.12", repo=ROOT),
                 tc.find_python_310_plus(repo=ROOT)):
        if cand and subprocess.run([str(cand), "-c", "import ply, jinja2, yaml"], capture_output=True).returncode == 0:
            return cand
    sys.exit("Run make setup once to install the kernel build's Python dependencies.")
