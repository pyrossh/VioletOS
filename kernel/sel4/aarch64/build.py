"""Build the pinned seL4 for QEMU virt, or with --target moto for the XT2163DL
handset (targets/moto-g-pure/build64.py).

The upstream archive is ../build.py's. Every difference from upstream is
listed in delta.json next to this file and enforced on each build (../delta.py):
the prepared tree, every build option, and the effective configuration
(CMakeCache.txt) against the nearest verified one. The Moto G Play 2024 has a
kernel build of its own (targets/moto-g-play-2024/build.py).

    python3 kernel/sel4/aarch64/build.py [--out DIR]   build kernel.elf and the libsel4 headers
    python3 kernel/sel4/aarch64/build.py --target moto --stock BOOT.IMG [--out DIR]
                                                       the handset kernel: the factory device tree, 13 MHz
    python3 kernel/sel4/aarch64/build.py --check       compare the repository with delta.json (host, no build)
    python3 kernel/sel4/aarch64/build.py --update      record the current source hashes
    python3 kernel/sel4/aarch64/build.py --table       print ../README.md's table of configuration differences
"""
import argparse
import fcntl
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT / "tools"))
from plain_path import plain
import violet_build_cas as cas
import violet_toolchain as tc
BOARD = ROOT / "platform/sel4/board"
MANIFEST = HERE / "delta.json"


def _module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


delta = _module("violet_kernel_delta", HERE.parent / "delta.py")


def load():
    return json.loads(MANIFEST.read_text())


def source_errors(manifest, repo=ROOT, script=None):
    """Does the repository still match what delta.json records?"""
    repo, errors = Path(repo), []

    def pins(path, *values):
        file = repo / path
        return file.is_file() and all(value in file.read_text() for value in values)

    upstream = manifest["upstream"]
    if not pins("kernel/sel4/build.py", f'"{upstream["name"]}"', upstream["sha256"]):
        errors.append("kernel/sel4/build.py does not pin the upstream archive delta.json names")
    for path, entry in manifest["added"].items():
        pin = entry.get("handset", {}).get("factory_boot_sha256")
        if pin and not pins("targets/moto-g-pure/build64.py", pin):
            errors.append(f"{path}: targets/moto-g-pure/build64.py does not pin the factory boot image delta.json names")
    # Every board file either enters the kernel, and so is hashed below, or is listed as one that does not.
    board = repo / "platform/sel4/board"
    present = {p.relative_to(repo).as_posix() for p in board.rglob("*") if p.is_file() and not delta.ignored(p.as_posix())}
    for path in sorted(present - set(manifest["sources"]) - set(manifest["not_in_kernel"])):
        errors.append(f"board file is neither a listed kernel source nor listed under not_in_kernel: {path}")
    for path, digest in manifest["sources"].items():
        file = repo / path
        if not file.is_file():
            errors.append(f"kernel source missing: {path}")
        elif hashlib.sha256(file.read_bytes()).hexdigest() != digest:
            errors.append(f"kernel source changed since delta.json was reviewed: {path}")
    for group in ("changed", "added"):
        for path, entry in manifest[group].items():
            origin = entry.get("from")
            if origin and origin not in manifest["sources"]:
                errors.append(f"{path}: its origin {origin} is not under sources")
            if not origin and not entry.get("copy_of"):
                errors.append(f"{path}: nothing says what it must contain")
            if not entry.get("why"):
                errors.append(f"{path}: no reason given")
    for patch in [p for p in manifest["sources"] if p.endswith(".patch")]:
        if (repo / patch).is_file():
            listed = {p for p, e in manifest["changed"].items() if e.get("from") == patch}
            actual = set(delta.patch_targets((repo / patch).read_text()))
            if listed != actual:
                errors.append(f"{patch} touches {sorted(actual)}, delta.json lists {sorted(listed)}")
    return errors + delta.option_errors(manifest, Path(script or __file__).read_text())


