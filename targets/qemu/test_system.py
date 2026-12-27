"""The QEMU end-to-end test of the local loop (`make test-system`, not in CI).

Everything else that waves 1 and 2 checked in QEMU is a host integration test
now (tests/integration, seconds; docs/test-map.md lists where each assertion
went). What is here needs the real kernel, the real MMU or the boot path.

Verified boot first (targets/qemu64/verify.c), four short boots to the entry
stub's line: the image starts; a changed kernel byte, a changed root task byte
and a rollback floor above its version are refused.

Boot 1, from slot A of a model A/B bootloader (tools/ota_boot.py):
  - the layers the system reaches, in order (LAYERS below);
  - a 64-bit program's signals, posix_spawn, fault endpoint and network bridge
    (targets/qemu64/test-apps/abi64) and a C program's fork and 47-bit layout
    (c64, two launches);
  - the Linux ABI (targets/qemu/abi-test-apps): signal frames and register
    state on delivery, SA_RESTART, timers, fork through the fork gate, execve,
    posix_spawn, wait statuses, a dynamically linked program run by musl's
    loader, Rust std and Go;
  - a native app's threads, files, clocks, heap and sockets (abi-test-apps/nativestd),
    which makes no Linux call;
  - W^X on real page tables (targets/qemu/wx-test-apps/wxprobe, seven
    launches): a write to code and to a constant, running the stack and the
    heap, reading PROT_NONE memory and writing memory made read-only after
    it was mapped each end the app with status 139 and the kind of access
    in the log; the program, stack, heap, mmap area and AT_RANDOM move between
    launches;
  - the capability policy through the real system call dispatch
    (targets/qemu/policy-test-apps): the probe's own run of every check;
  - an app's frames reach the screen only through Display, whose band stays;
  - an older signed release and a signed manifest sent with another image
    refused by the supervisor's own check (verify.rs ota_verify), then a
    signed full-system update fetched over HTTPS by Settings and staged in
    slot B;
  - a passcode set on Display's pad; the power key locks, the lock screen
    keeps every touch from the apps, a wrong passcode is refused and the
    right one unlocks.
After it the raw disk must hold neither the marker abi64 wrote to /data nor
the file's name, /data's volume header must name the cipher with the key block
after it (encryption at rest), and the key block's sectors 2 and 3 must both
hold the integrity record of /data's metadata, written again since the first
mount.

Boot 2, from slot B as a trial: the phone is locked from the start (the
passcode is in Storage's key block) with /data closed and no app running, taps
where Home's icons are open nothing, a wrong passcode is counted and the right
one opens /data and starts Home; the system comes up healthy and the
supervisor has Storage mark the slot successful, read here from the disk.

The image must be the one `make test-system` builds: VIOLET_SYSTEM_VERSION=2,
VIOLET_UPDATE_URL=https://updates.violet.test/latest.vota, the test CA of
`--prepare` as VIOLET_UPDATE_TEST_ROOT, VIOLET_OPEN_LDSO=1 and the three test
app folders in VIOLET_OPEN_EXTRA_APPS. A program whose toolchain was missing
when the image was built is reported as skipped.
"""
from concurrent.futures import ThreadPoolExecutor
from functools import partial
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory
import json
import os
import selectors
import socket
import ssl
import subprocess
import sys
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))
sys.path.insert(0, str(ROOT / "image/packages"))
sys.path.insert(0, str(ROOT / "targets/qemu"))
import home_grid  # noqa: E402
import ota_boot  # noqa: E402
import ota_bundle  # noqa: E402
import run  # noqa: E402
import sign  # noqa: E402

STATE = ROOT / "build/tests/ota/qemu-tls"
HOST = "updates.violet.test"
SYSTEM_VERSION = 2

# What the first boot reaches, in the order the system comes up: the
# supervisor creates the services, Storage serves /data through the file
# bridge (component 29, which faults once on purpose and is started again
# alone), the Open Runtime unpacks /apps and draws on the 720 x 1600 screen,
# and Home, a 64-bit program the Open Runtime loads and serves through its one
# dispatcher (runtime/arch/enter64.rs), shows.
# Writes a second the disk takes. Apps' writes are with Storage as they are made, so
# an fsync has only its commit to wait for: a few milliseconds on a Mac's disk, too
# short for abi64 to tell whether other calls waited for it. It is slow only until abi64
# has ended: at this rate the update alone would take minutes to store.
DISK_WRITES = 200
LAYERS = [
    ("the process manager (component 27) holds the apps' memory", "[open] memory: the process manager holds the pool"),
    ("the network bridge (component 28) answers the Open Runtime", "[open] net: the network bridge (component 28) answers (online 3)"),
    ("a fault in the network bridge restarts it alone: the request it served gets EIO, the next is answered",
     "[open] net: a fault in the network bridge (probe) restarted it alone: the request got -5, then online 3"),
    # That the Open Runtime maps no HCI page is read from the sources (tests/integration scenarios/btservice.rs), not probed here.
    ("the Bluetooth service (component 23) answers the Open Runtime",
     "[open] bluetooth: the Bluetooth service (component 23) answers (controller off)"),
    ("a fault in the Bluetooth service restarts it alone: the request it served gets EIO, the next is answered",
     "[open] bluetooth: a fault in the Bluetooth service (probe) restarted it alone: the request got -5, then answered"),
    ("Storage serves /data to the Open Runtime", "[open] /data: "),
    ("/data's metadata gets its integrity record (services/storage/violetfs/seal.rs)", "[open] /data: integrity record made"),
    ("the file bridge (component 29) answers the Open Runtime, and Runtime refuses it Storage's lane and private files",
     "[open] files: the file bridge (component 29) answers (start 1); Runtime refuses this process Storage's lane (1) and files (1)"),
    ("a fault in the file bridge restarts it alone: the request it served gets EIO, /data is read into it again",
     "[open] files: a fault in the file bridge (probe) restarted it alone: the request got -5, then 1 restart, /data kept true"),
    ("the Open Runtime reads the installed apps", "[open] installed apps: "),
    ("the policy reads the app manifests", "[open] policy: "),
    ("the Open Runtime unpacks /apps", "[open] ready: "),
    ("SMP: the kernel was built for four cores and started them (its boot core waits for every one)", "[open] scheduling: static priorities, 4 cores online"),
    ("the Open Runtime starts Home", "[open] started /apps/home as pid "),
    ("Home is ready", "home: ready"),
    ("Home shows", "home: shown"),
]

