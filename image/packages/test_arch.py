"""Host tests for the package build's architecture (make test-unit): milliseconds."""
from pathlib import Path
import struct
import sys
import unittest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import violet_arch


def elf(sections, elf_class=2):
    """A minimal ELF64 with section headers [(name, type, flags, addr, data)]."""
    names = b"\0" + b"".join(n.encode() + b"\0" for n, *_ in sections) + b".shstrtab\0"
    body, rows, at = b"", [], 64
    offset = 1
    for name, kind, flags, addr, data in sections:
        rows.append((offset, kind, flags, addr, at, len(data)))
        offset += len(name) + 1
        body += data
        at += len(data)
    rows.append((offset, 3, 0, 0, at, len(names)))
    body += names
    out = bytearray(64)
    out[:6] = b"\x7fELF" + bytes([elf_class, 1])
    struct.pack_into("<Q", out, 40, 64 + len(body))
    struct.pack_into("<3H", out, 58, 64, len(rows), len(rows) - 1)
    return bytes(out) + body + b"".join(struct.pack("<IIQQQQIIQQ", *row, 0, 0, 1, 0) for row in rows)


class Arch(unittest.TestCase):
    def test_there_is_one_architecture(self):
        for environ in ({}, {"VIOLET_ARCH": ""}, {"VIOLET_ARCH": "aarch64"}):
            self.assertEqual(violet_arch.check(environ), "aarch64")
        self.assertEqual(violet_arch.rust_target(), "aarch64-unknown-none")
        self.assertEqual(violet_arch.clang_flags(), ["--target=aarch64-none-elf", "-mcpu=cortex-a53", "-mgeneral-regs-only"])
        # Asking for another one stops the build instead of giving a 64-bit image under that name.
        for name in ("aarch32", "arm64", "riscv64", "AARCH64"):
            with self.assertRaisesRegex(SystemExit, "64-bit ARM"):
                violet_arch.check({"VIOLET_ARCH": name})

    def test_the_builder_takes_its_target_and_its_reader_from_here(self):
        builder = (HERE / "build.py").read_text()
        self.assertIn('"--target=" + violet_arch.rust_target()', builder)
        self.assertNotIn("aarch64-unknown-none", builder)
        self.assertIn("violet_arch.check()", builder)
        self.assertIn("violet_arch.sections(data)", builder)

    def test_sections_are_read_from_an_elf64(self):
        layout = [(".text", 1, 6, 0x100000, b"code" * 4), (".bss", 8, 3, 0x101000, b"")]
        data = elf(layout)
        rows, names = violet_arch.sections(data)
        self.assertEqual(names, 2)
        self.assertEqual(rows[0][1:4], (1, 6, 0x100000))
        self.assertEqual(rows[1][1:4], (8, 3, 0x101000))
        self.assertEqual(data[rows[0][4]:rows[0][4] + rows[0][5]], b"code" * 4)
        for bad in (elf(layout, elf_class=1), b"\x7fELF\x02\x02" + bytes(64), b"not an ELF file at all"):
            with self.assertRaises(ValueError):
                violet_arch.sections(bad)

    def test_the_builder_packages_a_linked_component(self):
        import build
        self.assertIn("*(.eh_frame*)", build.COMPONENT_SCRIPT)
        self.assertEqual(build.LINK_FLAGS, ["-z", "max-page-size=4096"])
        code = bytes(range(256)) * 16
        layout = [(".text", 1, 6, 0x100000, code), (".data", 1, 3, 0x101000, b"data"),
                  (".bss", 8, 3, 0x101004, b"\xff" * 12), (".comment", 1, 0, 0, b"not loaded")]
        size, image = build.package_image(elf(layout))
        self.assertEqual(size, 4096)
        self.assertEqual(bytes(image[:4096]), code)
        # .data, then .bss as zeroes (its file bytes are never copied).
        self.assertEqual(bytes(image[4096:]), b"data" + bytes(12))
        # The handset Radio's private RAM (NOBITS at 0x02800000) is left out of its image.
        radio = layout + [(".bss.private", 8, 3, 0x02800000, b"\xff" * 64)]
        self.assertEqual(len(build.package_image(elf(radio))[1]), 0x02800000 + 64 - 0x100000)
        self.assertEqual(build.package_image(elf(radio), 0x02800000)[1], image)
        for bad in ([(".text", 1, 6, 0x101000, code)], [(".text", 1, 6, 0x100000, code[:100])]):
            with self.assertRaises(ValueError):
                build.package_image(elf(bad))


if __name__ == "__main__":
    unittest.main()
