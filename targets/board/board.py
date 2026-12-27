"""Board descriptions: what is true of one machine, as data.

A board file (targets/board/<name>.json) says which CPU a board has, where its
RAM is, where the boot chain puts each image, and where each device's
registers are and which process may reach them. Code that needs a board fact
takes it from here (generated Rust constants, a C header, the emulator command
line) instead of repeating the number.

    python3 targets/board/board.py list
    python3 targets/board/board.py check                 validate every board, and compare them
                                                         with the code that still states the
                                                         same facts
    python3 targets/board/board.py rust qemu64 [-o FILE] constants for a Rust crate
    python3 targets/board/board.py c xt2163dl [-o FILE]  the same as a C header
    python3 targets/board/board.py sync                  rewrite the boards' device windows from
                                                         what the supervisor maps

README.md in this directory says what is and is not generated from these files today.
"""
import argparse
import importlib.util
import json
from pathlib import Path
import re
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
# VioletOS runs on 64-bit ARM alone. What that means for the compilers, read by
# every script that names a target (image/packages/violet_arch.py re-exports it).
ARCH = "aarch64"
CLANG_TRIPLE = "aarch64-none-elf"               # freestanding C
RUST_TARGET = "aarch64-unknown-none"            # freestanding Rust
APP_RUST_TARGET = "aarch64-unknown-hermit"      # open apps


class BoardError(ValueError):
    pass


def number(value, where):
    if isinstance(value, int) and not isinstance(value, bool):
        return value
    if isinstance(value, str) and re.fullmatch(r"0x[0-9a-fA-F]+|\d+", value):
        return int(value, 0)
    raise BoardError(f"{where}: {value!r} is not a number")


def names():
    return sorted(p.stem for p in HERE.glob("*.json"))


def load(name, directory=HERE):
    path = Path(directory) / f"{name}.json"
    if not path.is_file():
        raise BoardError(f"no board named {name} (have: {', '.join(names())})")
    board = json.loads(path.read_text())
    validate(board, name)
    return board


def spans(board):
    """Every physical range the board names, as (label, start, end)."""
    found = []
    for label, region in board["memory"].get("regions", {}).items():
        pa = number(region["pa"], f"memory.regions.{label}.pa")
        found.append((f"region {label}", pa, pa + number(region["size"], f"memory.regions.{label}.size")))
    for label, device in board.get("devices", {}).items():
        pa = number(device["pa"], f"devices.{label}.pa")
        found.append((f"device {label}", pa, pa + number(device["size"], f"devices.{label}.size")))
    return found


