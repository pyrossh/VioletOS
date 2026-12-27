"""Host test for tools/elf_check.py (make test-unit; well under a second)."""
import struct
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import elf_check


NONE, RELATIVE, ABS64, GLOB_DAT = 0, 1027, 257, 1025


def header(kind, headers, machine=183):
    """An ELF64 header for `headers`, program headers as (type, flags, offset, vaddr, filesz, memsz, align), and them."""
    ident = b"\x7fELF\x02\x01\x01" + bytes(9)
    head = ident + struct.pack("<HHIQQQIHHHHHH", kind, machine, 1, 0x10000, 64, 0, 0, 64, 56, len(headers), 64, 0, 0)
    return head + b"".join(struct.pack("<IIQQQQQQ", t, flags, offset, vaddr, vaddr, filesz, memsz, align)
                           for t, flags, offset, vaddr, filesz, memsz, align in headers)


def elf(kind, segments, interp=None, machine=183):
    """A minimal ELF: PT_LOAD (vaddr, memsz, flags) and maybe PT_INTERP naming `interp`."""
    headers = [(1, flags, 0, vaddr, 0, memsz, 0x10000) for vaddr, memsz, flags in segments]
    path = b""
    if interp is not None:
        path = interp.encode() + b"\0"
        headers.append((3, 4, 64 + 56 * (len(headers) + 1), 0, len(path), len(path), 1))
    return header(kind, headers, machine) + path


def elf32(kind=3):
    """A 32-bit ARM program's header, as the retired 32-bit system's apps had."""
    ident = b"\x7fELF\x01\x01\x01" + bytes(9)
    head = ident + struct.pack("<HHIIIIIHHHHHH", kind, 40, 1, 0x10000, 52, 0, 0, 52, 32, 1, 40, 0, 0)
    return head + struct.pack("<8I", 1, 0, 0x10000, 0x10000, 0, 64, 5, 0x10000)


def static_pie(relocations, textrel=False, relr=None, relro=(0x30000, 0x1000), sealed=True, phdr=True, interp=None,
               wx=False, code_at=0x10000, data_at=0x30000):
    """A static position-independent executable as ld.lld lays one out with its
    default 64 KiB max-page-size: constants at 0 (the relocation table at
    0x1000, RELR at 0x1800), code at `code_at`, data at `data_at` holding the
    dynamic section, its first page RELRO (`relro`: vaddr, size; None for no
    PT_GNU_RELRO), with the start code's mark unless `sealed` is false. Each is in
    its own 64 KiB window, as the loader requires. `relocations` are
    (address, type); `relr` is a DT_RELR table."""
    table = b"".join(struct.pack("<QQq", address, kind, 0) for address, kind in relocations)
    packed = b"".join(struct.pack("<Q", w) for w in relr or [])
    tags = [(7, 0x1000), (8, len(table)), (9, 24)]
    if relr:
        tags += [(36, 0x1800), (35, len(packed)), (37, 8)]
    if textrel:
        tags.append((22, 0))
    dynamic = b"".join(struct.pack("<QQ", *t) for t in tags + [(0, 0)])
    headers = [(1, 4, 0, 0, 0x2000, 0x2000, 0x10000), (1, 5 | (2 if wx else 0), 0x2000, code_at, 0, 0x1000, 0x10000),
               (1, 6, 0x2000, data_at, 0x1000, 0x1000, 0x10000), (2, 6, 0x2000, data_at, len(dynamic), len(dynamic), 8)]
    path = b""
    if interp is not None:
        path = interp.encode() + b"\0"
        headers.append((3, 4, 0x1a00, 0x1a00, len(path), len(path), 1))
    if relro:
        headers.append((elf_check.PT_GNU_RELRO, 4, 0x2000, relro[0], relro[1], relro[1], 1))
    if phdr:
        headers.insert(0, (elf_check.PT_PHDR, 4, 64, 64, 56 * (len(headers) + 1), 56 * (len(headers) + 1), 8))
    image = bytearray(0x3000)
    blob = header(3, headers)
    image[:len(blob)] = blob
    image[0x1000:0x1000 + len(table)] = table
    image[0x1800:0x1800 + len(packed)] = packed
    image[0x1a00:0x1a00 + len(path)] = path
    image[0x2000:0x2000 + len(dynamic)] = dynamic
    if sealed:
        image[0x1c00:0x1c00 + len(elf_check.SEAL_MARK)] = elf_check.SEAL_MARK
    return bytes(image)


# Constants, code, RELRO and data, 64 KiB apart as lld lays them out.
SHIPPED = [(0x10000, 0xd8c, 4), (0x20d90, 0x8f60, 5), (0x39cf0, 0x310, 6), (0x49d30, 0x80c, 6)]
FIXED = "not position-independent (ET_EXEC): its code would be at the same address on every start"


