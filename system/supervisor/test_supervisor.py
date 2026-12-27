#!/usr/bin/env python3
"""The supervisor of every board, run on this machine over a pretend kernel (tests/record.rs):
who shares what, and what it does when something faults, hangs or asks (`make test-unit`).

    python3 system/supervisor/test_supervisor.py

What may reach what in the strict sense, over every capability, is tools/cap_verify's. The rules
that need no kernel are tested in tests/rules_test.rs.
"""
from concurrent.futures import ThreadPoolExecutor
import re
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import build  # noqa: E402

AT = build.constants()
ID = {name: number for number, name in build.components().items()}
PLAY = ("fogona_wlan", "daily_audio", "fogona_gpu", "fp_service", "fogona_vulkan")
BOARDS = {"qemu64": (), "pixel": (), "xt2163dl": ("display_overlay",), "fogona": PLAY}
PAGE, ALL, READ, WRITE = 4096, 15, 2, 1
BUILT, WIRED = {}, {}


class Wired:
    """What one record says, by the names of layout.rs."""

    def __init__(self, record):
        self.record = record
        self.objects = {int(n): o for n, o in record["objects"].items()}
        self.threads = {ID_NAME[t["fault_badge"] - 16]: t for t in record["threads"] if t["fault_badge"]}
        spaces = {t["vspace"]: name for name, t in self.threads.items()}
        self.maps, self.seen = {}, {}
        for space, va, frame, rights, _ in record["maps"]:
            name = spaces.get(space, "SUPERVISOR")
            self.maps[name, va] = (frame, rights)
            self.seen.setdefault(frame, set()).add((name, rights))
        cnodes = {t["cnode"]: name for name, t in self.threads.items()}
        self.caps = {(cnodes[cnode], slot): (o, rights, badge) for cnode, slot, o, rights, badge in record["caps"] if cnode in cnodes}

    def frames(self, name, va, count=1):
        return [self.maps[name, va + i * PAGE][0] for i in range(count)]

    def who(self, name, va, count=1):
        """Everybody who maps these pages of a process, and may do what: the same for each."""
        found = [self.seen[frame] for frame in self.frames(name, va, count)]
        assert all(f == found[0] for f in found), found
        return dict(found[0])

    def cap(self, name, slot):
        return self.caps[name, AT[slot] if isinstance(slot, str) else slot]

    def endpoint(self, name):
        """What it answers at."""
        (found,) = {o for (who, slot), (o, rights, badge) in self.caps.items()
                    if who == name and slot in (1, 2) and self.objects[o]["kind"] == "Endpoint" and rights & READ}
        return found


ID_NAME = build.components()
WITHOUT_BRIDGES = "qemu64 without the bridges"
WITHOUT_VULKAN = "fogona without Vulkan"
# Mistakes in the addresses a board asks for: the supervisor stops, and maps nothing else instead.
QEMU = "targets/qemu64/supervisor.rs"
WRONG = {
    "an address below one already used": (QEMU, "pages(RADIO, 0x0901_0000, 0x0900_4000, 1),", "pages(RADIO, 0x08ff_0000, 0x0900_4000, 1),"),
    "64 KiB that do not begin at 64 KiB": (QEMU, "blocks(OPEN_RT, 0x4913_0000, 0x0953_0000, 1),", "blocks(OPEN_RT, 0x4913_1000, 0x0953_0000, 1),"),
    "memory the kernel did not hand over": (QEMU, "const SCANOUT: u64 = 0x7945_0000;", "const SCANOUT: u64 = 0x1_7945_0000;"),
}


def setUpModule():
    with ThreadPoolExecutor() as pool:
        jobs = {name: pool.submit(build.Pretend, name, options, level=1) for name, options in BOARDS.items()}
        jobs[WITHOUT_BRIDGES] = pool.submit(build.Pretend, "qemu64", without=[ID[n] for n in ("NET", "BT", "FILES")])
        jobs[WITHOUT_VULKAN] = pool.submit(build.Pretend, "fogona", [name for name in PLAY if name != "fogona_vulkan"])
        BUILT.update({name: job.result() for name, job in jobs.items()})
        WIRED.update(zip(BUILT, map(Wired, pool.map(build.Pretend.record, BUILT.values()))))


def tearDownModule():
    for pretend in BUILT.values():
        pretend.folder.cleanup()