def validate(board, name=None):
    """Raise BoardError unless the description is complete and self-consistent."""
    for key in ("name", "title", "arch", "cpu", "cores", "kernel", "memory"):
        if key not in board:
            raise BoardError(f"board has no {key!r}")
    if name is not None and board["name"] != name:
        raise BoardError(f"{name}.json describes a board named {board['name']!r}")
    if board["arch"] != ARCH:
        raise BoardError(f"{board['name']}: {board['arch']!r} is not the architecture VioletOS runs on ({ARCH})")
    memory = board["memory"]
    ram = memory["ram"]
    ram_start = number(ram["pa"], "memory.ram.pa")
    ram_end = ram_start + number(ram["size"], "memory.ram.size")
    kernel_ram = [(number(r["pa"], "kernel_ram.pa"), number(r["size"], "kernel_ram.size")) for r in memory.get("kernel_ram", [])]
    for i, (pa, size) in enumerate(kernel_ram):
        if size <= 0 or pa % 4096 or size % 4096 or not ram_start <= pa < pa + size <= ram_end:
            raise BoardError(f"{board['name']}: kernel_ram[{i}] is not a page-aligned range inside RAM")
        if i and pa < sum(kernel_ram[i - 1]):
            raise BoardError(f"{board['name']}: kernel_ram[{i}] overlaps or precedes the one before it")
    found = spans(board)
    for label, start, end in found:
        if end <= start or start % 4096 or end % 4096:
            raise BoardError(f"{board['name']}: {label} is not a page-aligned, non-empty range")
    # Image regions and exclusive devices must not overlap each other. A
    # window handed to more than one process says so with "shared": true.
    exclusive = [s for s in found if not _shared(board, s[0])]
    for i, (label, start, end) in enumerate(exclusive):
        for other, ostart, oend in exclusive[i + 1:]:
            if start < oend and ostart < end:
                raise BoardError(f"{board['name']}: {label} overlaps {other}")
    for label, region in memory.get("regions", {}).items():
        pa = number(region["pa"], label)
        if not ram_start <= pa < pa + number(region["size"], label) <= ram_end:
            raise BoardError(f"{board['name']}: region {label} is not inside RAM")
    windows = [(label, w) for label, device in board.get("devices", {}).items() for w in device.get("windows", [])]
    windows += [("supervisor_windows", w) for w in board.get("supervisor_windows", [])]
    for label, window in windows:
        # Every window says how it may be used: read-only or read-write.
        if window.get("rights") not in ("r", "rw"):
            raise BoardError(f"{board['name']}: a window of {label} has no rights (\"r\" or \"rw\")")
        if number(window.get("frames", 1), label) < 1:
            raise BoardError(f"{board['name']}: a window of {label} maps no frames")
    for label, device in board.get("devices", {}).items():
        for window in device.get("windows", []):
            extent = number(window.get("frames", 1), label) << number(window.get("bits", 12), label)
            if number(window.get("offset", 0), label) + extent > number(device["size"], label):
                raise BoardError(f"{board['name']}: a window of device {label} is larger than the device")
            if number(window["va"], label) + number(device["size"], label) > 1 << 32:
                # Every process keeps its device windows below 4 GiB: the
                # supervisor maps them at 32-bit addresses (memory.rs map_device).
                raise BoardError(f"{board['name']}: device {label} is mapped above 4 GiB")
    return board


def _shared(board, label):
    kind, _, name = label.partition(" ")
    return kind == "device" and board["devices"][name].get("shared", False)


def constants(board):
    """[(NAME, value, comment)] for the generated sources, in a stable order."""
    rows = [("CORES", number(board["cores"], "cores"), "cores the kernel boots"),
            ("TIMER_HZ", number(board["kernel"]["timer_hz"], "kernel.timer_hz"), "generic timer frequency"),
            ("RAM_PA", number(board["memory"]["ram"]["pa"], "ram"), "start of RAM"),
            ("RAM_SIZE", number(board["memory"]["ram"]["size"], "ram"), "bytes of RAM")]
    for label, region in sorted(board["memory"].get("regions", {}).items()):
        rows.append((f"{label.upper()}_PA", number(region["pa"], label), region.get("what", label)))
        rows.append((f"{label.upper()}_SIZE", number(region["size"], label), ""))
        if "va" in region:
            rows.append((f"{label.upper()}_VA", number(region["va"], label), ""))
    for label, device in sorted(board.get("devices", {}).items()):
        rows.append((f"{label.upper()}_PA", number(device["pa"], label), device.get("what", device.get("kind", label))))
        rows.append((f"{label.upper()}_SIZE", number(device["size"], label), ""))
    return rows


def rust(board):
    lines = [f"//! Board constants for {board['name']} ({board['title']}).",
             "//! Generated by targets/board/board.py from the board description: do not edit.",
             f"pub const NAME: &str = {json.dumps(board['name'])};",
             f"pub const ARCH: &str = {json.dumps(board['arch'])};"]
    for name, value, comment in constants(board):
        lines.append(f"pub const {name}: u64 = {value:#x};" + (f" // {comment}" if comment else ""))
    return "\n".join(lines) + "\n"


def c_header(board):
    guard = "VIOLET_BOARD_" + re.sub(r"\W", "_", board["name"]).upper()
    lines = [f"// Board constants for {board['name']} ({board['title']}).",
             "// Generated by targets/board/board.py from the board description: do not edit.",
             "#pragma once", f"#define {guard} 1",
             f"#define BOARD_NAME {json.dumps(board['name'])}"]
    for name, value, comment in constants(board):
        lines.append(f"#define BOARD_{name} {value:#x}ull" + (f" // {comment}" if comment else ""))
    return "\n".join(lines) + "\n"