# What each test program must print ("re:" lines are regular expressions).
CHECKS = {
    # targets/qemu64/test-apps/abi64: signal handlers through the signal gate
    # (a fault's handler returning to the faulting write, the SIMD registers
    # intact), siginfo, posix_spawn, and that an app cannot read or program
    # the supervisor's timer (the EL0 physical timer,
    # kernel/sel4/aarch64/ellis-timer.patch) while a sleep still ends on time.
    # On the four cores: a thread spinning in user code takes its signal, fork
    # while another thread writes copies one instant, and another app's fsync
    # with Storage does not hold this app's calls (Wait::Sync). Its fault
    # endpoint takes no receive, and a forged message there closes the app.
    "abi64": [
        "abi64: usr1 handler ran 2",
        "abi64: siginfo signo 12 code -6",
        "abi64: fault at page+0x8, then wrote 0x5eed, fp 3",
        "abi64: child exit Some(7)",
        'abi64: child said "from the child"',
        "abi64: physical timer refused 3 of 3, read 0x5a",
        "abi64: a 100 ms sleep took 100 to 1000 ms true",
        "abi64: missing program refused true",
        "abi64: /data marker kept true read back true",
        "abi64: short writes and open readers passed",
        "abi64: a thread spinning in user code took its signal true",
        "abi64: a signal ended a 3 s sleep with the time left true",
        "abi64: a blocked read ran the handler and went on waiting true",
        "abi64: fork while another thread writes: 5 of 5 children saw one instant",
        r"re:abi64: another app's fsync took \d+ ms, this app's slowest call \d+ ms meanwhile: answered beside it true",
        "abi64: fault endpoint receive refused true",
        r"re:abi64 \(pid \d+\): fault 1 at pc",
        "abi64: a forged message for a waiting thread closed the app true",
        "abi64: a TCP echo through the network bridge true",
        "a message of its own on its fault endpoint, as a thread waiting in a call: closed",
        "abi64 done",
        r"re:abi64 \(pid \d+\) exited with status 0",
    ],
    # targets/qemu64/test-apps/c64: fork without CLONE_VM (the child's writes
    # stay its own, its exit status comes back, d9 survives through the fork
    # gate) and vma::Layout (every part above 4 GiB, a 64 GiB reservation, a
    # fixed mapping far above 4 GiB copied from by a call while its low 32
    # bits are EFAULT, W^X).
    "c64": [
        "c64: fork 1 child exit 27, parent kept 1 10 3, fp 1",
        "c64: above 4 GiB 1",
        "c64: reserve 64 GiB 1",
        "c64: fixed 1 copy 4 'high', low word -1 errno 14",
        "c64: wx refused 1 1",
        "c64 done",
        r"re:c64 \(pid \d+\) exited with status 0",
    ],
    "nativestd": [
        "nativestd: hermit /apps/nativestd HOME=/data",
        *(f"nativestd: {what}: ok" for what in (
            "four threads, a lock and a condition variable", "thread-local variables of 200 threads, one after another",
            "40 threads at once", "50 threads nobody joins, and a channel", "a wait that times out",
            "a folder made twice", "a file written, added to and read", "a file from its end", "a folder listed",
            "a file that is gone", "another app's files", "asleep for 50 ms", "the time of day",
            "four threads on one heap", "8 MiB taken and given back 200 times", "a list that grows",
            "a connection to itself", "both ends' addresses", "a listener that does not wait", "a port nobody listens on",
            "a datagram", "a read that times out", "a host by its name, and back")),
        r"re:nativestd \(pid \d+\) exited with status 7",
    ],
    "csig": [
        "csig: usr1 2 info 1 altstack 1",
        "csig: blocked 2 pending 1 unblocked 3",
        "csig: SIGSEGV at 0x10 code 1",
        "csig: write to a constant code 2",
        "csig: SIGILL 1",
        "csig: spinner interrupted 1 fp kept",
        "csig: flags and x16/x17 under 2000 signals kept",
        "csig: SA_RESTART read 1, without -1 EINTR",
        "csig: alarm 1",
        "csig: interval timer 1 reads back 1",
        "csig: posix timer 1 value kept",
        "csig: sigqueue code -1 value kept",
        "csig: sigtimedwait 10 then -1 EAGAIN",
        "csig done",
        r"re:csig \(pid \d+\) exited with status 0",
    ],
    "cproc": [
        "cproc: fork 1 exit 22, parent kept 1 10",
        "abichild: exec ok, parent 1",
        "cproc: fork+exec status 7",
        "cproc: spawn 0 said 'env spawned cloexec closed' status 3",
        "cproc: missing program ENOENT",
        "cproc: execveat and waitid 0 1 code 1 status 7 usage 1",
        "cproc: vfork status 5",
        "cproc: killed child signal 15",
        "cproc: child may not signal its parent 1",
        "cproc: then ECHILD, SIGCHLD 1",
        "cproc done",
        r"re:cproc \(pid \d+\) exited with status 0",
    ],
    "cfault": [
        "cfault: about to fault",
        r"re:cfault \(pid \d+\): bad memory access \(Write\) at 0x20",
        r"re:cfault \(pid \d+\) exited with status 139",
    ],
    "charden": [
        "charden: fork kept d8 and rounding, child 1 parent 1",
        "charden: 1us timer floor 1",
        "charden: SIGBUS code 1 addr 1",
        "charden: uncaught SIGBUS signal 7",
        "charden: vfork child killed asleep 9 spinning 9",
        "charden: zombies capped at 64 EAGAIN 1 reaped 64, then fork 1",
        "charden: 400 vforks 1",
        "charden: hidden interpreter ENOENT, missing ENOENT",
        "charden: refused image ENOEXEC, caller lived 1",
        "charden done",
        r"re:charden \(pid \d+\) exited with status 0",
    ],
    "cdyn": [
        "cdyn: AT_BASE set, tls 42, sqrt 1.414, malloc 1",
        "cdyn: dlopen libc ok, dlsym ok",
        "cdyn done",
        r"re:cdyn \(pid \d+\) exited with status 0",
    ],
    "rsig": [
        "rsig: handler ran 1",
        "rsig: child exit Some(4)",
        'rsig: child said "child piped"',
        "rsig: missing program refused true",
        "rsig done",
    ],
    "goabi": [
        r"re:pid \d+ execve /apps/goabi",
        "goabi: running without GODEBUG true",
        "goabi: preempted busy loops true",
        "goabi: os/signal received user defined signal 1",
        "goabi: recovered: runtime error: invalid memory address or nil pointer dereference",
        'goabi: child said "child go" err <nil>',
        "goabi done",
    ],
}

