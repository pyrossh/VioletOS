"""Build VioletOS for the Google Pixel 10a (stallion): build/sel4/pixel/boot.img.

    python3 targets/pixel-10a/build.py [--out DIR] [--skip-apps]

The image is for `fastboot boot`, which runs it from the phone's memory and writes nothing to
the phone. README.md in this directory says how to try it and what does not work yet.
"""
import argparse
import hashlib
import importlib.util
import os
from pathlib import Path
import struct
import subprocess
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
for folder in ("targets/board", "image/packages", "tools", "targets/qemu64", "services/touch", "services/radio"):
    sys.path.insert(0, str(REPO / folder))

ROOT_BYTES = 0x300000  # memory.rs ROOT
CORES = 8
# boot_a and boot_b, which the bootloader's `fastboot boot` also reads as its limit.
BOOT_PARTITION = 64 << 20
# Apps of its own the phone starts with. The others come from Apps, once there is a network.
APPS_LEFT_OUT = ("ladybird", "community")


def module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    loaded = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(loaded)
    return loaded


def boot_image(kernel):
    """An Android boot image, header version 4: the kernel alone. The device tree and the rest of
    what a Pixel starts with come from its vendor_boot, which stays as it is."""
    page = 4096
    header = bytearray(page)
    header[:8] = b"ANDROID!"
    struct.pack_into("<I", header, 8, len(kernel))
    struct.pack_into("<I", header, 20, 1584)  # the header's own size
    struct.pack_into("<I", header, 40, 4)
    image = bytes(header) + kernel + bytes(-len(kernel) % page)
    if len(image) > BOOT_PARTITION:
        sys.exit(f"boot.img is {len(image) >> 20} MiB; the phone takes {BOOT_PARTITION >> 20}")
    return image


def root_key():
    """The development key of tools/root_key.py's form ("VRK1"): the same in every image, so it
    protects nothing. What it locks here is a disk in memory that a restart empties."""
    head = b"VRK1\x01\0\0\0" + hashlib.sha256(b"violetos-pixel-dev-root-key").digest()
    return head + hashlib.sha256(head).digest()[:24]


