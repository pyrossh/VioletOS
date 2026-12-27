"""What the hardware page tables can hold for open apps (make test-unit; about a second).

Two properties, followed from the Rust callers down to the page-table entry:

- The Open Runtime's own view of app memory (and its heap) is never
  executable: nothing an app wrote can run inside the runtime.
- No page of an app is ever writable and executable.

The chain has three links, and each is checked here against the shipped
source, not a copy of it:

1. Every page the Open Runtime maps is mapped in runtime/open/sel4.rs, with
   `map` of platform/sel4/sel4.rs. Each function there that maps a page is
   compiled for this machine as it is, over a stand-in for the kernel that
   does with the message what the kernel does (seL4 17, aarch64:
   maskVMRights, then the AP and UXN bits of the entry). Every combination of
   the function's flags is run; none gives a user-writable, executable entry.
   None of VioletOS's kernel patches touches that code.
2. runtime/open/sys.rs is the only caller of those functions; its wrappers
   pass the flags through unchanged.
3. The callers of the wrappers: the runtime's own page directory (SLOT_PD)
   is only ever mapped with `exec` false, and the one caller that can ask
   for an executable page (procmgr.rs `set`) takes `writable` and `exec` from
   two different values of one variable.

4. The supervisor (system/supervisor/supervisor.c and the headers it
   includes) maps frames straight into other processes' page directories,
   the Open Runtime's among them (shared buffers, the scanout, the camera,
   its stack and package). Every one of its seL4_ARM_Page_Map calls outside
   its own page directory (bootstrap.pd) passes ExecuteNever, traced through
   an `attrs` variable to every value it is given, except private_page's
   mapping of a package's code, which is then read-only.

procmgr.rs's decisions (which page gets which rights, through every mmap,
mprotect, fault and fork) are tested in tests/memprot_host.rs, whose stand-in
`page_map` panics on a writable and executable request. The real page tables
can only be read in the guest: see README.md, "Memory protection".

If this test fails after a change to how pages are mapped, the change needs
the same audit: the message says which link no longer matches.
"""
import itertools
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SHIM = ROOT / "runtime/open/sel4.rs"
SYS = ROOT / "runtime/open/sys.rs"
# The process manager (system/procmgr), which maps app pages since the
# split, has its own shim and wrappers with the same shapes (pm_page_map).
PM_SHIM = ROOT / "system/procmgr/sel4.rs"
# The calls both make, and the numbers they are compiled with.
SEL4 = ROOT / "platform/sel4/sel4.rs"
sys.path.insert(0, str(SEL4.parent))
import sel4_numbers  # noqa: E402
PM_SYS = ROOT / "system/procmgr/sys.rs"
# Everything compiled into the Open Runtime or the process manager that could
# map a page: their own sources and the ones they take by #[path].
SOURCES = ["runtime/open", "runtime/arch", "system/supervisor", "system/sentinel", "services/sentinel", "system/procmgr"]
# The supervisor's C, which maps pages into every process (link 4).
SUPERVISOR_C = ["system/supervisor", "platform/sel4/board"]