def handset_tree(stock):
    """The handset's base device tree: decompiled from the factory boot image."""
    parent = _module("violet_kernel_build", HERE.parent / "build.py")
    sys.path.insert(0, str(ROOT / "tools"))
    from phone_image import factory_dtb
    with __import__("tempfile").TemporaryDirectory() as scratch:
        dtb = Path(scratch) / "base.dtb"
        dtb.write_bytes(factory_dtb(Path(stock).read_bytes()))
        dtc_bin = tc.find_dtc(repo=ROOT) or "dtc"
        dts = subprocess.check_output([dtc_bin, "-q", "-I", "dtb", "-O", "dts", dtb])
        controller = b"\n\tinterrupt-controller@0c000000 {"
        if dts.count(controller) == 1:
            dts = dts.replace(controller, b"\n\tgic: " + controller.lstrip())
        return dts


def prepare(src, base=None):
    """Turn a pristine upstream tree into the VioletOS kernel tree.
    `base`: the handset's base device tree (handset_tree); QEMU's otherwise."""
    plat = src / "src/plat/ellis"
    plat.mkdir(exist_ok=True)
    subprocess.run([sys.executable, HERE / "gic-v3-mmio.py", src], check=True)
    parent = _module("violet_kernel_build", HERE.parent / "build.py")
    parent.update(plat / "config.cmake", (HERE / "config.cmake").read_bytes())
    for name in ("kernel-overlay.dts", "moto-radio-memory.dts", "moto64-memory.dts", "qemu64-memory.dts"):
        parent.update(plat / name, (BOARD / name).read_bytes())
    parent.update(plat / "factory-base.dts", base if base is not None else (BOARD / "qemu.dts").read_bytes())
    constants = Path("sel4/plat/api/constants.h")
    headers = src / "libsel4/sel4_plat_include"
    (headers / "ellis" / constants).parent.mkdir(parents=True, exist_ok=True)
    parent.update(headers / "ellis" / constants, (headers / "imx8mm-evk" / constants).read_bytes())
    # The Wi-Fi secure-monitor extension: four operations (platform/sel4/board/wifi
    # table.h, invoke.h) behind one root cap in the seL4_CapSMC slot, and their
    # stubs (monitor.S, assembled for the handset only).
    wifi = plat / "wifi"
    wifi.mkdir(exist_ok=True)
    parent.update(wifi / "monitor.S", (HERE / "monitor.S").read_bytes())
    includes = src / "include/arch/arm/arch/object/ellis_wifi"
    includes.mkdir(parents=True, exist_ok=True)
    for name in ("table.h", "invoke.h", "power.h"):
        parent.update(includes / name, (BOARD / "wifi" / name).read_bytes())
    # The power operations (secure-monitor questions, the SPM's system sleep).
    parent.update(includes / "power_invoke.h", (HERE / "power_invoke.h").read_bytes())
    # The EL0 physical timer for flagged threads only (ellis-timer.patch,
    # ellis_timer.h): CNTKCTL_EL1.EL0PTEN follows the running thread's TCB flag.
    parent.update(src / "include/arch/arm/arch/object/ellis_timer.h", (HERE / "ellis_timer.h").read_bytes())
    # The remote call that parks a core for a sleep (ellis-park.patch, power_invoke.h).
    # HVF compatibility on QEMU: 8-bit HW-ASID rotation and dynamic CNTFRQ_EL0 reload.
    for patch in (HERE / "linux-svc.patch", HERE / "ellis-wifi.patch", HERE / "ellis-timer.patch",
                  HERE / "ellis-park.patch", HERE / "aarch64-8bit-asid.patch", HERE / "ellis-dynamic-timer.patch"):
        if subprocess.run(["git", "apply", "--reverse", "--check", patch], cwd=src,
                          stderr=subprocess.DEVNULL, env={**os.environ, "GIT_CEILING_DIRECTORIES": str(src.parent)}).returncode:
            subprocess.run(["git", "apply", patch], cwd=src, check=True,
                           env={**os.environ, "GIT_CEILING_DIRECTORIES": str(src.parent)})


def handset_base(factory_boot_sha256, device_tree):
    """The `derived` entry for the handset's base device tree, pinned through the factory image's SHA-256."""
    manifest = load()
    for path, entry in manifest["added"].items():
        pin = entry.get("handset", {}).get("factory_boot_sha256")
        if pin:
            if factory_boot_sha256 != pin:
                sys.exit(f"Kernel delta check failed: the factory boot image is not the one kernel/sel4/aarch64/delta.json pins for {path}")
            return {path: hashlib.sha256(device_tree).hexdigest()}
    sys.exit("Kernel delta check failed: kernel/sel4/aarch64/delta.json pins no factory boot image")