class Wiring(unittest.TestCase):
    """Who shares what: the parts of it other programs rely on."""

    def everywhere(self):
        for name in BOARDS:
            with self.subTest(board=name):
                yield WIRED[name]

    def test_the_open_runtime_reaches_no_storage(self):
        # /data is the file bridge's: it has Storage's window, the page that says whose turn it
        # is, and the endpoint on which Runtime takes requests for Storage from it alone
        # (services/files, services/storage/turn.rs, runtime/process.rs).
        for w in self.everywhere():
            both = {"STORAGE": 3, "FILES": 3}
            self.assertEqual(w.who("STORAGE", AT["STORAGE_WINDOW"], 16), both)
            self.assertEqual(w.frames("STORAGE", AT["STORAGE_WINDOW"], 16), w.frames("FILES", AT["FILES_STORAGE_WINDOW"], 16))
            self.assertEqual(w.who("STORAGE", AT["STORAGE_TURN"]), both)
            self.assertEqual(w.frames("STORAGE", AT["STORAGE_TURN"]), w.frames("FILES", AT["FILES_TURN"]))
            for (name, va), (frame, _) in w.maps.items():
                # (The page that everybody writes its last words to on the Moto G Pure aside.)
                if name == "STORAGE" and "WIFI" not in dict(w.seen[frame]):
                    self.assertNotIn("OPEN_RT", dict(w.seen[frame]), hex(va))
            self.assertEqual(w.cap("FILES", "FILES_SLOT_RUNTIME"), (w.endpoint("RUNTIME"), 9, AT["FILES_RUNTIME_BADGE"]))
            self.assertNotIn(w.endpoint("STORAGE"), [o for (name, _), (o, *_) in w.caps.items() if name in ("OPEN_RT", "FILES")])
        # An image without the bridge: the Open Runtime has the window, and nobody the page.
        w = WIRED[WITHOUT_BRIDGES]
        self.assertEqual(w.frames("STORAGE", AT["STORAGE_WINDOW"], 16), w.frames("OPEN_RT", AT["OPEN_STORAGE_WINDOW"], 16))
        self.assertEqual(w.who("STORAGE", AT["STORAGE_TURN"]), {"STORAGE": 3})

    def test_the_sockets_are_the_network_bridges(self):
        # runtime/open/netlink.rs names none of their pages. tools/test_net_layout.py checks
        # which pages there are.
        for w in self.everywhere():
            pages = [va for name, va in w.maps if name == "NET" and AT["NET_PAGES"] <= va < 0x0A00_0000]
            self.assertGreater(len(pages), 200)
            for va in pages:
                self.assertNotIn("OPEN_RT", w.who("NET", va))
            # Its heap, which services/net/process.rs hands its allocator (HEAP_BYTES there).
            heap = w.frames("NET", AT["PRIVATE"], AT["HEAP_BYTES"] // PAGE)
            self.assertEqual({len(w.seen[frame]) for frame in heap}, {1})
        w = WIRED[WITHOUT_BRIDGES]
        self.assertLessEqual({("OPEN_RT", va) for name, va in WIRED["qemu64"].maps if name == "NET" and AT["NET_PAGES"] <= va < 0x0A00_0000}, set(w.maps))

    def test_bluetooth_is_its_services(self):
        for w in self.everywhere():
            # The controller's pages: Radio's, where it drives one, and never the Open Runtime's.
            self.assertLessEqual(set(w.who("BT", AT["BT_HCI"], 2)), {"BT", "RADIO"})
            self.assertFalse({("OPEN_RT", AT["BT_HCI"] + i * PAGE) for i in range(2)} & set(w.maps))
            # The key of its bond store: Storage writes it.
            self.assertEqual(w.who("BT", AT["BT_SEAL_KEY"]), {"STORAGE": 3, "BT": 2})
            # It asks for the pairing prompt under its own name.
            self.assertEqual(w.cap("BT", "BT_SLOT_DISPLAY"), (w.endpoint("DISPLAY"), 9, ID["BT"]))

    def test_a_page_is_run_or_written(self):
        # A process runs its package's code, which it cannot write, and nothing else; and nobody
        # else has those pages. (What an app may do with its own: runtime/open/tests/test_page_rights.py.)
        for w in self.everywhere():
            runs = {}
            for space, va, frame, rights, attributes in w.record["maps"]:
                if not attributes & 4:  # execute never
                    runs.setdefault(space, []).append((va, rights, len(w.seen[frame])))
            self.assertEqual(runs, {thread["vspace"]: [(AT["BASE"], READ, 1)] for thread in w.threads.values()})

    def test_the_next_catalog_is_cached_where_it_is_shared(self):
        # The supervisor writes it and Storage puts it on the disk: past the cache Storage saw
        # what the memory held before, and the loader refused the catalog at the next start.
        w, there = WIRED["xt2163dl"], build.constants("targets/moto-g-pure/supervisor.rs")
        both = {(va, attributes & 1) for _, va, frame, _, attributes in w.record["maps"] if frame == w.maps["STORAGE", there["STORAGE_NEXT_CATALOG"]][0]}
        self.assertEqual(both, {(there["NEXT_CATALOG"], 1), (there["STORAGE_NEXT_CATALOG"], 1)})

    def test_the_apps_memory_is_what_the_runtime_counts_on(self):
        # The sizes of the pool's pieces and of the CSpaces that hold them (runtime/open/pages.rs).
        text = (build.REPO / "runtime/open/pages.rs").read_text()

        def sizes(name):
            return [int(n) for n in re.findall(r"\d+", re.search(rf"^pub const {name}: [^=]*=\s*([^;]*);", text, re.M)[1].partition("[")[2])]
        pools = {"qemu64": [27, 28], "xt2163dl": sizes("BOARD_POOL_BITS_MOTO64"), "fogona": sizes("BOARD_POOL_BITS_FOGONA_VULKAN"), "pixel": [29] * 4,
                 WITHOUT_VULKAN: sizes("BOARD_POOL_BITS_FOGONA")}
        self.assertIn("[&[27, 28], BOARD_POOL_BITS_MOTO64, BOARD_POOL_BITS_FOGONA, &[29; 4]]", text)
        tables = dict(zip(("qemu64", "xt2163dl", "fogona", "pixel"), sizes("BOARD_CNODE_BITS")))
        small = int(re.search(r"RUNTIME_CNODE_BITS: u32 = (\d+);", text)[1])
        for name, pool in pools.items():
            w = WIRED[name]
            bits = {who: w.objects[w.threads[who]["cnode"]]["bits"] for who in ("PROCMGR", "OPEN_RT")}
            self.assertEqual(bits, {"PROCMGR": tables[name.split()[0]], "OPEN_RT": small}, name)
            if name != "xt2163dl":
                pieces = [w.caps.get(("PROCMGR", 16 + i)) for i in range(len(pool))]
                self.assertEqual([w.objects[o]["bits"] for o, *_ in pieces], pool, name)
                self.assertTrue(all(w.objects[o]["kind"] == "Untyped" for o, *_ in pieces))
        # The Moto G Pure's loader says which of its pieces are free: none, here. The two have one table.
        source = (build.REPO / "targets/moto-g-pure/supervisor.rs").read_text()
        table = re.search(r"const POOL: [^=]*= \[(.*?)\n\];", source, re.S)[1]
        table = [(int(pa.replace("_", ""), 16), int(bits)) for pa, bits in re.findall(r"\((0x[0-9a-f_]+), (\d+)\)", table)]
        header = (build.REPO / "platform/sel4/board/moto_pool.h").read_text().split("moto_pool[] = {")[1].split("};")[0]
        self.assertEqual(table, [(int(pa, 16), int(bits)) for pa, bits in re.findall(r"\{(0x[0-9a-f]+)u?, (\d+)\}", header)])
        self.assertEqual([bits for _, bits in table], pools["xt2163dl"])

    def test_the_services_that_step_aside_may_come_back(self):
        # Bluetooth gathers its seed (services/bluetooth/seed.rs) and Files waits for Storage at
        # the services' priority, each by its own thread, and goes back to the Open Runtime's.
        for w in self.everywhere():
            for name, slot in (("BT", "BT_SLOT_TCB"), ("FILES", "FILES_SLOT_TCB")):
                thread = w.threads[name]
                self.assertEqual((thread["priority"], thread["most"]), (AT["EVENT_PRIORITY"],) * 2)
                self.assertEqual(w.cap(name, slot), (thread["tcb"], ALL, 0))

    def test_its_own_threads_have_no_buffer(self):
        # The timekeeper, the Moto G Pure's load meters and the Moto G Play's USB worker share
        # the supervisor's space, so they may make no call that uses its buffer
        # (test_what_its_own_threads_call).
        for name, own in (("qemu64", 1), ("pixel", 1), ("xt2163dl", 5), ("fogona", 2)):
            w = WIRED[name]
            threads = [t for t in w.record["threads"] if not t["fault_badge"] and t["tcb"] != 2]
            self.assertEqual([(t["buffer"], t["vspace"]) for t in threads], [(0, 1)] * own, name)

    def test_the_pixels_devices(self):
        # Each page a driver of its uses is the service's, at the address it uses.
        w, folder = WIRED["pixel"], build.REPO / "targets/pixel-10a"
        ports = {}
        for file in ("spi", "keys", "i2c", "dpu"):
            text = (folder / f"{file}.rs").read_text()
            ports |= {f"{file}::{name}": int(value.replace("_", ""), 16) for name, value in re.findall(r"^pub const (\w+): \w+ = (0x[0-9a-f_]+);", text, re.M)}
        pins = re.search(r"INTERRUPT: \w+ = \w+ \{ bank: (0x[0-9a-f_]+)", (folder / "touch_power.rs").read_text())
        ports["PINS"] = int(pins[1].replace("_", ""), 16)
        for service in ("TOUCH", "POWER", "DISPLAY", "AUDIO"):
            file = {"DISPLAY": "panel"}.get(service, service.lower())
            table = re.search(r"static PAGES[^=]*= \[(.*?)\];", (folder / f"{file}.rs").read_text(), re.S)[1]
            uses = {(ports[pa], int(va.replace("_", ""), 16)) for pa, va in re.findall(r"\(([\w:]+), (0x[0-9a-f_]+)", table)}
            maps = {(w.objects[frame]["pa"], va) for (name, va), (frame, _) in w.maps.items() if name == service and w.objects[frame]["device"] and w.objects[frame]["pa"] < 0x4000_0000}
            self.assertTrue(uses)
            self.assertEqual(uses, maps, service)

    def test_an_address_that_cannot_be_stops_it(self):
        def stops(edit):
            with tempfile.TemporaryDirectory() as tree:
                pretend = build.Pretend("qemu64", tree=build.changed(tree, edit))
                with pretend.folder:
                    return pretend.drive()[-1]
        with ThreadPoolExecutor() as pool:
            for name, last in zip(WRONG, pool.map(stops, WRONG.values())):
                self.assertRegex(last, "^stopped", name)


SERVING = f"word {AT['STORAGE_READY_VA']:#x} {AT['STORAGE_SERVING']:#x}"


def busy(lane, since):
    """A lane's worker is at one request since then: the counter, 0 for not at all."""
    return f"word {AT['LANE_BASE'] + (ID[lane] - ID['TOUCH']) * PAGE + 4 * AT['LANE_BUSY_SINCE']:#x} {since:#x}"


class Running(unittest.TestCase):
    """What it does then: every line after an event, but for what the package manager was asked."""

    def drive(self, board, *events):
        lines = BUILT[board].drive(*events)
        at = [i for i, line in enumerate(lines) if line.startswith("> ")] + [len(lines)]
        self.before = lines[:at[0]]
        return [(lines[a][2:], [line for line in lines[a + 1:b] if " = " not in line]) for a, b in zip(at, at[1:])]

    def answers(self, board, *events):
        return [does for _, does in self.drive(board, *events)]

    def side_by_side(self, cases, events):
        """The same for many cases (a board, and what `events` makes of it)."""
        with ThreadPoolExecutor() as pool:
            jobs = [(case, pool.submit(self.answers, case[0], *events(*case))) for case in cases]
            return [(case, job.result()) for case, job in jobs]

    def entry(self, name):
        """Its thread starts at the package's entry, on a fresh stack, told only who it is."""
        stack = {"OPEN_RT": "OPEN_STACK_TOP"}.get(name, "SERVICE_STACK_TOP")
        return f"start {ID[name]} {AT['BASE']:#x} {AT[stack]:#x} {ID[name]} 0x0 0x0"

    def rebuilt(self, does):
        """Every process was stopped, and the system started once more."""
        starts = [int(line.split()[1]) for line in does if line.startswith("start ")]
        return {ID[name] for name in ("RUNTIME", "TOUCH", "DISPLAY", "STORAGE", "OPEN_RT", "PROCMGR", "LAUNCHER")} <= set(starts) and f"suspend {ID['OPEN_RT']}" in does

    def test_some_services_start_again_alone(self):
        # Three times without ten quiet seconds between, then as any component's (restart.rs).
        fault = lambda name: f"fault {ID[name]} 6 0x1234 0x5678 0 0x92000006"  # noqa: E731
        services = [(board, name) for board in BOARDS for name in ("NET", "BT", "FILES", *(["GPU"] if board == "fogona" else []))]
        for of, does in self.side_by_side(services, lambda board, name: ["quiet 100", *[fault(name)] * 4]):
            self.assertEqual(does[1:4], [[self.entry(of[1])]] * 3, of)
            self.assertTrue(self.rebuilt(does[4]), of)
        for of, does in self.side_by_side(services, lambda board, name: ["quiet 100", *[fault(name), "quiet 6000", "quiet 6000"] * 9]):
            self.assertEqual(does[1::3], [[self.entry(of[1])]] * 8 + [does[-3]], of)
            self.assertTrue(self.rebuilt(does[-3]), f"{of}: more than eight in all")

    def test_a_fault_of_the_open_runtime_costs_only_the_apps(self):
        fault, start, stop = f"fault {ID['OPEN_RT']} 6 1 2 3 4", [self.entry("OPEN_RT")], [f"suspend {ID['OPEN_RT']}"]
        for board in BOARDS:
            with self.subTest(board=board):
                does = self.answers(board, "quiet 100", fault, fault, fault, fault, "quiet 100", f"ask {ID['PACKAGES']} 2 11")
                self.assertEqual(does[1:6], [start, start, start, stop, []])
                self.assertEqual(len(does[6]), 1, "the rest goes on, and is answered")
        # One that hangs is no fault of its own: it would hang again. It stays down.
        focus = AT["LANE_BASE"] + 4 * AT["FOCUS"]
        does = self.answers("qemu64", f"word {focus:#x} {AT['OPEN_RUNTIME_BADGE']}", f"word {focus + 4:#x} {1 << 30}", "quiet 15000", "quiet 6000", "quiet 100")
        self.assertEqual(does[2:4], [[], stop])

    def test_any_other_fault_builds_the_same_system_again(self):
        fault = f"fault {ID['TOUCH']} 6 1 2 3 4"
        for board, does in self.side_by_side([[board] for board in BOARDS], lambda board: ["sum", "quiet 100", *[fault, "quiet 100", "sum"] * 4, fault]):
            self.assertTrue(all(map(self.rebuilt, does[2:-1:3])), board)
            # Nothing is left over from the last: the same objects at the same places.
            sums = [does[0], *does[4::3]]
            self.assertEqual(sums, [does[0]] * 5, board)
            # The fifth without a healthy period between: it does not go on for ever.
            self.assertRegex(does[-1][-1], "^stopped 0 0$", board)

    def test_who_may_sleep_on_the_timekeeper(self):
        # The word each is started with (deadlines.rs LIVE). The process manager, the two bridges
        # and the fingerprints have no page of deadlines, nor has the Sentinel, though on the
        # Moto G Play the GPU service has the place that would be its.
        for board in BOARDS:
            self.drive(board, "quiet 10")
            starts = {ID_NAME[int(line.split()[1])]: int(line.split()[5], 16) for line in self.before if line.startswith("start ")}
            without = {"SENTINEL", "PROCMGR", "NET", "FILES", "FINGERPRINT"}
            self.assertEqual({name: token for name, token in starts.items() if token != 0x314B_4954}, {name: 0 for name in without & set(starts)}, board)
            self.assertEqual("GPU" in starts, board == "fogona")

    def test_the_last_faults_words_are_kept(self):
        for board, id in (("qemu64", "DISPLAY"), ("fogona", "STORAGE")):
            does = self.answers(board, "quiet 100", f"fault {ID[id]} 6 0x111 0x222 1 0x92000047", "faults", f"fault {ID['OPEN_RT']} 3 7 8 9 10", "faults")
            self.assertEqual(does[2], [f"last_fault {ID[id]:#x} 0x6 0x111 0x222 0x1 0x92000047", "open_fault 0x0 0x0 0x0 0x0 0x0 0x0"])
            self.assertEqual(does[4][1], "open_fault 0x544c4146 0x3 0x7 0x8 0x9 0xa")

    def test_a_component_that_hangs(self):
        second = 62_500_000
        now = 1 << 30
        # A lane that is at the same request for twenty seconds, or Runtime without a sign of life.
        does = self.answers("qemu64", SERVING, "quiet 100", busy("POWER", now), "quiet 15000", "quiet 6000")
        self.assertEqual(does[3], [])
        self.assertTrue(self.rebuilt(does[4]))
        does = self.answers("qemu64", "quiet 100", "hang 15000", "hang 6000")
        self.assertEqual(does[1], [])
        self.assertTrue(self.rebuilt(does[2]))
        # Radio's, which joins a network, has as long as it needs for that where it does.
        for board, waits in (("xt2163dl", True), ("pixel", False)):
            does = self.answers(board, "quiet 100", busy("RADIO", now), "quiet 15000", "quiet 30000")
            self.assertEqual(self.rebuilt(does[3]), not waits, board)
        # On its first boot Storage copies the installed apps for minutes before it serves: it
        # is not taken for one that hangs.
        does = self.answers("qemu64", busy("STORAGE", now), *["quiet 10000"] * 14)
        self.assertEqual(does, [[]] * 15)
        does = self.answers("qemu64", SERVING, busy("STORAGE", now), "quiet 21000")
        self.assertTrue(self.rebuilt(does[2]))
        self.assertGreater(second, 0)

    def test_storage_is_asked_nothing_before_it_serves(self):
        # The supervisor would wait in that call, its heartbeat with it, and the watchdog reset
        # the phone, at every start.
        mark = f"call {ID['STORAGE']} 14 0x4f54414b 0x0"
        for board in BOARDS:
            with self.subTest(board=board):
                does = self.answers(board, "answer ota_mark_due 1", *["quiet 10000"] * 6, SERVING, "quiet 100", "answer ota_mark_due 0", "quiet 100")
                self.assertEqual(does[:7], [[]] * 7)
                self.assertEqual(len(does[8]), 1)
                self.assertTrue(does[8][0].startswith(mark), does[8])
                self.assertEqual(does[10], [])
        # What the system's update asks of it on the way fails then, and does not wait.
        self.assertTrue(any("ota_mark_restart" in line for line in self.before))

    def test_the_slot_is_marked_once_the_system_ran_well(self):
        def due(*events):
            """The events after which the package manager was asked, and Storage."""
            lines, asked, at = BUILT["qemu64"].drive(SERVING, *events), [], 0
            for line in lines:
                at += line.startswith("> ")
                if line.startswith(("package_trial_healthy", "ota_mark_due")):
                    asked.append((at - 1, line.split()[0]))
            return asked
        self.assertEqual(due("quiet 15000", "quiet 6000", "quiet 100"),
                         [(2, "package_trial_healthy"), (2, "ota_mark_due"), (3, "ota_mark_due")])

    def test_the_moto_g_pures_heartbeat(self):
        # Touch serves the watchdog as long as it moves (services/touch/watchdog.rs).
        text = (build.REPO / "targets/moto-g-pure/supervisor.rs").read_text()
        word = int(re.search(r"const HEARTBEAT: usize = (\d+);", text)[1])
        ring = int(re.search(r"const TOUCH_RING_VA: u64 = (0x[0-9a-f_]+);", text)[1].replace("_", ""), 16) if "const TOUCH_RING_VA" in text else 0x0C0E_0000
        look = f"look {ring + 4 * word:#x}"
        does = self.answers("xt2163dl", *["quiet 10000", look] * 5)
        beats = [int(lines[0].split()[2], 16) for lines in does[1::2]]
        self.assertEqual(beats, list(range(beats[0], beats[0] + 5)))
        self.assertGreater(beats[0], 0)

    def test_the_moto_g_plays_watchdog(self):
        # Served by each health check, whatever Storage does; left alone after fifteen minutes on
        # trial (boot_watchdog.rs); off once the slot is marked.
        serve, enable = 0x0E06_0004, 0x0E06_0008
        trial = f"word {AT['STORAGE_READY_VA'] + 4 * 7:#x} 0x41495254"
        clear, look = f"word {serve:#x} 0", f"look {serve:#x}"
        on = f"word {enable:#x} 1"
        served = lambda does, at: does[at][0].endswith(" 0x1")  # noqa: E731
        does = self.answers("fogona", on, trial, "quiet 100", look, clear, *["quiet 100000"] * 8, look, clear, *["quiet 100000"] * 3, look, f"look {enable:#x}")
        self.assertTrue(served(does, 3) and served(does, 13))
        self.assertFalse(served(does, 18), "it goes on after its time")
        self.assertTrue(served(does, 19), "it must be able to bite")
        does = self.answers("fogona", on, trial, SERVING, "answer ota_mark_due 1", "quiet 100", "quiet 21000", "quiet 100", f"look {enable:#x}")
        self.assertFalse(served(does, 7), "marked: off")

    def test_what_the_package_manager_asks(self):
        ask = f"ask {ID['PACKAGES']}"
        inventory = self.answers("qemu64", f"{ask} 2 11")[0][0].split()
        has = int(inventory[3], 16)
        self.assertEqual([name for name in ("NET", "BT", "FILES", "GPU", "SENTINEL", "PROCMGR", "OPEN_RT") if has >> ID[name] & 1], ["FILES", "SENTINEL", "PROCMGR", "OPEN_RT"])
        # An installed package builds the system again, a refused one changes nothing.
        does = self.answers("qemu64", f"{ask} 3 17 10", "answer catalog_update 1", f"{ask} 3 17 10", "quiet 100", f"{ask} 3 18 10")
        self.assertRegex(does[0][0], "^reply 0x2 ")
        self.assertTrue(self.rebuilt(does[2]) and self.rebuilt(does[4]))
        # Nobody else may ask for that, nor for what Runtime may.
        self.assertRegex(self.answers("qemu64", "answer catalog_update 1", f"ask {ID['RUNTIME']} 3 17 10")[1][0], "^reply 0x2 ")
        self.assertRegex(self.answers("qemu64", f"{ask} 3 4 10")[0][0], "^reply 0x2 ")

    def test_an_app_that_is_closed_starts_afresh(self):
        ask = f"ask {ID['RUNTIME']}"
        does = self.answers("qemu64", f"{ask} 3 4 10", f"{ask} 3 10 10", f"{ask} 3 4 10", f"{ask} 3 4 {ID['DISPLAY']}", f"{ask} 3 10 {ID['DISPLAY']}")
        self.assertEqual([line.split()[:2] for line in does[0]], [["start", "10"], ["reply", "0x0"]])
        self.assertEqual(does[1][0], "suspend 10")
        # Its data as the package has it, though the package leaves out the end of the code's
        # page; its blank page, its stack and its message buffer empty.
        self.assertEqual(does[1][1:-1], [
            "fill 10 0x101000 0xda7a", "fill 10 0x102000 0x0", "fill 10 0x13e000 0x0", "fill 10 0x13f000 0x0", "fill 10 0x200000 0x0"])
        self.assertEqual(does[2][0].split()[:2], ["start", "10"])
        # Only apps are opened and closed.
        self.assertEqual([lines[0].split()[1] for lines in does[3:]], ["0x2", "0x2"])

    def test_what_its_own_threads_call(self):
        # Calls that pass everything in registers. One that uses the buffer would write over the
        # supervisor's own words.
        allowed = {"receive", "try_receive", "signal", "try_signal", "irq_ack", "yield_now", "counter", "counter_frequency", "call", "debug_put"}
        play = "targets/moto-g-play-2024/"
        for path, function in (("system/supervisor/timekeeper.rs", "fn keep_time()"), ("targets/moto-g-pure/load_meter.rs", "fn measure<"),
                               (play + "usb_device.rs", ""), (play + "usb_requests.rs", ""), (play + "usb_status.rs", "")):
            text = re.sub(r"//[^\n]*", "", (build.REPO / path).read_text())
            # The worker's whole file, but for how the supervisor starts and stops it.
            body = text[text.index(function):].split("\n}\n")[0] if function else re.sub(r"\npub fn (start|stop)_worker\(.*?\n}\n", "", text, flags=re.S)
            self.assertLessEqual(set(re.findall(r"sel4::(\w+)\(", body)), allowed, path)
            self.assertNotRegex(body, r"crate::(call|word|set_word|clear_words|reply)\b")
        sel4 = (build.REPO / "platform/sel4/sel4.rs").read_text()
        # A call of more words than travel in registers would leave the others to the buffer.
        self.assertEqual(re.findall(r"sel4::call\(\w+, Tag::new\(0, 0, (\d+)\)", (build.REPO / play / "usb_device.rs").read_text()), ["4"])
        for name in allowed - {"irq_ack", "counter", "counter_frequency"}:
            body = sel4[sel4.index(f"pub unsafe fn {name}("):].split("\n}\n")[0]
            self.assertNotIn("buffer()", body)
        self.assertIn("operate(handler, IRQ_ACK, [], [])", sel4)


if __name__ == "__main__":
    unittest.main()