# The kernel as far as mapping goes, behind the shims' own entry to it (cfg sel4_traced).
STAND_IN = r"""
#[path = "@SHIM@"] mod open;
#[path = "@PM_SHIM@"] mod pm;
#[allow(dead_code)] mod numbers { include!(env!("VIOLET_SEL4_RS")); }
const KERNEL_ONLY: u64 = 0;
const READ_WRITE: u64 = 1;
const READ_ONLY: u64 = 3;
/// The rights of the frame capability being mapped (a fresh frame is read-write), and what the
/// last mapping made: AP, UXN, cached, how many mappings.
static mut FRAME: u64 = READ_WRITE;
static mut MADE: (u64, bool, bool, u32) = (0, false, false, 0);
static mut WORDS: [u64; 128] = [0; 128];
#[no_mangle] static mut __sel4_ipc_buffer: *mut u64 = std::ptr::null_mut();
#[no_mangle] static tk_on: u32 = 0;
#[no_mangle] extern "C" fn timekeeper_arm_ticks(_: u32) {}
#[no_mangle] extern "C" fn watch_note(_: u32, _: u32, _: u32) {}
/// src/arch/arm/64/kernel/vspace.c, in a kernel not built as a hypervisor: maskVMRights, then
/// makeUserPagePTE. AP[2:1] is the rights (APFromVMRights), UXN the ExecuteNever attribute (bit
/// 2) or a frame capability without read.
#[no_mangle]
unsafe extern "C" fn sel4_traced(call: i64, _: *mut u64, tag: *mut u64, regs: *mut [u64; 4], _: *mut u64) {
    assert_eq!((call, *tag >> 12, *tag & 0x7f), (numbers::SYS_CALL, numbers::PAGE_MAP, 3), "not one page mapping");
    let [_, rights, attributes, _] = *regs;
    let (read, write) = (rights >> 1 & 1 != 0, rights & 1 != 0);
    let ap = match FRAME {
        READ_ONLY if read => READ_ONLY,
        READ_WRITE if read => if write { READ_WRITE } else { READ_ONLY },
        _ => KERNEL_ONLY,
    };
    MADE = (ap, attributes & 4 != 0 || FRAME == KERNEL_ONLY, attributes & 1 != 0, MADE.3 + 1);
    *tag = 0;
}
fn main() {
    unsafe {
        __sel4_ipc_buffer = std::ptr::addr_of_mut!(WORDS).cast();
        for frame in [READ_ONLY, READ_WRITE] {
            FRAME = frame;
@CALLS@
        }
    }
}
"""


def mapping_functions():
    """(text, [(name, [parameter names], source text)]) for every function of the shims that maps a page."""
    text = SHIM.read_text() + PM_SHIM.read_text()
    found = []
    for m in re.finditer(r'^unsafe extern "C" fn (\w+)\(([^)]*)\)[^{\n]*\{\n.*?^\}\n', text, re.S | re.M):
        if MAPS.search(m.group(0)):
            names = [p.split(":")[0].strip() for p in m.group(2).split(",")]
            found.append((m.group(1), names, m.group(0)))
    return text, found


# A page mapped with sel4.rs, whichever way.
MAPS = re.compile(r"\bsel4::(?:map|page_map)\(")


def run_shim(functions):
    """Run every mapping function with every combination of its flags (the
    parameters after frame, pd, va), for a read-write and a read-only frame.
    Returns {(name, flags..., frame rights): (ap, uxn, cached)}."""
    lines = []
    for name, names, _ in functions:
        for values in itertools.product((0, 1), repeat=len(names[3:])):
            args = ", ".join(["1", "2", "0x10000", *map(str, values)])
            label = json.dumps(json.dumps([name, *values]))
            lines.append(f'            MADE.3 = 0; assert_eq!({name.split("_")[0]}::{name}({args}), 0); let m = MADE; '
                         f'println!("{{}}\\t{{}}\\t{{}}\\t{{}}\\t{{}}\\t{{}}", {label}, FRAME, m.3, m.0, m.1 as u8, m.2 as u8);')
    program = STAND_IN.replace("@SHIM@", str(SHIM)).replace("@PM_SHIM@", str(PM_SHIM)).replace("@CALLS@", "\n".join(lines))
    with tempfile.TemporaryDirectory(prefix="violet-page-rights-") as work:
        source, binary, numbers = Path(work) / "shim.rs", Path(work) / "shim", Path(work) / "numbers.rs"
        # The shims' functions are private to their files; here main calls them.
        for shim, name in ((SHIM, "open.rs"), (PM_SHIM, "pm.rs")):
            text = re.sub(r'^unsafe extern "C" fn', 'pub unsafe extern "C" fn', shim.read_text(), flags=re.M)
            text = re.sub(r'^#\[path = "[^"]*"\]', f'#[path = "{SEL4}"]', text, count=1, flags=re.M)
            (Path(work) / name).write_text(text)
            program = program.replace(str(shim), name)
        source.write_text(program)
        # Any numbers do, as long as they differ: the stand-in reads the same ones.
        numbers.write_text(sel4_numbers.constants({name: i + 1 for i, name in enumerate(sel4_numbers.NUMBERS)}))
        subprocess.run([os.environ.get("RUSTC") or "rustc", "--edition=2021", "--cfg", "sel4_traced", "-Awarnings", str(source), "-o", str(binary)],
                       check=True, env={**os.environ, "VIOLET_SEL4_RS": str(numbers)})
        out = subprocess.run([str(binary)], check=True, capture_output=True, text=True).stdout
    table = {}
    for line in out.splitlines():
        label, frame, maps, ap, uxn, cached = line.split("\t")
        assert maps == "1", f"{label}: expected exactly one page mapping, saw {maps}"
        table[(*json.loads(label), int(frame))] = (int(ap), int(uxn), int(cached))
    return table


