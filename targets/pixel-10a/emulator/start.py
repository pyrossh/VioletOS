#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
"""In the app VioletOS Pixel 10a: the phone's disk, its virtual Wi-Fi and its way to the internet.

The app's own program (QEMU, qemu/pixel10a-app.c) starts this one, reads from it with which words to go on, and draws the
window. This one stays and carries what the phone's apps send and receive (tools/net_relay.py, the one VioletOS' own
emulator uses).

The phone's disk is a file, data/disk beside the app (PIXEL_DATA names another folder): delete it, with the window
closed, and the phone is new again. As in VioletOS' own emulator, VIOLET_NETWORKS lists other virtual networks,
VIOLET_EMULATOR_BUNDLE=NAME[:TITLE]=FILE.vbdl installs an app, VIOLET_QEMU_TEST_FIX sets a position, and net_relay.py
says what VIOLET_NET_* do.
"""
import binascii
import fcntl
import hashlib
import json
import mmap
import os
from pathlib import Path
import re
import struct
import sys
import time

HERE = Path(__file__).resolve().parent
# The memory the phone shares with the Mac: 16 MiB of its own, with the apps' sockets in it, then 256 KiB no phone has
# (violetos.patch, pixel_devices.h): Radio's page, the sound card's, and the window for installs from the Mac.
SHARED, EXTRA = 16 << 20, 256 << 10
SOCKETS, RADIO, INSTALL = 0x230000, SHARED, SHARED + 0x10000
DISK = 512 << 20
NETWORKS = ["VIOLET LAB", "GUEST WIFI", {"name": "VIOLET HOME", "password": "violet-home"}]


def networks():
    """Radio's page: that it is there, then each network's identity and name, and its key."""
    wanted = json.loads(os.environ.get("VIOLET_NETWORKS") or json.dumps(NETWORKS))
    if not isinstance(wanted, list) or len(wanted) > 8:
        sys.exit("VIOLET_NETWORKS is a list of up to eight networks")
    page = bytearray(4096)
    page[0] = 1
    seen = {0, 1}
    for i, network in enumerate(wanted):
        network = network if isinstance(network, dict) else {"name": network}
        name, password = network["name"], network.get("password")
        if not re.fullmatch(r"[A-Z0-9 -]{1,16}", name):
            sys.exit(f"{name}: a network's name is up to 16 capitals, digits, spaces and dashes")
        identity = binascii.crc32(name.encode()) or 2
        if identity in seen:
            sys.exit(f"{name} is there twice")
        seen.add(identity)
        struct.pack_into("<I16s", page, 0x100 + 20 * i, identity, name.encode())
        if password is not None:
            if not 8 <= len(password) <= 63:
                sys.exit(f"{name}: a password has 8 to 63 characters")
            key = hashlib.pbkdf2_hmac("sha1", password.encode(), name.encode(), 4096, 32)
            struct.pack_into("<I32s", page, 0x200 + 36 * i, 3 if network.get("stalls") else 1, key)
    if fix := os.environ.get("VIOLET_QEMU_TEST_FIX"):
        latitude, longitude = (float(v) for v in fix.split(","))
        struct.pack_into("<I2d", page, 0x400, 0x47505331, latitude, longitude)
    return bytes(page)


def carry(pages, alive):
    """The apps' connections, until the phone is gone, and with it the other end of the pipe `alive`."""
    sys.path.insert(0, str(HERE))
    sys.dont_write_bytecode = True  # the app is signed: nothing new in it
    import emulator_push
    import net_relay
    # VioletOS for the Mac's companion is found in the repository, if this is still in its build folder.
    companion = next((p / "build/local-companion/connection.json" for p in HERE.parents if (p / "AGENTS.md").is_file()), None)
    if companion:
        net_relay.LOCAL_COMPANION = companion

    class Relay(net_relay.Relay):
        """Each start of the phone empties these pages: its header is written again, and old connections end."""
        HEADER = struct.pack("<IIIII", net_relay.MAGIC, 3, net_relay.SLOTS, net_relay.TX, net_relay.RX)

        def finish(self):
            if self.mem[:20] != self.HEADER and not self.stopped.is_set():
                for slot in range(net_relay.SLOTS):
                    self.drop(slot)
                self.mem[4:20] = self.HEADER[4:]
                self.mem[:4] = self.HEADER[:4]
            super().finish()

    relay = Relay(pages, SOCKETS)
    relay.start()
    if bundle := os.environ.get("VIOLET_EMULATOR_BUNDLE"):
        import threading
        what, file = bundle.rsplit("=", 1)
        name, _, title = what.partition(":")

        def install():
            with open(pages, "r+b") as f, mmap.mmap(f.fileno(), 0x11000, offset=INSTALL) as window:
                ok = emulator_push.push_memory(window, f"bundle/{name}\t{title}" if title else f"bundle/{name}", Path(file).read_bytes())
            print(f"install: {name} {'is there' if ok else 'was refused'}", flush=True)
        threading.Thread(target=install, daemon=True).start()
    while os.read(alive, 64):
        pass
    relay.stop()
    os.unlink(pages)


def prepare(words):
    """The phone's files; then what the app goes on with: its log, the disk, and QEMU's words, `words` at their end."""
    data = Path(os.environ.get("PIXEL_DATA") or HERE.parents[2] / "data").resolve()
    data.mkdir(parents=True, exist_ok=True)
    # One phone, one disk: the app and this program keep it open and locked. One that was just closed is still tidying up.
    disk = os.open(data / "disk", os.O_RDWR | os.O_CREAT, 0o600)
    for patience in range(20, -1, -1):
        try:
            fcntl.flock(disk, fcntl.LOCK_EX | fcntl.LOCK_NB)
            break
        except BlockingIOError:
            if not patience:
                sys.exit("The emulator is already open.")
            time.sleep(0.1)
    if os.fstat(disk).st_size < DISK:
        os.ftruncate(disk, DISK)
    pages = data / "pages"
    with open(pages, "wb") as f:
        f.truncate(SHARED + EXTRA)
        f.seek(RADIO)
        f.write(networks())
    log = os.open(data / "phone.log", os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_APPEND, 0o600)
    fcntl.flock(disk, fcntl.LOCK_SH)
    path = lambda p: str(p).replace(",", ",,")
    return pages, log, [
        str(data / "phone.log"), str(data / "disk"),
        "-name", "VioletOS on a Pixel 10a", "-M", f"pixel10a,pages={path(pages)},disk={path(data / 'disk')}",
        "-smp", "8", "-m", "8G", "-accel", "hvf", "-cpu", "host",
        "-kernel", str(HERE / "violetos.img"), "-dtb", str(HERE / "phone.dtb"),
        "-display", "cocoa,zoom-to-fit=on,zoom-interpolation=on,show-cursor=on", "-serial", "none", "-monitor", "none", *words]


def main():
    tell, alive = int(sys.argv[1]), int(sys.argv[2])
    try:
        pages, log, words = prepare(sys.argv[3:])
    except (SystemExit, OSError, ValueError) as why:
        os.write(tell, str(why).encode())
        sys.exit(1)
    os.dup2(log, 1)
    os.dup2(log, 2)
    with open(tell, "wb") as f:
        f.write("".join(w + "\0" for w in words).encode())
    os.setsid()
    carry(pages, alive)


if __name__ == "__main__":
    main()
