"""Run the test programs of targets/qemu/open-test-apps under the Open Runtime in QEMU.

A scripted viewer opens each in turn, by its icon on Home or, where Home shows
none, through the emulator's shared-memory commands (`make test-open` builds
them into the image), reading what it prints from the Open Runtime's log: TCP
(rnet), "canvas" draws through /dev/violet/screen, answers taps, leaves for
Home through /dev/violet/sys and keeps its frame when reopened. "rtone" streams
PCM to /dev/violet/audio, checked at the emulated sound card.
"""

from pathlib import Path
from tempfile import TemporaryDirectory
import json
import os
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))
sys.path.insert(0, str(ROOT / "targets/qemu"))
import home_grid
import run

SCRIPT = r'''#!/usr/bin/env python3
import json, mmap, os, struct, sys, time
ram = open(sys.argv[1], "r+b")
log = mmap.mmap(ram.fileno(), 0x10000, offset=0x49220000 - 0x40000000)
card = mmap.mmap(ram.fileno(), 9 * 4096, offset=0x49204000 - 0x40000000)
screen = mmap.mmap(ram.fileno(), 720 * 1600 * 4, offset=0x79450000 - 0x40000000, prot=mmap.PROT_READ)
CHECKS = json.loads(os.environ["OPEN_CHECKS"])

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
    print("open test failed:", why, "\n--- log ---\n" + text(), file=sys.stderr)
    sys.exit(1)
def until(what, check, timeout=10.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(0.05)
    fail(what)
def tap(x, y):
    os.write(1, bytes([9, x >> 4, y >> 4, ((x & 15) << 4) | (y & 15), 1, 1]))
    time.sleep(.15); os.write(1, bytes(6)); time.sleep(.35)
def pixel(x, y):
    return struct.unpack_from("<I", screen, (y * 720 + x) * 4)[0]
def card_word(i):
    return struct.unpack_from("<I", card, 4 * i)[0]
def start(name):
    open_app(name)
def console(name, timeout=60):
    n = home_shown()
    start(name)
    until(f"{name} finishes", lambda: f"{name} (pid" in everything() and "exited" in everything(), timeout)
    for line in CHECKS[name]:
        if line not in everything():
            fail(f"{name} did not print {line!r}")
    until(f"Home after {name}", lambda: home_shown() > n)  # a program that exits returns to Home
    print(f"{name}: passed", file=sys.stderr)

until("Open Runtime ready", lambda: "[open] ready" in everything(), 60)
until("Home", lambda: "home: ready" in everything(), 60)
time.sleep(3)  # Let Home finish starting services.
console("rnet")

n = home_shown()
start("rtone")
peak = frames = sound = 0
deadline = time.monotonic() + 60
while "rtone done" not in everything():
    if time.monotonic() > deadline:
        fail("rtone did not finish")
    peak, frames, sound = max(peak, card_word(10)), max(frames, card_word(11)), max(sound, card_word(9))
    time.sleep(0.01)
# 12000 at volume 8 (gain 2920/32768) is about 1069.
if sound != 6 or frames < 24000 or not 1000 <= peak <= 1100:
    fail(f"PCM stream: sound {sound}, frames {frames}, peak {peak}")
until("Home after rtone", lambda: home_shown() > n)
print("rtone: passed", file=sys.stderr)

start("canvas")
until("canvas draws", lambda: "canvas: drew gradient" in everything())
until("gradient on screen", lambda: pixel(10, 100) == 0xff2a7f62 and pixel(10, 1590) & 0xff0000 > 0xf00000)
tap(360, 800)
until("tap reaches canvas", lambda: "canvas: tap 1 at 360,800" in everything())
until("square drawn", lambda: pixel(360, 800) == 0xffffffff and pixel(360, 700) != 0xffffffff)
leave_to_home(lambda: tap(360, 120))  # below the system's band; canvas asks /dev/violet/sys to go Home
start("canvas")
until("canvas comes back with its frame", lambda: pixel(360, 800) == 0xffffffff)
print("canvas: passed", file=sys.stderr)
'''

CHECKS = {
    # TCP through the host relay to the test's web server, which stands in for example.com.
    "rnet": ["rnet: resolving example.com -> 198.18.", "rnet: HTTP 200, 84 bytes, title 'Violet test page'"],
}


with TemporaryDirectory() as tmp:
    viewer = Path(tmp) / "input.py"
    original = run.IMAGE
    if not (original / "initfs.cpio").exists():
        raise SystemExit("Build the QEMU image first (make test-open builds it with the test programs).")
    viewer.write_text(home_grid.viewer(SCRIPT, (original / "initfs.cpio").read_bytes()))
    viewer.chmod(0o755)
    lacking = {"rnet", "rtone", "canvas"} - set(home_grid.titled((original / "initfs.cpio").read_bytes()))
    if lacking:
        raise SystemExit(f"The image lacks {sorted(lacking)}: build it with make test-open.")
    run.scratch_image(tmp)
    # A local web server stands in for example.com; the host relay sends connections there.
    import http.server, socketserver, threading
    page = b"<html><head><title>Violet test page</title></head><body>hello over tcp</body></html>"
    class Page(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Length", str(len(page)))
            self.end_headers()
            self.wfile.write(page)
        def log_message(self, *args):
            pass
    server = socketserver.TCPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    os.environ["VIOLET_NET_HOSTS"] = json.dumps({"example.com": f"127.0.0.1:{server.server_address[1]}"})
    os.environ["OPEN_CHECKS"] = json.dumps(CHECKS)
    status = run.main(str(viewer))
    if status != 0:
        raise SystemExit(f"open runtime test failed (viewer status {status})")
    print("Open Runtime verified: rnet, rtone, canvas")
