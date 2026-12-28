"""Check that every copy of the open apps' socket layout agrees (make test-unit).

The layout ("NET2") is written by hand in four places: the Open Runtime
(runtime/open/net.rs, slots.rs), Radio (services/radio/ip/page.rs), the
emulator's relay (tools/net_relay.py) and the supervisor's mappings (each
board's supervisor.rs). A build with one of them out of step would corrupt
rings or fault at run time; this reads the constants out of the first three,
and what the supervisor maps from a run of it over a pretend kernel
(system/supervisor/build.py), and fails instead.

Three layouts: the narrow one (16 KiB receive rings) on QEMU, whose Radio is
the relay, Moto G Pure's wide one (64 KiB: `wide_sockets` in net.rs, `PURE` in
page.rs), and Moto G Play 2024's (256 KiB: `fogona_wide_sockets` in net.rs,
`PLAY` in page.rs). Each is checked against the copies that use it.
"""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / "tools"), str(ROOT / "system/supervisor")]
import build as supervisor
import net_relay

PLAY = ("fogona_wlan", "daily_audio", "fogona_gpu", "fp_service", "fogona_vulkan")


class Mapped:
    """What a board's supervisor maps of the sockets: the network bridge's side and Radio's."""

    def __init__(self, record):
        self.objects, self.words = record["objects"], record["words"]
        names = supervisor.components()
        spaces = {thread["vspace"]: names[thread["fault_badge"] - 16] for thread in record["threads"] if thread["fault_badge"]}
        self.maps = {(spaces.get(space), va): (str(frame), rights) for space, va, frame, rights, _ in record["maps"]}
        self.pages = {(name, va + i): self.objects[frame]["pa"] + i for (name, va), (frame, _) in self.maps.items()
                      if name in ("NET", "RADIO") for i in range(0, 1 << self.objects[frame]["bits"], 4096)}

    def sockets(self, base, extent):
        """The offsets of the pages that are there, and the physical address of each."""
        return {va - base: pa for (name, va), pa in sorted(self.pages.items()) if name == "NET" and base <= va < base + extent}

    def served(self, base, extent, radio_base):
        """How much Radio is told there is (the control page's word 5), its pages being the bridge's."""
        bridge = self.sockets(base, extent)
        for offset, pa in bridge.items():
            assert self.pages["RADIO", radio_base + offset] == pa, f"Radio's page at {offset:#x} is another"
        others = {va - radio_base for name, va in self.pages if name == "RADIO" and radio_base <= va < radio_base + extent and va - radio_base not in bridge}
        assert others <= {0x40000, 0x41000, 0x42000}, "Radio has more there than the sockets and its Bluetooth pages"
        return self.words[self.maps["NET", base][0]][5]


def rust_variant(text, variant="narrow"):
    """The Rust source as built for 'narrow', 'wide' (`wide_sockets`), or 'fogona' (`fogona_wide_sockets`)."""
    keep = {
        "narrow": "#[cfg(not(any(wide_sockets, fogona_wide_sockets)))]",
        "wide": "#[cfg(wide_sockets)]",
        "fogona": "#[cfg(fogona_wide_sockets)]",
    }[variant]
    all_cfgs = (
        r"#\[cfg\(not\(any\(wide_sockets, fogona_wide_sockets\)\)\)\]",
        r"#\[cfg\(wide_sockets\)\]",
        r"#\[cfg\(fogona_wide_sockets\)\]",
    )
    for pat in all_cfgs:
        plain = pat.replace("\\", "")
        if plain != keep:
            text = re.sub(rf"[ \t]*{pat}\n[^\n]*\n", "", text)
    return text


def rust(path, *names, variant="narrow"):
    text = rust_variant((ROOT / path).read_text(), variant)
    found = {}
    for name in names:
        m = re.search(rf"\bconst {name}: \w+ = (0x[0-9a-fA-F_]+|\d[\d_]*);", text)
        assert m, f"{path} ({variant}): no const {name}"
        found[name] = int(m.group(1).replace("_", ""), 0)
    return found