def build(out, skip_apps=False):
    import violet_arch
    violet_arch.check()
    from build_tls import build as build_crypto
    from firmware import prepare
    from sign import config as signing_config, summary, write_keys
    parent = module("violet_kernel_build", REPO / "kernel/sel4/build.py")
    qemu64 = module("qemu64_image_build", REPO / "targets/qemu64/build.py")
    packages = module("violet_package_build", REPO / "image/packages/build.py")
    stack = module("qemu64_stack_build", REPO / "targets/qemu64/stack.py")
    kernel_build = module("pixel_kernel_build", HERE / "kernel.py")
    loader_build = module("pixel_loader_build", HERE / "loader/build.py")

    out.mkdir(parents=True, exist_ok=True)
    out = out.resolve()
    rustc = stack.find_rustc("aarch64-unknown-none")
    os.environ["RUSTC"] = rustc
    os.environ["VIOLET_HOST_RUSTC"] = stack.find_rustc("aarch64-unknown-linux-musl")
    parent.fetch_shared(radio=False)
    kernel = kernel_build.build(out)
    cc, incs = qemu64.kernel_tools(kernel)
    ld, objcopy, nm = (qemu64._llvm_sibling(cc, n) for n in ("ld.lld", "llvm-objcopy", "llvm-nm"))
    common = [
        cc, *violet_arch.clang_flags(), "-mstrict-align", "-Oz", "-ffreestanding", "-fno-builtin", "-fno-stack-protector",
        "-fno-unwind-tables", "-fno-asynchronous-unwind-tables", "-fno-pic", "-ffunction-sections", "-fdata-sections",
    ]
    includes = ["-I", out, "-I", REPO / "platform/sel4/include", "-I", HERE, "-std=gnu11"]
    defines = ["-DNDEBUG", f"-DROOT_BYTES={ROOT_BYTES:#x}", f"-DVIOLET_CORES={CORES}", "-DVIOLET_QEMU", "-DVIOLET_PIXEL"]
    strings = REPO / "platform/sel4/loader/strings.c"
    bearssl = REPO / "build/sel4/bearssl-0.6/inc"

    def run(args):
        subprocess.run([str(a) for a in args], cwd=out, check=True)

    # The services, with this phone's drivers.
    prepare(out, "qemu", None)  # what touch.c's fixture needs; this controller carries its own firmware
    os.environ["VIOLET_FIRMWARE_RS"] = str(out / "firmware.rs")
    os.environ["VIOLET_CATALOG_VOLUME_RS"] = str(REPO / "system/package-manager/catalog_volume.rs")
    shims = []
    for source in (HERE / "poweroff.c", REPO / "services/touch/events.c", REPO / "services/storage/storage_ipc.c",
                   REPO / "platform/sel4/board/watchdog.c", strings):
        shims.append(out / f"component-{source.name}.o")
        run([*common, *incs, *defines, "-DVIOLET_COMPONENT", *includes, "-c", source, "-o", shims[-1]])
    packages.components(
        REPO, out, cc, common, incs, rustc, shims, target="pixel",
        storage_backend=HERE / "ramdisk.rs", touch_backend=HERE / "touch.rs", power_backend=HERE / "power.rs",
        radio_backend=HERE / "radio.rs", audio_backend=HERE / "audio.rs",
    )

    # The supervisor, with the services in it.
    (out / "catalog.S").write_text(
        '.section .rodata.catalog,"a"\n.balign 4\n.global builtin_catalog,builtin_catalog_end\n'
        'builtin_catalog: .incbin "catalog.bin"\nbuiltin_catalog_end:\n.balign 4\n'
        '.global recovery_manager\nrecovery_manager: .incbin "packages/package_manager.vpk"\n')
    run([*common, "-c", "catalog.S", "-o", "catalog.o"])
    signer = signing_config(REPO, "pixel")
    os.environ["VIOLET_PACKAGE_KEYS_RS"] = str(write_keys(signer, out))
    run([*common, "-I", bearssl, "-I", REPO / "services/radio/freestanding",
         "-c", REPO / "system/package-manager/verify_crypto.c", "-o", "verify-crypto.o"])
    rust = stack.rust_flags(rustc, {"cpu": "cortex-a53"})
    run([*rust, "--crate-type=lib", "--emit=obj", REPO / "system/package-manager/verify.rs", "-o", "package-verify.o"])
    run([*rust, "--crate-type=staticlib", HERE / "volume.rs", "-o", "volume.a"])
    run([*common, f"-DROOT_BYTES={ROOT_BYTES:#x}", "-c", REPO / "platform/sel4/loader/root64.S", "-o", "supervisor-entry.o"])
    for source in (strings, REPO / "system/supervisor/supervisor.c"):
        run([*common, *incs, *defines, *includes, "-c", source, "-o", source.stem + ".o"])
    (out / "root.ld").write_text(
        "ENTRY(_start)\nSECTIONS { . = 0x100000; .image : { KEEP(*(.entry)) *(.text*) *(.rodata*) "
        ". = ALIGN(4096); writable_start = .; *(.data*) *(.got*) *(.bss*) *(COMMON) image_end = .; } "
        "/DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) } }\n")
    run([ld, "--gc-sections", "-z", "max-page-size=4096", "-T", "root.ld", "supervisor-entry.o", "supervisor.o", "strings.o",
         "catalog.o", "volume.a", "package-verify.o", "verify-crypto.o", build_crypto(REPO, out, common)[1], "-o", "root.elf"])
    run([objcopy, "-O", "binary", "root.elf", "root.bin"])
    size = (out / "root.bin").stat().st_size
    if size > ROOT_BYTES - 8192:
        sys.exit(f"root.bin is {size} bytes; its place holds {ROOT_BYTES}")
    print(f"pixel root.bin: {size} bytes, entry {qemu64.symbols(nm, out / 'root.elf')['_start']:#x}")
    print(summary(signer))

    apps = out / "initfs.cpio"
    if not (skip_apps and apps.is_file()):
        build_apps(apps)
    (out / "root-key.bin").write_bytes(root_key())
    image = boot_image(loader_build.build(out / "loader", cc, rustc, {
        "kernel_elf": kernel / "kernel.elf", "root_bin": out / "root.bin", "root_key": out / "root-key.bin", "apps": apps}))
    (out / "boot.img").write_bytes(image)
    print(f"{out / 'boot.img'}: {len(image) / (1 << 20):.1f} MiB")
    return out / "boot.img"


def build_apps(path):
    from build_initfs import main as build_initfs
    ours = {
        # The apps as a release has them, smaller and faster than a development build's.
        "VIOLET_RELEASE_PARITY": "1",
        "VIOLET_OPEN_SKIP": ",".join(APPS_LEFT_OUT),
        "VIOLET_OPEN_LDSO": "1",
    }
    # What the caller set stays; nothing is left behind for a second image in the same process.
    added = {k: v for k, v in ours.items() if k not in os.environ}
    os.environ.update(added)
    try:
        build_initfs(path, compress=True)
    finally:
        for k in added:
            del os.environ[k]


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out", type=Path, default=REPO / "build/sel4/pixel")
    ap.add_argument("--skip-apps", action="store_true", help="keep the apps archive that is there")
    args = ap.parse_args()
    build(args.out, args.skip_apps)
