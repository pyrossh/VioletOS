"""Tests for tools/cap_verify: the real supervisor passes, and each leak put into it is found.

    python3 tools/cap_verify/test_cap_verify.py

A leak that a wrong line in a table or a wrong argument would make is put into what the supervisor
was seen to do. The mistakes in the functions that everything goes through are made in copies of
the sources, which are compiled and run.
"""
from __future__ import annotations

import concurrent.futures
import contextlib
import copy
import io
import json
from pathlib import Path
import re
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))  # run as a file: the imports below start at the repository

from tools.cap_verify.capdl import export_capdl
from tools.cap_verify.extract import FogonaConfig, extract_fogona_graph, supervisor_build
from tools.cap_verify.model import Rights
from tools.cap_verify.verify import AUTH_READ, main as cli_main, verify_fogona

REPO = Path(__file__).resolve().parents[2]
COMMITTED_CDL = Path(__file__).resolve().parent / "fogona.cdl"
PLAY = "targets/moto-g-play-2024/supervisor.rs"
PROCESS = "system/supervisor/process.rs"
ROOT_KEY = 0xC501_3000
UFSHCI = 0x0480_4000
SPI = 0x04A8_0000
CALL = 9  # WRITE | GRANT_REPLY
BUILD = supervisor_build()
ID = {name: number for number, name in BUILD.components().items()}
AT = BUILD.constants()

PROFILES = {p.profile_name: p for p in (FogonaConfig.full(), FogonaConfig.daily(), FogonaConfig.minimal(), FogonaConfig.governor())}
# The mistakes made in the sources: which file, and what in it.
SOURCE_MISTAKES = {
    "grant() lets the caller hand over capabilities": (
        PROCESS, "self.give_badged(slot, endpoint, WRITE | GRANT_REPLY, badge);", "self.give_badged(slot, endpoint, WRITE | GRANT_REPLY | 4, badge);"),
    "map_copy() maps everything writable": (
        "system/supervisor/memory.rs", "self.map(copy, space, va, rights, attributes | EXECUTE_NEVER);", "self.map(copy, space, va, ALL_RIGHTS, attributes | EXECUTE_NEVER);"),
    "the apps' memory begins below the loader's": (PLAY, "((0xc800_0000, 27), (0xd800_0000, 27))", "((0xc000_0000, 27), (0xd800_0000, 27))"),
    "the GPU's buffers begin in Fingerprint's": (
        PLAY, "GPU_PA + 0x01c0_0000, GPU_MEMORY + 0x01c0_0000, 0x0140_0000", "GPU_PA + 0x0140_0000, GPU_MEMORY + 0x0140_0000, 0x0140_0000"),
    "a page is mapped where one is": ("targets/moto-g-play-2024/devices.rs", "page(STORAGE, 0x0480_4000, 0x0a00_4000)", "page(STORAGE, 0x0480_4000, 0x0b00_4000)"),
}


def record_all():
    """A record of each profile, and one of each mistaken source, side by side."""
    absent = {name: [n for n, o in ((30, "fp_service"), (31, "fogona_gpu")) if o not in p] for name, p in PROFILES.items()}
    with tempfile.TemporaryDirectory() as work, concurrent.futures.ThreadPoolExecutor() as pool:
        jobs = {name: pool.submit(BUILD.record, "fogona", p.options, without=absent[name]) for name, p in PROFILES.items()}
        for i, (name, edit) in enumerate(SOURCE_MISTAKES.items()):
            tree = Path(work) / str(i)
            tree.mkdir()
            jobs[name] = pool.submit(BUILD.record, "fogona", FogonaConfig.full().options, tree=BUILD.changed(tree, edit))
        return {name: job.exception() or job.result() for name, job in jobs.items()}


RECORDS = {}


def setUpModule() -> None:
    RECORDS.update(record_all())


def check(profile: FogonaConfig, record: dict):
    return verify_fogona(REPO, profile, graph=extract_fogona_graph(config=profile, record=record))