SCRIPT = r"""#!/usr/bin/env python3
import json, mmap, os, re, struct, sys, time
sys.path.insert(0, os.environ["OTA_TOOLS"])
import ota_boot
import run
ram = open(sys.argv[1], "r+b")
log = mmap.mmap(ram.fileno(), 0x10000, offset=0x49220000 - 0x40000000)
screen = mmap.mmap(ram.fileno(), 720 * 1600 * 4 + 4096, offset=0x79450000 - 0x40000000, prot=mmap.PROT_READ)
low = mmap.mmap(ram.fileno(), 0x4000, offset=0x49000000 - 0x40000000)
LAYERS = json.loads(os.environ["SYSTEM_LAYERS"])
CHECKS = json.loads(os.environ["SYSTEM_CHECKS"])
PRESENT = json.loads(os.environ["SYSTEM_PRESENT"])
STAGE = os.environ["SYSTEM_STAGE"]
DISK = os.environ["OTA_DISK"]
SERVE = os.environ["OTA_SERVE"]

def text():
    n = struct.unpack_from("<I", log, 4)[0]
    data = bytes(log[8:4096])
    if n <= len(data):
        return data[:n].decode(errors="replace")
    s = n % len(data)
    return (data[s:] + data[:s]).decode(errors="replace")
seen = ""
def everything():
    # The log is a 4 KiB ring; keep what scrolled past.
    global seen
    t = text()
    for k in range(min(len(seen), len(t)), 0, -1):
        if seen.endswith(t[:k]):
            seen += t[k:]
            return seen
    seen += t
    return seen
def fail(why):
    print("system test failed:", why, "\n--- log ---\n" + everything()[-6000:], file=sys.stderr)
    sys.exit(1)
def until(what, check, timeout=10.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(0.02)
    fail(what)
def passed(what):
    print(f"layer: {what}: ok", file=sys.stderr)
def tap(x, y):
    # Queue the release with the press so the HID fixture steps across guest polls cleanly.
    os.write(1, bytes([9, x >> 4, y >> 4, ((x & 15) << 4) | (y & 15), 1, 1]) + bytes(6))
    time.sleep(.10)
def control():
    return ota_boot.read_control(DISK)
def px(x, y):
    return struct.unpack_from("<I", screen, (y * 720 + x) * 4)[0]
BAND_BG, ACCENT, PANEL = 0xffdddddb, 0xffd1b0fe, 0xff302a39
def pad_shown(what):
    # The passcode pad and the lock screen: the band in its colour, a key's corner.
    if px(2, 2) != ACCENT or px(45, 805) != PANEL:
        fail(f"{what} is not on screen ({px(2, 2):#x} at the band, {px(45, 805):#x} on a key)")
def power():
    # targets/qemu/power.rs words 17 (held) and 18 (presses); 13 bit 0 the wake line.
    struct.pack_into("<I", low, 0x2000 + 17 * 4, 1)
    struct.pack_into("<I", low, 0x2000 + 18 * 4, struct.unpack_from("<I", low, 0x2000 + 18 * 4)[0] + 1)
    struct.pack_into("<I", low, 0x2000 + 13 * 4, struct.unpack_from("<I", low, 0x2000 + 13 * 4)[0] | 1)
    time.sleep(0.15)
    struct.pack_into("<I", low, 0x2000 + 17 * 4, 0)
def key(k):
    # Display's keypad (system/compositor/trusted.rs pad_rect): 1-9, DEL 0 OK.
    n = {"0": 10, "OK": 11}[k] if k in ("0", "OK") else int(k) - 1
    tap(40 + n % 3 * 220 + 100, 800 + n // 3 * 160 + 70)
    time.sleep(0.04)
def enter(pin):
    for d in pin:
        key(d)
    key("OK")
PAD_QUIET = 0.50  # past trusted.rs ARM_NS (400 ms), in which a new overlay takes no key

if STAGE == "trial":
    # Boot 2: the slot the update went to, running as a trial.
    until("Open Runtime ready", lambda: "[open] ready" in everything(), 90)
    slot = control().suffix()
    if slot != 1:
        fail(f"the trial is running from slot {slot}, not B")
    # The passcode set in boot 1 is in Storage's key block (services/storage/
    # mount.rs): the phone is locked from the start, /data stays closed and
    # no app runs until it is typed, and a tap reaches nothing.
    until("locked at boot", lambda: "trusted ui: locked" in everything(), 60)
    if "/data: closed until the passcode is typed" not in everything():
        fail("/data was opened before the passcode")
    time.sleep(PAD_QUIET)
    pad_shown("the lock screen")
    # Where Home's first icons are, above the pad.
    for x, y in HOME_ICONS.values():
        if y < 760:
            tap(x, y)
    time.sleep(1.5)
    ran = re.search(r"started /apps/\S+|\w+: ready", everything())
    if ran:
        fail(f"an app ran behind the lock screen before the passcode ({ran[0]})")
    enter("0000")
    until("a wrong passcode is counted", lambda: "trusted ui: wrong passcode" in everything(), 60)
    if "trusted ui: unlocked" in everything() or "trusted ui: volume open" in everything():
        fail("a wrong passcode unlocked the phone")
    time.sleep(PAD_QUIET)
    enter("1357")
    until("the passcode unlocks", lambda: "trusted ui: unlocked" in everything(), 60)
    until("the passcode opens /data", lambda: "trusted ui: volume open" in everything(), 10)
    until("Home after the passcode", lambda: "home: ready" in everything(), 120)
    passed("the passcode survived the restart in the key block: locked at boot with /data closed, taps opened nothing, "
           "a wrong passcode was counted, the right one opened /data and Home started")
    until("the supervisor marks the slot successful", lambda: control().slot(slot)["successful"], 90)
    passed("slot B marked successful after a healthy boot")
    before = everything().count("screen off, locked")
    power()
    until("the power key turns the screen off and locks", lambda: everything().count("screen off, locked") > before, 15)
    before = everything().count("screen on")
    time.sleep(0.5)
    power()
    until("the power key turns the screen on", lambda: everything().count("screen on") > before, 15)
    passed("the power key turns the screen off and locks, the next press turns it on")
    sys.exit(0)

# ---- 1. The layers, in order ----
until("Home shows", lambda: "home: shown" in everything(), 120)
at = 0
for what, line in LAYERS:
    found = everything().find(line, at)
    if found < 0:
        fail(f"{what}: no line starting {line!r} after the ones before it")
    passed(what)
    at = found
frame = screen[:720 * 1600 * 4]
drawn = sum(1 for i in range(0, len(frame), 4 * 101) if frame[i:i + 3] != b"\0\0\0")
if drawn < (len(frame) // (4 * 101)) // 2:
    fail(f"the screen is not drawn ({drawn} of {len(frame) // (4 * 101)} sampled pixels are not black)")
passed("Home draws the 720 x 1600 screen")
# The timer this image was built with is the one the Open Runtime runs with.
polling = "no timer: polling at priority" in everything()
if polling != (os.environ["SYSTEM_USER_TIMER"] == "0"):
    fail("the Open Runtime's timer is not what missing-protections.json says (user timer %s, polling %s)" % (os.environ["SYSTEM_USER_TIMER"], polling))
if "entropy: seeded" not in everything() and "too little timer jitter" in everything():
    fail("the random generator was not seeded")
until("the Sentinel answers", lambda: "[open] shield: mode enforce" in everything(), 30)
passed("the Sentinel answers (Violet Shield)")
# Once /data is open, at the Open Runtime's next tick of it (a quarter second apart).
until("the Bluetooth service has Storage's sealing key for its bond store",
      lambda: "[open] bluetooth: no bond store yet; it is sealed with Storage's key" in everything(), 10)
passed("the Bluetooth service seals its bond store with the key Storage derives from the root key (a page the Open Runtime does not map)")

# ---- 2. The Linux ABI on the real kernel ----
def program(name, timeout=120):
    time.sleep(.1)  # Home back in front
    n = home_shown()
    start = len(everything())
    open_app(name)
    # The program itself, not a child it forked (children keep its name).
    started = re.compile(r"started /apps/" + re.escape(name) + r" as pid (\d+)")
    until(f"{name} starts", lambda: started.search(everything()[start:]), 30)
    pid = started.search(everything()[start:]).group(1)
    done = re.compile(re.escape(name) + r" \(pid " + pid + r"\) exited with status (-?\d+)")
    until(f"{name} finishes", lambda: done.search(everything()[start:]), timeout)
    out = everything()[start:]
    for line in CHECKS[name]:
        if line.startswith("re:"):
            if not re.search(line[3:], out):
                fail(f"{name}: no line matching {line[3:]!r}")
        elif line not in out:
            fail(f"{name} did not print {line!r}")
    until(f"Home after {name}", lambda: home_shown() > n)
    return out

out = program("abi64")
run.disk_at_full_speed(os.environ["OTA_DISK"])
for found in re.finditer(r"abi64: (a thread spinning|a signal ended|a blocked read|fork while|another app's fsync).*", out):
    print(f"SMP: {found[0]}", file=sys.stderr)
passed("signals (handler, siginfo, a fault's handler), posix_spawn, the fault endpoint and the network bridge from a program")
passed("an app's reads and writes of the timekeeper's timer trap, and its sleep still ends on time")
places = []
for _ in range(2):
    found = re.search(r"c64: layout main=(\S+) stack=(\S+) heap=(\S+) mmap=(\S+)", program("c64"))
    if not found:
        fail("c64 printed no layout")
    places.append(found.groups())
for k, part in enumerate(("program", "stack", "heap", "mmap")):
    if places[0][k] == places[1][k]:
        fail(f"the {part} did not move between two launches ({places[0][k]})")
passed("fork without CLONE_VM (copy of memory, exit status, SIMD kept) and vma::Layout (every part above 4 GiB and moved between "
       "launches, a 64 GiB reservation, no 32-bit alias of a high address, W^X)")
for name in ("csig", "cproc", "cfault", "charden", "cdyn", "rsig", "goabi"):
    if name in PRESENT:
        program(name)
        passed(f"the Linux ABI: {name}")

if "nativestd" in PRESENT:
    if "FAILED" in program("nativestd"):
        fail("nativestd: a check failed")
    passed("a native app (apps/lib/native): threads, locks, thread-local storage, files, clocks, the heap and the "
           "sockets of Rust's standard library with no Linux call")

# ---- 3. W^X on real page tables ----
PROBES = [("write-code", "Write"), ("write-constant", "Write"), ("run-stack", "Exec"),
          ("run-heap", "Exec"), ("read-none", "Read"), ("write-readonly", "Write")]
layouts = []
ended = re.compile(r"wxprobe \(pid (\d+)\) exited with status (-?\d+)")
for n in range(len(PROBES) + 1):
    shown = home_shown()
    start = len(everything())
    open_icon("wxprobe")
    until(f"launch {n} of the probe did not end", lambda: ended.search(everything()[start:]) and home_shown() > shown, 45)
    out = everything()[start:]
    if "wx: FAIL" in out:
        fail("A refusal the policy promises did not happen")
    if "SURVIVED" in out:
        fail("The hardware let a forbidden access through")
    layout = re.search(rf"wx {n}: layout main=(\S+) stack=(\S+) heap=(\S+) mmap=(\S+) random=([0-9a-f]{{32}})", out)
    if f"wx {n}: checks ok" not in out or not layout:
        fail(f"launch {n}: the checks did not all pass")
    layouts.append(layout.groups())
    status = ended.search(out).group(2)
    if n < len(PROBES):
        name, access = PROBES[n]
        probe = re.search(rf"wx {n}: probe ([a-z-]+)", out)
        fault = re.search(r"wxprobe \(pid \d+\): bad memory access \((\w+)\) at", out)
        if not probe or probe.group(1) != name or not fault or fault.group(1) != access or status != "139":
            fail(f"launch {n}: expected {name} to end the app on a {access} fault with status 139")
    elif f"wx {n}: all probes done" not in out or status != "0":
        fail(f"launch {n}: the harmless run did not exit cleanly (status {status})")
    time.sleep(.2)
# At least 22 random bits each (vma.rs PIE_BITS, STACK_BITS, MMAP_BITS), 128 for AT_RANDOM: none repeats in seven launches.
for part, column in zip(("program", "stack", "heap", "mmap area", "AT_RANDOM"), zip(*layouts)):
    if len(set(column)) != len(layouts):
        fail(f"The {part} did not move with every launch: {layouts}")
if any(r == "00" * 16 for *_, r in layouts):
    fail("AT_RANDOM is zero")
passed(f"W^X on real page tables: {len(PROBES)} forbidden accesses stopped by the hardware; the program, stack, heap, mmap area and "
       f"AT_RANDOM different in {len(layouts)} launches")

# ---- 4. The capability policy through the real dispatch ----
shown = home_shown()
start = len(everything())
open_icon("victim")
until("the victim did not write its files", lambda: "victim: wrote" in everything()[start:], 60)
until("the victim did not go Home", lambda: home_shown() > shown, 30)
start = len(everything())
open_icon("probe")
until("the probe did not finish", lambda: re.search(r"policy: (ok|FAILED) \d+ checks", everything()[start:]), 90)
out = everything()[start:]
failed = re.findall(r"policy: FAIL [^\n]*", out)
if failed or "policy: FAILED" in out:
    fail("\n".join(failed) or "the probe failed")
refused = set(re.findall(r"policy: probe \(pid \d+\) may not use (\S+)", out))
for cap in ("net", "mic", "system", "wifi-admin"):
    if cap not in refused:
        fail(f"the runtime did not log the refused {cap} (saw {sorted(refused)})")
until("Home after the probe", lambda: home_shown() > shown + 1, 30)
passed("the capability policy through the real dispatch, " + re.findall(r"policy: ok (\d+ checks)", out)[-1])

# ---- 5. The compositor (system/compositor): Display alone writes scanout ----
# Its frame budget record (scene.rs Budget: "CMPS", ticks a millisecond,
# compositions, over budget, last, worst, total, kilopixels) follows the
# frame; the band's rows are Display's colour whatever the app draws.
def budget():
    w = struct.unpack_from("<8I", screen, 720 * 1600 * 4 + 64)
    if w[0] != 0x53504d43:
        fail(f"no compositor record after the frame ({w[0]:#x}): Display did not compose")
    return w
time.sleep(.5)
before = budget()
start = len(everything())
open_icon("settings")
until("Settings starts", lambda: "settings: root shown, city=" in everything()[start:], 60)
time.sleep(0.75)
after = budget()
if after[2] <= before[2] or after[7] < before[7] + 700:
    fail(f"Settings' frames were not composed by Display (compositions {before[2]} -> {after[2]}, kilopixels {before[7]} -> {after[7]})")
if px(2, 2) != BAND_BG or px(360, 700) != 0xfff3f2ed:
    fail(f"the band is not Display's over Settings ({px(2, 2):#x} at the band, {px(360, 700):#x} below)")
per = max(after[1], 1)
passed(f"an open app's frames reach scanout only through Display ({after[2] - before[2]} compositions, last {after[4] * 1000 // per} us, "
       f"worst {after[5] * 1000 // per} us, {after[3]} over the 8 ms budget), the band is Display's")

# The screen off and on with no passcode: the app in front is shown whole again at once (mod.rs
# refocus; 18 December, its whole frame was dropped and only what it redrew came back on black).
n = everything().count("screen on")
power()
until("the power key turns the screen off", lambda: "screen off" in everything()[start:], 15)
time.sleep(0.3)
power()
until("the power key turns the screen on", lambda: everything().count("screen on") > n, 15)
time.sleep(0.5)
if "whole frame of the app in front dropped" in everything()[start:]:
    fail("waking dropped the whole frame of the app in front")
if px(360, 700) != 0xfff3f2ed:
    fail(f"Settings is not whole after the screen came on ({px(360, 700):#x} below the band)")
passed("screen off and on: the app in front shown whole again")

# ---- 6. A signed update staged in the other slot ----
settings_open("Updates")
until("Updates opens", lambda: "settings: updates, system=Some(%s)" % os.environ["OTA_SYSTEM"] in everything(), 30)
# The ready line precedes the slide into Updates. Wait for it to settle.
time.sleep(.7)
def install(name, expect, timeout):
    before = everything().count("settings: update ")
    began = time.monotonic()
    open(SERVE, "w").write(name)
    # The dark download key is below a status message of any height: find its
    # two margins again after each rejected update.
    time.sleep(.4)
    rows = []
    def key_visible():
        # A busy host can log Updates before the compositor presents the key.
        rows[:] = [y for y in range(600, 1560) if all(screen[(720 * y + x) * 4] < 96 for x in (44, 676))]
        return len(rows) >= 60
    until("Download and install key missing on Updates", key_visible, 4)
    tap(360, rows[len(rows) // 2])
    until(f"{name}: {expect}", lambda: everything().count("settings: update ") > before and expect in everything()[-4000:], timeout)
    print(f"update: {name}: {expect} ({time.monotonic() - began:.1f} s)", file=sys.stderr)
# The supervisor's own check (verify.rs ota_verify, called by supervisor.c
# with this build's floor, keys and target, and on apply with the digest
# Storage read back) refuses an older release and a swapped image.
install("old.vota", "older than this system", 120)
install("forged.vota", "does not match its signature", 300)
install("good.vota", "update staged version=2", 900)
passed("an older and a forged system update refused, a signed one fetched over HTTPS and staged")
time.sleep(1)

# ---- 7. The trusted UI is Display's: the passcode pad and the lock screen ----
n = everything().count("settings: Menu")
start = len(everything())
tap(56, 120)  # Back (apps/lib/violet HOME_BOX) to the Settings menu
until("the Settings menu", lambda: everything().count("settings: Menu") > n, 10)
time.sleep(0.5)
settings_open("Passcode")
time.sleep(0.65)  # the slide onto Page::Passcode
tap(360, 540)  # Set passcode (apps/open/settings/src/faceplate.rs Page::Passcode)
until("Display's passcode pad", lambda: "trusted ui: passcode pad" in everything()[start:], 15)
time.sleep(PAD_QUIET)
pad_shown("the passcode pad")
enter("1357")
time.sleep(PAD_QUIET)
enter("1357")
until("the passcode is saved", lambda: "trusted ui: passcode set" in everything()[start:], 60)
time.sleep(0.15)
n = everything().count("screen off, locked")
power()
until("the power key turns the screen off and locks", lambda: everything().count("screen off, locked") > n, 15)
time.sleep(0.15)
power()
until("the screen comes back locked", lambda: "trusted ui: locked" in everything()[start:], 15)
time.sleep(PAD_QUIET)
pad_shown("the lock screen")
mark = len(everything())
tap(360, 400)
time.sleep(0.25)
if "settings:" in everything()[mark:] or "home:" in everything()[mark:]:
    fail("a touch on the lock screen reached an app")
enter("0000")
until("a wrong passcode is counted", lambda: "trusted ui: wrong passcode" in everything()[start:], 60)
if "trusted ui: unlocked" in everything()[start:]:
    fail("a wrong passcode unlocked the phone")
time.sleep(PAD_QUIET)
enter("1357")
until("the passcode unlocks", lambda: "trusted ui: unlocked" in everything()[start:], 60)
time.sleep(0.25)
if px(2, 2) == ACCENT:
    fail("the lock screen stayed after the passcode")
passed("the trusted UI is Display's: a passcode set on its pad, the power key locks, the lock screen keeps its touches from the "
       "apps, a wrong passcode is refused and the right one unlocks")
notes = sorted({l.strip() for l in everything().splitlines() if re.search(r"unsupported (AArch64 )?system call", l)})
if notes:
    print("note: " + "; ".join(notes), file=sys.stderr)
time.sleep(2)  # the runtime writes /data back on its next pass
"""


