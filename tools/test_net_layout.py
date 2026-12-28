"""Check that every copy of the open apps' socket layout agrees (make test-unit).

The layout ("NET2") is written by hand in four places: the Open Runtime
(runtime/open/net.rs, slots.rs), Radio (targets/moto-g-pure/ip/sockets.c), the
emulator's relay (tools/net_relay.py) and the supervisor's mappings (each
board's supervisor.rs). A build with one of them out of step would corrupt
rings or fault at run time; this reads the constants out of the first three,
and what the supervisor maps from a run of it over a pretend kernel
(system/supervisor/build.py), and fails instead.

Three layouts: the narrow one (16 KiB receive rings) on QEMU,
Moto G Pure's wide one (64 KiB: `wide_sockets` in net.rs,
VIOLET_WIDE_SOCKETS in sockets.c and lwipopts.h),
and Moto G Play 2024's scaled wide one (256 KiB: `fogona_wide_sockets` in
net.rs, VIOLET_FOGONA_WIDE_SOCKETS in sockets.c and lwipopts.h). Each is
checked against the copies that use it.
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


def _eval_c_cond(cond, macros):
    cond = re.sub(r"defined\s*\(\s*(\w+)\s*\)", lambda m: "1" if macros.get(m.group(1), 0) else "0", cond)
    cond = re.sub(r"\b([A-Za-z_]\w*)\b", lambda m: str(macros.get(m.group(1), 0)) if m.group(1) not in ("and", "or", "not") else m.group(1), cond)
    cond = cond.replace("&&", " and ").replace("||", " or ").replace("!", " not ")
    return bool(eval(cond, {"__builtins__": {}}, {}))


def c_variant(text, variant="narrow"):
    """The C source as compiled for 'narrow', 'wide', or 'fogona'."""
    macros = {
        "VIOLET_WIDE_SOCKETS": 1 if variant in ("wide", "fogona") else 0,
        "VIOLET_FOGONA_WIDE_SOCKETS": 1 if variant == "fogona" else 0,
        "FOGONA_CELL_IPV6": 1 if variant == "fogona" else 0,
        "LWIP_IPV6": 1 if variant == "fogona" else 0,
    }
    tracked = set(macros.keys())
    out = []
    # stack entries: (is_tracked, any_taken, currently_active)
    stack = []
    for line in text.splitlines(keepends=True):
        s = line.strip()
        m_if = re.match(r"^#(ifdef|ifndef|if)\s+(.+)$", s)
        m_elif = re.match(r"^#elif\s+(.+)$", s)
        if m_if:
            kind, expr = m_if.group(1), m_if.group(2)
            uses_tracked = any(re.search(rf"\b{k}\b", expr) for k in tracked)
            if uses_tracked and all(t for _, _, t in stack):
                if kind == "ifdef":
                    taken = bool(macros.get(expr.strip(), 0))
                elif kind == "ifndef":
                    taken = not bool(macros.get(expr.strip(), 0))
                else:
                    taken = _eval_c_cond(expr, macros)
                stack.append((True, taken, taken))
                continue
            stack.append((False, True, True))
        elif m_elif and stack:
            is_t, any_t, _cur = stack[-1]
            if is_t:
                parent_active = all(t for _, _, t in stack[:-1])
                taken = parent_active and (not any_t) and _eval_c_cond(m_elif.group(1), macros)
                stack[-1] = (True, any_t or taken, taken)
                continue
        elif s.startswith("#else") and stack:
            is_t, any_t, _cur = stack[-1]
            if is_t:
                parent_active = all(t for _, _, t in stack[:-1])
                taken = parent_active and (not any_t)
                stack[-1] = (True, True, taken)
                continue
        elif s.startswith("#endif") and stack:
            is_t, _, _ = stack.pop()
            if is_t:
                continue
        if all(t for _, _, t in stack):
            out.append(line)
    return "".join(out)


def rust(path, *names, variant="narrow"):
    text = rust_variant((ROOT / path).read_text(), variant)
    found = {}
    for name in names:
        m = re.search(rf"\bconst {name}: \w+ = (0x[0-9a-fA-F_]+|\d[\d_]*);", text)
        assert m, f"{path} ({variant}): no const {name}"
        found[name] = int(m.group(1).replace("_", ""), 0)
    return found


def c_enums(path, variant="narrow"):
    text = c_variant((ROOT / path).read_text(), variant)
    found = {}
    for body in re.findall(r"enum\s*\{([^}]*)\}", text):
        for item in body.split(","):
            m = re.fullmatch(r"\s*(\w+)\s*=\s*(0x[0-9a-fA-F]+|\d+)\s*", item)
            if m:
                found[m.group(1)] = int(m.group(2), 0)
    return found


def defines(path, variant="narrow"):
    text = c_variant((ROOT / path).read_text(), variant)
    return {m.group(1): m.group(2) for m in re.finditer(r"^#define (\w+) (.+)$", text, re.M)}


def main():
    net = rust("runtime/open/net.rs", "BASE", "TX", "RX", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "FIRST", "RINGS_B")
    slots = rust("runtime/open/slots.rs", "SLOTS", "RESERVED", "APP_MAX", "APP_FLOOR")
    names = rust("runtime/open/names.rs", "MAX_NAME")
    radio = c_enums("targets/moto-g-pure/ip/sockets.c")
    relay = {k: getattr(net_relay, k) for k in ("TX", "RX", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "FIRST", "RINGS_B", "SLOTS")}

    # The same numbers in all three.
    for key in ("TX", "RX", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "FIRST", "RINGS_B"):
        assert net[key] == radio[key] == relay[key], f"{key}: net.rs {net[key]:#x}, sockets.c {radio[key]:#x}, net_relay.py {relay[key]:#x}"
    count = slots["SLOTS"]
    assert count == radio["SLOTS"] == relay["SLOTS"], "the slot count differs"
    assert "pub const SLOTS: usize = slots::SLOTS;" in (ROOT / "runtime/open/net.rs").read_text()
    assert radio["MAX_NAME"] == names["MAX_NAME"] == 253 and names["MAX_NAME"] < net["NAME"]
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
        mapped = board.sockets(base, radio["MAX_EXTENT"])
        assert needed <= set(mapped), f"socket pages not mapped from {min(needed - set(mapped)):#x}"
        assert hci not in mapped and hci + 0x1000 not in mapped, "the bridge has Bluetooth's pages"
    mapped = emulator.sockets(base, radio["MAX_EXTENT"])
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

    assert fitting(limit) == count and radio["LEGACY_EXTENT"] == 49 * 4096 and fitting(radio["LEGACY_EXTENT"]) == 7
    assert limit <= radio["MAX_EXTENT"]

    # lwIP has a connection for every slot, and a window that fits the ring.
    lwip = defines("targets/moto-g-pure/ip/lwipopts.h")
    assert int(lwip["MEMP_NUM_TCP_PCB"]) >= count + 2
    # A UDP PCB for every slot, for each source port DNS uses at once (with
    # LWIP_DNS_SECURE's random ports lwIP makes one a port), and for DHCP.
    assert int(lwip["LWIP_DNS_SECURE"]) & 2 and 1 <= int(lwip["DNS_MAX_SOURCE_PORTS"]) <= int(lwip["DNS_TABLE_SIZE"])
    assert int(lwip["MEMP_NUM_UDP_PCB"]) >= count + int(lwip["DNS_MAX_SOURCE_PORTS"]) + 1
    assert int(lwip["MEMP_NUM_TCP_SEG"]) >= count
    # Commands are numbered alike; a listener's connections waiting to be
    # accepted have lwIP connections of their own, and lwIP counts them
    # against the backlog (which drops SYNs past it).
    cmds = rust("runtime/open/net.rs", "CMD_CONNECT", "CMD_CLOSE", "CMD_UDP", "CMD_LISTEN", "CMD_ACCEPT")
    for name, value in cmds.items():
        assert radio[name] == value == getattr(net_relay, name), f"{name} differs"
    assert int(lwip["MEMP_NUM_TCP_PCB"]) >= count + radio["PARKED"] + 2
    assert lwip["TCP_LISTEN_BACKLOG"] == "1" and lwip["SO_REUSE"] == "1"
    loop = rust("runtime/open/loopback.rs", "MAX_BACKLOG")
    assert radio["LISTEN_BACKLOG"] == net_relay.LISTEN_BACKLOG <= loop["MAX_BACKLOG"] and radio["LISTEN_BACKLOG"] <= radio["PARKED"]
    assert 1 <= int(lwip["MEMP_NUM_TCP_PCB_LISTEN"]) <= count
    # The window is the whole receive ring: received bytes go straight into it.
    assert int(lwip["TCP_WND"]) == net["RX"] and 4 * int(lwip["TCP_MSS"]) <= int(lwip["TCP_WND"]) <= 0xffff
    assert lwip["TCP_SND_BUF"] == "(8*TCP_MSS)" and 8 * int(lwip["TCP_MSS"]) <= int(lwip["MEM_SIZE"]) // 2
    assert 2 * 8 <= int(lwip["TCP_SND_QUEUELEN"]) <= int(lwip["MEMP_NUM_TCP_SEG"])
    # lwIP's own local ports and the Open Runtime's port 0 picks never meet.
    eph = rust("runtime/open/loopback.rs", "EPHEMERAL")["EPHEMERAL"]
    for proto in ("TCP", "UDP"):
        lo, hi = int(lwip[f"{proto}_LOCAL_PORT_RANGE_START"], 0), int(lwip[f"{proto}_LOCAL_PORT_RANGE_END"], 0)
        assert 1024 <= lo <= hi < eph, f"lwIP's {proto} local ports {lo}-{hi} overlap the runtime's from {eph}"

    # The quotas add up: every app its floor, the system its reserve.
    runtime = (ROOT / "runtime/open/mod.rs").read_text()
    apps = max(int(n) for n in re.findall(r"pub const QUOTA_APPS: usize = (\d+);", runtime))
    assert slots["RESERVED"] + apps * slots["APP_FLOOR"] <= count
    assert slots["APP_FLOOR"] <= slots["APP_MAX"] <= count - slots["RESERVED"]
    # Names lwIP may be asking for: every app its questions, the Open Runtime
    # its own, and four of lwIP's table left for Radio.
    sockets_c = (ROOT / "targets/moto-g-pure/ip/sockets.c").read_text()
    assert "ASKS = APP_ASKS + ASKS_EACH" in sockets_c
    assert radio["APP_ASKS"] >= apps * radio["ASKS_EACH"]
    assert int(lwip["DNS_TABLE_SIZE"]) >= radio["APP_ASKS"] + radio["ASKS_EACH"] + 4
    wide_end, stride_wide = check_wide(count, hole, pure, stride_narrow=stride)
    fogona_end = check_fogona_wide(count, hole, play, stride_wide=stride_wide)
    print(f"socket layout: {count} slots, {end:#x} bytes ({wide_end:#x} Moto G Pure, {fogona_end:#x} Moto G Play), "
          "consistent in net.rs, sockets.c, net_relay.py and the supervisor")


def check_wide(count, hole, board, stride_narrow):
    """The Moto G Pure's layout: 64 KiB receive rings, the same headers."""
    names = ("BASE", "TX", "RX", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "FIRST", "RINGS_B")
    net = rust("runtime/open/net.rs", *names, variant="wide")
    narrow = rust("runtime/open/net.rs", *names)
    radio = c_enums("targets/moto-g-pure/ip/sockets.c", variant="wide")
    for key in names[1:]:
        assert net[key] == radio[key], f"wide {key}: net.rs {net[key]:#x}, sockets.c {radio[key]:#x}"
    for key in ("BASE", "TX", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "RINGS_B"):
        assert net[key] == narrow[key], f"wide {key} differs from the narrow layout's"
    assert net["RX"] == 65536 and net["RX"] & (net["RX"] - 1) == 0
    stride = net["TX"] + net["RX"]
    assert stride > stride_narrow
    assert net["RINGS_A"] + net["FIRST"] * stride <= hole[0] < net["RINGS_A"] + (net["FIRST"] + 1) * stride
    assert net["RINGS_B"] >= hole[1]
    end = net["RINGS_B"] + (count - net["FIRST"]) * stride
    check_mapped(board, net, stride, hole, end, radio["MAX_EXTENT"])
    assert end <= radio["MAX_EXTENT"]
    host = re.search(r"#\[cfg\(wide_sockets\)\]\n\s*pub const BYTES: usize = (0x[0-9a-f]+);", (ROOT / "runtime/open/net.rs").read_text())
    assert host and int(host.group(1), 16) == end, "net.rs's host buffer is not the wide region"
    # Radio's and the bridge's next mappings are clear of it.
    assert 0x0B000000 + end <= 0x0B000000 + 0x300000 and net["BASE"] + end <= 0x09700000
    lwip = defines("targets/moto-g-pure/ip/lwipopts.h", variant="wide")
    assert int(lwip["TCP_WND"]) == min(net["RX"], 0xffff), "the wide window is not the ring"
    assert lwip["LWIP_DISABLE_TCP_SANITY_CHECKS"] == "1" and 0 < int(lwip["TCP_OOSEQ_MAX_PBUFS"]) < int(lwip["PBUF_POOL_SIZE"])
    build = (ROOT / "image/packages/build.py").read_text()
    assert '"--cfg", "wide_sockets"] if target == "moto" and name == "net" else []' in build
    assert 'ip_objects(repo, out, [*common_mapped, "-DVIOLET_WIDE_SOCKETS"])' in build
    return end, stride


