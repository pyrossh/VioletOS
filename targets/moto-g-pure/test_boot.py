"""Run the Moto G Pure's supervisor through launcher start on QEMU.

The loader (loader64.S, loader.rs) is relinked around a QEMU kernel with the
handset's memory map and cores (QEMU's interrupt controller and timer, the
Wi-Fi extension's failing stubs); the supervisor, catalog and the open apps'
image are the handset build's (targets/moto-g-pure/build64.py, make moto). QEMU starts the CPU at EL2
with the image away from its link address, as the handset's LK may: the loader
moves itself, drops to EL1 and enters the kernel. Checks the level it was
entered at, the four supervisor stages, Home presented and Radio's memory IPC
through the kernel extension. Peripheral responses need the phone.
"""
from pathlib import Path
from tempfile import TemporaryDirectory
import argparse
import importlib.util
import json
import os
import selectors
import struct
import subprocess
import sys
import time

repo = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(repo / "tools"), str(repo / "image/packages"), str(repo / "platform/sel4")]
from run import finish
from package_format import HANDSET_LIMIT, HEADER, code_word, pack, unpack
import sel4_numbers
import sign

moto = repo / "build/sel4/moto-aarch64"
CATALOG_PA = 0x43c00000  # supervisor.rs INSTALLED_PA: the installed catalog, then the Diagnostics trial's scratch
TRIAL_PA = CATALOG_PA + HANDSET_LIMIT
BRANCH_TO_SELF = 0x14000000
UNDEFINED = 0x00000000

parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
parser.add_argument("--radio-package", type=Path, help="exercise an independently built Radio VPK against the same kernel")
parser.add_argument("--diagnostics-trial", choices=("fault", "timeout", "confirm"),
                    help="start at the post-activation boundary with a test Diagnostics candidate")
args = parser.parse_args()


def module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    loaded = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(loaded)
    return loaded


if not (moto / "loader.json").is_file():
    raise SystemExit(f"{moto / 'loader.json'} is missing: make moto")
build64 = module("violet_build64", repo / "targets/moto-g-pure/build64.py")
saved = json.loads((moto / "loader.json").read_text())
cc = Path(saved["cc"])


def run(*command, cwd):
    subprocess.run([str(c) for c in command], cwd=cwd, check=True)


# Name to address; where files share a static's name, the first (the supervisor is linked first).
symbols = {name: int(address, 16) for address, _, name in
           (line.split() for line in reversed(subprocess.check_output(
               [cc.with_name("llvm-nm"), "--defined-only", "--no-sort", moto / "root.elf"], text=True).splitlines()))}


def offset(name):
    """Where a variable of the supervisor is in root.bin, which is linked at 0x100000."""
    return symbols[name] - 0x100000


def edited(blob, code=None, first=None):
    """A package with other code, or with another first instruction, made valid again:
    its checksum, and its signature by this build's developer key (the supervisor
    runs nothing a pinned key did not sign). It keeps its length."""
    blob = bytearray(blob)
    size, = struct.unpack_from("<I", blob, 16)  # header[24] | image[size] | signature trailer[80]
    if code is not None:
        assert len(code) % 4096 == 0 and len(code) < size, "the test's code does not fit this package"
        struct.pack_into("<I", blob, 12, code_word(len(code)))
        blob[HEADER:HEADER + size] = code.ljust(size, b"\0")
    if first is not None:
        struct.pack_into("<I", blob, HEADER, first)
    signer = sign.config(repo, "moto")
    target, pinned = sign.load_keys(moto / "package-keys.json")
    assert target == "moto" and pinned.get(signer.key_id) == signer.keys[signer.key_id], \
        f"{moto} was not built with this developer key: run make moto again"
    return bytes(sign.resign(bytes(blob), signer))