def emulator(board, loads=(), entry=None):
    """The emulator command line for a board that has one: `loads` is [(path, address)]."""
    spec = board.get("emulator")
    if not spec:
        raise BoardError(f"{board['name']} is not an emulated board")
    command = [spec["binary"], "-machine", spec["machine"], "-cpu", board["cpu"], "-smp", str(board["cores"]),
               "-m", spec["memory"], "-display", "none", "-serial", "stdio", "-monitor", "none"]
    for path, address in loads:
        command += ["-device", f"loader,file={str(path).replace(',', ',,')},addr={address:#x},force-raw=on"]
    if entry is not None:
        command += ["-device", f"loader,addr={entry:#x},cpu-num=0"]
    return command


# ---- The device windows the supervisor maps --------------------------------

# The boards described here whose supervisor is checked, with every option an image of them can have
# that adds a window: the names system/supervisor/build.py gives rustc.
OPTIONS = {"qemu64": (), "xt2163dl": ("display_overlay", "developer_key")}


def _supervisor():
    spec = importlib.util.spec_from_file_location("violet_supervisor_build", REPO / "system/supervisor/build.py")
    loaded = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(loaded)
    return loaded


def supervisor_record(name, tree=REPO):
    """What the board's supervisor does when it starts, found by running it on this machine."""
    return _supervisor().record(name, OPTIONS[name], tree=tree)


def supervisor_windows(record):
    """The device windows of a record: {"owner", "pa", "va", "bits", "frames", "rights"}.

    Every mapping of a place in the address space, in any process, is in one: `frames` frames of
    2^bits bytes that follow each other both there and in the process, with the same rights ("r" or
    "rw"). `owner` is the process, "supervisor" for the supervisor itself, "everyone" for all the
    others at once. Memory the kernel hands out, which is nowhere in particular, is no window."""
    names = _supervisor().components()
    owners = {t["vspace"]: names[t["fault_badge"] - 16].lower() if t["fault_badge"] else "supervisor" for t in record["threads"]}
    processes = {space for space, owner in owners.items() if owner != "supervisor"}
    maps, holders = [], {}
    for space, va, number_, rights, _ in sorted(record["maps"]):
        frame = record["objects"][str(number_)]
        if frame["device"]:
            maps.append((space, va, frame, rights))
            holders.setdefault((frame["pa"], va, rights), set()).add(space)
    found, everyone = [], set()
    for space, va, frame, rights in maps:
        owner = owners[space]
        if holders[page := (frame["pa"], va, rights)] == processes:
            if page in everyone:
                continue
            everyone.add(page)
            owner = "everyone"
        window = {"owner": owner, "pa": frame["pa"], "va": va, "bits": frame["bits"], "frames": 1, "rights": "rw" if rights & 1 else "r"}
        if found:
            last = found[-1]
            size = last["frames"] << last["bits"]
            if window | {"pa": last["pa"] + size, "va": last["va"] + size} == window and all(window[k] == last[k] for k in ("owner", "bits", "rights")):
                last["frames"] += 1
                continue
        found.append(window)
    return found


def window_key(window):
    return (window["pa"], window["owner"], window["va"], window["bits"], window.get("frames", 1), window["rights"])


def described_windows(board):
    rows = []
    for device in board.get("devices", {}).values():
        for window in device.get("windows", []):
            rows.append({"owner": window["owner"], "pa": number(device["pa"], "pa") + number(window.get("offset", 0), "offset"),
                         "va": number(window["va"], "va"), "bits": number(window.get("bits", 12), "bits"),
                         "frames": number(window.get("frames", 1), "frames"), "rights": window["rights"]})
    for window in board.get("supervisor_windows", []):
        rows.append({"owner": window["owner"], "pa": number(window["pa"], "pa"), "va": number(window["va"], "va"),
                     "bits": number(window.get("bits", 12), "bits"), "frames": number(window.get("frames", 1), "frames"),
                     "rights": window["rights"]})
    return rows


def _region(board, name, key):
    return number(board["memory"]["regions"][name][key], name)


