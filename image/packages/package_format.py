"""Wire formats shared with the supervisor. The factory catalog in a boot image
holds up to 1.9375 MiB (FACTORY_LIMIT); an installed one what its board's
banks hold (catalog_limit).

A package is a VPK2 record: header[24] | image[size] | signature trailer[80]
(sign.py). inspect() checks a record's shape; given the pinned keys it also
checks the publisher signature, as the supervisor does before running it.

The header's code word says how the image lies in memory without the package
carrying zeros (split_code): bits 12-19 are the code's size, whole 4 KiB pages;
bits 20-31 the zero bytes left out at the end of its last page; bits 0-11 the
blank pages the component starts with after its image (its .bss, and .data that
ends in zeros).

The header's ABI word also names the CPU architecture the image was built for:
0x64, AArch64, in the top byte (ARCH_ABI). The word is inside the signed
bytes, and the supervisor accepts only these exact words, so a package of the
retired 32-bit system (nothing in the top byte) is never loaded.
"""

import binascii
import struct

LIMIT = 1 << 20
# The Moto G Pure's installed catalogs: its catalog banks
# (system/package-manager/catalog_volume.rs LIMIT under package_catalog) and
# the supervisor's CATALOG_LIMIT. The banks end just below the installed apps
# at 20 MiB of boot_b, so this cannot grow without moving those.
HANDSET_LIMIT = 0x170000
# QEMU's installed catalogs: 2 MiB windows (targets/qemu64/supervisor.rs, tools/run.py) and
# two banks in the 4 MiB package disk.
QEMU_LIMIT = 0x1F0000
# The factory catalog of every image. It is part of the supervisor's
# image, not of a bank, so only the root task's window bounds it (ROOT_BYTES in
# targets/qemu64/stack.py and both handsets' builds), which leaves the
# supervisor's own code, data and stack more than a MiB beside it. On a handset
# it may be larger than catalog_limit: that image boots, but installing a
# single package (the supervisor then writes the whole set to a bank) is
# refused until the set fits one.
FACTORY_LIMIT = 0x1F0000


def catalog_limit(target):
    """The largest installed catalog the supervisor of `target` boots."""
    return {"moto": HANDSET_LIMIT, "qemu": QEMU_LIMIT, "pixel": QEMU_LIMIT}.get(target, LIMIT)


HEADER = 24
# "VSG1", key ID, security version, target tag, then the raw P-256 signature.
TRAILER = 80


# Services whose stack is outside their image (layout.rs own_stack) may
# fill 0x80000 bytes, the Open Runtime (24) 0xC0000; Runtime (3) 0x38000; the rest 0x3E000. The supervisor's own
# rule is catalog.rs `window`, which test_package_format.py compares.
# catalog.rs TOTAL - 1: the most records a catalog may hold (parse).
MAX_RECORDS = 31
OWN_STACK = (4, 5, 6, 7, 8, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31)


def split_code(word):
    """(code bytes in memory, blank pages after the image, zero bytes left out
    at the end of the code) of a header's code word."""
    return word & 0xFF000, word & 0xFFF, word >> 20


def code_word(code, blank=0, padding=0):
    if code % 4096 or code >= 1 << 20 or not 0 <= blank < 4096 or not 0 <= padding < 4096:
        raise ValueError("sizes do not fit the header's code word")
    return code | blank | padding << 20


def trim_zeros(image, code):
    """(image without its zeros, the code word). `image` runs from the code to
    the end of .bss; its blank tail and the padding of the code's last page go."""
    kept = max(len(image.rstrip(b"\0")), code)
    pages = lambda size: (size + 4095) // 4096
    # In steps of 8 bytes: the supervisor copies what follows from memory that
    # may be mapped as device memory, where words must stay aligned.
    padding = min(code - len(image[:code].rstrip(b"\0")), 4095) & ~7
    return image[:code - padding] + image[code:kept], code_word(code, pages(len(image)) - pages(kept), padding)


