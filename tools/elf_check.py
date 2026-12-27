"""What the Open Runtime's loader will make of a program (system/procmgr/procmgr.rs).

`inspect` reads an AArch64 ELF's program headers and dynamic relocations.
`problems` lists what makes the loader refuse it, or what would end it as it
starts: a segment both writable and executable, or code sharing a 64 KiB
window with any other segment (the Open Runtime's W^X unit, WINDOW below), or
a dynamic interpreter (there is none), or a fixed address (ET_EXEC), at which
its code would sit on every start, or a relocation its own start code
(apps/lib/native/src/start.rs) cannot apply: anything but a relative one, or
one that patches memory the program may not write (code and constants are
mapped read-only, so the patch would be the program's first and last fault),
or constant pointer tables left writable: those (vtables, function-pointer
tables, the GOT) sit in PT_GNU_RELRO, writable while the start code relocates
them, which then makes that range read-only. So a program needs PT_GNU_RELRO
ending on a 4 KiB page boundary, PT_PHDR (how the start code finds its load
address) and the start code's mark (SEAL_MARK).

`check` is the release gate tools/build_initfs.py runs over every program in
the image.
"""
import struct

# The unit of the code/data rule: the Open Runtime's W^X window (runtime/open/
# vma.rs WINDOW, which procmgr.rs load checks with vma::mixed), though the
# hardware's pages are 4 KiB. So a program whose code and data sit on
# different 4 KiB pages of one window is refused here, as the loader refuses it.
WINDOW = 0x10000
# The relocation types the start code applies.
R_NONE, R_RELATIVE = 0, 1027
WORD = 8
PT_PHDR, PT_GNU_RELRO = 6, 0x6474E552
# start.rs's VIOLET_RELRO_SEAL: the program seals its RELRO.
SEAL_MARK = b"violet:relro-seal:1\0"
# The most relocations looked at (a large program has tens of thousands).
MAX_RELOCATIONS = 1 << 22


def inspect(data):
    """None if `data` is not a little-endian AArch64 ELF executable, else
    {"pie": bool, "interp": None or the PT_INTERP path, "segments": [(start, end, flags)],
     "textrel": bool, "relocations": [(address, type)] or None if they cannot be read,
     "relro": (start, end) of PT_GNU_RELRO or None, "phdr": has PT_PHDR,
     "sealed": holds SEAL_MARK}."""
    if len(data) < 64 or data[:6] != b"\x7fELF\x02\x01":
        return None
    kind, machine = struct.unpack_from("<HH", data, 16)
    if machine != 183 or kind not in (2, 3):
        return None
    phoff, = struct.unpack_from("<Q", data, 32)
    phentsize, phnum = struct.unpack_from("<HH", data, 54)
    if phentsize < 56 or phoff + phentsize * phnum > len(data):
        return None
    segments, interp, files, dynamic, relro, phdr = [], None, [], None, None, False
    for i in range(phnum):
        ptype, flags, offset, vaddr, _paddr, filesz, memsz, _align = struct.unpack_from("<IIQQQQQQ", data, phoff + i * phentsize)
        if ptype == 3:
            raw = data[offset:offset + filesz]
            interp = raw[:-1].decode(errors="replace") if raw.endswith(b"\0") and len(raw) == filesz else "(bad PT_INTERP)"
        if ptype == 2:
            dynamic = (offset, filesz)
        if ptype == PT_GNU_RELRO:
            relro = (vaddr, vaddr + memsz)
        phdr |= ptype == PT_PHDR
        if ptype == 1 and memsz:
            segments.append((vaddr, vaddr + memsz, flags))
            files.append((vaddr, offset, filesz))
    textrel, relocations = _dynamic(data, dynamic, files)
    return {"pie": kind == 3, "interp": interp, "segments": segments, "textrel": textrel, "relocations": relocations,
            "relro": relro, "phdr": phdr, "sealed": SEAL_MARK in data}


