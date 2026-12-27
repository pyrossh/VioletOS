"""Host tests for the board descriptions (make test-unit): milliseconds, nothing is built."""
import concurrent.futures
import copy
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import board as boards


class Descriptions(unittest.TestCase):
    def test_every_board_is_valid_and_matches_the_code(self):
        self.assertEqual(boards.names(), ["qemu64", "xt2163dl"])
        for name in boards.names():
            self.assertEqual(boards.drift(boards.load(name)), [], name)

    def test_the_handset_is_one_board_among_several(self):
        handset, qemu = boards.load("xt2163dl"), boards.load("qemu64")
        self.assertEqual((handset["arch"], qemu["arch"]), ("aarch64", "aarch64"))
        # The same kernel platform and memory reservations on both, and one more range each for the apps' kernel memory.
        self.assertEqual(handset["kernel"]["platform"], qemu["kernel"]["platform"])
        self.assertEqual(handset["memory"]["kernel_ram"][:3], qemu["memory"]["kernel_ram"][:3])
        self.assertEqual([len(b["memory"]["kernel_ram"]) for b in (handset, qemu)], [4, 4])
        # Only the handset has no emulator.
        self.assertNotIn("emulator", handset)
        self.assertIn("emulator", qemu)
        self.assertEqual(boards.number(handset["devices"]["storage"]["pa"], "pa"), 0x11230000)
        self.assertEqual(boards.number(qemu["devices"]["storage"]["pa"], "pa"), 0x0a000000)

    def test_validation_refuses_inconsistent_descriptions(self):
        good = boards.load("qemu64")
        def broken(change):
            board = copy.deepcopy(good)
            change(board)
            with self.assertRaises(boards.BoardError):
                boards.validate(board)
        for arch in ("riscv64", "aarch32", "x86_64"):
            broken(lambda b: b.update(arch=arch))
        broken(lambda b: b.pop("memory"))
        broken(lambda b: b["memory"]["regions"]["root"].update(pa="0x40000000"))          # overlaps the kernel
        broken(lambda b: b["memory"]["regions"]["root"].update(pa="0x40400800"))          # not page aligned
        broken(lambda b: b["memory"]["regions"]["root"].update(pa="0x90000000"))          # outside RAM
        broken(lambda b: b["memory"]["regions"]["root"].update(size="0"))
        broken(lambda b: b["memory"]["regions"]["staging"].update(pa="0x7f000000", size="0x02000000"))  # runs past RAM's end
        broken(lambda b: b["memory"]["kernel_ram"][1].update(pa="0x40800000"))            # overlaps the region before
        broken(lambda b: b["memory"]["kernel_ram"][2].update(size="0x80000000"))          # past the end of RAM
        broken(lambda b: b["devices"]["uart"].update(pa="0x08000000"))                    # two devices at one address
        broken(lambda b: b["devices"]["uart"].update(pa="zero"))
        broken(lambda b: b["devices"]["uart"].update(windows=[{"owner": "x", "va": "0xfffff000", "rights": "rw"}], size="0x2000"))
        # A window without rights, or larger than its device.
        broken(lambda b: b["devices"]["uart"].update(windows=[{"owner": "x", "va": "0x09000000"}]))
        broken(lambda b: b["devices"]["uart"].update(windows=[{"owner": "x", "va": "0x09000000", "rights": "rwx"}]))
        broken(lambda b: b["devices"]["uart"].update(windows=[{"owner": "x", "va": "0x09000000", "rights": "r", "frames": 2}]))
        broken(lambda b: b.update(supervisor_windows=[{"owner": "x", "pa": "0x1000", "va": "0x1000", "bits": 12}]))
        with self.assertRaises(boards.BoardError):
            boards.validate(good, name="xt2163dl")
        with self.assertRaisesRegex(boards.BoardError, "no board named qemu "):
            boards.load("qemu")
        boards.validate(good)

    def test_generated_sources_carry_the_board_facts(self):
        rust = boards.rust(boards.load("qemu64"))
        self.assertIn('pub const ARCH: &str = "aarch64";', rust)
        self.assertIn("pub const UART_PA: u64 = 0x9000000;", rust)
        self.assertIn("pub const ROOT_VA: u64 = 0x100000;", rust)
        self.assertIn("pub const TIMER_HZ: u64 = 0x3b9aca0;", rust)
        self.assertEqual(rust, boards.rust(boards.load("qemu64")), "stable output")
        header = boards.c_header(boards.load("xt2163dl"))
        self.assertIn("#define BOARD_STORAGE_PA 0x11230000ull", header)
        self.assertIn("#define BOARD_TIMER_HZ 0xc65d40ull", header)
        self.assertIn("#define BOARD_FRAMEBUFFER_PA 0x79450000ull", header)

    def test_emulator_command_comes_from_the_board(self):
        command = boards.emulator(boards.load("qemu64"), [("a,b.bin", 0x48000000)], 0x48000000)
        self.assertEqual(command[:7], ["qemu-system-aarch64", "-machine", "virt,gic-version=3", "-cpu", "cortex-a53", "-smp", "4"])
        self.assertIn("loader,file=a,,b.bin,addr=0x48000000,force-raw=on", command)
        self.assertIn("loader,addr=0x48000000,cpu-num=0", command)
        with self.assertRaises(boards.BoardError):
            boards.emulator(boards.load("xt2163dl"))

    def test_there_is_one_architecture(self):
        self.assertEqual((boards.ARCH, boards.CLANG_TRIPLE, boards.RUST_TARGET, boards.APP_RUST_TARGET),
                         ("aarch64", "aarch64-none-elf", "aarch64-unknown-none", "aarch64-unknown-hermit"))
        for name in boards.names():
            self.assertEqual(boards.load(name)["arch"], boards.ARCH)