def check_mapped(board, net, stride, hole, end, most):
    """The supervisor maps every page the layout uses and nothing beyond it, and says so."""
    mapped = set(board.sockets(net["BASE"], most))
    needed = set(range(0, net["RINGS_A"] + net["FIRST"] * stride, 4096)) | set(range(net["RINGS_B"], end, 4096))
    assert needed <= mapped, f"socket pages not mapped from {min(needed - mapped):#x}"
    assert max(mapped) + 4096 == end, f"the supervisor maps {max(mapped) + 4096:#x} bytes, the layout needs {end:#x}"
    assert not mapped & set(range(*hole, 4096)), "the bridge has Bluetooth's pages"
    assert board.served(net["BASE"], most, 0x0B000000) == end, "Radio is told of another size"


def check_fogona_wide(count, hole, board, stride_wide):
    """Moto G Play 2024's scaled layout: 256 KiB receive rings, TCP_RCV_SCALE=3."""
    names = ("BASE", "TX", "RX", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "FIRST", "RINGS_B")
    net = rust("runtime/open/net.rs", *names, variant="fogona")
    narrow = rust("runtime/open/net.rs", *names)
    radio = c_enums("targets/moto-g-pure/ip/sockets.c", variant="fogona")
    for key in names[1:]:
        assert net[key] == radio[key], f"fogona {key}: net.rs {net[key]:#x}, sockets.c {radio[key]:#x}"
    for key in ("BASE", "MAGIC", "HEADERS", "HEADER", "NAME", "RINGS_A", "RINGS_B"):
        assert net[key] == narrow[key], f"fogona {key} differs from the narrow layout's"
    assert net["TX"] == 65536 and net["TX"] & (net["TX"] - 1) == 0
    assert net["RX"] == 262144 and net["RX"] & (net["RX"] - 1) == 0 and net["FIRST"] == 0
    stride = net["TX"] + net["RX"]
    assert stride > stride_wide
    assert net["RINGS_A"] + (net["FIRST"] + 1) * stride > hole[0]
    assert net["RINGS_B"] >= hole[1]
    end = net["RINGS_B"] + (count - net["FIRST"]) * stride
    check_mapped(board, net, stride, hole, end, radio["MAX_EXTENT"])
    assert end <= radio["MAX_EXTENT"]
    host = re.search(r"#\[cfg\(fogona_wide_sockets\)\]\n\s*pub const BYTES: usize = (0x[0-9a-f]+);", (ROOT / "runtime/open/net.rs").read_text())
    assert host and int(host.group(1), 16) == end, "net.rs's host buffer is not the Fogona wide region"
    assert 0x0B000000 + end <= 0x0B000000 + radio["MAX_EXTENT"] and net["BASE"] + end <= net["BASE"] + radio["MAX_EXTENT"]
    lwip = defines("targets/moto-g-pure/ip/lwipopts.h", variant="fogona")
    tcp_wnd = int(lwip["TCP_WND"])
    rcv_scale = int(lwip["TCP_RCV_SCALE"])
    assert lwip["LWIP_WND_SCALE"] == "1" and rcv_scale == 3 and (tcp_wnd >> rcv_scale) <= 0xffff
    assert tcp_wnd == net["RX"], f"Fogona TCP_WND {tcp_wnd} != RX {net['RX']}"
    assert lwip["LWIP_DISABLE_TCP_SANITY_CHECKS"] == "1" and 0 < int(lwip["TCP_OOSEQ_MAX_PBUFS"]) < int(lwip["PBUF_POOL_SIZE"])
    build = (ROOT / "image/packages/build.py").read_text()
    assert '"--cfg", "fogona_wide_sockets"] if target == "fogona" and name == "net" else []' in build
    assert '[*common, "-DVIOLET_WIDE_SOCKETS", "-DVIOLET_FOGONA_WIDE_SOCKETS"]' in (ROOT / "targets/moto-g-play-2024/build.py").read_text()
    check_fogona(net, board, end, radio["MAX_EXTENT"])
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
    layout = defines("targets/moto-g-play-2024/wlan/memory.h")
    controls = ("FG_RADIO_AUDIO_CONTROL_VA", "FG_RADIO_ACCEL_SAMPLE_VA")
    control_pages = [int(layout[name].rstrip("u"), 16) for name in controls]
    assert len(set(control_pages)) == len(control_pages), "Radio control pages must be distinct"
    for name, va in zip(controls, control_pages):
        assert va % 4096 == 0, f"{name} must start on a page boundary"
        assert va >= 0x0B000000 + max_extent, f"{name} overlaps the reserved socket range"
        assert board.maps["RADIO", va][1] == 3, f"{name} is not Radio's to write"
    assert "word(FG_RADIO_AUDIO_CONTROL_VA)" in (folder / "wlan/audio_transport.c").read_text()
    assert "(uintptr_t)FG_RADIO_ACCEL_SAMPLE_VA" in (folder / "audio_glink.h").read_text()
    loader = (folder / "loader/main.rs").read_text()
    row = f"const NETWORK: Range<u64> = {base >> 16:#x}_{base & 0xffff:04x}..{base + end >> 16:#x}_{base + end & 0xffff:04x};"
    assert row in loader, f"the loader's {row}"
    assert "[&SHARED, &NETWORK].into_iter().for_each(|r| clear(" in loader and "\n        NETWORK,\n" in loader.split("let cached = ")[-1]


if __name__ == "__main__":
    main()