def _dynamic(data, dynamic, files):
    """(has text relocations, [(address, type)]) from PT_DYNAMIC; the list is
    None if a table lies outside the file or is in a form not read here."""
    if dynamic is None:
        return False, []

    def at(vaddr, size):
        """The file offset of `size` bytes at `vaddr`, or None."""
        for start, offset, filesz in files:
            if start <= vaddr and vaddr + size <= start + filesz:
                return offset + vaddr - start
        return None

    offset, size = dynamic
    if offset + size > len(data):
        return False, None
    tags = {}
    for k in range(size // (2 * WORD)):
        tag, value = struct.unpack_from("<QQ", data, offset + 2 * WORD * k)
        if tag == 0:
            break
        tags.setdefault(tag, value)
    # DT_TEXTREL, or DF_TEXTREL in DT_FLAGS.
    textrel = 22 in tags or bool(tags.get(30, 0) & 4)
    out = []
    # (table, its size, entry size): DT_REL, DT_RELA, DT_JMPREL (REL unless DT_PLTREL says RELA).
    # Elf64_Rel is 16 bytes, Elf64_Rela 24, and the type is r_info's low 32 bits.
    rel, rela = 2 * WORD, 3 * WORD
    tables = [(tags.get(17), tags.get(18, 0), rel), (tags.get(7), tags.get(8, 0), rela),
              (tags.get(23), tags.get(2, 0), rela if tags.get(20) == 7 else rel)]
    for table, total, entry in tables:
        if table is None or total == 0:
            continue
        where = at(table, total)
        if where is None or total // entry > MAX_RELOCATIONS:
            return textrel, None
        for k in range(total // entry):
            address, info = struct.unpack_from("<QQ", data, where + entry * k)
            out.append((address, info & 0xffffffff))
    # DT_RELR: packed relative relocations (an address word, then bitmaps of the words after it).
    if tags.get(36) is not None and tags.get(35, 0):
        where = at(tags[36], tags[35])
        if where is None or tags[35] // WORD > MAX_RELOCATIONS:
            return textrel, None
        base, bits = 0, 8 * WORD - 1
        for k in range(tags[35] // WORD):
            entry, = struct.unpack_from("<Q", data, where + WORD * k)
            if entry & 1 == 0:
                out.append((entry, R_RELATIVE))
                base = entry + WORD
            else:
                out += [(base + WORD * bit, R_RELATIVE) for bit in range(bits) if entry >> (bit + 1) & 1]
                base += WORD * bits
            if len(out) > MAX_RELOCATIONS:
                return textrel, None
    return textrel, out


def problems(info):
    """Why the loader would refuse this program, or why it would end as it
    starts (empty: it loads and its start code can relocate it)."""
    found = []
    if info["interp"] is not None:
        found.append(f"dynamically linked against {info['interp']} (there is no dynamic loader)")
    if not info["pie"]:
        found.append("not position-independent (ET_EXEC): its code would be at the same address on every start")
    if any(flags & 3 == 3 for _, _, flags in info["segments"]):
        found.append("a segment is writable and executable")
    code, data = set(), set()
    for start, end, flags in info["segments"]:
        # The loader rounds a segment out to 4 KiB; the W^X window is 64 KiB.
        first, last = (start & ~0xfff) // WINDOW, (((end + 0xfff) & ~0xfff) - 1) // WINDOW
        (code if flags & 1 else data).update(range(first, last + 1))
    if code & data:
        found.append(f"code shares a {WINDOW // 1024} KiB page with data")
    if info.get("textrel"):
        found.append("it has text relocations (code is never writable)")
    if info["pie"] and info["interp"] is None:
        # It relocates itself before main, with no loader's help.
        relocations = info.get("relocations")
        if relocations is None:
            found.append("its relocations cannot be read")
        else:
            writable = sorted((start, end) for start, end, flags in info["segments"] if flags & 2)
            kinds = sorted({kind for _, kind in relocations} - {R_NONE, R_RELATIVE})
            if kinds:
                found.append(f"relocations its start code cannot apply (types {', '.join(map(str, kinds))}; only relative ones)")
            stray = sum(1 for address, kind in relocations if kind == R_RELATIVE
                        and not any(start <= address and address + WORD <= end for start, end in writable))
            if stray:
                found.append(f"{stray} relocation(s) patch memory that is not writable (it would fault as it starts)")
        # Its constant pointer tables must not stay writable after relocation.
        relro = info.get("relro")
        if relro is None:
            found.append("no PT_GNU_RELRO: its vtables and GOT would stay writable (link with -z relro)")
        else:
            start, end = relro
            if not any(s <= start and end <= e for s, e, flags in info["segments"] if flags & 2):
                found.append("PT_GNU_RELRO is not inside one writable segment")
            if end % 0x1000:
                found.append("PT_GNU_RELRO does not end on a 4 KiB page: its last page would stay writable")
            if not info.get("sealed") or not info.get("phdr"):
                found.append("it does not seal its RELRO read-only after relocating (start.rs's mark is missing, or PT_PHDR)")
    return found


def check(files):
    """`files` maps a name to a program's bytes. Raises SystemExit naming
    every program the loader would refuse."""
    refused = []
    for name, data in sorted(files.items()):
        info = inspect(data)
        if info is not None and (why := problems(info)):
            refused.append(f"{name}: {'; '.join(why)}")
    if refused:
        raise SystemExit("the Open Runtime would refuse to load:\n  " + "\n  ".join(refused))


if __name__ == "__main__":
    # python3 tools/elf_check.py FILE...: say what each program is.
    import sys
    from pathlib import Path
    bad = 0
    for path in sys.argv[1:]:
        info = inspect(Path(path).read_bytes())
        if info is None:
            print(f"{path}: not an AArch64 executable")
            continue
        why = problems(info)
        bad += bool(why)
        print(f"{path}: {'; '.join(why) if why else 'PIE, loads'}")
    sys.exit(1 if bad else 0)
