"""Build a VioletOS seL4 target.

    python3 tools/build_sel4.py qemu     the VioletOS system for QEMU (targets/qemu64: the kernel,
                                         then stack.py; build/sel4/qemu-aarch64)
    python3 tools/build_sel4.py moto     the Moto G Pure's boot image (targets/moto-g-pure/build64.py;
                                         build/sel4/moto-aarch64/boot.img)
    python3 tools/build_sel4.py kernel   the QEMU kernel alone (targets/qemu64/build.py; build/sel4/qemu64)

qemu-aarch64 and moto-aarch64 are the older names of qemu and moto. The Moto G
Play 2024 has a build script of its own (targets/moto-g-play-2024/build.py).
"""
import importlib.util
from pathlib import Path
import runpy
import sys

ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = {"qemu": "targets/qemu64/stack.py", "moto": "targets/moto-g-pure/build64.py", "kernel": "targets/qemu64/build.py"}


def fetch_shared(radio):
    """The pinned upstream sources a system image compiles against (kernel/sel4/build.py)."""
    spec = importlib.util.spec_from_file_location("violet_kernel_sources", ROOT / "kernel/sel4/build.py")
    kernel = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(kernel)
    kernel.fetch_shared(radio)


if __name__ == "__main__":
    target = (sys.argv[1] if len(sys.argv) > 1 else "").removesuffix("-aarch64")
    if target not in SCRIPTS:
        sys.exit(__doc__)
    if target != "kernel":
        fetch_shared(radio=target == "moto")
    sys.argv[1:2] = []
    runpy.run_path(str(ROOT / SCRIPTS[target]), run_name="__main__")