def enforce_tree(src, archive, derived=None):
    manifest = load()
    if hashlib.sha256(archive.read_bytes()).hexdigest() != manifest["upstream"]["sha256"]:
        sys.exit(f"{archive} is not the upstream archive kernel/sel4/aarch64/delta.json pins")
    expected = delta.expected_hashes(manifest, archive, derived=derived)
    errors = source_errors(manifest) + delta.tree_errors(manifest, delta.archive_hashes(archive), delta.tree_hashes(src), expected)
    if errors:
        sys.exit("Kernel delta check failed (kernel/sel4/aarch64/delta.json):\n  " + "\n  ".join(errors))


def configuration_errors(cache_text, verified, manifest=None):
    """Differences between a build's CMakeCache.txt and what delta.json
    says it is: the nearest verified configuration plus the recorded differences."""
    return delta.configuration_errors(manifest or load(), verified, delta.cache_settings(cache_text))


def verified_settings(archive, manifest=None):
    near = (manifest or load())["nearest_verified"]
    return delta.verified_settings(delta.archive_texts(archive, [*near.get("includes", []), near["config"]]))


def enforce_configuration(cache_text, archive):
    errors = configuration_errors(cache_text, verified_settings(archive))
    if errors:
        sys.exit("Kernel delta check failed (kernel/sel4/aarch64/delta.json):\n  " + "\n  ".join(errors))


def cores(target):
    """The cores the kernel is built for (KernelMaxNumNodes): the board's
    (targets/board: QEMU's 4, the handset's 8, both MT6762 clusters), or
    VIOLET_CORES. The loader or entry stub starts exactly these: the kernel's
    boot core waits for every one of them."""
    sys.path.insert(0, str(ROOT / "targets/board"))
    import board as boards
    return os.environ.get("VIOLET_CORES") or str(boards.load("qemu64" if target == "qemu" else "xt2163dl")["cores"])


def _kernel_cas_key(manifest, parent, target, stock, clang_bin, py):
    stock_sha = cas.sha256_file(stock) if target == "moto" else ""
    if target == "moto":
        expected_pin = next((e.get("handset", {}).get("factory_boot_sha256") for e in manifest["added"].values() if e.get("handset", {}).get("factory_boot_sha256")), None)
        if not expected_pin or stock_sha != expected_pin:
            sys.exit("Kernel delta check failed: the factory boot image is not the one kernel/sel4/aarch64/delta.json pins")
    archive = parent.ensure_archive(parent.KERNEL)
    dtc_archive = parent.ensure_archive(parent.DTC)
    # The kernel's own sources are the manifest's, below.
    scripts = [HERE / "build.py", HERE.parent / "build.py", HERE.parent / "delta.py", MANIFEST]
    parts = [
        "kernel64-v1",
        target,
        cores(target),
        stock_sha,
        cas.sha256_file(archive),
        cas.sha256_file(dtc_archive),
        cas.tool_version(clang_bin, "--version"),
        cas.tool_version(tc.find_cmake(repo=ROOT) or "cmake", "--version"),
        cas.tool_version(tc.find_ninja(repo=ROOT) or "ninja", "--version"),
        cas.tool_version(py, "--version"),
        cas.tool_version(tc.find_dtc(repo=ROOT) or "dtc", "--version") if target == "moto" else "",
    ]
    for p in scripts:
        parts.append(f"{p.relative_to(ROOT)}:{cas.sha256_file(p)}")
    for rel, digest in sorted(manifest["sources"].items()):
        parts.append(f"{rel}:{digest}:{cas.sha256_file(ROOT / rel)}")
    return hashlib.sha256("\0".join(parts).encode()).hexdigest()[:20], archive


def _cas_meta_valid(cas_dir):
    meta_path = cas_dir / "manifest.json"
    if not meta_path.is_file():
        return None
    try:
        meta = json.loads(meta_path.read_text())
        for rel, digest in meta.get("files", []):
            p = cas_dir / rel
            if not p.is_file() or cas.sha256_file(p) != digest:
                return None
        return meta
    except Exception:
        return None