def radio(board):
    """Radio's side (page.rs): what holds for every board, and this one's row."""
    path = "services/radio/ip/page.rs"
    text = (ROOT / path).read_text()
    found = rust(path, "MAGIC", "SLOTS", "HEADERS", "HEADER", "NAME", "RINGS_A", "RINGS_B", "LEGACY_EXTENT",
                 "CMD_CONNECT", "CMD_CLOSE", "CMD_UDP", "CMD_LISTEN", "CMD_ACCEPT")
    row = re.search(rf"\bconst {board}: Layout = Layout \{{ tx: ([\d_]+), rx: ([\d_]+), first: (\d+), most: (0x[\da-f_]+) \}};", text)
    assert row, f"{path}: no {board}"
    return found | dict(zip(("TX", "RX", "FIRST", "MAX_EXTENT"), (int(n.replace("_", ""), 0) for n in row.groups())))


def windows(board):
    """The buffers this board's connections have (mod.rs): [how many, for receiving, for sending]."""
    text = (ROOT / "services/radio/ip/mod.rs").read_text()
    body = re.search(rf"pub static {board}: Board = Board \{{(.*?)\n\}};", text, re.S)[1]
    connections = rust("services/radio/ip/streams.rs", "CONNECTIONS")["CONNECTIONS"]
    rows = re.findall(r"(?:first|rest): Buffers \{ count: ([^,]+), receive: ([\d_]+), send: ([\d_]+) \}", body)
    assert len(rows) == 2, f"mod.rs: {board} has other buffers"
    many = {"CONNECTIONS": connections} | {f"CONNECTIONS - {n}": connections - n for n in range(connections)}
    return [[many.get(n) or int(n.replace("_", "")) for n in row] for row in rows]


