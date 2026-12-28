"""The pinned upstream source VioletOS is built from: seL4, and what compiles its device tree.

Each is downloaded once, checked against its SHA-256 and unpacked under
build/sel4. The kernel itself is built by aarch64/build.py (QEMU and the
Moto G Pure) and by targets/moto-g-play-2024/build.py.
"""
import fcntl
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT/"tools"))
import violet_build_cas as cas
import violet_toolchain as tc
BUILD = ROOT / "build/sel4"
KERNEL = ("seL4-17.0.0", "https://codeload.github.com/seL4/seL4/tar.gz/refs/tags/17.0.0",
          "cda7844ba516ba8920ba1f24ec8ab98302f0527007c1ec0cfe294aa46443b0fe")
DTC = ("dtc-1.7.2", "https://codeload.github.com/dgibson/dtc/tar.gz/refs/tags/v1.7.2",
       "8f1486962f093f28a2f79f01c1fd82f144ef640ceabe555536d43362212ceb7c")

def ensure_archive(package):
    name, url, digest = package
    return cas.download(url, digest, BUILD / "downloads" / (name + ".tar.gz"))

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