# Board facts that code outside this directory still states for itself:
# (boards, what, file, pattern with one group per value, the values the board file gives).
FACTS = [
    (("xt2163dl",), "the kernel's region", "targets/moto-g-pure/build64.py", r"KERNEL_PA = (0x[0-9a-f]+)\nKERNEL_REGION = (0x[0-9a-f]+)",
     lambda b: [_region(b, "kernel", "pa"), _region(b, "kernel", "size")]),
    (("xt2163dl",), "the kernel's staging copy", "targets/moto-g-pure/build64.py", r"KERNEL_STAGE = (0x[0-9a-f]+)",
     lambda b: [_region(b, "kernel_stage", "pa")]),
    (("xt2163dl",), "the loader's last stage", "targets/moto-g-pure/build64.py", r"TRAMPOLINE = (0x[0-9a-f]+)",
     lambda b: [_region(b, "trampoline", "pa")]),
    (("xt2163dl",), "the root task's window", "targets/moto-g-pure/build64.py", r"ROOT_PA = (0x[0-9a-f]+) .*\nROOT_BYTES = (0x[0-9a-f]+)",
     lambda b: [_region(b, "root", "pa"), _region(b, "root", "size")]),
    (("xt2163dl",), "the framebuffer", "targets/moto-g-pure/memory.rs", r"FRAMEBUFFER: Range = Range\((0x[0-9a-f_]+), (0x[0-9a-f_]+)\)",
     lambda b: [_region(b, "framebuffer", "pa"), _region(b, "framebuffer", "size")]),
    (("qemu64",), "the framebuffer", "tools/run.py", r"offset = \((0x[0-9a-f_]+) - 0x4000_0000\)",
     lambda b: [_region(b, "framebuffer", "pa")]),
    (("xt2163dl",), "the open apps' memory", "targets/moto-g-pure/memory.rs", r"OPEN: Range = Range\((0x[0-9a-f_]+), (0x[0-9a-f_]+)\)",
     lambda b: [_region(b, "open_apps", "pa"), _region(b, "open_apps", "size")]),
    (("xt2163dl",), "the camera's frame memory", "targets/moto-g-pure/memory.rs", r"CAMERA: Range = Range\((0x[0-9a-f_]+), (0x[0-9a-f_]+)\)",
     lambda b: [_region(b, "camera", "pa"), _region(b, "camera", "size")]),
    (("xt2163dl",), "Storage's DMA window", "targets/moto-g-pure/memory.rs", r"STORAGE: Range = Range\((0x[0-9a-f_]+), (0x[0-9a-f_]+)\)",
     lambda b: [_region(b, "storage_dma", "pa"), _region(b, "storage_dma", "size")]),
    (("xt2163dl",), "the factory boot image", "targets/moto-g-pure/build64.py", r'STOCK_SHA256 = "([0-9a-f]{64})"',
     lambda b: [b["boot"]["factory_boot_sha256"]]),
    (("xt2163dl",), "the timer frequency", "kernel/sel4/aarch64/config.cmake",
     r"if\(VioletHandsetBoard\)\n        declare_default_headers\(TIMER_FREQUENCY (\d+)",
     lambda b: [number(b["kernel"]["timer_hz"], "timer")]),
    (("qemu64",), "the timer frequency", "kernel/sel4/aarch64/config.cmake", r"else\(\)\n        declare_default_headers\(TIMER_FREQUENCY (\d+)",
     lambda b: [number(b["kernel"]["timer_hz"], "timer")]),
    (("qemu64",), "the file system image's address", "tools/run.py", r"addr=(0x4a000000),force-raw",
     lambda b: [_region(b, "initfs", "pa")]),
]
# The device tree that gives each board's kernel its RAM (kernel/sel4/aarch64/config.cmake).
KERNEL_RAM = {"qemu64": "platform/sel4/board/qemu64-memory.dts", "xt2163dl": "platform/sel4/board/moto64-memory.dts"}