def main():
    net = rust("runtime/open/net.rs", "BASE", "TX", "RX", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "FIRST", "RINGS_B")
    slots = rust("runtime/open/slots.rs", "SLOTS", "RESERVED", "APP_MAX", "APP_FLOOR")
    names = rust("runtime/open/names.rs", "MAX_NAME")
    ours = radio("PURE")
    relay = {k: getattr(net_relay, k) for k in ("TX", "RX", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "FIRST", "RINGS_B", "SLOTS")}

    # The same numbers in all three.
    for key in ("TX", "RX", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "FIRST", "RINGS_B"):
        # The rings' sizes are a board's own: check_wide.
        if key in ("TX", "RX", "FIRST"):
            assert net[key] == relay[key], f"{key}: net.rs {net[key]:#x}, net_relay.py {relay[key]:#x}"
        else:
            assert net[key] == ours[key] == relay[key], f"{key}: net.rs {net[key]:#x}, page.rs {ours[key]:#x}, net_relay.py {relay[key]:#x}"
    count = slots["SLOTS"]
    assert count == ours["SLOTS"] == relay["SLOTS"], "the slot count differs"
    assert "pub const SLOTS: usize = slots::SLOTS;" in (ROOT / "runtime/open/net.rs").read_text()
    asks = rust("services/radio/ip/names.rs", "NAMES", "EACH", "APPS", "LONGEST")
    assert asks["LONGEST"] == names["MAX_NAME"] == 253 and names["MAX_NAME"] < net["NAME"]
    assert net["MAGIC"] == int.from_bytes(b"NET2", "little")

    # The region: headers, then two runs of rings around the Bluetooth pages.
    stride = net["TX"] + net["RX"]
    hci = rust("runtime/open/hci.rs", "BASE")["BASE"] - net["BASE"]
    bt = rust("targets/moto-g-pure/bt.rs", "BASE")["BASE"] - 0x0B000000
    assert hci == bt == 0x40000, "the Bluetooth pages moved"
    hole = (hci, hci + 0x3000)  # two shared pages and Radio's own
    assert count <= 32, "the slot table is a 32-bit mask"
    assert net["TX"] & (net["TX"] - 1) == 0 and net["RX"] & (net["RX"] - 1) == 0, "ring positions wrap with the counters"
    assert 64 + net["NAME"] <= net["HEADER"]
    assert net["HEADERS"] + count * net["HEADER"] <= net["RINGS_A"]
    assert net["RINGS_A"] + net["FIRST"] * stride <= hole[0]
    assert net["RINGS_B"] >= hole[1]
    end = net["RINGS_B"] + (count - net["FIRST"]) * stride
    assert end == net_relay.SIZE
    used = [(0, net["RINGS_A"] + net["FIRST"] * stride), (net["RINGS_B"], end)]

    # The supervisor maps all of it on every board: in the emulator, where the relay finds it.
    with ThreadPoolExecutor() as pool:
        boards = [("qemu64", ()), ("pixel", ()), ("xt2163dl", ("display_overlay",)), ("fogona", PLAY)]
        emulator, pixel, pure, play = pool.map(lambda of: Mapped(supervisor.record(*of)), boards)
    base, physical = net["BASE"], net_relay.PAGE + 0x40000000
    needed = {off for start, stop in used for off in range(start & ~4095, stop, 4096)}
    for board in (emulator, pixel):
        mapped = board.sockets(base, ours["MAX_EXTENT"])
        assert needed <= set(mapped), f"socket pages not mapped from {min(needed - set(mapped)):#x}"
        assert hci not in mapped and hci + 0x1000 not in mapped, "the bridge has Bluetooth's pages"
    mapped = emulator.sockets(base, ours["MAX_EXTENT"])
    assert {off: physical + off for off in mapped} == mapped, "socket pages are mapped at another offset"
    assert physical + max(mapped) + 4096 <= 0x49300000, "the socket pages run into the report page"

    limit = max(mapped) + 4096
    assert limit % 0x10000 == 0 and limit >= end
    assert "SOCKETS: *mut u8 = 0x0b00_0000" in (ROOT / "targets/moto-g-pure/radio.rs").read_text()
    # The supervisor says how much it mapped (page 0, word 5) and Radio serves
    # the slots that fit: all of them here, 7 in the 49 pages older ones mapped.

    def fitting(extent):
        offsets = [net["RINGS_A"] + i * stride if i < net["FIRST"] else net["RINGS_B"] + (i - net["FIRST"]) * stride for i in range(count)]
        return sum(1 for o in offsets if o + stride <= extent)

    assert fitting(limit) == count and ours["LEGACY_EXTENT"] == 49 * 4096 and fitting(ours["LEGACY_EXTENT"]) == 7
    assert limit <= ours["MAX_EXTENT"]

    # Commands are numbered alike.
    cmds = rust("runtime/open/net.rs", "CMD_CONNECT", "CMD_CLOSE", "CMD_UDP", "CMD_LISTEN", "CMD_ACCEPT")
    for name, value in cmds.items():
        assert ours[name] == value == getattr(net_relay, name), f"{name} differs"
    # Radio has a connection for every slot, for those that wait to be accepted and two of its own.
    streams = rust("services/radio/ip/streams.rs", "CONNECTIONS", "PARKED")
    assert streams["CONNECTIONS"] >= count + streams["PARKED"] + 2
    text = (ROOT / "services/radio/ip/streams.rs").read_text()
    assert "const PARKED_EACH: usize = PARKED / 2;" in text
    assert "const BACKLOG: usize = PARKED_EACH;" in (ROOT / "services/radio/ip/sockets.rs").read_text()
    loop = rust("runtime/open/loopback.rs", "MAX_BACKLOG", "EPHEMERAL")
    assert streams["PARKED"] // 2 == net_relay.LISTEN_BACKLOG <= loop["MAX_BACKLOG"]
    # The ports Radio picks and the Open Runtime's port 0 picks never meet.
    low, high = (int(n, 0) for n in re.search(r"const PORTS: [\w:<>]+ = (0x\w+)\.\.=(0x\w+);", text).groups())
    assert 1024 <= low <= high < loop["EPHEMERAL"], f"Radio's ports {low}-{high} overlap the runtime's from {loop['EPHEMERAL']}"

    # The quotas add up: every app its floor, the system its reserve.
    runtime = (ROOT / "runtime/open/mod.rs").read_text()
    apps = max(int(n) for n in re.findall(r"pub const QUOTA_APPS: usize = (\d+);", runtime))
    assert slots["RESERVED"] + apps * slots["APP_FLOOR"] <= count
    assert slots["APP_FLOOR"] <= slots["APP_MAX"] <= count - slots["RESERVED"]
    # Names Radio may be asking for: every app its questions, the Open Runtime
    # its own, and four left for Radio.
    assert asks["APPS"] >= apps * asks["EACH"]
    assert asks["NAMES"] >= asks["APPS"] + asks["EACH"] + 4
    wide_end, stride_wide = check_wide(count, hole, pure, stride_narrow=stride)
    fogona_end = check_fogona_wide(count, hole, play, stride_wide=stride_wide)
    print(f"socket layout: {count} slots, {end:#x} bytes ({wide_end:#x} Moto G Pure, {fogona_end:#x} Moto G Play), "
          "consistent in net.rs, page.rs, net_relay.py and the supervisor")