def _save_kernel_cas(cas_dir, src_plain, kernel_plain, cc_bin):
    import shlex
    ninja_bin = tc.find_ninja(repo=ROOT) or "ninja"
    cmds = subprocess.check_output([ninja_bin, "-C", kernel_plain, "-t", "commands", "sel4"], text=True).splitlines()
    line = next(s for s in cmds if " -c " in s and s.endswith("/sel4_bootinfo.c"))
    args = shlex.split(line)
    raw_incs = [a[2:] for a in args if a.startswith("-I") and ("libsel4" in a or "autoconf" in a or "gen_config" in a)]
    with __import__("tempfile").TemporaryDirectory(dir=cas_dir.parent) as tmp:
        stage = Path(tmp)
        k_stage = stage / "kernel"
        s_stage = stage / "libsel4_src"
        k_stage.mkdir()
        s_stage.mkdir()
        shutil.copy2(kernel_plain / "kernel.elf", k_stage / "kernel.elf")
        shutil.copy2(kernel_plain / "CMakeCache.txt", k_stage / "CMakeCache.txt")
        k_res = str(kernel_plain.resolve())
        s_res = str((src_plain / "libsel4").resolve())
        inc_specs = []
        for inc in raw_incs:
            inc_path = Path(inc).resolve()
            if not inc_path.is_dir():
                continue
            inc_res = str(inc_path)
            if inc_res == k_res or inc_res.startswith(k_res + "/"):
                rel = os.path.relpath(inc_res, k_res)
                inc_specs.append(["kernel", rel])
                shutil.copytree(inc_path, k_stage / rel, symlinks=True, dirs_exist_ok=True)
            elif inc_res == s_res or inc_res.startswith(s_res + "/"):
                rel = os.path.relpath(inc_res, s_res)
                inc_specs.append(["libsel4_src", rel])
                shutil.copytree(inc_path, s_stage / rel, symlinks=True, dirs_exist_ok=True)
        for extra in ("gen_config", "autoconf"):
            if (kernel_plain / extra).is_dir():
                shutil.copytree(kernel_plain / extra, k_stage / extra, symlinks=True, dirs_exist_ok=True)
        files = [[str(p.relative_to(stage)), cas.sha256_file(p)] for p in sorted(stage.rglob("*")) if p.is_file()]
        meta = {
            "kernel_sha256": cas.sha256_file(k_stage / "kernel.elf"),
            "cc": str(cc_bin),
            "inc_specs": inc_specs,
            "files": files,
        }
        (stage / "manifest.json").write_text(json.dumps(meta, indent=1) + "\n")
        if cas_dir.exists():
            shutil.rmtree(cas_dir)
        os.replace(stage, cas_dir)
        return meta


def _ensure_build_tools_on_path():
    """Ensure cmake/ninja/dtc (hermetic toolchain or Android SDK CMake fallback) are discoverable via PATH."""
    cur = os.environ.get("PATH", "")
    extra = []
    for tool in (tc.find_cmake(repo=ROOT), tc.find_ninja(repo=ROOT), tc.find_dtc(repo=ROOT)):
        # Only a folder PATH lacks: /usr/bin put first would hide the LLVM that PATH names before it,
        # and give a clang without its ld.lld and llvm-ar beside it.
        if tool and str(tool.parent) not in cur.split(os.pathsep):
            extra.append(str(tool.parent))
    if extra:
        os.environ["PATH"] = os.pathsep.join([*dict.fromkeys(extra), *([cur] if cur else [])])


def _write_compat_build_ninja(out_kernel, k_plain, clang_bin, resolved_incs):
    """Materialize minimal build.ninja for callers such as services/check_aarch64.py (`ninja -t commands sel4`)."""
    import shlex
    bootinfo = next((k_plain / "libsel4_src").glob("**/sel4_bootinfo.c"), k_plain / "libsel4_src/src/sel4_bootinfo.c")
    flags = shlex.join(resolved_incs)
    content = (
        "# Generated by VioletOS kernel64 CAS for libsel4 command introspection\n"
        "rule cc\n"
        f"  command = {shlex.quote(str(clang_bin))} {flags} -o $out -c $in\n"
        f"build sel4_bootinfo.o: cc {shlex.quote(str(bootinfo))}\n"
        "build sel4: phony sel4_bootinfo.o\n"
    )
    ninja_file = out_kernel / "build.ninja"
    if not ninja_file.is_file() or ninja_file.read_text() != content:
        ninja_file.write_text(content)