def fact_errors(board, repo=REPO):
    """Board facts repeated in code that no longer agree with the board file."""
    errors = []
    for boards, what, file, pattern, expected in FACTS:
        if board["name"] not in boards:
            continue
        path = Path(repo) / file
        match = re.search(pattern, path.read_text()) if path.is_file() else None
        if not match:
            errors.append(f"{board['name']}: {file} no longer states {what} where the board check expects it")
            continue
        found = [g if re.fullmatch(r"[0-9a-f]{64}", g) else int(g, 0) for g in match.groups()]
        if found != expected(board):
            show = lambda values: ", ".join(v if isinstance(v, str) else hex(v) for v in values)
            errors.append(f"{board['name']}: {what} is {show(found)} in {file}, {show(expected(board))} in the board file")
    tree = KERNEL_RAM.get(board["name"])
    if tree:
        cells = [int(c, 16) for c in re.findall(r"0x[0-9a-f]+", (Path(repo) / tree).read_text().split("reg = <", 1)[1].split(">", 1)[0])]
        kernel_ram = [(cells[i + 1], cells[i + 3]) for i in range(0, len(cells), 4)]
        described = [(number(r["pa"], "pa"), number(r["size"], "size")) for r in board["memory"].get("kernel_ram", [])]
        if kernel_ram != described:
            errors.append(f"{board['name']}: kernel_ram differs from {tree}")
    return errors


def drift(board, record=None):
    """Differences between a board's description and the code that still states the same facts:
    the supervisor, and unless its record is given, what fact_errors() looks at."""
    errors = fact_errors(board) if record is None else []
    if board["name"] not in OPTIONS:
        return errors
    code = supervisor_windows(record or supervisor_record(board["name"]))
    have = sorted(set(map(window_key, described_windows(board))))
    want = sorted(set(map(window_key, code)))
    for pa, owner, va, bits, frames, rights in sorted(set(want) - set(have)):
        errors.append(f"{board['name']}: the supervisor maps {pa:#x} for {owner} at {va:#x} ({frames} x {bits} bits, {rights}); "
                      "the board file does not say so")
    for pa, owner, va, bits, frames, rights in sorted(set(have) - set(want)):
        errors.append(f"{board['name']}: the board file gives {owner} {pa:#x} at {va:#x} ({frames} x {bits} bits, {rights}); "
                      "the supervisor does not map it")
    return errors


def sync(name):
    """Rewrite a board's `supervisor_windows` from what the supervisor maps. Named devices are kept."""
    path = HERE / f"{name}.json"
    board = json.loads(path.read_text())
    code = set(map(window_key, supervisor_windows(supervisor_record(name))))
    named = set()
    for device in board.get("devices", {}).values():
        for window in device.get("windows", []):
            place = (number(device["pa"], "pa") + number(window.get("offset", 0), "offset"), window["owner"], number(window["va"], "va"))
            # A named window takes its extent and rights from the code when the code maps it.
            for key in [key for key in code if key[:3] == place]:
                window["frames"], window["rights"] = key[4:]
                if key[3] != 12 or "bits" in window:
                    window["bits"] = key[3]
                named.add(key)
    rest = sorted(code - named)
    board["supervisor_windows"] = [{"owner": owner, "pa": f"{pa:#010x}", "va": f"{va:#010x}", "bits": bits, "frames": frames, "rights": rights}
                                   for pa, owner, va, bits, frames, rights in rest]
    path.write_text(json.dumps(board, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["list", "check", "rust", "c", "sync"])
    parser.add_argument("board", nargs="?")
    parser.add_argument("-o", "--output", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "list":
            for name in names():
                board = load(name)
                print(f"{name:10} {board['title']}")
            return
        if args.command == "check":
            errors = []
            for name in names():
                errors += drift(load(name))
            if errors:
                sys.exit("Board descriptions disagree with the code (python3 targets/board/board.py sync):\n  " + "\n  ".join(errors))
            print(f"{len(names())} board descriptions are valid and match the code")
            return
        if args.command == "sync":
            for name in [args.board] if args.board else OPTIONS:
                sync(name)
            return
        if not args.board:
            parser.error("name a board")
        text = (rust if args.command == "rust" else c_header)(load(args.board))
        if args.output:
            args.output.write_text(text)
        else:
            sys.stdout.write(text)
    except BoardError as error:
        sys.exit(f"board: {error}")


if __name__ == "__main__":
    main()