def openssl(*args):
    subprocess.run(["openssl", *args], check=True, capture_output=True)


def prepare():
    """The test CA and server certificate; prints the CA (DER, hex) for the image build."""
    STATE.mkdir(parents=True, exist_ok=True)
    ca, key = STATE / "ca.pem", STATE / "ca-key.pem"
    if not ca.exists():
        openssl("ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", str(key))
        openssl("req", "-x509", "-new", "-sha256", "-key", str(key), "-days", "3650", "-subj", "/CN=VioletOS OTA test CA",
                "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign,cRLSign",
                "-out", str(ca))
        server_key, csr, ext = STATE / "server-key.pem", STATE / "server.csr", STATE / "server.ext"
        openssl("ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", str(server_key))
        openssl("req", "-new", "-key", str(server_key), "-subj", f"/CN={HOST}", "-out", str(csr))
        ext.write_text(f"subjectAltName=DNS:{HOST}\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n")
        # SHA-256 explicitly: LibreSSL signs with ECDSA-SHA1 otherwise, which rustls refuses.
        openssl("x509", "-req", "-sha256", "-in", str(csr), "-CA", str(ca), "-CAkey", str(key), "-CAcreateserial",
                "-days", "3650", "-extfile", str(ext), "-out", str(STATE / "server.pem"))
    der = subprocess.run(["openssl", "x509", "-in", str(ca), "-outform", "DER"], check=True, capture_output=True).stdout
    print(der.hex())