def check_wide(count, hole, board, stride_narrow):
    """The Moto G Pure's layout: 64 KiB receive rings, the same headers."""
    names = ("BASE", "TX", "RX", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "FIRST", "RINGS_B")
    net = rust("runtime/open/net.rs", *names, variant="wide")
    narrow = rust("runtime/open/net.rs", *names)
    ours = radio("PURE")
    for key in names[1:]:
        assert net[key] == ours[key], f"wide {key}: net.rs {net[key]:#x}, page.rs {ours[key]:#x}"
    for key in ("BASE", "TX", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "RINGS_B"):
        assert net[key] == narrow[key], f"wide {key} differs from the narrow layout's"
    assert net["RX"] == 65536 and net["RX"] & (net["RX"] - 1) == 0
    stride = net["TX"] + net["RX"]
    assert stride > stride_narrow
    assert net["RINGS_A"] + net["FIRST"] * stride <= hole[0] < net["RINGS_A"] + (net["FIRST"] + 1) * stride
    assert net["RINGS_B"] >= hole[1]
    end = net["RINGS_B"] + (count - net["FIRST"]) * stride
    check_mapped(board, net, stride, hole, end, ours["MAX_EXTENT"])
    assert end <= ours["MAX_EXTENT"]
    host = re.search(r"#\[cfg\(wide_sockets\)\]\n\s*pub const BYTES: usize = (0x[0-9a-f]+);", (ROOT / "runtime/open/net.rs").read_text())
    assert host and int(host.group(1), 16) == end, "net.rs's host buffer is not the wide region"
    # Radio's and the bridge's next mappings are clear of it.
    assert 0x0B000000 + end <= 0x0B000000 + 0x300000 and net["BASE"] + end <= 0x09700000
    check_windows("PURE", net)
    build = (ROOT / "image/packages/build.py").read_text()
    assert '"--cfg", "wide_sockets"] if target == "moto" and name == "net" else []' in build
    return end, stride


def check_windows(board, net):
    """The first connections offer a window as large as the ring, the rest what fits without
    scaling; each can have on its way what the runtime's ring holds, or a round of packets."""
    first, rest = windows(board)
    assert sum(count for count, _, _ in (first, rest)) == rust("services/radio/ip/streams.rs", "CONNECTIONS")["CONNECTIONS"]
    best = first if first[0] else rest
    assert best[1] == net["RX"] and best[2] >= net["TX"], f"{board}: buffers of {best}, rings of {net['RX']} and {net['TX']}"
    assert rest[1] == 65536 and rest[2] >= 8 * 1460


def check_mapped(board, net, stride, hole, end, most):
    """The supervisor maps every page the layout uses and nothing beyond it, and says so."""
    mapped = set(board.sockets(net["BASE"], most))
    needed = set(range(0, net["RINGS_A"] + net["FIRST"] * stride, 4096)) | set(range(net["RINGS_B"], end, 4096))
    assert needed <= mapped, f"socket pages not mapped from {min(needed - mapped):#x}"
    assert max(mapped) + 4096 == end, f"the supervisor maps {max(mapped) + 4096:#x} bytes, the layout needs {end:#x}"
    assert not mapped & set(range(*hole, 4096)), "the bridge has Bluetooth's pages"
    assert board.served(net["BASE"], most, 0x0B000000) == end, "Radio is told of another size"