def confirming_code(out):
    """services/usb-diagnostics/tests/confirmation.rs, linked as a package's code."""
    packages = moto / "packages"
    rustc = module("violet_stack64", repo / "targets/qemu64/stack.py").find_rustc("aarch64-unknown-none")
    run(*sel4_numbers.glue(rustc, repo / "services/usb-diagnostics/tests/confirmation.rs", "confirm.o", "confirm.d"), cwd=out)
    run(cc.with_name("ld.lld"), "--gc-sections", "-z", "max-page-size=4096", "-T", packages / "component.ld",
        packages / "transport.o", "confirm.o", packages / "strings.o", "-o", "confirm.elf", cwd=out)
    run(cc.with_name("llvm-objcopy"), "-O", "binary", "-j", ".text", "confirm.elf", "confirm.bin", cwd=out)
    return (out / "confirm.bin").read_bytes()


def changed(out):
    """The supervisor's image this run starts, or None for the build's own; and the
    Diagnostics candidate staged beside it, or None."""
    if not (args.radio_package or args.diagnostics_trial):
        return None, None
    root = bytearray((moto / "root.bin").read_bytes())
    catalog = (moto / "catalog.bin").read_bytes()
    if len(catalog) > HANDSET_LIMIT:
        raise SystemExit("These trials install a package, and this image's packages are too large together for that "
                         "(README.md, \"Building an image that fits\"): VIOLET_NO_BLUETOOTH=1 VIOLET_OPEN_OPT=z make moto")
    packages = unpack(catalog, HANDSET_LIMIT)
    trial = None
    if args.radio_package:
        packages[7] = args.radio_package.read_bytes()
    if args.diagnostics_trial == "confirm":
        code = confirming_code(out)
        trial = edited(packages[21], code=code)
        packages[6] = edited(packages[6], code=code)  # Storage, which commits the catalog
    elif args.diagnostics_trial:
        trial = edited(packages[21], first=UNDEFINED if args.diagnostics_trial == "fault" else BRANCH_TO_SELF)
    candidate = pack(packages.values(), limit=HANDSET_LIMIT)
    if len(candidate) != len(catalog):
        raise ValueError("Fixture substitution requires an equal-sized catalog")
    assert root.count(catalog) == 1
    at = root.index(catalog)
    root[at:at + len(catalog)] = candidate
    if trial:
        # Seed exactly the volatile state the supervisor sets after signature verification,
        # in a disposable copy of the linked first task, never the handset image.
        if args.diagnostics_trial == "timeout":
            assert struct.unpack_from("<I", root, offset("usb_trial_timeout_ms"))[0] == 45000
            struct.pack_into("<I", root, offset("usb_trial_timeout_ms"), 5)
        struct.pack_into("<I", root, offset("usb_trial_bytes"), len(trial))
    return bytes(root), trial