class Server(ThreadingHTTPServer):
    daemon_threads = True


def https_server(directory, serve_file):
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            name = serve_file.read_text().strip() if serve_file.exists() else ""
            path = directory / name
            if self.path != "/latest.vota" or not name or not path.is_file():
                self.send_error(404)
                return
            data = path.read_bytes()
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Content-Type", "application/octet-stream")
            self.end_headers()
            self.wfile.write(data)

        def log_message(self, *a):
            pass

    server = Server(("127.0.0.1", 0), Handler)
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(STATE / "server.pem", STATE / "server-key.pem")
    server.socket = tls.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


class Echo:
    """The echo of abi64 and nativestd through the network bridge: the relay dials this for its name."""
    SENT, REPLY = b"through the bridge", b"echo received"

    def __init__(self):
        self.replied = threading.Event()  # the guest's last words arrived after its FIN
        self.socket = socket.socket()
        self.socket.bind(("127.0.0.1", 0))
        self.socket.listen(4)
        self.port = self.socket.getsockname()[1]
        threading.Thread(target=self.serve, daemon=True).start()

    def serve(self):
        while True:
            try:
                c, _ = self.socket.accept()
            except OSError:
                return
            with c:
                c.settimeout(10)
                try:
                    data = bytearray()
                    while len(data) < len(self.SENT):
                        chunk = c.recv(len(self.SENT) - len(data))
                        if not chunk:
                            break
                        data.extend(chunk)
                    c.sendall(data)
                    c.shutdown(socket.SHUT_WR)
                    reply = bytearray()
                    while chunk := c.recv(64):
                        reply.extend(chunk)
                    if data == self.SENT and reply == self.REPLY:
                        self.replied.set()
                except OSError:
                    pass