def calls(text, name):
    """The argument lists of every call of `name` in Rust `text` (not its definition or declaration)."""
    out = []
    for m in re.finditer(r"(?<![\w.])(?:\w+::)*" + name + r"\(", text):
        line_start = text.rfind("\n", 0, m.start()) + 1
        if re.search(r"\bfn\s+$", text[line_start:m.start()] + " ") or text[line_start:m.start()].rstrip().endswith("fn"):
            continue
        depth, at, args, piece = 1, m.end(), [], ""
        while depth:
            c = text[at]
            depth += c in "([{"
            depth -= c in ")]}"
            if depth == 1 and c == ",":
                args.append(piece.strip())
                piece = ""
            elif depth:
                piece += c
            at += 1
        args.append(piece.strip())
        out.append((text.count("\n", 0, m.start()) + 1, args))
    return out


def enclosing_fn(text, line):
    """The source of the function around `line` (1-based), by its `fn` line."""
    lines = text.splitlines()
    start = next(i for i in range(line - 1, -1, -1) if re.match(r"\s*(pub(\([a-z]+\))? )?(unsafe )?fn \w+", lines[i]))
    return "\n".join(lines[start:line])


def c_function(text, line):
    """The C function around `line` (1-based): from its header (a line at
    column 0 with a parenthesis, not a declaration) to `line`."""
    lines = text.splitlines()
    start = next(i for i in range(line - 1, -1, -1)
                 if re.match(r"(?:static )?[A-Za-z_][\w\s*]*\b\w+\(", lines[i]) and not lines[i].rstrip().endswith(";"))
    end = next((i for i in range(line, len(lines)) if lines[i].startswith("}")), len(lines) - 1)
    return "\n".join(lines[start:end + 1])


def runtime_sources():
    for folder in SOURCES:
        for path in sorted((ROOT / folder).rglob("*.rs")) if (ROOT / folder).is_dir() else []:
            if "tests" not in path.relative_to(ROOT).parts and not path.name.startswith("test_"):
                yield path


READ_WRITE, READ_ONLY = 1, 3             # AP[2:1], and the kernel's VMReadWrite and VMReadOnly
USER_WRITE = lambda ap: ap == READ_WRITE                # noqa: E731
USER_READ = lambda ap: ap in (READ_WRITE, READ_ONLY)    # noqa: E731
USER_EXEC = lambda uxn: not uxn          # noqa: E731  UXN alone decides: a page can be executed without being readable