def _materialize_kernel_cas(cas_dir, meta, out, clang_bin, cas_key):
    out_kernel = out / "kernel"
    stamp = out_kernel / ".violet-cas-key"
    tools_json = out_kernel / "violet-kernel-tools.json"
    elf = out_kernel / "kernel.elf"
    k_plain = plain(out_kernel)
    resolved_incs = [
        "-I" + str((k_plain / rel) if kind == "kernel" else (k_plain / "libsel4_src" / rel))
        for kind, rel in meta["inc_specs"]
    ]
    if (
        stamp.is_file()
        and stamp.read_text() == cas_key
        and elf.is_file()
        and cas.sha256_file(elf) == meta["kernel_sha256"]
        and tools_json.is_file()
        and (out_kernel / "build.ninja").is_file()
        and all(Path(i[2:]).is_dir() for i in resolved_incs)
    ):
        existing = json.loads(tools_json.read_text())
        if existing.get("cc") == str(clang_bin) and existing.get("incs") == resolved_incs:
            _write_compat_build_ninja(out_kernel, k_plain, clang_bin, resolved_incs)
            return k_plain
    cas.apfs_clone_tree(cas_dir / "kernel", out_kernel)
    cas.apfs_clone_tree(cas_dir / "libsel4_src", out_kernel / "libsel4_src")
    k_plain = plain(out_kernel)
    resolved_incs = [
        "-I" + str((k_plain / rel) if kind == "kernel" else (k_plain / "libsel4_src" / rel))
        for kind, rel in meta["inc_specs"]
    ]
    (out_kernel / "violet-kernel-tools.json").write_text(json.dumps({"cc": str(clang_bin), "incs": resolved_incs}) + "\n")
    _write_compat_build_ninja(out_kernel, k_plain, clang_bin, resolved_incs)
    (out_kernel / ".violet-cas-key").write_text(cas_key)
    return k_plain


