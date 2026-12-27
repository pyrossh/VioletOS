"""The phone's wiring as a TLA+ module, for Phone.tla: which part can tell which other what.

Taken from what the supervisor itself does, by tools/cap_verify, for the Moto G Play 2024 with
everything on, the build with the most parts. A channel is memory two parts share, an endpoint one serves and
others call, or the devices a part has for itself, and is named after who holds it. So whoever gets
at something new makes a channel Phone.tla does not know, and it says so.

The supervisor is not a part here: it makes the wiring, and judges what it is asked (Boot.tla,
Packages.tla). A notification only says that something happened. Print the module:
python3 tests/tla/wiring.py
"""
from collections import defaultdict
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
from tools.cap_verify import FogonaConfig, ObjectKind, Rights, extract_fogona_graph  # noqa: E402
from tools.cap_verify.extract import supervisor_build  # noqa: E402,F401  (test_tla.py's)

MEMORY = {ObjectKind.FRAME, ObjectKind.DEVICE_MMIO}
CONTROL = {ObjectKind.CNODE, ObjectKind.VSPACE, ObjectKind.TCB}


def wiring(tree=ROOT):
    """(the parts, {channel: {part: its rights}}, {(who, whom it can change)}) of the supervisor in `tree`."""
    graph = extract_fogona_graph(tree, FogonaConfig.full())
    # (Identities that no package has today are left out.)
    parts = {name for name in graph.components if name != "SUPERVISOR" and not name.startswith("APP_")}
    channels, changes = defaultdict(lambda: defaultdict(lambda: Rights.NONE)), set()
    for name, thing in graph.objects.items():
        held = [e for e in graph.edges_for_object(name) if e.subject in parts]
        if thing.kind in MEMORY:
            ends = defaultdict(lambda: Rights.NONE)
            for e in held:
                ends[e.subject] |= e.rights & Rights.READ_WRITE
            writers = sorted(p for p in ends if ends[p] & Rights.WRITE)
            readers = sorted(set(ends) - set(writers))
            if len(ends) > 1:
                called = "_and_".join(writers or ["SUPERVISOR"]) + ("_to_" + "_and_".join(readers) if readers else "")
            elif ends and name.startswith(("phys_", "mmio_")):   # (any other is the part's own memory)
                [called] = (f"{p}_alone" for p in ends)
            else:
                continue
            for part, rights in ends.items():
                channels[called][part] |= rights
        elif thing.kind == ObjectKind.ENDPOINT:
            serves = [e.subject for e in held if e.rights & Rights.READ]
            callers = defaultdict(set)   # by badge: the server knows no more of who calls
            for e in held:
                if e.subject not in serves:
                    callers[e.badge].add(e.subject)
            for who in callers.values() if serves else ():
                for part in {*serves, *who}:
                    channels["_and_".join(sorted(serves)) + "_for_" + "_and_".join(sorted(who))][part] |= Rights.READ_WRITE
        elif thing.kind in CONTROL:
            [owner] = (c.name for c in graph.components.values() if name in (c.cnode_id, c.vspace_id, c.tcb_id))
            changes |= {(e.subject, owner) for e in held if e.subject != owner}
    return parts, channels, changes


def module(parts, channels, changes):
    def text(value):
        return f'"{value}"' if isinstance(value, str) else "<<" + ", ".join(map(text, value)) + ">>"

    def define(name, values):
        return f"{name} == {{\n  " + ",\n  ".join(map(text, sorted(values))) + " }\n"

    def ends(right):
        return {(part, name) for name, held in channels.items() for part, rights in held.items() if rights & right}
    return ("------------------------------- MODULE Wiring -------------------------------\n"
            "\\* Made by wiring.py from the supervisor's source: do not edit.\n"
            + define("Parts", parts) + define("Channels", channels)
            + "\\* Who sees what passes there, and who can put something else there.\n"
            + define("Reads", ends(Rights.READ)) + define("Writes", ends(Rights.WRITE))
            + "\\* Who can change whom: its memory, its threads or what it may touch.\n" + define("Changes", changes)
            + "=============================================================================\n")


if __name__ == "__main__":
    print(module(*wiring()), end="")