QEMU = "targets/qemu64/supervisor.rs"


class Supervisor(unittest.TestCase):
    """The device windows, from what each board's supervisor maps when it is run here."""

    @classmethod
    def setUpClass(cls):
        with concurrent.futures.ThreadPoolExecutor() as pool:
            cls.records = dict(zip(boards.OPTIONS, pool.map(boards.supervisor_record, boards.OPTIONS)))

    def test_the_frame_doorbell_is_displays_alone(self):
        # QEMU virt's second PL011 (the Mac emulator's frame doorbell) and the
        # page that arms it: mapped into Display and nothing else, so no open
        # app or other service can ring the host (docs/design/doorbell-frame-signaling.md).
        windows = boards.supervisor_windows(self.records["qemu64"])
        for pa in (0x09040000, 0x49005000):
            self.assertEqual([w["owner"] for w in windows if w["pa"] <= pa < w["pa"] + (w["frames"] << w["bits"])], ["display"], hex(pa))
        self.assertEqual(boards.load("qemu64")["devices"]["frame_doorbell"]["pa"], "0x09040000")

    def test_pages_in_a_row_are_one_window(self):
        page = lambda pa: {"kind": "Frame", "pa": pa, "bits": 12, "device": pa != 0}
        thread = lambda space, badge: {"vspace": space, "fault_badge": badge}
        record = {"objects": {"10": page(0x5000), "11": page(0x6000), "12": page(0x7000), "13": page(0), "14": page(0x9000)},
                  "threads": [thread(1, 0), thread(2, 16 + 4), thread(3, 16 + 5)],
                  "maps": [[1, 0x1000, 10, 3, 0], [1, 0x2000, 11, 3, 0], [1, 0x3000, 12, 2, 0], [1, 0x4000, 13, 3, 0],
                           [2, 0x1000, 10, 3, 0], [2, 0x3000, 11, 3, 0], [2, 0xf000, 14, 3, 0], [3, 0xf000, 14, 3, 0]]}
        self.assertEqual([boards.window_key(w) for w in boards.supervisor_windows(record)], [
            (0x5000, "supervisor", 0x1000, 12, 2, "rw"),    # two pages alike,
            (0x7000, "supervisor", 0x3000, 12, 1, "r"),     # one with other rights; the kernel's own memory is none;
            (0x5000, "touch", 0x1000, 12, 1, "rw"),         # another process's; pages with a gap between them there;
            (0x6000, "touch", 0x3000, 12, 1, "rw"),
            (0x9000, "everyone", 0xf000, 12, 1, "rw")])     # what every process has is said once.

    def test_a_window_added_moved_or_opened_is_reported(self):
        def changed(name, change):
            record = copy.deepcopy(self.records[name])
            sentinel = next(t["vspace"] for t in record["threads"] if t["fault_badge"] == 16 + 26)
            # A page of a device's that one process reads.
            page = next(m for m in record["maps"] if m[3] == 2 and record["objects"][str(m[2])]["pa"] == {"qemu64": 0x49003000, "xt2163dl": 0x10006000}[name])
            change(record["maps"], page, sentinel)
            return len(boards.drift(boards.load(name), record))

        for name, record in self.records.items():
            self.assertEqual(boards.drift(boards.load(name), record), [])
            self.assertEqual(changed(name, lambda maps, page, other: maps.append([other, 0x0c000000, page[2], 2, 0])), 1, "a page more")
            self.assertEqual(changed(name, lambda maps, page, other: page.__setitem__(3, 3)), 2, "read-only before")
            self.assertEqual(changed(name, lambda maps, page, other: page.__setitem__(1, 0x0c000000)), 2, "elsewhere")
        # A window the board file has and the code does not.
        board = boards.load("xt2163dl")
        board["devices"]["watchdog"]["windows"][0]["owner"] = "storage"
        self.assertEqual(len(boards.drift(board, self.records["xt2163dl"])), 2, "a window given to another process")

    def test_the_sources_cannot_change_a_window_unnoticed(self):
        build = boards._supervisor()
        edits = {"another page": ("qemu64", QEMU, "0x0901_0000", "0x0902_0000"), "out of order": ("qemu64", QEMU, "0x0901_0000", "0x0b01_0000")}
        with tempfile.TemporaryDirectory() as work:
            for name, (board, *edit) in edits.items():
                tree = Path(work) / name
                tree.mkdir()
                try:
                    errors = boards.drift(boards.load(board), boards.supervisor_record(board, build.changed(tree, edit)))
                except RuntimeError as stopped:
                    errors = [str(stopped)]
                self.assertTrue(errors, name)

    def test_a_board_fact_changed_in_the_code_is_reported(self):
        with tempfile.TemporaryDirectory() as directory:
            repo = Path(directory)
            for file in {*(fact[2] for fact in boards.FACTS), *boards.KERNEL_RAM.values()}:
                (repo / file).parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(boards.REPO / file, repo / file)
            handset = boards.load("xt2163dl")
            for name in boards.names():
                self.assertEqual(boards.fact_errors(boards.load(name), repo), [])
            memory = repo / "targets/moto-g-pure/memory.rs"
            memory.write_text(memory.read_text().replace("Range(0x7945_0000", "Range(0x7946_0000"))
            errors = boards.fact_errors(handset, repo)
            self.assertEqual(len(errors), 1)
            self.assertIn("0x79460000", errors[0])
            # A fact the check can no longer find is an error too, not a silent pass.
            memory.write_text(memory.read_text().replace("OPEN: Range", "APPS: Range"))
            self.assertEqual(len(boards.fact_errors(handset, repo)), 2)
            for name, file in boards.KERNEL_RAM.items():
                dts = repo / file
                dts.write_text(dts.read_text().replace("0x00d00000", "0x00c00000"))
                self.assertTrue(any("kernel_ram" in e for e in boards.fact_errors(boards.load(name), repo)), name)

    def test_the_pixel_emulators_changes_fit_the_sources(self):
        # Its image is built from a copy of the sources with these changes, and by nothing in CI.
        patch = boards.REPO / "targets/pixel-10a/emulator/violetos.patch"
        run = subprocess.run(["git", "apply", "--check", patch], cwd=boards.REPO, capture_output=True, text=True)
        self.assertEqual(run.returncode, 0, run.stderr)


if __name__ == "__main__":
    unittest.main()