def build(out, target="qemu", stock=None):
    """Build into `out`; returns the CMake build directory (kernel.elf and libsel4 headers).
    `target` "moto" builds the handset kernel from the factory boot image `stock`;
    "moto-qemu" QEMU's with the handset's memory map and cores, which the handset's
    supervisor runs on in targets/moto-g-pure/test_boot.py."""
    if target not in ("qemu", "moto", "moto-qemu") or (target == "moto") != (stock is not None):
        sys.exit("kernel/sel4/aarch64: target qemu or moto-qemu, or moto with the factory boot image")
    _ensure_build_tools_on_path()
    parent = _module("violet_kernel_build", HERE.parent / "build.py")
    clang_bin = tc.find_llvm_bin("clang", repo=ROOT)
    objdump_bin = tc.find_llvm_bin("llvm-objdump", repo=ROOT)
    if not clang_bin or not objdump_bin:
        sys.exit("Install the hermetic toolchain or set ANDROID_NDK_HOME to the Android NDK 28.2.13676358 directory.")
    py = parent._kernel_python()
    manifest = load()
    errors = source_errors(manifest)
    if errors:
        sys.exit("Kernel delta check failed (kernel/sel4/aarch64/delta.json):\n  " + "\n  ".join(errors))
    cas_key, archive = _kernel_cas_key(manifest, parent, target, stock, clang_bin, py)
    cas_entry = cas.cas_dir(ROOT, "kernel64", cas_key)
    out.mkdir(parents=True, exist_ok=True)
    meta = _cas_meta_valid(cas_entry)
    if meta is not None:
        with (out / "build.lock").open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            return _materialize_kernel_cas(cas_entry, meta, out, clang_bin, cas_key)

    env = os.environ.copy()
    cmake_bin = tc.find_cmake(repo=ROOT, env=env)
    ninja_bin = tc.find_ninja(repo=ROOT, env=env)
    dtc_bin = tc.find_dtc(repo=ROOT, env=env)
    tool_dirs = [str(p.parent) for p in (py, clang_bin, cmake_bin, ninja_bin, dtc_bin) if p is not None]
    env.update(PATH=os.pathsep.join([*dict.fromkeys(tool_dirs), env.get("PATH", "")]),
               CMAKE_POLICY_VERSION_MINIMUM="3.5")
    with cas.cas_lock(cas_entry.parent / f".{cas_key}.lock"):
        meta = _cas_meta_valid(cas_entry)
        if meta is not None:
            with (out / "build.lock").open("a+") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                return _materialize_kernel_cas(cas_entry, meta, out, clang_bin, cas_key)
        with (out / "build.lock").open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            # From the pristine archive each time: a tree or objects left by an
            # older build carry that build's patches.
            src = out / "upstream"
            for stale in (src, out / "kernel"):
                if stale.exists():
                    shutil.rmtree(stale)
            parent.source(parent.KERNEL, src)
            base = handset_tree(stock) if target == "moto" else None
            prepare(src, base)
            enforce_tree(src, archive, handset_base(cas.sha256_file(stock), base) if target == "moto" else None)
            src, kernel, py = plain(src), plain(out / "kernel"), plain(py.parents[1]) / "bin" / py.name
            (out / "kernel").mkdir()
            subprocess.run([
                str(cmake_bin or "cmake"), "-GNinja", "-S", src, "-B", kernel, "-DCMAKE_TOOLCHAIN_FILE=" + str(src / "llvm.cmake"),
                "-DTRIPLE=aarch64-none-elf", "-DPYTHON3=" + str(py), "-DKernelPlatform=ellis",
                "-DKernelSel4Arch=aarch64", "-DKernelIsMCS=OFF", "-DKernelPrinting=OFF",
                "-DKernelDebugBuild=OFF", "-DKernelVerificationBuild=OFF",
                "-DKernelArmExportVCNTUser=ON", "-DKernelArmExportPTMRUser=OFF",
                "-DKernelMaxNumNodes=" + cores(target),
                "-DKernelRootCNodeSizeBits=16",
                "-DKernelArmHypervisorSupport=OFF",
                "-DVioletHandsetMemory=" + ("OFF" if target == "qemu" else "ON"),
                "-DVioletHandsetBoard=" + ("ON" if target == "moto" else "OFF")], env=env, check=True)
            enforce_configuration((kernel / "CMakeCache.txt").read_text(), archive)
            generated = ["include/sel4/" + f for f in ["shared_types_gen.h", "syscall.h", "invocation.h"]]
            generated += ["include/interfaces/sel4_client.h", "arch_include/arm/sel4/arch/invocation.h",
                          "sel4_arch_include/aarch64/sel4/sel4_arch/invocation.h",
                          "sel4_arch_include/aarch64/sel4/sel4_arch/types_gen.h"]
            subprocess.run([str(ninja_bin or "ninja"), "-C", kernel, "kernel.elf", *["libsel4/" + f for f in generated]], env=env, check=True)
            listing = subprocess.check_output([objdump_bin, "-d", kernel / "kernel.elf"], text=True)
            errors = delta.smc_errors(manifest if target == "moto" else {"smc": {"functions": []}}, listing)
            if errors:
                sys.exit("Kernel delta check failed (kernel/sel4/aarch64/delta.json):\n  " + "\n  ".join(errors))
            meta = _save_kernel_cas(cas_entry, src, kernel, clang_bin)
            return _materialize_kernel_cas(cas_entry, meta, out, clang_bin, cas_key)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--target", choices=("qemu", "moto", "moto-qemu"), default="qemu")
    parser.add_argument("--stock", type=Path, help="the XT2163DL factory boot.img (--target moto)")
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--update", action="store_true")
    parser.add_argument("--table", action="store_true")
    args = parser.parse_args()
    if args.table:
        print(delta.nearest_table(load()))
        return
    if args.update:
        manifest = load()
        for path in manifest["sources"]:
            manifest["sources"][path] = hashlib.sha256((ROOT / path).read_bytes()).hexdigest()
        MANIFEST.write_text(json.dumps(manifest, indent=2) + "\n")
    if args.check or args.update:
        errors = source_errors(load())
        if errors:
            sys.exit("Kernel delta check failed (kernel/sel4/aarch64/delta.json):\n  " + "\n  ".join(errors))
        print("kernel/sel4/aarch64/delta.json matches the repository")
        return
    out = args.out or ROOT / ("build/sel4/moto-aarch64" if args.target == "moto" else "build/sel4/qemu64")
    print(build(out.resolve(), args.target, args.stock))


if __name__ == "__main__":
    main()