with TemporaryDirectory() as tmp:
    out = Path(tmp)
    # The handset's supervisor and packages are built against its kernel's
    # configuration and memory map, so they run on a QEMU kernel with the
    # handset's memory and as many cores as the image (seL4's object sizes and
    # SMP calls differ with them), built here once.
    cores = int(next((d.split("=")[1] for d in saved["defines"] if d.startswith("-DVIOLET_CORES=")), "1"))
    os.environ["VIOLET_CORES"] = str(cores)
    kbuild = module("violet_kernel64", repo / "kernel/sel4/aarch64/build.py")
    kernel = kbuild.build(repo / "build/sel4/moto-qemu", target="moto-qemu") / "kernel.elf"
    # The build's files, with this run's supervisor in place of its own: the
    # loader is linked, and its verified-boot manifest signed, for that one.
    root, trial = changed(out)
    build = moto
    if root:
        build = out / "build"
        build.mkdir()
        for file in moto.iterdir():
            if file.name != "root.bin":
                (build / file.name).symlink_to(file)
        (build / "root.bin").write_bytes(root)
    build64.link_loader(build, out, kernel, cores=cores)
    # The handset's firmware routes every core's private interrupts (the
    # virtual timer's PPI, the SGIs the kernel's cores signal each other
    # with) to nonsecure Group 1, as it powers the core on; QEMU's does
    # not: each core's redistributor (128 KiB apart) is set here. Then x0
    # is the device tree, as LK passes it.
    groups = "".join(f"  ldr x9, ={0x080b0080 + n * 0x20000:#x}\n  str w10, [x9]\n" for n in range(cores))
    (out / "entry.S").write_text(".text\n.global _start\n_start:\n  mov w10, #0xffffffff\n" + groups +
                                 "  dsb sy\n  ldr x0, =0x47880000\n  ldr x9, =0x45000000\n  br x9\n.ltorg\n")
    run(cc, "--target=aarch64-none-elf", "-c", "entry.S", "-o", "entry.o", cwd=out)
    run(cc.with_name("llvm-objcopy"), "-O", "binary", "-j", ".text", "entry.o", "entry.bin", cwd=out)
    # The handset's bootloader hands the loader the boot image's ramdisk (the
    # open apps' file system image) with its start and end; without the end
    # the loader stages nothing and the Open Runtime, and so Home, cannot start.
    dts = (repo / "platform/sel4/board/qemu.dts").read_text()
    start = "linux,initrd-start = <0x51b00000>;"
    assert dts.count(start) == 1
    end = 0x51b00000 + (moto / "initfs.cpio").stat().st_size
    (out / "handoff.dts").write_text(dts.replace(start, start + f" linux,initrd-end = <{end:#x}>;"))
    run("dtc", "-q", "-I", "dts", "-O", "dtb", "-o", "handoff.dtb", "handoff.dts", cwd=out)
    cmd = ["qemu-system-aarch64", "-machine", "virt,gic-version=3,virtualization=on", "-cpu", "cortex-a53", "-m", "3G", "-smp", str(cores),
           "-accel", "tcg", "-display", "none", "-serial", "none", "-monitor", "none", "-no-reboot",
           "-device", f"loader,file={out}/Image,addr=0x45000000,force-raw=on",
           "-device", f"loader,file={out}/handoff.dtb,addr=0x47880000,force-raw=on",
           "-device", f"loader,file={moto}/initfs.cpio,addr=0x51b00000,force-raw=on",
           "-device", f"loader,file={out}/entry.bin,addr=0x44000000,force-raw=on,cpu-num=0", "-qmp", "stdio"]
    if trial:
        (out / "trial.vpk").write_bytes(trial)
        cmd += ["-device", f"loader,file={out}/trial.vpk,addr={TRIAL_PA:#x},force-raw=on"]
    guest = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    try:
        def receive():
            with selectors.DefaultSelector() as sel:
                sel.register(guest.stdout, selectors.EVENT_READ)
                if not sel.select(5):
                    raise TimeoutError("QEMU monitor timed out")
            return json.loads(guest.stdout.readline())

        def command(op, arguments):
            guest.stdin.write(json.dumps({"execute": op, "arguments": arguments}) + "\n")
            guest.stdin.flush()
            while True:
                msg = receive()
                if "return" in msg:
                    return msg["return"]
                if "error" in msg:
                    raise RuntimeError(msg)

        def monitor(line):
            return command("human-monitor-command", {"command-line": line})

        def word(address):
            return int(monitor(f"xp /1wx {address:#x}").strip().rsplit(None, 1)[1], 16)

        def variable(name, at=0):
            return word(build64.ROOT_PA + offset(name) + 4 * at)

        def generation():
            return variable("handset_report", 2)

        def wait(what, test, seconds=20):
            deadline = time.monotonic() + seconds
            while not test():
                if time.monotonic() >= deadline:
                    raise RuntimeError(f"Moto boot: {what() if callable(what) else what}")
                time.sleep(.05)

        assert "QMP" in receive()
        command("qmp_capabilities", {})
        try:
            wait("the supervisor's four stages", lambda: variable("boot_stages") == 15)
        except RuntimeError:
            # How far each core got (loader64.S SMP notes: CPU_ON answers, then "UP", then steps).
            for name, block in (("CPU_ON", 0x000), ("up", 0x040), ("step", 0x060)):
                print(f"{name}: " + " ".join(f"{word(0x43fffc00 + block + 4 * n):#x}" for n in range(cores)), file=sys.stderr)
            raise
        el = word(0x43ffffd0)
        assert el == 0x454c0002, f"loader entry level word {el:#x}, not EL2"
        # Every secondary core (the SMP notes at 0x43fffc00, loader64.S): PSCI
        # CPU_ON answered 0 and it reached EL1 ("UP") through the loader's entry.
        for n in range(1, cores):
            assert word(0x43fffc00 + 4 * n) == 0, f"core {n}: CPU_ON answered {word(0x43fffc00 + 4 * n):#x}"
            assert word(0x43fffc40 + 4 * n) == 0x5055, f"core {n} did not reach EL1 through the loader's secondary entry"
        # This guest has no Moto eMMC or touch controller. Check the first
        # displayed Home frame itself, past the supervisor's start marker.
        if args.diagnostics_trial != "confirm":
            # (The battery in the band at the top, Display's; a tile and the paper
            # between the tiles, Home's.)
            for x, y, color in [(630, 32, 0xff919191), (480, 220, 0xfff0f0f0), (360, 800, 0xffffffff)]:
                wait(lambda: f"Home at ({x}, {y}): {word(0x79450000 + 4 * (720 * y + x)):#x}, not {color:#x}",
                     lambda: word(0x79450000 + 4 * (720 * y + x)) == color, 120)
            # The Moto Radio performs a read-only IPC at startup. Require a
            # completed kernel capability call, even when firmware reads fail.
            wait(lambda: f"Radio's Wi-Fi memory IPC: policy {variable('wifi_memory_policy'):#x}",
                 lambda: variable("wifi_memory_checks") > 0)
        if trial:
            # A confirmed trial ends when the process manager has the whole
            # pool mapped: hundreds of thousands of pages to take back, each
            # with an interrupt to every core. That is most of a minute here.
            wait(lambda: "the USB trial did not finish: " + f"generation={generation()}, " + ", ".join(
                    f"{name}={variable(name)}" for name in ("usb_trial_bytes", "volume_bank", "boot_stages")),
                 lambda: generation() >= 2 and variable("boot_stages") == 15, 180)
            assert variable("usb_trial_generation") == 1, "candidate was never selected"
            assert variable("usb_trial_bytes") == 0
            if args.diagnostics_trial == "confirm":
                assert variable("volume_bank") == 1 and variable("handset_report", 3) == 3
                active = out / "active-catalog.bin"
                monitor(f'pmemsave {CATALOG_PA:#x} {(moto / "catalog.bin").stat().st_size} "{active}"')
                assert unpack(active.read_bytes(), HANDSET_LIMIT)[21] == trial
                print("Supervisor confirmed Diagnostics and loaded the replacement from the committed catalog.")
            else:
                reason = variable("usb_last_failure") & 0xff
                assert reason == {"fault": 1, "timeout": 2}[args.diagnostics_trial], reason
                assert variable("volume_bank") == 0
                print(f"Supervisor abandoned the {args.diagnostics_trial} candidate and restarted from the factory catalog.")
        assert variable("check_failed") == 0, f"a supervisor check failed at line {variable('check_failed')}"
        print(f"Moto loader entered at EL2, started {cores} core{'s' if cores > 1 else ''}, dropped to EL1 and started seL4; "
              "the supervisor wired every process"
              + ("." if args.diagnostics_trial == "confirm" else
                 " and the Open Runtime presented Home on the 720-pixel scanout with the handset's peripherals absent; "
                 "Radio's memory IPC reached the kernel extension."))
    finally:
        finish(guest)
