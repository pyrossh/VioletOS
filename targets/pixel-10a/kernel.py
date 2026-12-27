"""The Pixel 10a's seL4: the pinned 17.0.0 source, VioletOS' patches and this folder's board files.

build(out) returns the CMake build directory (kernel.elf and libsel4's generated headers), kept
under a key of the archive and the patches, so only a changed source is built again.
"""
import fcntl
import hashlib
import importlib.util
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
if str(REPO / "tools") not in sys.path:
    sys.path.insert(0, str(REPO / "tools"))
import violet_toolchain as tc

PLATFORM = "pixel10a"
CORES = 8
# board.dts, kernel.patch and memory.rs name the same RAM; check() compares the built kernel with it.
KERNEL_RAM = (0xA0000000, 0xB0000000)
CONSOLE = (0xFD3FF000, 0x10000)
REDISTRIBUTORS = [0x10440000 + n * 0x20000 for n in range(CORES)]
# The RAM console is the Moto G Play's: one driver, two addresses.
CONSOLE_DRIVER = REPO / "targets/moto-g-play-2024/violet-pstore.c"
CONSOLE_TRACE = REPO / "targets/moto-g-play-2024/reset_trace.h"

OPTIONS = {
    "KernelPlatform": PLATFORM,
    "KernelSel4Arch": "aarch64",
    "KernelIsMCS": "OFF",
    "KernelPrinting": "ON",
    "KernelDebugBuild": "OFF",
    "KernelVerificationBuild": "OFF",
    "KernelIRQReporting": "ON",
    "KernelColourPrinting": "OFF",
    "KernelArmExportVCNTUser": "ON",
    "KernelArmExportPTMRUser": "OFF",
    "KernelAllowSMCCalls": "ON",
    "KernelMaxNumNodes": str(CORES),
    "KernelRootCNodeSizeBits": "16",
    "KernelArmHypervisorSupport": "OFF",
}
HEADERS = [
    "include/sel4/shared_types_gen.h", "include/sel4/syscall.h", "include/sel4/invocation.h",
    "include/interfaces/sel4_client.h", "arch_include/arm/sel4/arch/invocation.h",
    "sel4_arch_include/aarch64/sel4/sel4_arch/invocation.h", "sel4_arch_include/aarch64/sel4/sel4_arch/types_gen.h",
]


def _parent():
    spec = importlib.util.spec_from_file_location("violet_kernel_build", REPO / "kernel/sel4/build.py")
    parent = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(parent)
    return parent


