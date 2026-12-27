#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""Use the emulator without hands: open it in the background, touch it, take pictures, close it.

    python3 targets/pixel-10a/emulator/drive.py 'until 60 store: ready' 'wait 1' 'shot home' 'tap .5 .945' 'wait 1' 'shot networks'

It has a phone of its own (--data), so a window that is open is not in its way. X and Y are parts of the screen from its
top left corner: .5 .5 is the middle.

    until SECONDS TEXT     until the phone's log has a new line with TEXT; an error if it has none in time
    wait SECONDS
    tap X Y [MS]           a finger, for a tenth of a second or MS
    swipe X Y X Y MS       from the first place to the second
    type TEXT              on the phone's keyboard, small letters only
    key NAME [MS]          power, volume-up or volume-down, for a tenth of a second or MS
    set NAME VALUE         headphones true, battery-percent 12, battery-warmth 31000 (thousandths of a degree)
    shot NAME              a picture: NAME.png in --out
"""
import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import zlib

BUILT = Path(__file__).resolve().parents[3] / "build/pixel-emulator"
KEYBOARD = (("qwertyuiop", 0.058), ("asdfghjkl", 0.107), ("zxcvbnm", 0.204))


class Phone:
    def __init__(self, app, data, out):
        self.data, self.log, self.out, self.seen = data, data / "phone.log", out, 0
        port = Path(tempfile.gettempdir()) / f"pixel10a-{zlib.crc32(str(data).encode()):08x}"
        self.qmp = socket.socket(socket.AF_UNIX)
        try:
            self.qmp.connect(str(port))  # one that the last call left running
            self.seen = len(self.said())
        except OSError:
            port.unlink(missing_ok=True)
            program = subprocess.Popen(
                [app / "Contents/MacOS/qemu-system-aarch64", "-qmp", f"unix:{port},server=on,wait=off"],
                env={**os.environ, "PIXEL_DATA": str(data), "PIXEL_QUIET": "1"}, stdin=subprocess.DEVNULL)
            while not port.exists():
                if program.poll() is not None:
                    sys.exit("the emulator did not start")
                time.sleep(0.02)
            self.qmp.connect(str(port))
        self.lines = self.qmp.makefile()
        self.lines.readline()
        self.ask("qmp_capabilities")

    def said(self):
        return self.log.read_text(errors="replace") if self.log.is_file() else ""

    def ask(self, command, **arguments):
        try:
            self.qmp.sendall(json.dumps({"execute": command, "arguments": arguments}).encode() + b"\n")
            for line in self.lines:
                answer = json.loads(line)
                if "error" in answer:
                    sys.exit(f"{command}: {answer['error']['desc']}")
                if "return" in answer:
                    return answer["return"]
        except OSError:
            pass
        sys.exit("the phone is off")

    def finger(self, x, y, down=None):
        """Where it is now; and that it comes down there, or leaves."""
        self.ask("input-send-event", events=[
            {"type": "abs", "data": {"axis": axis, "value": int(at * 0x7fff)}} for axis, at in (("x", x), ("y", y))])
        if down is not None:
            self.ask("input-send-event", events=[{"type": "btn", "data": {"button": "left", "down": down}}])

    def until(self, seconds, *text):
        text, end = " ".join(text), time.monotonic() + float(seconds)
        while (at := self.said().find(text, self.seen)) < 0:
            if time.monotonic() > end:
                sys.exit(f"not said in {seconds} s: {text}")
            time.sleep(0.05)
        self.seen = at + len(text)

    def wait(self, seconds):
        time.sleep(float(seconds))

    def tap(self, x, y, ms=100):
        self.finger(float(x), float(y), True)
        time.sleep(float(ms) / 1000)
        self.finger(float(x), float(y), False)

    def swipe(self, *numbers):
        x, y, to_x, to_y, ms = map(float, numbers)
        steps, start = max(2, int(ms / 16)), time.monotonic()
        self.finger(x, y, True)
        for i in range(1, steps + 1):
            time.sleep(max(0, start + ms / 1000 * i / steps - time.monotonic()))
            self.finger(x + (to_x - x) * i / steps, y + (to_y - y) * i / steps)
        self.finger(to_x, to_y, False)

    def type(self, text):
        for letter in text:
            row = next(i for i, (letters, _) in enumerate(KEYBOARD) if letter in letters)
            letters, left = KEYBOARD[row]
            self.tap(left + 0.098 * letters.index(letter), 0.763 + 0.0595 * row, 90)
            time.sleep(0.16)

    def set(self, name, value):
        self.ask("qom-set", path="/machine", property=name, value=json.loads(value))

    def key(self, name, ms=100):
        self.set(name, "true")
        time.sleep(float(ms) / 1000)
        self.set(name, "false")

    def shot(self, name):
        with tempfile.TemporaryDirectory() as folder:
            self.ask("screendump", filename=f"{folder}/shot.ppm")
            subprocess.run(["sips", "-s", "format", "png", f"{folder}/shot.ppm", "--out", self.out / f"{name}.png"],
                           check=True, stdout=subprocess.DEVNULL)

    def close(self):
        try:
            self.qmp.sendall(b'{"execute": "quit"}\n')
        except OSError:
            pass  # it is off already
        for _ in range(100):
            if not (self.data / "pages").exists():  # the last thing that goes
                return
            time.sleep(0.05)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--app", type=Path, default=BUILT / "VioletOS Pixel 10a.app")
    ap.add_argument("--data", type=Path, default=BUILT / "driven", help="its phone's folder; what it saves is there next time")
    ap.add_argument("--out", type=Path, default=Path.cwd(), help="the pictures' folder")
    ap.add_argument("--keep", action="store_true", help="leave it running; the next call goes on with it")
    ap.add_argument("steps", nargs="+", metavar="STEP")
    args = ap.parse_args()
    phone = Phone(args.app, args.data.resolve(), args.out)
    steps = {name: getattr(phone, name) for name in ("until", "wait", "tap", "swipe", "type", "key", "set", "shot")}
    try:
        for step in args.steps:
            name, *words = step.split()
            steps[name](*words)
    finally:
        if not args.keep:
            phone.close()


if __name__ == "__main__":
    main()
