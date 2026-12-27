"""The capability graph of the Moto G Play's system, from what its supervisor does.

system/supervisor/build.py `record` runs supervisor.rs for this board on this machine, over a
kernel that notes every capability and mapping it is asked for. Here that record becomes a graph:
each process with its spaces, each object with a name, and one edge for each way a process has to
one. Pages that the same processes map alike, one after the other, are one object. What an
object means is said by its place: the physical address the board has it at (PLACES), or the
address the supervisor's layout.rs gives it in a process.
"""
from __future__ import annotations

from dataclasses import dataclass
import importlib.util
from pathlib import Path
from typing import Dict, List, Optional, Set, Tuple, Union

from .model import CapEdge, CapGraph, CapObject, Component, ObjectKind, Rights

PAGE = 4096
REPO = Path(__file__).resolve().parents[2]


def supervisor_build(tree: Path = REPO):
    spec = importlib.util.spec_from_file_location("violet_supervisor_build", tree / "system/supervisor/build.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@dataclass(frozen=True)
class FogonaConfig:
    """What an image is built with (targets/moto-g-play-2024/build.py), as rustc's cfg names."""

    profile_name: str = "fogona-full"
    options: Tuple[str, ...] = ("fogona_wlan", "daily_audio", "fogona_gpu", "fp_service")

    def __contains__(self, option: str) -> bool:
        return option in self.options

    @classmethod
    def full(cls) -> "FogonaConfig":
        return cls()

    @classmethod
    def governor(cls) -> "FogonaConfig":
        """A development image whose GPU service sets its own clock."""
        return cls("fogona-governor", (*cls().options, "fogona_vulkan", "fogona_gpu_governor"))

    @classmethod
    def daily(cls) -> "FogonaConfig":
        return cls("fogona-daily", ("fogona_wlan", "daily_audio"))

    @classmethod
    def minimal(cls) -> "FogonaConfig":
        return cls("fogona-minimal", ())


# Registers are below this, memory above.
MMIO_END = 0x0F60_0000
FRAMEBUFFER_BYTES = 720 * 1600 * 4
FRAMEBUFFERS = (0x5C00_0000, 0x5C60_0000)
# What is where on this phone, by what the theorems call it: address and bytes.
PLACES: Dict[str, List[Tuple[int, int]]] = {
    "framebuffer": [(at, FRAMEBUFFER_BYTES) for at in FRAMEBUFFERS],
    "root_key": [(0xC501_3000, PAGE)],
    "touch_gpio": [(0x0055_0000, PAGE)],
    "touch_spi": [(0x04A8_0000, 4 * PAGE)],
    "touch_mbox": [(0xC500_6000, PAGE)],
    "ufshci": [(0x0480_4000, PAGE)],
    "ufs_dma": [(0xC500_8000, 2 * PAGE), (0xC510_0000, PAGE)],
    "fp_mmio": [(0x0055_3000, PAGE), (0x0096_8000, PAGE), (0x0096_C000, PAGE)],
    "fp_ta": [(0xF200_0000, 0x40_0000)],
    "fp_shm": [(0xF240_0000, 0x80_0000)],
}
UNTRUSTED = {"OPEN_RT", "OPEN_APP"}
KINDS = {
    "Untyped": ObjectKind.UNTYPED, "Tcb": ObjectKind.TCB, "Endpoint": ObjectKind.ENDPOINT, "Notification": ObjectKind.NOTIFICATION,
    "Cnode": ObjectKind.CNODE, "Vspace": ObjectKind.VSPACE, "Irq": ObjectKind.IRQ_HANDLER, "AsidPool": ObjectKind.ASID_POOL,
    "Smc": ObjectKind.SMC,
}


class _Record:
    """A record with the processes' names."""

    def __init__(self, record: dict, names: Dict[int, str]):
        self.objects = {int(key): value for key, value in record["objects"].items()}
        self.caps, self.maps = record["caps"], record["maps"]
        self.processes: Dict[str, dict] = {"SUPERVISOR": record["threads"][0]}
        for thread in record["threads"][1:]:
            # Every process's faults come to the supervisor under a badge of its own. A thread
            # without one is another of the supervisor's.
            if thread["fault_badge"]:
                self.processes[names[thread["fault_badge"] - 16]] = thread | {"id": thread["fault_badge"] - 16}
        self.cnodes = {p["cnode"]: name for name, p in self.processes.items()}
        self.spaces = {p["vspace"]: name for name, p in self.processes.items()}


def extract_fogona_graph(
    repo_root: Union[str, Path] = REPO, config: Optional[FogonaConfig] = None, record: Optional[dict] = None
) -> CapGraph:
    """The graph of the supervisor in `repo_root`, or of a record of it."""
    config = config or FogonaConfig.full()
    build = supervisor_build()
    if record is None:
        without = [number for number, option in ((30, "fp_service"), (31, "fogona_gpu")) if option not in config]
        record = build.record("fogona", config.options, without=without, tree=Path(repo_root))
    at = build.constants()
    r = _Record(record, build.components())
    graph = CapGraph(target="moto-g-play-2024-fogona", features=sorted(config.options))
    names = _object_names(r)

    for name, process in r.processes.items():
        graph.add_component(Component(
            name=name, proc_id=process.get("id", 0), trusted=name not in UNTRUSTED, cnode_id=names[process["cnode"]],
            vspace_id=names[process["vspace"]], tcb_id=names[process["tcb"]], cnode_bits=r.objects[process["cnode"]]["bits"],
            bound_notification=names.get(process["bound"]),
        ))
    for number, name in sorted(names.items()):
        o = r.objects[number]
        placed = o["kind"] == "Untyped" and o["device"]
        graph.add_object(CapObject(
            obj_id=name, kind=KINDS[o["kind"]], name=name, size_bits=o["bits"], paddr=o["pa"] if placed else None,
            size_bytes=1 << o["bits"] if o["kind"] == "Untyped" else None, is_device=o["device"],
            tags=frozenset({"app_pool"} if placed else ()),
        ))
    # What a process holds. The supervisor holds everything, which is said by naming it: of its own
    # capabilities only the two are listed that nothing else is made from.
    for cnode, slot, number, rights, badge in r.caps:
        subject = r.cnodes.get(cnode)
        if subject is None or number not in names or subject == "SUPERVISOR" and r.objects[number]["kind"] not in ("Smc", "AsidPool"):
            continue
        graph.add_edge(CapEdge(subject, names[number], Rights(rights), "cap", slot=slot, badge=badge or None))
    for name, process in r.processes.items():
        if process["bound"] is not None and process["bound"] in names:
            graph.add_edge(CapEdge(name, names[process["bound"]], Rights.READ, "bound_ntfn"))
    _add_frames(graph, r, at)
    _add_open_app(graph)
    return graph


def _object_names(r: _Record) -> Dict[int, str]:
    """A name for every object but the pages, by whose it is, the same in every record."""
    names: Dict[int, str] = {}
    for name, process in r.processes.items():
        for part, kind in (("cnode", "cnode"), ("vspace", "vspace"), ("tcb", "tcb")):
            names[process[part]] = f"{kind}_{name.lower()}"
    readers: Dict[int, List[Tuple[str, int]]] = {}
    holders: Dict[int, List[Tuple[str, int]]] = {}
    for cnode, slot, number, rights, _ in r.caps:
        subject = r.cnodes.get(cnode)
        if subject and subject != "SUPERVISOR":
            holders.setdefault(number, []).append((subject, slot))
            if rights & Rights.READ:
                readers.setdefault(number, []).append((subject, slot))
    for number, o in sorted(r.objects.items()):
        kind = o["kind"]
        if kind in ("Frame", "IrqControl") or number in names:
            continue
        if kind == "Smc":
            names[number] = "smc_root"
        elif kind == "AsidPool":
            names[number] = "asid_pool"
        elif number not in holders:
            continue  # The supervisor's alone.
        elif kind == "Irq":
            names[number] = f"irq_{o['pa']}"
        elif kind == "Untyped":
            names[number] = f"ut_{o['pa']:#010x}_{o['bits']}" if o["device"] else f"ut_{holders[number][0][0].lower()}_slot{holders[number][0][1]}"
        else:
            # An endpoint or a notification is its receiver's.
            what = {"Endpoint": "ep", "Notification": "ntfn"}.get(kind, kind.lower())
            whose, slot = (readers.get(number) or [("SUPERVISOR", 0)])[0]
            name = f"{what}_{whose.lower()}"
            names[number] = name if name not in names.values() else f"{name}_slot{slot}" if slot else f"{name}_{number}"
    return names


def _add_frames(graph: CapGraph, r: _Record, at: Dict[str, int]) -> None:
    """The pages, those that go together as one object, with an edge for each mapping or capability."""
    ways: Dict[int, List[Tuple[str, str, int, int, int]]] = {}
    for space, va, number, rights, attributes in r.maps:
        ways.setdefault(number, []).append((r.spaces[space], "page_map", va, rights, attributes))
    for cnode, slot, number, rights, _ in r.caps:
        subject = r.cnodes.get(cnode)
        if r.objects[number]["kind"] == "Frame" and subject not in (None, "SUPERVISOR"):
            ways.setdefault(number, []).append((subject, "cap", slot, rights & 3, 0))

    def moved(way: List[Tuple[str, str, int, int, int]], by: int):
        return [(s, how, place + (by if how == "page_map" else 0), rights, attributes) for s, how, place, rights, attributes in way]

    groups: List[Tuple[int, int, list]] = []  # first object, bytes, its ways
    order = sorted((number for number in ways), key=lambda n: (not r.objects[n]["device"], r.objects[n]["pa"] if r.objects[n]["device"] else 0, sorted(ways[n])))
    for number in order:
        o, way = r.objects[number], sorted(ways[number])
        if groups:
            first, size, before = groups[-1]
            f = r.objects[first]
            if f["device"] == o["device"] and (not o["device"] or f["pa"] + size == o["pa"]) and moved(before, size) == way and all(
                    how == "page_map" for _, how, *_ in way):
                groups[-1] = (first, size + (1 << o["bits"]), before)
                continue
        groups.append((number, 1 << o["bits"], way))
    for number, size, way in groups:
        o = r.objects[number]
        tags = _tags(o["pa"] if o["device"] else None, size, way, at)
        if o["device"]:
            kind = ObjectKind.DEVICE_MMIO if o["pa"] < MMIO_END else ObjectKind.FRAME
            name = f"{'mmio' if kind == ObjectKind.DEVICE_MMIO else 'phys'}_{o['pa']:#010x}_{size:#x}"
        else:
            # Memory of the kernel's: which of it is as it comes. It is named by where its first holder has it.
            kind, first = ObjectKind.FRAME, min(way, key=lambda w: (w[0] == "SUPERVISOR", w))
            name = f"ram_{first[0].lower()}_{first[2]:#010x}"
        graph.add_object(CapObject(
            obj_id=name, kind=kind, name=name, paddr=o["pa"] if o["device"] else None, size_bytes=size, is_device=o["device"], tags=frozenset(tags),
        ))
        for subject, how, place, rights, attributes in way:
            mapped = how == "page_map"
            graph.add_edge(CapEdge(
                subject, name, Rights(rights), how, vaddr=place if mapped else None, slot=None if mapped else place,
                cached=bool(attributes & 1) if mapped else None, executable=not attributes & 4 if mapped else None,
            ))


def _tags(pa: Optional[int], size: int, way: List[Tuple[str, str, int, int, int]], at: Dict[str, int]) -> Set[str]:
    if pa is not None:
        tags = {tag for tag, places in PLACES.items() if any(pa < start + n and start < pa + size for start, n in places)}
    else:
        tags = set()
    where = {(subject, va) for subject, how, va, *_ in way if how == "page_map"}
    subjects = {subject for subject, _ in where}

    def there(subject: str, start: int, pages: int = 1) -> bool:
        return any(s == subject and va < start + pages * PAGE and start < va + size for s, va in where)

    surface = at["OPEN_SURFACE_VA"]
    if there("OPEN_RT", surface, 2 * at["SURFACE_STEP"] // PAGE):
        tags.add("open_surface")
    for tag, start, pages in (("passcode_page", at["STORAGE_LOCK"], 1), ("storage_bt_key", at["STORAGE_BT_KEY"], 1), ("storage_files_turn", at["STORAGE_TURN"], 1),
                              ("storage_files_window", at["STORAGE_WINDOW"], 16), ("fp_storage_window", at["STORAGE_FP_WINDOW"], 16)):
        if there("STORAGE", start, pages):
            tags.add(tag)
    if there("DISPLAY", at["DISPLAY_TOUCH_RING"]):
        tags.add("touch_ring")
    window = at["SENTINEL_WINDOW_PAGES"]
    if there("SENTINEL", at["SENTINEL_REQUEST"], window) or there("SENTINEL", at["SENTINEL_REPLY"], window):
        tags.add("sentinel_window")
    elif pa is None and "SENTINEL" in subjects:
        tags.add("sentinel_private")
    shared = [(at["FP_CMD_VA"], 1), (at["FP_STATE_VA"], 1), (at["FP_STORAGE_VA"], 16)]
    if pa is None and "FINGERPRINT" in subjects and not any(there("FINGERPRINT", *place) for place in shared):
        tags.add("fp_private")
    if pa is not None and "RADIO" in subjects:
        tags.add("radio_window")
    return tags


def _add_open_app(graph: CapGraph) -> None:
    """An open app, which is untrusted and is made while the system runs: the process manager
    (system/procmgr) makes its spaces and pages from the memory it holds, and the Open Runtime maps
    the pages and holds its threads."""
    if "OPEN_RT" not in graph.components or "PROCMGR" not in graph.components:
        return
    parts = {kind: f"{kind.value}_open_app" for kind in (ObjectKind.CNODE, ObjectKind.VSPACE, ObjectKind.TCB)}
    for kind, name in parts.items():
        graph.add_object(CapObject(obj_id=name, kind=kind, name=name, size_bits=5 if kind == ObjectKind.CNODE else None))
        graph.add_edge(CapEdge("PROCMGR", name, Rights.ALL, "at_run_time"))
    cnode, vspace, tcb = parts.values()
    graph.add_component(Component("OPEN_APP", None, False, cnode, vspace, tcb))
    graph.add_object(CapObject(obj_id="ram_open_app", kind=ObjectKind.FRAME, name="ram_open_app", size_bytes=PAGE))
    graph.add_edge(CapEdge("OPEN_RT", tcb, Rights.ALL, "at_run_time"))
    for subject in ("OPEN_APP", "OPEN_RT"):
        graph.add_edge(CapEdge(subject, "ram_open_app", Rights.READ_WRITE, "at_run_time"))
    # Its threads fault to the Open Runtime (system/procmgr/sys.rs FAULT_EP_RIGHTS).
    faults = [e.obj_id for e in graph.edges if e.subject == "PROCMGR" and e.slot == 8 and e.obj_id.startswith("ep_open_rt")]
    for name in faults:
        graph.add_edge(CapEdge("OPEN_APP", name, Rights.SEND_CALL, "at_run_time", slot=1, badge=0x101))