class PageRights(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.shim_text, cls.functions = mapping_functions()
        cls.table = run_shim(cls.functions)

    def test_link_1_every_mapping_the_shim_can_make(self):
        # All of the shim's page mappings were found and run.
        self.assertEqual(len(MAPS.findall(self.shim_text)), len(self.functions),
                         "sel4.rs maps a page somewhere this test does not run")
        # And no other Rust of the phone maps one: sel4.rs is taken by these two and the transport.
        users = [path for path in subprocess.run(["git", "grep", "-l", "--untracked", "-F", "platform/sel4/sel4.rs\"]", "--", "*.rs"],
                                                 cwd=ROOT, capture_output=True, text=True).stdout.splitlines()]
        self.assertEqual(sorted(users), ["runtime/open/sel4.rs", "runtime/transport.rs", "system/procmgr/sel4.rs"])
        self.assertIsNone(MAPS.search((ROOT / "runtime/transport.rs").read_text()))
        self.assertIn("open_page_map", [name for name, _, _ in self.functions])
        self.assertIn("pm_page_map", [name for name, _, _ in self.functions])
        # The process manager's maps exactly as the runtime's did.
        for key, entry in self.table.items():
            if key[0] == "open_page_map":
                self.assertEqual(self.table[("pm_page_map", *key[1:])], entry, key)
        for name, names, _ in self.functions:
            self.assertEqual(names[:3], ["frame", "pd", "va"], f"{name}: unexpected parameters {names}")
        for key, (ap, uxn, _) in self.table.items():
            # W^X in the entry itself, whatever the caller asked for.
            self.assertFalse(USER_WRITE(ap) and USER_EXEC(uxn), f"{key}: a writable and executable page-table entry")
            # A read-only frame capability can only tighten the mapping.
            if key[-1] == READ_ONLY:
                self.assertFalse(USER_WRITE(ap), f"{key}: a read-only frame mapped writable")

    def test_link_1_open_page_map_gives_exactly_what_is_asked(self):
        names = next(names for name, names, _ in self.functions if name == "open_page_map")
        self.assertEqual(names[3:], ["writable", "cached", "exec"], "open_page_map's flags changed: audit its callers again")
        for writable, cached, execute in itertools.product((0, 1), repeat=3):
            ap, uxn, is_cached = self.table[("open_page_map", writable, cached, execute, READ_WRITE)]
            self.assertTrue(USER_READ(ap))
            self.assertEqual(USER_WRITE(ap), bool(writable))
            # Executable only if asked, and never together with writable.
            self.assertEqual(USER_EXEC(uxn), bool(execute and not writable), (writable, cached, execute))
            self.assertEqual(bool(is_cached), bool(cached))
        # The three mappings the runtime makes: its own view of the pool,
        # an app's data, an app's code.
        self.assertEqual(self.table[("open_page_map", 1, 1, 0, READ_WRITE)][:2], (READ_WRITE, 1), "read-write, Execute-Never")
        self.assertEqual(self.table[("open_page_map", 0, 1, 0, READ_WRITE)][:2], (READ_ONLY, 1), "read-only, Execute-Never")
        self.assertEqual(self.table[("open_page_map", 0, 1, 1, READ_WRITE)][:2], (READ_ONLY, 0), "read-only, executable")

    def test_link_1_the_kernel_maps_as_upstream_does(self):
        # The stand-in above is upstream's code: no patch of ours changes the
        # functions it stands for (their names appear in no line and no hunk
        # header), and no kernel is built as a hypervisor, whose entries have
        # other AP values.
        patches = [p for folder in ("kernel", "targets") for p in (ROOT / folder).rglob("*.patch")]
        self.assertGreaterEqual(len(patches), 8, "the kernels' patches were not found")
        for path in patches:
            for name in ("maskVMRights", "makeUserPagePTE", "APFromVMRights", "vm_rights"):
                self.assertNotIn(name, path.read_text(), f"{path.relative_to(ROOT)} changes how rights become page-table bits")
        self.assertIn('"-DKernelArmHypervisorSupport=OFF"', (ROOT / "kernel/sel4/aarch64/build.py").read_text())
        self.assertIn('"KernelArmHypervisorSupport": "OFF"', (ROOT / "targets/moto-g-play-2024/build.py").read_text())

    def test_link_2_sys_rs_passes_the_flags_through(self):
        for sys_rs, shim_fn in ((PM_SYS, "pm_page_map"),):
            text = sys_rs.read_text()
            seen = calls(text, shim_fn)
            self.assertTrue(seen, f"{sys_rs.name} no longer calls {shim_fn}")
            for line, args in seen:
                self.assertRegex(enclosing_fn(text, line), r"pub fn page_map\(frame: u32, pd: u32, va: u64, writable: bool, exec: bool\)")
                self.assertEqual(args[3:], ["writable as i32", "1", "exec as i32"])
        text = SYS.read_text()
        seen = calls(text, "open_page_map")
        self.assertTrue(seen, "sys.rs no longer calls open_page_map: audit the new path")
        for line, args in seen:
            where = enclosing_fn(text, line)
            self.assertEqual(len(args), 6, f"sys.rs:{line}")
            writable, cached, execute = args[3:]
            if execute == "exec as i32":
                # page_map: the caller's own two booleans, cached.
                self.assertRegex(where, r"pub fn page_map\(frame: u32, pd: u32, va: u64, writable: bool, exec: bool\)", f"sys.rs:{line}")
                self.assertEqual((writable, cached), ("writable as i32", "1"), f"sys.rs:{line}")
            else:
                # Anything else (device memory) is never executable.
                self.assertEqual(execute, "0", f"sys.rs:{line}: an executable mapping this test does not know")
        # No other Rust file reaches the shim's mapping functions.
        for path in runtime_sources():
            if path not in (SYS, PM_SYS):
                for name, _, _ in self.functions:
                    self.assertEqual(calls(path.read_text(), name), [], f"{path.relative_to(ROOT)} calls {name} directly")

    def test_link_3_who_asks_for_what(self):
        vma = (ROOT / "runtime/open/vma.rs").read_text()
        hw = {name: int(value) for name, value in re.findall(r"pub const (HW_\w+): u8 = (\d+);", vma)}
        self.assertNotEqual(hw["HW_RW"], hw["HW_RX"])
        own, executable = [], []
        for path in runtime_sources():
            text = path.read_text()
            rel = str(path.relative_to(ROOT))
            for line, args in calls(text, "page_map"):
                self.assertEqual(len(args), 5, f"{rel}:{line}")
                _, pd, _, writable, execute = args
                if pd == "SLOT_PD" or "SLOT_PD" in pd:
                    own.append((rel, writable, execute))
                    # The runtime's own address space: never executable.
                    self.assertEqual(execute, "false", f"{rel}:{line}: the runtime maps memory executable in its own address space")
                elif execute != "false":
                    executable.append(rel)
                    # The one caller that can ask for code: procmgr.rs `set`,
                    # where one value cannot equal both HW_RW and HW_RX.
                    self.assertEqual(rel, "system/procmgr/procmgr.rs", f"{rel}:{line}: a new caller that can map executable pages")
                    self.assertEqual((writable, execute), ("w", "x"), f"{rel}:{line}")
                    self.assertIn("let (w, x) = (hw == HW_RW, hw == HW_RX);", enclosing_fn(text, line), f"{rel}:{line}")
                    self.assertNotIn("SLOT_PD", enclosing_fn(text, line))
            for line, args in calls(text, "device_map"):
                self.assertEqual(len(args), 3, f"{rel}:{line}")
        # The view of the pool is there, writable and not executable; app code has one source.
        self.assertIn(("runtime/open/pool.rs", "true", "false"), own)
        self.assertEqual(executable, ["system/procmgr/procmgr.rs"])
        # And procmgr.rs is compiled into the process manager only, not the
        # Open Runtime (runtime/open/mod.rs takes memory.rs, its client).
        mod = (ROOT / "runtime/open/mod.rs").read_text()
        self.assertNotIn("procmgr/procmgr.rs", mod)
        # procmgr.rs never names the runtime's page directory at all.
        self.assertNotIn("SLOT_PD", (ROOT / "system/procmgr/procmgr.rs").read_text())


    def test_link_4_the_supervisors_mappings_are_execute_never(self):
        files = [p for folder in SUPERVISOR_C for p in sorted((ROOT / folder).glob("*.[ch]"))]
        own, checked, code = 0, 0, 0
        for path in files:
            text = path.read_text()
            rel = str(path.relative_to(ROOT))
            for line, args in calls(text, "seL4_ARM_Page_Map"):
                self.assertEqual(len(args), 5, f"{rel}:{line}")
                _, pd, _, rights, attrs = (" ".join(a.split()) for a in args)
                if pd == "bootstrap.pd":
                    own += 1        # the supervisor's own address space
                    continue
                checked += 1
                function = c_function(text, line)
                if attrs == "attrs":
                    # Every value the variable gets carries ExecuteNever.
                    name = re.match(r"\s*(?:static )?\w+[\s*]+(\w+)\(", function).group(1)
                    if re.search(r"\(seL4_CPtr \w+, unsigned \w+, seL4_ARM_VMAttributes attrs\)", function.splitlines()[0]):
                        # A parameter: every caller passes ExecuteNever.
                        callers = [a for f in files for n, a in calls(f.read_text(), name)
                                   if not f.read_text().splitlines()[n - 1].startswith("static ")]   # not its definition
                        self.assertTrue(callers, f"{rel}:{line}: {name} has no callers")
                        for a in callers:
                            self.assertIn("seL4_ARM_ExecuteNever", a[-1], f"{name}({', '.join(a)}): an executable mapping")
                            self.assertNotIn("?", a[-1], f"{name}({', '.join(a)})")
                    else:
                        values = re.findall(r"\battrs\s*=\s*([^;]+);", function)
                        self.assertTrue(values, f"{rel}:{line}: where does attrs come from?")
                        for v in values:
                            self.assertIn("seL4_ARM_ExecuteNever", v, f"{rel}:{line}: attrs = {v}")
                            self.assertNotIn("?", v, f"{rel}:{line}: attrs = {v}")
                elif "?" in attrs:
                    # The one conditional: private_page, executable only for a
                    # package's code, which is then mapped read-only.
                    self.assertIn("static void private_page(", function.splitlines()[0], f"{rel}:{line}")
                    self.assertEqual(attrs, "seL4_ARM_Default_VMAttributes | (exec ? 0 : seL4_ARM_ExecuteNever)", f"{rel}:{line}")
                    self.assertEqual(rights, "seL4_CapRights_new(0, 0, 1, !exec)", f"{rel}:{line}")
                    code += 1
                else:
                    self.assertIn("seL4_ARM_ExecuteNever", attrs, f"{rel}:{line}: a mapping into another process without ExecuteNever")
        self.assertGreaterEqual(checked, 8, "the supervisor's mappings were not found")
        self.assertEqual(code, 1)
        self.assertGreaterEqual(own, 1)

    def test_link_4_the_composed_catalog_is_cached_where_it_is_shared(self):
        # The handset's installed catalog is composed by the supervisor in two
        # RAM sections and written to disk by Storage. Both must map them with
        # the same (cacheable) attributes: Storage reading them uncached saw
        # stale RAM, so the bank's checksum did not match its sectors and the
        # loader refused the catalog at the next boot (catalog_volume.rs).
        text = (ROOT / "system/supervisor/supervisor.c").read_text()
        maps = [(line, args) for name in ("seL4_ARM_Page_Map", "map_section") for line, args in calls(text, name)
                if re.search(r"\bcatalog_candidate_frame\b", args[0])]
        self.assertEqual(sorted(args[1] for _, args in maps), ["&bootstrap", "&procs[STORAGE].task"],
                         "the supervisor's and Storage's mappings of the composed catalog")
        for line, args in maps:
            self.assertIn("seL4_ARM_Default_VMAttributes", args[4], f"supervisor.c:{line}: an uncached view of the catalog")

    def test_link_4_finds_what_it_must(self):
        # The audit itself: a share_with_open_attrs caller without ExecuteNever
        # and a plain cacheable mapping are what it reports.
        bad = "static void s(seL4_CPtr frame, unsigned va, seL4_ARM_VMAttributes attrs) {\n  check(seL4_ARM_Page_Map(copy, t->pd, va, seL4_AllRights, attrs));\n}\n"
        self.assertEqual(calls(bad + "  s(f, 0x1000, seL4_ARM_PageCacheable);\n", "s")[-1][1][-1], "seL4_ARM_PageCacheable")
        self.assertIn("static void s(", c_function(bad, 2).splitlines()[0])

if __name__ == "__main__":
    unittest.main()
