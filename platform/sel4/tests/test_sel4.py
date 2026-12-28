"""sel4.rs asks the kernel exactly what libsel4 does (make test-unit; a few seconds).

libsel4's stubs, from the kernel build's own headers, are compiled for this machine with a kernel
entry that calls the test (traced.h in place of its sel4/sel4_arch/syscalls.h); sel4.rs is
compiled with the same one (cfg sel4_traced). sel4_test.rs runs the two side by side.
"""
import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(ROOT / "platform/sel4"), str(ROOT / "tools")]
import sel4_numbers  # noqa: E402
import violet_toolchain as tc  # noqa: E402

KERNEL = ROOT / "build/sel4/qemu64/kernel"  # what `make kernel` builds, in CI too


def kernel_tools():
    spec = importlib.util.spec_from_file_location("violet_qemu64_build", ROOT / "targets/qemu64/build.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.kernel_tools(KERNEL)


@unittest.skipUnless((KERNEL / "violet-kernel-tools.json").is_file(), "needs the kernel's libsel4: make kernel")
class Sel4(unittest.TestCase):
    def test_every_call_is_libsel4s(self):
        cc, incs = kernel_tools()
        with tempfile.TemporaryDirectory(prefix="violet-sel4-") as work:
            work = Path(work)
            (work / "sel4/sel4_arch").mkdir(parents=True)
            (work / "sel4/sel4_arch/syscalls.h").write_text((HERE / "traced.h").read_text())
            numbers = sel4_numbers.write(cc, incs, work / "sel4_numbers.rs")
            # libsel4's IPC buffer pointer is a plain variable here, as in our programs. Ubuntu's cc guards the
            # stack unasked, with a symbol that rustc's link lacks.
            subprocess.run(["cc", "-std=gnu11", "-O1", "-w", "-fno-stack-protector", "-D__thread=", "-DNDEBUG", "-I", str(work), *map(str, incs),
                            "-c", str(HERE / "stubs.c"), "-o", str(work / "stubs.o")], check=True)
            subprocess.run([os.environ.get("RUSTC") or "rustc", "--edition=2021", "--test", "--cfg", "sel4_traced", "-Copt-level=1", str(HERE / "sel4_test.rs"),
                            "-Clink-arg=" + str(work / "stubs.o"), "-o", str(work / "test")],
                           check=True, env={**os.environ, "VIOLET_SEL4_RS": str(numbers)})
            subprocess.run([str(work / "test"), "--quiet"], check=True)


if __name__ == "__main__":
    unittest.main()
