#!/usr/bin/env python3
"""Build the XT2163DL entry probe as a boot_b image (see ../README.md, "Boot path").

The kernel is an arm64 Image (magic "ARM\\x64" at 0x38, flags LE/4K/anywhere)
whose first word branches to a64.S at 0x1000. a64.S paints a band by exception
level, sets the RTC fast-boot flag and resets, so fastboot with reason "Reboot
mode set to fastboot" says the bootloader started it.

Output: probe-boot.img, probe-boot.simg and probe.json (the options, the
header's kernel_addr and both sha256s), so each probe run can be recorded
against the exact image it flashed (README, "Boot path").

probe-boot.simg is a sparse image that writes only the probe's blocks and leaves the rest of boot_b (the storage window and the
installed apps) as it is. Flash it with `fastboot flash boot_b probe-boot.simg`.
"""
import argparse
import gzip
import hashlib
import json
import struct
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT / "tools"))
import phone_image  # noqa: E402

STOCK = Path("/Users/rose/VioletOS/build/xt2163dl/S3RHS32.20-42-13-2-3-2/stock/boot.img")
A64_B_0x1000, A64_NOP = 0x14000000 | (0x1000 // 4), 0xD503201F


def text(obj):
    """The .text of a one-section AArch64 object without relocations."""
    d = obj.read_bytes()
    shoff, = struct.unpack_from("<Q", d, 0x28)
    size, count, names = struct.unpack_from("<HHH", d, 0x3a)
    secs = [struct.unpack_from("<IIQQQQIIQQ", d, shoff + i * size) for i in range(count)]
    table = secs[names][4]
    name = lambda s: d[table + s[0]:d.index(b"\0", table + s[0])].decode()
    for s in secs:
        if name(s).startswith(".rel"):
            raise SystemExit(f"{obj}: unexpected {name(s)}")
    code = next(s for s in secs if name(s) == ".text")
    return d[code[4]:code[4] + code[5]]


def layout(code):
    """The probe kernel: the arm64 Image header with a branch to 0x1000, and `code` there."""
    image = bytearray(0x1000)
    struct.pack_into("<II", image, 0, A64_B_0x1000, A64_NOP)
    image += code
    image += bytes(-len(image) % 4096)
    struct.pack_into("<QQQ", image, 8, 0, len(image), 0xa)  # text_offset, image_size, flags
    image[0x38:0x3c] = b"ARM\x64"
    return bytes(image)


def kernel(work):
    obj = work / "a64.o"
    subprocess.run(["clang", "--target=aarch64-none-elf", "-c", str(HERE / "a64.S"), "-o", str(obj)], check=True)
    return layout(text(obj))


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--gzip", action="store_true", help="ship the kernel as Image.gz")
    parser.add_argument("--kernel-addr", type=lambda v: int(v, 0), help="override the header's kernel_addr")
    parser.add_argument("--bootopt", help="replace the header's bootopt= (MediaTek LK reads its last field as the kernel's state, e.g. 64S3,32N2,64N2)")
    parser.add_argument("--stock", type=Path, default=STOCK)
    parser.add_argument("--out", type=Path, default=ROOT / "build/probe64")
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    payload = kernel(args.out)
    if args.gzip:
        payload = gzip.compress(payload, 9, mtime=0)
    name = b"TRAILER!!!\0"  # an empty newc ramdisk: v2 requires one
    cpio = b"070701" + b"".join(b"%08X" % v for v in (0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, len(name), 0)) + name
    cpio += bytes(-len(cpio) % 4)
    cpio += bytes(-len(cpio) % 512)
    boot = bytearray(phone_image.rebuild_v2(args.stock.read_bytes(), cpio, kernel=payload))
    boot += bytes(-len(boot) % 512)
    if args.kernel_addr is not None:
        struct.pack_into("<I", boot, 12, args.kernel_addr)
    if args.bootopt:
        line = boot[64:64 + 512].split(b"\0")[0]
        words = [w for w in line.split(b" ") if not w.startswith(b"bootopt=")]
        line = b" ".join([b"bootopt=" + args.bootopt.encode()] + words)
        if len(line) >= 512:
            raise SystemExit("command line too long")
        boot[64:64 + 512] = line + bytes(512 - len(line))
        # The v2 header's id (SHA-1 over the parts) does not cover the command line; LK does not check it.
    if len(boot) >= 16 << 20:
        raise SystemExit("probe image would reach the storage marker at 16 MiB")
    (args.out / "probe-boot.img").write_bytes(boot)
    block, total = 512, (32 << 20) // 512
    used = len(boot) // block
    sparse = (struct.pack("<IHHHHIIII", 0xED26FF3A, 1, 0, 28, 12, block, total, 2, 0)
              + struct.pack("<HHII", 0xCAC1, 0, used, 12 + len(boot)) + boot
              + struct.pack("<HHII", 0xCAC3, 0, total - used, 12))
    (args.out / "probe-boot.simg").write_bytes(sparse)
    kernel_addr, = struct.unpack_from("<I", boot, 12)
    record = {"gzip": args.gzip, "kernel_addr": f"{kernel_addr:#x}", "bootopt": args.bootopt, "stock": str(args.stock),
              "probe-boot.img": hashlib.sha256(boot).hexdigest(), "probe-boot.simg": hashlib.sha256(sparse).hexdigest()}
    (args.out / "probe.json").write_text(json.dumps(record, indent=2) + "\n")
    print(f"{args.out / 'probe-boot.simg'}: {len(boot)} bytes, sha256 {record['probe-boot.img']}; recorded in probe.json")


if __name__ == "__main__":
    main()