def fail(why):
    raise SystemExit(f"system test failed: {why}")


def image_files(path):
    data, at, names = path.read_bytes(), 0, set()
    while data[at:at + 6] == b"070701":
        size, namesize = int(data[at + 54:at + 62], 16), int(data[at + 94:at + 102], 16)
        names.add(data[at + 110:at + 110 + namesize - 1].decode())
        at = (((at + 110 + namesize + 3) & ~3) + size + 3) & ~3
    return names


def serial_boot(image, until, seconds=20):
    """Boot the image directory `image` (tools/run.py's machine) with the
    console on a pipe until a line containing `until` is printed: the console so far."""
    guest = subprocess.Popen(run.machine(image=image) + ["-serial", "stdio"], stdin=subprocess.DEVNULL,
                             stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    out, deadline = b"", time.monotonic() + seconds
    try:
        with selectors.DefaultSelector() as wait:
            wait.register(guest.stdout, selectors.EVENT_READ)
            while until.encode() not in out and time.monotonic() < deadline and guest.poll() is None:
                if wait.select(0.1):
                    out += os.read(guest.stdout.fileno(), 4096)
    finally:
        run.finish(guest)
        guest.stdout.close()
    return out.decode(errors="replace")


def verified_boot(original):
    """Verified boot (targets/qemu64/verify.c in the entry stub): the image as
    built starts, and one changed byte in the kernel or the root task, or a
    rollback floor above the image's version, stops it at the refusal line
    (boot/loader/verified.rs reasons 7, 8 and 5), before the kernel runs. Each
    refused boot ends within a second of QEMU starting."""
    signed = json.loads((original / "qemu64.json").read_text()).get("verified")
    if not signed:
        fail(f"{original / 'qemu64.json'} records no verified boot: rebuild with targets/qemu64/stack.py")
    version = signed["version"]
    ok = f"VioletOS loader: verified boot, system version {version}"
    cases = [("the image as built starts", None, None, ok),
             ("a changed kernel byte is refused", "kernel", None, "VioletOS loader: boot refused, reason 7"),
             ("a changed root task byte is refused", "root", None, "VioletOS loader: boot refused, reason 8"),
             (f"a rollback floor of {version + 1} is refused", None, version + 1, "VioletOS loader: boot refused, reason 5")]

    def check(case):
        what, part, floor, line = case
        with TemporaryDirectory() as tmp:
            image = Path(tmp)
            blob = bytearray((original / "qemu64.bin").read_bytes())
            if part:
                at, length = signed[part]
                blob[at + length // 2] ^= 0x01
            (image / "qemu64.bin").write_bytes(blob)
            (image / "qemu64.json").symlink_to(original / "qemu64.json")
            if floor is not None:
                (image / "rollback-floor").write_text(str(floor))
            console = serial_boot(image, line)
            if line not in console or (line != ok and ok in console):
                fail(f"verified boot: {what}: expected {line!r}, the console said {console[-400:]!r}")
            return what, line

    # At most 2 of these 4-vCPU guests at once: beside test_open_apps that stays at 12 vCPUs.
    with ThreadPoolExecutor(max_workers=2) as pool:
        for what, line in pool.map(check, cases):
            print(f"layer: verified boot: {what}: ok ({line})", file=sys.stderr)


MARKER = b"VIOLET-PLAINTEXT-MARKER-abi64-0123456789"
DATA_FIRST = 28672  # services/storage/extent.rs QEMU_FIRST: /data's volume on a 16 MiB disk


def encrypted_at_rest(disk):
    """After the first boot: abi64 wrote MARKER to /data and read it back, so
    the volume held it; on the raw disk it must be nowhere (services/storage/
    volume.rs: the filesystem is XTS-AES-256 under the key block). The
    volume's header names the cipher and the key block follows it."""
    with disk.open("rb") as f:
        raw = f.read(ota_boot.QEMU.misc * 512)  # the boot slots after it hold abi64 itself, marker included
    if MARKER in raw or MARKER[:16] in raw:
        fail("the /data marker abi64 wrote is on the raw disk in the clear")
    header = raw[DATA_FIRST * 512:DATA_FIRST * 512 + 512]
    if not header.startswith(b"VioletOS data volume v1\n") or header[24:28] != (2).to_bytes(4, "little"):
        fail(f"/data's volume header does not name the cipher: {header[:40]!r}")
    if raw[(DATA_FIRST + 8) * 512:][:8] != b"VKB1\x01\0\0\0":
        fail("no key block after /data's volume header")
    if b"abi64" in raw[DATA_FIRST * 512:(DATA_FIRST + 4096) * 512]:
        fail("a file name of /data is on the raw disk in the clear")
    # The integrity record (violetfs/seal.rs) in the key block's sectors 2
    # and 3: written at the first mount and at every commit since, to both
    # copies (copy 0 first, so it is at most one ahead if QEMU stopped
    # between the two).
    records = [raw[(DATA_FIRST + 8 + k) * 512:][:512] for k in (2, 3)]
    counts = [int.from_bytes(r[8:16], "little") for r in records if r.startswith(b"VANCHOR1")]
    if len(counts) != 2 or max(counts) < 2 or counts[0] - counts[1] not in (0, 1) or (counts[0] == counts[1] and records[0] != records[1]):
        fail(f"no integrity record for /data's metadata in both copies, or none written since the first: {[r[:16] for r in records]!r}")
    print(f"layer: /data is encrypted at rest (no file name or data of it on the raw disk, the key block after the header) "
          f"and its metadata under an integrity record (written {max(counts)} times): ok", file=sys.stderr)


def main():
    original = run.IMAGE
    if not all((original / name).exists() for name in (*run.IMAGE_FILES, "missing-protections.json")):
        fail(f"build the test image first: make test-system ({original})")
    # The protections this image was built without (targets/qemu64/stack.py):
    # printed as layers that are absent, never as passes, and checked against
    # the boot below.
    record = json.loads((original / "missing-protections.json").read_text())
    if record.get("verified_boot") is not True:
        fail(f"{original / 'missing-protections.json'} does not record verified boot: rebuild the image with targets/qemu64/stack.py")
    cpio = (original / "initfs.cpio").read_bytes()
    files = image_files(original / "initfs.cpio")
    on_home = home_grid.apps(cpio)
    lacking = {"abi64", "c64", "wxprobe", "probe", "victim", "settings"} - set(on_home)
    if lacking:
        fail(f"the image lacks {sorted(lacking)} on Home: build it with make test-system")
    abi = [p.name for p in sorted((ROOT / "targets/qemu/abi-test-apps").iterdir()) if (p / "app.txt").exists()]
    present = [a for a in abi if f"apps/{a}" in files]
    if "apps/abichild" not in files:
        fail("the image lacks /apps/abichild, which the process tests start (is the musl sysroot built?)")
    if "cdyn" in present and "lib/ld-musl-aarch64.so.1" not in files:
        fail("cdyn is in the image without /lib/ld-musl-aarch64.so.1 (build it with VIOLET_OPEN_LDSO=1)")
    # The update the server hands out: this build itself, signed by its key.
    image_bytes = ota_bundle.qemu_image(original)
    if ota_bundle.image_version(image_bytes) != SYSTEM_VERSION:
        fail(f"the image was not built with VIOLET_SYSTEM_VERSION={SYSTEM_VERSION}")
    for name in sorted(set(abi) - set(present)):
        print(f"skipping {name}: its toolchain was not available when the image was built", file=sys.stderr)
    verified_boot(original)
    for d in record["missing"]:
        print(f"layer ABSENT (this image lacks a protection): {d}", file=sys.stderr)
    with TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        viewer = tmp / "input.py"
        viewer.write_text(home_grid.viewer(SCRIPT, cpio))
        viewer.chmod(0o755)
        served = tmp / "served"
        served.mkdir()
        signer = sign.config(ROOT, "qemu")
        (served / "good.vota").write_bytes(ota_bundle.bundle(signer, SYSTEM_VERSION, ota_bundle.LAYOUT_QEMU, image_bytes))
        # Deliberately wrong bundles, made without ota_bundle's own version check:
        # an older signed release, and a signed manifest sent with another image.
        (served / "old.vota").write_bytes(ota_bundle.bundle(signer, SYSTEM_VERSION - 1, ota_bundle.LAYOUT_QEMU, image_bytes, check_version=False))
        small = ota_bundle.bundle(signer, SYSTEM_VERSION, ota_bundle.LAYOUT_QEMU, b"\x11" * 8192, check_version=False)
        (served / "forged.vota").write_bytes(small[:512] + b"\x22" * 8192)
        serve_file = tmp / "serve"
        server, echo = https_server(served, serve_file), Echo()
        # A fresh disk with misc and two boot slots; slot A holds the image just
        # built. QEMU loads the files of the slot that was chosen, not the build's.
        image = tmp / "image"
        image.mkdir()
        disk = image / "stopwatch.disk"
        ota_boot.provision(disk, image_bytes)
        run.IMAGE = image
        machine = run.machine
        run.machine = partial(machine, disk_writes=DISK_WRITES)
        update = f"127.0.0.1:{server.server_address[1]}"
        os.environ.update({
            "SYSTEM_LAYERS": json.dumps(LAYERS), "SYSTEM_CHECKS": json.dumps(CHECKS), "SYSTEM_PRESENT": json.dumps(present),
            "SYSTEM_USER_TIMER": "1" if record["user_timer"] else "0",
            "OTA_TOOLS": str(ROOT / "tools"), "OTA_DISK": str(disk), "OTA_SERVE": str(serve_file),
            "OTA_SYSTEM": str(SYSTEM_VERSION),
            "VIOLET_NET_HOSTS": json.dumps({HOST: update, f"{HOST}:443": update, "bridge-echo.test": f"127.0.0.1:{echo.port}"}),
        })

        def boot(stage):
            """One power-on through the model bootloader; the slot that ran."""
            slot = ota_boot.boot(disk, image)
            if slot is None:
                fail(f"boot ({stage}): the chosen slot did not load")
            os.environ["SYSTEM_STAGE"] = stage
            print(f"boot ({stage}) from slot {'AB'[slot]}: {ota_boot.read_control(disk).describe()}")
            status = run.main(str(viewer))
            if status != 0:
                fail(f"{stage} boot from slot {'AB'[slot]} (viewer status {status})")
            return slot

        if boot("first") != 0:
            fail("the first boot was not from slot A")
        if not echo.replied.wait(10):
            fail("the host did not receive the final reply after its TCP FIN")
        encrypted_at_rest(disk)
        c = ota_boot.read_control(disk)
        if not (c.slot(1)["priority"] == 15 and c.slot(1)["tries"] == ota_boot.ACTIVE_TRIES and not c.slot(1)["successful"]
                and c.slot(0)["successful"]):
            fail(f"B is not staged as a trial: {c.describe()}")
        with disk.open("rb") as f:
            f.seek(ota_boot.QEMU.first[1] * 512)
            want = ota_bundle.pad(image_bytes)
            if f.read(len(want)) != want:
                fail("slot B does not hold the image that was sent")
        run.machine = machine
        if boot("trial") != 1:
            fail("the trial did not boot from B")
        c = ota_boot.read_control(disk)
        if not c.slot(1)["successful"]:
            fail(f"B was not marked successful: {c.describe()}")
        server.shutdown()
        echo.socket.close()
    print("System verified on the real kernel: verified boot (a changed kernel or root task and an old version refused), the supervisor and "
          "services, /data encrypted at rest, the Open Runtime with its policy and Sentinel, the Linux ABI (abi64, c64, " + ", ".join(present) +
          "), W^X and layout randomization on real page tables, the capability policy and the Shield's side doors through the real dispatch, "
          "Display's screen, passcode pad and lock screen, an older and a forged update refused, a signed update staged in slot B, booted as a "
          "trial and marked successful, the passcode lock kept across the restart. "
          "Protections this image lacks: " + ("; ".join(record["missing"]) or "none"))


if __name__ == "__main__":
    # --prepare: the update server's test CA, which the image build pins.
    if sys.argv[1:] == ["--prepare"]:
        prepare()
    elif not sys.argv[1:]:
        main()
    else:
        sys.exit("usage: test_system.py [--prepare]")