class Leak:
    """What the supervisor did, and something more."""

    def __init__(self, profile: str = "fogona-full"):
        self.profile, self.record = PROFILES[profile], copy.deepcopy(RECORDS[profile])
        self.process = {t["fault_badge"] - 16: t for t in self.record["threads"] if t["fault_badge"]}

    def pages(self, pa: int, size: int = 4096):
        """The objects of a physical place."""
        return [int(n) for n, o in self.record["objects"].items() if o["kind"] == "Frame" and pa <= o["pa"] < pa + size and o["device"]]

    def mapped(self, who: str, va: int, count: int = 1):
        space = self.process[ID[who]]["vspace"]
        return [m[2] for i in range(count) for m in self.record["maps"] if m[:2] == [space, va + i * 4096]]

    def map(self, who: str, va: int, frames, rights: Rights) -> "Leak":
        assert frames, "nothing to leak"
        for i, frame in enumerate(frames):
            self.record["maps"].append([self.process[ID[who]]["vspace"], va + i * 4096, frame, int(rights), 5])
        return self

    def caps(self, who: str):
        return [c for c in self.record["caps"] if c[0] == self.process[ID[who]]["cnode"]]

    def served(self, who: str) -> int:
        """The endpoint a service answers."""
        (found,) = {c[2] for c in self.caps(who) if self.record["objects"][str(c[2])]["kind"] == "Endpoint" and c[3] & Rights.READ}
        return found

    def report(self):
        return check(self.profile, self.record)