def package_window(identity):
    if identity == 3:
        return 0x38000
    if identity == 24:
        return 0xC0000
    return 0x80000 if identity in OWN_STACK else 0x3E000


# The architecture part of the ABI word: the top byte, 0x64 for AArch64 (a
# package of the retired 32-bit system has 0 there).
ARCH_ABI = 0x64 << 24
ARCH_MASK = 0xFF << 24


def package_abi(identity):
    # Runtime also boots as service workers using the supervisor's mailbox ABI.
    return (2 if identity == 3 else 1) | ARCH_ABI


# Moto G Pure Touch with a signed SHA-256 of its slot-owned firmware.
TOUCH_ASSETS_ABI = 6 | ARCH_ABI


# The Moto G Pure's Radio has 128 KiB (3), 192 KiB (4) or 4 MiB (7), the Moto G Play's 1 MiB (5) or 12 MiB (8).
RADIO_ABIS = (3, 4, 5, 7, 8)


def radio_abi(revision):
    """Radio's private-RAM ABIs, as mapped by the matching supervisor."""
    if revision not in RADIO_ABIS:
        raise ValueError(f"Radio's ABI is one of {RADIO_ABIS}")
    return revision | ARCH_ABI


def version(blob):
    """The security version in an inspected record's signature trailer."""
    return struct.unpack_from("<I", blob, len(blob) - TRAILER + 8)[0]