def _source(parent, out):
    """The patched source, under a key of the pinned archive and the patches in their order."""
    patches = [p.read_bytes() for p in (REPO / "kernel/sel4/aarch64/linux-svc.patch",
                                        REPO / "kernel/sel4/aarch64/ellis-timer.patch", HERE / "kernel.patch")]
    key = hashlib.sha256(parent.KERNEL[2].encode("ascii"))
    for patch in patches:
        key.update(hashlib.sha256(patch).digest())
    cache = out / f"sel4-{key.hexdigest()}"
    cache.mkdir(parents=True, exist_ok=True)
    src = cache / "upstream"
    with (cache / "source.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if not src.is_dir():
            # Publish only a fully patched tree, so an interrupted build can start again.
            with tempfile.TemporaryDirectory(dir=cache) as staging:
                fresh = Path(staging) / "upstream"
                parent.source(parent.KERNEL, fresh)
                env = {**os.environ, "GIT_CEILING_DIRECTORIES": staging}
                for patch in patches:
                    subprocess.run(["git", "apply"], input=patch, cwd=fresh, env=env, check=True)
                fresh.rename(src)
    return src


def check(kernel):
    """The compiled board against the addresses the rest of this folder uses."""
    devices = (kernel / "gen_headers/plat/machine/devices_gen.h").read_text()
    frames = {int(pa, 16) for pa in re.findall(r"\.paddr = (0x[0-9a-fA-F]+),", devices)}
    # A device page is 4 KiB in this kernel's device window.
    need = [*range(CONSOLE[0], sum(CONSOLE), 4096), *(r + off for r in REDISTRIBUTORS for off in range(0, 0x20000, 4096))]
    if missing := [hex(pa) for pa in need if pa not in frames]:
        sys.exit(f"The kernel does not map {len(missing)} of its device pages, from {missing[0]}")
    ram = re.search(r"avail_p_regs\[\] = \{(.*?)\n\};", devices, re.S).group(1)
    ranges = [tuple(int(x, 16) for x in m) for m in re.findall(r"\.start = (0x[0-9a-f]+),\s*\.end\s*= (0x[0-9a-f]+)", ram)]
    if ranges != [KERNEL_RAM]:
        sys.exit(f"The kernel's RAM is {ranges}, not {KERNEL_RAM}")
    window = int(re.search(r"PHYS_BASE_RAW >= UL_CONST\((0x[0-9a-f]+)\)", (HERE / "kernel.patch").read_text()).group(1), 16)
    if window != KERNEL_RAM[1] - KERNEL_RAM[0]:
        sys.exit(f"kernel.patch opens the kernel's window over {window:#x} bytes, not its RAM")


def build(out):
    parent = _parent()
    clang = tc.find_llvm_bin("clang", repo=REPO)
    if clang is None:
        sys.exit("Install the hermetic toolchain or set ANDROID_NDK_HOME to the Android NDK directory.")
    py = parent._kernel_python()
    env = os.environ.copy()
    cmake = tc.find_cmake(repo=REPO, env=env)
    ninja = tc.find_ninja(repo=REPO, env=env)
    tools = [str(p.parent) for p in (py, clang, cmake, ninja) if p is not None]
    env.update(PATH=os.pathsep.join([*dict.fromkeys(tools), env.get("PATH", "")]), CMAKE_POLICY_VERSION_MINIMUM="3.5")
    src = _source(parent, out)

    plat = src / "src/plat" / PLATFORM
    plat.mkdir(parents=True, exist_ok=True)
    constants = Path("sel4/plat/api/constants.h")
    headers = src / "libsel4/sel4_plat_include"
    (headers / PLATFORM / constants).parent.mkdir(parents=True, exist_ok=True)
    for path, data in {
        plat / "board.dts": (HERE / "board.dts").read_bytes(),
        plat / "config.cmake": (HERE / "config.cmake").read_bytes(),
        src / "src/drivers/serial/violet-pstore.c": CONSOLE_DRIVER.read_bytes(),
        src / "include/fogona_reset_trace.h": CONSOLE_TRACE.read_bytes(),
        src / "include/arch/arm/arch/object/ellis_timer.h": (REPO / "kernel/sel4/aarch64/ellis_timer.h").read_bytes(),
        headers / PLATFORM / constants: (headers / "imx93" / constants).read_bytes(),
    }.items():
        parent.update(path, data)

    kernel = src.parent / "kernel"
    cache = kernel / "CMakeCache.txt"
    if cache.is_file():
        text = cache.read_text()
        kept = {k: (re.search(rf"^{k}:[^=]*=(.*)$", text, re.M) or [None, None])[1] for k in OPTIONS}
        if any(kept[k] is not None and kept[k].strip() != v for k, v in OPTIONS.items()):
            shutil.rmtree(kernel)
    subprocess.run([str(cmake or "cmake"), "-GNinja", "-S", src, "-B", kernel,
                    "-DCMAKE_TOOLCHAIN_FILE=" + str(src / "llvm.cmake"), "-DTRIPLE=aarch64-none-elf", "-DPYTHON3=" + str(py),
                    *[f"-D{k}={v}" for k, v in OPTIONS.items()]], env=env, check=True)
    subprocess.run([str(ninja or "ninja"), "-C", kernel, "kernel.elf", *["libsel4/" + h for h in HEADERS]], env=env, check=True)
    check(kernel)
    return kernel