def layout(segments):
    """What is wrong with these segments of a program that has nothing else."""
    return [why for why in elf_check.problems(elf_check.inspect(elf(2, segments))) if why != FIXED]


class ElfCheck(unittest.TestCase):
    def test_layout_like_the_shipped_apps_loads(self):
        self.assertEqual(layout(SHIPPED), [])
        self.assertFalse(elf_check.inspect(elf(2, SHIPPED))["pie"])
        self.assertTrue(elf_check.inspect(elf(3, SHIPPED))["pie"])

    def test_wx_segment(self):
        self.assertEqual(layout([(0x10000, 64, 7)]), ["a segment is writable and executable"])

    def test_code_and_data_in_one_hardware_page(self):
        why = ["code shares a 64 KiB page with data"]
        self.assertEqual(layout([(0x10000, 64, 5), (0x11000, 64, 6)]), why)
        # Constants in a page of code would be executable: refused like writable data.
        self.assertEqual(layout([(0x10000, 64, 5), (0x1f000, 64, 4)]), why)
        self.assertEqual(layout([(0x10000, 0x800, 4), (0x10800, 64, 5)]), why)
        self.assertEqual(layout([(0x10000, 64, 5), (0x10800, 64, 5)]), [])
        self.assertEqual(layout([(0x10000, 64, 5), (0x20000, 64, 4)]), [])
        # Rounded out to 4 KiB as the loader does: data ending at 0x1fff0 reaches 0x20000, not beyond.
        self.assertEqual(layout([(0x10000, 0xfff0, 6), (0x20000, 64, 5)]), [])
        self.assertEqual(layout([(0x10000, 0x10001, 6), (0x21000, 64, 5)]), why)

    def test_a_dynamically_linked_program_is_refused(self):
        for loader in ("/lib/ld-linux-aarch64.so.1", "/lib/ld-musl-aarch64.so.1"):
            self.assertEqual(elf_check.problems(elf_check.inspect(elf(3, SHIPPED, interp=loader))),
                             [f"dynamically linked against {loader} (there is no dynamic loader)"])

    def test_not_a_program(self):
        # Not ELF, cut short, a relocatable object, an empty header, x86-64, a 32-bit ARM program.
        for data in [b"", b"#!/bin/sh\n", elf(2, SHIPPED)[:40], elf(2, SHIPPED)[:100], elf(1, SHIPPED), b"\x7fELF\x02" + bytes(60),
                     elf(3, SHIPPED, machine=62), elf32()]:
            self.assertIsNone(elf_check.inspect(data))

    def test_check_refuses_a_fixed_base(self):
        files = {"apps/a": elf(2, SHIPPED), "apps/b": static_pie([]), "apps/notes.txt": b"hello"}
        with self.assertRaises(SystemExit) as refused:
            elf_check.check(files)
        self.assertIn(f"apps/a: {FIXED}", str(refused.exception))
        self.assertNotIn("apps/b", str(refused.exception))
        del files["apps/a"]
        elf_check.check(files)

    def test_a_static_pie_must_be_able_to_relocate_itself(self):
        ok = static_pie([(0x30010, RELATIVE), (0x30ff8, RELATIVE), (0, NONE)])
        info = elf_check.inspect(ok)
        self.assertTrue(info["pie"])
        self.assertEqual(info["relocations"], [(0x30010, RELATIVE), (0x30ff8, RELATIVE), (0, NONE)])
        self.assertEqual(elf_check.problems(info), [])
        elf_check.check({"apps/ok": ok})
        # A relative relocation in code or constants: the start code's write
        # would hit a read-only page and end the program before main. So would an
        # 8-byte patch that straddles the end of the writable segment.
        for address in (0x10040, 0x40, 0x30ffc, 0x30ffe, 0x31000, 0xffff_ffff_ffff_fff8):
            why = elf_check.problems(elf_check.inspect(static_pie([(0x30010, RELATIVE), (address, RELATIVE)])))
            self.assertEqual(why, ["1 relocation(s) patch memory that is not writable (it would fault as it starts)"], hex(address))
        # Anything that needs a symbol: the start code applies relative relocations only.
        why = elf_check.problems(elf_check.inspect(static_pie([(0x30010, ABS64), (0x30018, GLOB_DAT)])))
        self.assertEqual(why, ["relocations its start code cannot apply (types 257, 1025; only relative ones)"])
        self.assertEqual(elf_check.problems(elf_check.inspect(static_pie([], textrel=True))),
                         ["it has text relocations (code is never writable)"])
        # Packed relative relocations (DT_RELR): an address, then a bitmap of the words after it.
        packed = elf_check.inspect(static_pie([], relr=[0x30010, 0b1011]))
        self.assertEqual(packed["relocations"], [(0x30010, RELATIVE), (0x30018, RELATIVE), (0x30028, RELATIVE)])
        self.assertEqual(elf_check.problems(packed), [])
        self.assertEqual(elf_check.problems(elf_check.inspect(static_pie([], relr=[0x10010]))),
                         ["1 relocation(s) patch memory that is not writable (it would fault as it starts)"])
        # A table that is not in the file cannot be vouched for.
        broken = bytearray(ok)
        struct.pack_into("<Q", broken, 0x2000 + 8, 0x7000_0000)   # DT_RELA's address
        self.assertEqual(elf_check.problems(elf_check.inspect(bytes(broken))), ["its relocations cannot be read"])
        with self.assertRaises(SystemExit):
            elf_check.check({"apps/broken": bytes(broken)})
        with self.assertRaises(SystemExit):
            elf_check.check({"apps/symbolic": static_pie([(0x30010, GLOB_DAT)])})

    def test_code_and_data_of_a_static_pie_keep_their_own_windows(self):
        # The Open Runtime's W^X unit (vma.rs WINDOW, procmgr.rs load's
        # vma::mixed) is 64 KiB, though the hardware's pages are 4 KiB. Code
        # and data on different 4 KiB pages of one window (ld.lld -z
        # max-page-size=4096) are refused, as the loader refuses them.
        why = "code shares a 64 KiB page with data"
        self.assertIn(why, elf_check.problems(elf_check.inspect(static_pie([], code_at=0x2000))))
        self.assertIn(why, elf_check.problems(elf_check.inspect(static_pie([], data_at=0x13000, relro=(0x13000, 0x1000)))))
        self.assertEqual(elf_check.problems(elf_check.inspect(static_pie([], data_at=0x20000, relro=(0x20000, 0x1000)))), [])
        self.assertIn("a segment is writable and executable", elf_check.problems(elf_check.inspect(static_pie([], wx=True))))

    def test_a_static_pie_seals_its_relro(self):
        # What lld makes with -z relro, with the start code that seals it: loads.
        self.assertEqual(elf_check.problems(elf_check.inspect(static_pie([(0x30010, RELATIVE)]))), [])
        cases = [
            (dict(relro=None), "no PT_GNU_RELRO: its vtables and GOT would stay writable (link with -z relro)"),
            (dict(sealed=False), "it does not seal its RELRO read-only after relocating (start.rs's mark is missing, or PT_PHDR)"),
            (dict(phdr=False), "it does not seal its RELRO read-only after relocating (start.rs's mark is missing, or PT_PHDR)"),
            (dict(relro=(0x30000, 0x800)), "PT_GNU_RELRO does not end on a 4 KiB page: its last page would stay writable"),
            (dict(relro=(0x10000, 0x1000)), "PT_GNU_RELRO is not inside one writable segment"),
        ]
        for kwargs, why in cases:
            self.assertEqual(elf_check.problems(elf_check.inspect(static_pie([(0x30010, RELATIVE)], **kwargs))), [why], kwargs)
            with self.assertRaises(SystemExit):
                elf_check.check({"apps/x": static_pie([], **kwargs)})

    def test_the_start_code_carries_the_mark(self):
        source = (Path(__file__).resolve().parents[1] / "apps/lib/native/src/start.rs").read_text()
        self.assertIn('*b"' + elf_check.SEAL_MARK[:-1].decode() + '\\0"', source)

    def test_the_image_gate_reads_every_elf_file(self):
        import build_initfs
        fixed = elf(2, SHIPPED)
        for name in ("apps/x", "bin/x", "usr/bin/helper", "lib/x", "sbin/x", "apps/folder/tool"):
            with self.assertRaises(SystemExit, msg=name) as refused:
                build_initfs.release_gate({name: (fixed, 0o100755), "etc/hosts": (b"x", 0o100644)})
            self.assertIn(f"{name}: not position-independent", str(refused.exception))
        build_initfs.release_gate({"usr/bin/helper": (static_pie([]), 0o100755)})
        # A file the checker cannot read is refused, not skipped: a 32-bit program,
        # another machine's, an object, and one whose headers lie outside it.
        for name, data in (("apps/old", elf32()), ("apps/pc", elf(3, SHIPPED, machine=62))):
            with self.assertRaises(SystemExit) as refused:
                build_initfs.release_gate({name: (data, 0o100755)})
            self.assertIn(f"{name}: not a little-endian AArch64 ELF file", str(refused.exception))
        for name, data in (("apps/object", elf(1, SHIPPED)), ("apps/cut", elf(3, SHIPPED)[:100])):
            with self.assertRaises(SystemExit) as refused:
                build_initfs.release_gate({name: (data, 0o100755)})
            self.assertIn(f"{name}: tools/elf_check.py does not read it", str(refused.exception))


if __name__ == "__main__":
    unittest.main()