def inspect(blob, keys=None, target=None):
    """The record's component ID once its shape (and, given keys, its signature) checks out."""
    if len(blob) < HEADER + TRAILER:
        raise ValueError("truncated package")
    magic, abi, identity, code, size, crc = struct.unpack_from("<4s5I", blob)
    if magic == b"VPK1":
        raise ValueError("unsigned VPK1 package: rebuild it to get a signed VPK2")
    if magic == b"VPK2" and abi & ARCH_MASK != ARCH_ABI:
        other = "an unknown architecture" if abi & ARCH_MASK else "32-bit ARM"
        raise ValueError(f"unsupported package or ABI: built for {other}, not 64-bit ARM")
    if (
        magic != b"VPK2"
        or (abi != package_abi(identity)
            and not (identity == 4 and abi == TOUCH_ASSETS_ABI)
            and not (identity == 7 and abi in map(radio_abi, RADIO_ABIS)))
        or not (1 <= identity <= 8 or 10 <= identity <= 14 or 21 <= identity <= 31)
    ):
        raise ValueError("unsupported package or ABI")
    window = package_window(identity)
    code, blank, padding = split_code(code)
    if (not 0 < code <= size + padding or padding % 8
            or (size + padding + 4095) // 4096 * 4096 + blank * 4096 > window or len(blob) != HEADER + size + TRAILER):
        raise ValueError("invalid segment sizes")
    # Both end in a fixed footer, so neither has zeros to leave out.
    if (blank or padding) and (11 <= identity <= 14 or abi == TOUCH_ASSETS_ABI):
        raise ValueError("package with a footer cannot leave zeros out")
    if identity == 4 and abi == TOUCH_ASSETS_ABI and size - code < 32:
        raise ValueError("Touch package missing board asset digest")
    image = blob[HEADER : HEADER + size]
    if blob[HEADER + size : HEADER + size + 4] != b"VSG1" or not version(blob):
        raise ValueError("package has no signature trailer")
    if identity == 3 and size > 0x38000:
        raise ValueError("package overlaps its process stack")
    if binascii.crc32(image) != crc:
        raise ValueError("package checksum mismatch")
    if 11 <= identity <= 14:
        title = image[-16:].rstrip(b"\0")
        if (
            size > 65512
            or size < code + 20
            or image[-20:-16] != b"APP1"
            or not title
            or any(
                chr(ch) not in "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 -" for ch in title
            )
        ):
            raise ValueError("invalid application manifest")
    if keys is not None:
        from sign import verify

        verify(blob, keys, target)
    return identity


FLOOR_IDS = 32


def floor_record(floors):
    """The floor record that ends a catalog: {component ID: version}, or b"" when empty.

    The supervisor writes one into every catalog it composes: the highest
    version seen of each component where that is above the factory's, so a
    removed component leaves its version behind (verify.rs, Floors).
    """
    if not floors:
        return b""
    if any(not 0 <= i < FLOOR_IDS or not 0 < v < 1 << 32 for i, v in floors.items()):
        raise ValueError("invalid version floor")
    return struct.pack("<4sI", b"VFL1", len(floors)) + b"".join(struct.pack("<2I", i, v) for i, v in sorted(floors.items()))


def pack(packages, floors=None, limit=LIMIT):
    """A VCT1 catalog of `packages`."""
    records = {}
    for blob in packages:
        identity = inspect(blob)
        if identity in records:
            raise ValueError("duplicate package identity")
        records[identity] = blob
    # catalog.rs parse() takes at most TOTAL - 1 records (identities 1-31);
    # the handset's catalog has 16, more than the 15 services.
    if len(records) > MAX_RECORDS:
        raise ValueError("more packages than the supervisor takes")
    if not {1, 3, 4, 5} <= records.keys():
        raise ValueError("required component missing")
    for identity, floor in (floors or {}).items():
        if identity in records and version(records[identity]) < floor:
            raise ValueError("package is older than the catalog's version floor")
    body = bytearray()
    for _, blob in sorted(records.items()):
        body += blob
        body += bytes(-len(body) % 4)
    body += floor_record(floors)
    result = (
        struct.pack("<4s3I", b"VCT1", len(body), len(records), binascii.crc32(body))
        + body
    )
    if len(result) > limit:
        raise ValueError(f"catalog exceeds boot window ({len(result):#x} > {limit:#x})")
    return result


def _parse(data, limit=LIMIT):
    if len(data) < 16:
        raise ValueError("truncated catalog")
    magic, size, count, crc = struct.unpack_from("<4s3I", data)
    if (
        magic != b"VCT1"
        or size + 16 != len(data)
        or len(data) > limit
        or binascii.crc32(data[16:]) != crc
    ):
        raise ValueError("invalid catalog")
    pos = 16
    blobs = {}
    for _ in range(count):
        if pos + HEADER > len(data):
            raise ValueError("truncated package header")
        length = HEADER + struct.unpack_from("<I", data, pos + 16)[0] + TRAILER
        blob = data[pos : pos + length]
        identity = inspect(blob)
        if identity in blobs:
            raise ValueError("duplicate component")
        blobs[identity] = blob
        pos += (length + 3) & ~3
    record = {}
    if pos != len(data):
        # Only a floor record may follow the packages.
        if len(data) - pos < 16 or data[pos : pos + 4] != b"VFL1":
            raise ValueError("invalid catalog contents")
        entries = struct.unpack_from("<I", data, pos + 4)[0]
        if not 0 < entries <= FLOOR_IDS or len(data) - pos != 8 + 8 * entries:
            raise ValueError("invalid version floor record")
        for at in range(entries):
            identity, floor = struct.unpack_from("<2I", data, pos + 8 + 8 * at)
            record[identity] = floor
        if list(record) != sorted(record) or len(record) != entries:
            raise ValueError("invalid version floor record")
    # pack() refuses bad floors and packages below them; the bytes must match exactly.
    if pack(blobs.values(), record, limit) != data:
        raise ValueError("invalid catalog contents")
    return blobs, record


def unpack(data, limit=LIMIT):
    """{component ID: record} of a catalog."""
    return _parse(data, limit)[0]


def floors(data, limit=LIMIT):
    """{component ID: version} from a catalog's floor record (empty without one)."""
    return _parse(data, limit)[1]