class Shipped(unittest.TestCase):
    """The supervisor as it is."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.reports = {name: check(p, RECORDS[name]) for name, p in PROFILES.items()}
        cls.full = cls.reports["fogona-full"].graph

    def test_every_theorem_holds_in_every_profile(self) -> None:
        for name, report in self.reports.items():
            self.assertEqual([t.theorem_id for t in report.theorems], ["A", "B", "C", "D1", "D", "E"])
            self.assertTrue(report.all_passed, f"{name}: {[(t.theorem_id, [v.summary for v in t.violations]) for t in report.theorems if not t.passed]}")
            # Who may hear and who may send faults, and with no more rights than that.
            faults = report.graph.holders_of_object("ep_open_rt")
            self.assertEqual(faults["OPEN_RT"], Rights.READ | Rights.WRITE | Rights.GRANT_REPLY)
            self.assertEqual(faults["PROCMGR"], Rights.SEND_CALL)
            self.assertFalse(report.closure.has("OPEN_RT", AUTH_READ, "phys_0xc5013000_0x1000"))

    def test_components_and_assets(self) -> None:
        graph = self.full
        self.assertLessEqual({
            "SUPERVISOR", "LAUNCHER", "WATCH", "RUNTIME", "TOUCH", "DISPLAY", "STORAGE", "RADIO", "POWER", "PACKAGES", "WIFI", "AUDIO", "BT",
            "OPEN_RT", "CAMERA", "SENTINEL", "PROCMGR", "NET", "FILES", "FINGERPRINT", "GPU", "OPEN_APP"}, set(graph.components))
        self.assertEqual({name for name, c in graph.components.items() if not c.trusted}, {"OPEN_RT", "OPEN_APP"})
        # The apps' memory: 2 GiB in six pieces.
        pools = graph.objects_by_tag("app_pool")
        self.assertEqual((len(pools), sum(o.size_bytes for o in pools)), (6, 2 << 30))
        # The root key: two read it, nobody writes it.
        (key,) = graph.objects_by_tag("root_key")
        self.assertEqual(key.paddr, ROOT_KEY)
        self.assertEqual(graph.holders_of_object(key.obj_id), {"STORAGE": Rights.READ, "SENTINEL": Rights.READ})
        # Which firmware calls may be made: Fingerprint's fourteen, and off and restart for Power.
        smc = {who: [e.badge for e in graph.edges if e.obj_id == "smc_root" and e.subject == who] for who in graph.components}
        self.assertEqual(len(smc.pop("FINGERPRINT")), 14)
        self.assertEqual(sorted(smc.pop("POWER")), [0x8400_0009, 0xC200_0902])
        self.assertEqual(smc.pop("SUPERVISOR"), [None])
        self.assertFalse(any(smc.values()))
        # The two surfaces: the Open Runtime draws, Display reads.
        (surfaces,) = graph.objects_by_tag("open_surface")
        self.assertEqual(surfaces.size_bytes, 2 * AT["SURFACE_STEP"])
        holders = graph.holders_of_object(surfaces.obj_id)
        self.assertEqual((holders["OPEN_RT"], holders["DISPLAY"]), (Rights.READ_WRITE, Rights.READ))

    def test_the_gpu_service_shares_one_notification_and_has_its_deadline_page_to_itself(self) -> None:
        gpu = [e for e in self.full.edges if e.subject == "GPU"]
        self.assertEqual([e.obj_id for e in gpu if e.slot == 2], ["irq_209"])
        notes = [e for e in gpu if e.slot in (3, 29)]
        self.assertEqual(({e.slot for e in notes}, len({e.obj_id for e in notes}), {e.rights for e in notes}), ({3, 29}, 1, {Rights.READ}))
        # Its kick to the timekeeper, under a badge nobody else has.
        kicks = [e for e in self.full.edges if e.badge == 1 << 26 and e.obj_id == "ntfn_supervisor"]
        self.assertEqual([(e.subject, e.rights) for e in kicks], [("GPU", Rights.WRITE)])
        page = "ram_gpu_0x00201000"
        self.assertEqual(set(self.full.holders_of_object(page)), {"GPU", "SUPERVISOR"})
        self.assertFalse(any(e.executable for e in self.full.edges if e.obj_id == page))

    def test_nothing_writable_can_be_run(self) -> None:
        for report in self.reports.values():
            self.assertEqual([e for e in report.graph.edges if e.executable and e.rights & Rights.WRITE], [])

    def test_a_service_that_an_image_leaves_out_has_nothing(self) -> None:
        for name in ("fogona-daily", "fogona-minimal"):
            self.assertFalse({"FINGERPRINT", "GPU"} & set(self.reports[name].graph.components))
        self.assertGreater(len(self.reports["fogona-daily"].graph.objects_by_tag("radio_window")), 5)

    def test_the_gpu_governor_alone_has_the_clock_and_only_reads_its_ceiling(self) -> None:
        graph = self.reports["fogona-governor"].graph
        # A Vulkan image's apps have 2 GiB less the 160 MiB of a game's vertices, which only the GPU service holds.
        self.assertEqual(sum(o.size_bytes for o in graph.objects_by_tag("app_pool")), (2048 - 160) << 20)
        (clock,) = [o for o in graph.objects.values() if o.overlaps_pa(0x0599_0000, 0x2000)]
        self.assertEqual((clock.size_bytes, graph.holders_of_object(clock.obj_id)), (0x2000, {"GPU": Rights.READ_WRITE}))
        self.assertFalse([o for o in self.full.objects.values() if o.overlaps_pa(0x0599_0000, 0x2000)])
        limits = [e.obj_id for e in graph.edges if e.subject == "SUPERVISOR" and e.vaddr == 0x0E09_0000]
        self.assertEqual([graph.holders_of_object(o) for o in limits], [{"SUPERVISOR": Rights.READ_WRITE, "GPU": Rights.READ}])
        leak = Leak("fogona-governor")
        report = leak.map("CAMERA", 0x0909_0000, leak.pages(0x0599_0000), Rights.READ_WRITE).report()
        self.assertTrue(any("0x05990000" in v.summary and "CAMERA" in v.summary for v in report.theorem("A").violations))


class Leaks(unittest.TestCase):
    def assertCaught(self, report, theorem: str, subject: str, *words: str) -> None:
        found = report.theorem(theorem).violations
        self.assertTrue(any(v.subject == subject and all(w in v.summary for w in words) for v in found), [(v.subject, v.summary) for v in found])

    def test_a_record_that_is_only_copied_passes(self) -> None:
        self.assertTrue(Leak().report().all_passed)

    def test_the_root_key_in_the_open_runtime(self) -> None:
        leak = Leak()
        self.assertCaught(leak.map("OPEN_RT", 0x0932_0000, leak.pages(ROOT_KEY), Rights.READ).report(), "C", "OPEN_RT", "Root key")

    def test_two_owners_of_the_disk(self) -> None:
        leak = Leak()
        report = leak.map("DISPLAY", 0x0985_0000, leak.pages(UFSHCI), Rights.READ_WRITE).report()
        self.assertTrue(any("0x04804000" in v.summary and "DISPLAY" in v.summary and "STORAGE" in v.summary for v in report.theorem("A").violations))

    def test_touchs_controller_in_the_open_runtime(self) -> None:
        leak = Leak()
        report = leak.map("OPEN_RT", 0x0990_0000, leak.pages(SPI), Rights.READ_WRITE).report()
        self.assertFalse(report.theorem("A").passed)
        self.assertFalse(report.theorem("C").passed)

    def test_either_framebuffer_in_the_open_runtime(self) -> None:
        for pa in (0x5C00_0000, 0x5C60_0000):
            leak = Leak()
            report = leak.map("OPEN_RT", 0x09A0_0000, leak.pages(pa, 0x1000), Rights.READ_WRITE).report()
            self.assertCaught(report, "B", "OPEN_RT", "Write", f"{pa:#010x}")

    def test_the_passcode_page_in_the_open_runtime(self) -> None:
        leak = Leak()
        self.assertCaught(leak.map("OPEN_RT", 0x0981_0000, leak.mapped("STORAGE", AT["STORAGE_LOCK"]), Rights.READ).report(), "C", "OPEN_RT", "passcode page")

    def test_touchs_reports_in_the_runtime(self) -> None:
        leak = Leak()
        self.assertCaught(leak.map("RUNTIME", 0x0980_7000, leak.mapped("DISPLAY", AT["DISPLAY_TOUCH_RING"]), Rights.READ).report(), "C", "RUNTIME", "report ring")
        # Its worker for Touch asks Display, which keeps the finger on the passcode pad to itself: not Touch.
        leak = Leak()
        asks = [c for c in leak.caps("WORKER_TOUCH") if c[2] == leak.served("DISPLAY")]
        self.assertTrue(asks)
        for cap in asks:
            cap[2] = leak.served("TOUCH")
        self.assertCaught(leak.report(), "C", "WORKER_TOUCH", "Touch's endpoint")

    def test_the_file_bridges_memory_in_the_runtime(self) -> None:
        """What it asks of Storage, and where the bytes of apps and files pass through: the runtime
        calls the one for the other and sees neither."""
        for at, pages, what in ((AT["STORAGE_TURN"], 1, "file bridge requests"), (AT["STORAGE_WINDOW"], 16, "file bridge window")):
            leak = Leak()
            self.assertCaught(leak.map("RUNTIME", 0x0981_0000, leak.mapped("STORAGE", at, pages), Rights.READ).report(), "C", "RUNTIME", what)

    def test_the_apps_memory_over_the_root_key(self) -> None:
        leak = Leak()
        (pool,) = [o for c in leak.caps("PROCMGR") if (o := leak.record["objects"][str(c[2])])["pa"] == 0xC800_0000 and o["kind"] == "Untyped"]
        pool["pa"] = 0xC400_0000
        report = leak.report()
        self.assertFalse(report.theorem("E").passed)
        self.assertFalse(report.theorem("C").passed)

    def test_a_grant_on_sentinels_endpoint(self) -> None:
        """What the Open Runtime could be handed over it includes the root key."""
        leak = Leak()
        for cap in leak.caps("OPEN_RT"):
            if cap[2] == leak.served("SENTINEL"):
                cap[3] |= Rights.GRANT
        report = leak.report()
        self.assertTrue(any(v.obj_id == "ep_sentinel" for v in report.theorem("D1").violations))
        self.assertCaught(report, "C", "OPEN_RT", "Root key")

    def test_a_grant_on_the_endpoint_of_faults(self) -> None:
        leak = Leak()
        faults = leak.served("OPEN_RT")
        for cap in leak.record["caps"]:
            if cap[2] == faults:
                cap[3] |= Rights.GRANT
        found = leak.report().theorem("D").violations
        self.assertEqual(({v.obj_id for v in found}, {v.subject for v in found} - {"SUPERVISOR"}), ({"ep_open_rt"}, {"OPEN_RT", "PROCMGR"}))


class Mistakes(unittest.TestCase):
    """In the sources."""

    def report(self, name: str):
        record = RECORDS[name]
        if isinstance(record, Exception):
            raise record
        return check(FogonaConfig.full(), record)

    def test_grant_with_grant(self) -> None:
        report = self.report("grant() lets the caller hand over capabilities")
        # Through Display and Sentinel it breaks what they keep as well.
        for theorem in ("D1", "D", "B", "C"):
            self.assertFalse(report.theorem(theorem).passed, theorem)

    def test_rights_that_are_not_passed_on(self) -> None:
        report = self.report("map_copy() maps everything writable")
        self.assertTrue(any("Sentinel" in v.summary and "OPEN_RT" in v.subject for v in report.theorem("C").violations))

    def test_memory_given_twice(self) -> None:
        with self.assertRaises(RuntimeError):  # The kernel gives no memory a second time: the system does not start.
            self.report("the apps' memory begins below the loader's")
        with self.assertRaises(RuntimeError):
            self.report("the GPU's buffers begin in Fingerprint's")

    def test_two_pages_at_one_address(self) -> None:
        with self.assertRaises(RuntimeError):
            self.report("a page is mapped where one is")


class Output(unittest.TestCase):
    def test_capdl_names_only_what_it_has_and_is_up_to_date(self) -> None:
        graph = extract_fogona_graph(config=FogonaConfig.full(), record=RECORDS["fogona-full"])
        cdl = export_capdl(graph)
        objects = set(re.findall(r"^\s{2}([A-Za-z_]\w*)\s*=", cdl, re.M))
        caps = cdl.split("caps {", 1)[1]
        used = set(re.findall(r"^\s{4}(?:0x[0-9a-fA-F]+|cspace|vspace|bound_notification):\s*([A-Za-z_]\w*)", caps, re.M))
        holders = set(re.findall(r"^\s{2}([A-Za-z_]\w*)\s*\{", caps, re.M))
        self.assertEqual((used - objects, holders - objects), (set(), set()))
        self.assertEqual(re.findall(r"^\s{4}0x00000000:.*", caps, re.M), [])
        self.assertEqual(len(objects), len(graph.objects))
        self.assertTrue(COMMITTED_CDL.read_text(encoding="utf-8") == cdl,
                        "fogona.cdl is of another supervisor: python3 -m tools.cap_verify --capdl tools/cap_verify/fogona.cdl")

    def test_the_command(self) -> None:
        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stdout(io.StringIO()) as out:
            report, cdl = Path(tmp) / "report.json", Path(tmp) / "out.cdl"
            self.assertEqual(cli_main(["--profile", "full", "--json", str(report), "--capdl", str(cdl)]), 0)
            data = json.loads(report.read_text(encoding="utf-8"))
            self.assertEqual((data["target"], data["all_passed"]), ("moto-g-play-2024-fogona", True))
            self.assertEqual(cdl.read_bytes(), COMMITTED_CDL.read_bytes())
        self.assertIn("[PASS] Theorem D:", out.getvalue())


if __name__ == "__main__":
    unittest.main()
