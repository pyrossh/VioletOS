"""Verify that a foreground allocation can reclaim a background app in QEMU."""

from pathlib import Path
from tempfile import TemporaryDirectory
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))
import home_grid
import run

SCRIPT = r'''#!/usr/bin/env python3
import mmap, os, struct, sys, time

ram = open(sys.argv[1], "r+b")
log = mmap.mmap(ram.fileno(), 0x10000, offset=0x49220000 - 0x40000000)

def text():
    count = struct.unpack_from("<I", log, 4)[0]
    data = bytes(log[8:4096])
    if count <= len(data):
        return data[:count].decode(errors="replace")
    start = count % len(data)
    return (data[start:] + data[:start]).decode(errors="replace")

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
    sys.exit(f"{why}\n{everything()[-6000:]}")

def until(what, check, timeout=45):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(.05)
    fail(what)

def tap(x, y):
    os.write(1, bytes([9, x >> 4, y >> 4, ((x & 15) << 4) | (y & 15), 1, 1]))
    time.sleep(.15)
    os.write(1, bytes(6))

until("Home did not start", lambda: "home: ready" in everything())
shown = home_shown()
open_app("cache")
until("Cache did not return to Home", lambda: home_shown() > shown)
open_app("pressure")
until("Foreground allocation failed",
      lambda: "memory test: foreground allocation survived" in everything())
log = everything()
marks = ["memory test: allocating past the free pool",
         "closed cache in the background",
         "memory test: foreground allocation survived"]
positions = [log.find(mark) for mark in marks]
if min(positions) < 0 or positions != sorted(positions):
    fail("Background memory was not reclaimed during the foreground allocation")
print("Foreground allocation reclaimed the background cache", file=sys.stderr)
'''

with TemporaryDirectory(prefix="violet-memory-") as directory:
    image = run.scratch_image(directory)
    viewer = Path(directory) / "viewer"
    cpio = (image / "initfs.cpio").read_bytes()
    viewer.write_text(home_grid.viewer(SCRIPT, cpio))
    viewer.chmod(0o755)
    raise SystemExit(run.main(str(viewer)))