def check_fogona_wide(count, hole, board, stride_wide):
    """Moto G Play 2024's layout: 256 KiB receive rings."""
    names = ("BASE", "TX", "RX", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "FIRST", "RINGS_B")
    net = rust("runtime/open/net.rs", *names, variant="fogona")
    narrow = rust("runtime/open/net.rs", *names)
    ours = radio("PLAY")
    for key in names[1:]:
        assert net[key] == ours[key], f"fogona {key}: net.rs {net[key]:#x}, page.rs {ours[key]:#x}"
    for key in ("BASE", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "RINGS_B"):
        assert net[key] == narrow[key], f"fogona {key} differs from the narrow layout's"
    assert net["TX"] == 65536 and net["TX"] & (net["TX"] - 1) == 0
    assert net["RX"] == 262144 and net["RX"] & (net["RX"] - 1) == 0 and net["FIRST"] == 0
    stride = net["TX"] + net["RX"]
    assert stride > stride_wide
    assert net["RINGS_A"] + (net["FIRST"] + 1) * stride > hole[0]
    assert net["RINGS_B"] >= hole[1]
    end = net["RINGS_B"] + (count - net["FIRST"]) * stride
    check_mapped(board, net, stride, hole, end, ours["MAX_EXTENT"])
    assert end <= ours["MAX_EXTENT"]
    host = re.search(r"#\[cfg\(fogona_wide_sockets\)\]\n\s*pub const BYTES: usize = (0x[0-9a-f]+);", (ROOT / "runtime/open/net.rs").read_text())
    assert host and int(host.group(1), 16) == end, "net.rs's host buffer is not the Fogona wide region"
    assert 0x0B000000 + end <= 0x0B000000 + ours["MAX_EXTENT"] and net["BASE"] + end <= net["BASE"] + ours["MAX_EXTENT"]
    check_windows("PLAY", net)
    build = (ROOT / "image/packages/build.py").read_text()
    assert '"--cfg", "fogona_wide_sockets"] if (target == "fogona" and name == "net") or fogona_radio else []' in build
    check_fogona(net, board, end, ours["MAX_EXTENT"])
    return end


def check_fogona(net, board, end, max_extent):
    """The Moto G Play maps the wide region from one run of clean DRAM
    (devices.rs NET), which its loader zeroes."""
    mapped = board.sockets(net["BASE"], max_extent)
    base = mapped[0]
    assert {off: base + off for off in mapped} == mapped, "the sockets are not one run of memory"
    assert base + end <= 0xc5000000, "the sockets run into the scratch region"

    # Radio also shares Audio's control page and publishes the accelerometer
    # sample. Keep both pages outside even the largest supported socket map.
    folder = ROOT / "targets/moto-g-play-2024"
    controls = ("CONTROL", "MOTION")
    rows = dict(re.findall(r"^const (\w+): usize = (0x[0-9a-f_]+);", (folder / "dsp/mod.rs").read_text(), re.M))
    control_pages = [int(rows[name].replace("_", ""), 16) for name in controls]
    assert len(set(control_pages)) == len(control_pages), "Radio control pages must be distinct"
    for name, va in zip(controls, control_pages):
        assert va % 4096 == 0, f"{name} must start on a page boundary"
        assert va >= 0x0B000000 + max_extent, f"{name} overlaps the reserved socket range"
        assert board.maps["RADIO", va][1] == 3, f"{name} is not Radio's to write"
    loader = (folder / "loader/main.rs").read_text()
    row = f"const NETWORK: Range<u64> = {base >> 16:#x}_{base & 0xffff:04x}..{base + end >> 16:#x}_{base + end & 0xffff:04x};"
    assert row in loader, f"the loader's {row}"
    assert "[&SHARED, &NETWORK].into_iter().for_each(|r| clear(" in loader and "\n        NETWORK,\n" in loader.split("let cached = ")[-1]


if __name__ == "__main__":
    main()
