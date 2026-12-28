"""The TCP/IP library of the handsets' Radio (ip/): smoltcp, in Rust, and the six small crates it needs.

Each is downloaded once from crates.io, checked against its SHA-256 and compiled by the rustc that
compiles Radio: no cargo, no build script run. `flags` gives what a rustc command adds to use it.
"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

_TOOLS = str(Path(__file__).resolve().parents[2] / "tools")
if _TOOLS not in sys.path:
    sys.path.insert(0, _TOOLS)
import violet_build_cas as cas

# In this order: name, version, SHA-256 of the crate file, edition, features, the crates it uses.
CRATES = (
    ("bitflags", "1.3.2", "bef38d45163c2f1dde094a7dfd33ccf595c92905c8f8f4fdc18d06fb1037718a", 2018, (), ()),
    ("byteorder", "1.5.1", "34fb07aac3b9f547c7af8dc897dfe73c10847b6c71130c364bdd7891d979c816", 2021, (), ()),
    ("cfg-if", "1.0.5", "4e7648175b45a9a48536d676f68d918270699102aa8dab5496df06904c914600", 2018, (), ()),
    ("managed", "0.8.0", "0ca88d725a0a943b096803bd34e73a4437208b6077654cc4ecb2947a5f91618d", 2015, ("map",), ()),
    ("stable_deref_trait", "1.2.1", "6ce2be8dc25455e1f91df71bfa12ad37d7af1092ae736f3a6cd0e37bc7810596", 2015, (), ()),
    ("hash32", "0.3.1", "47d60b12902ba28e2730cd37e95b8c9223af2808df9e902d4df49588d1470606", 2021, (), ("byteorder",)),
    ("heapless", "0.9.4", "411fdef4df93751117bd9ef8caa0e7f99c65dafec5bd84313eb8e2fdd75e32f2", 2021, (),
     ("hash32", "stable_deref_trait")),
    ("smoltcp", "0.14.0", "b6f8b28ad56c6e35524a37dd492af5d1a47e31e1a4d175cd12f89c075f01980f", 2024,
     # Radio does Ethernet, ARP and UDP itself. socket-udp is for the answer to a closed port,
     # medium-ethernet for the form of a DHCP message.
     ("socket", "medium-ip", "medium-ethernet", "proto-ipv4", "proto-ipv6", "proto-dhcpv4", "proto-dns",
      "auto-icmp-echo-reply", "socket-tcp", "socket-tcp-reno", "socket-udp"),
     ("bitflags", "byteorder", "cfg-if", "heapless", "managed")),
)
# smoltcp's build script does nothing but write these: how much of each it has room for.
ROOM = {
    "IFACE_MAX_ADDR_COUNT": 2, "IFACE_MAX_MULTICAST_GROUP_COUNT": 1, "IFACE_MAX_SIXLOWPAN_ADDRESS_CONTEXT_COUNT": 1,
    "IFACE_NEIGHBOR_CACHE_COUNT": 1, "IFACE_MAX_ROUTE_COUNT": 1, "IFACE_MAX_PREFIX_COUNT": 1,
    "FRAGMENTATION_BUFFER_SIZE": 256,
    # Pieces of a connection's stream that came before a lost one.
    "ASSEMBLER_MAX_SEGMENT_COUNT": 32,
    "REASSEMBLY_BUFFER_SIZE": 256, "REASSEMBLY_BUFFER_COUNT": 1, "IPV6_HBH_MAX_OPTIONS": 4, "DNS_MAX_RESULT_COUNT": 1,
    "DNS_MAX_SERVER_COUNT": 1, "DNS_MAX_NAME_SIZE": 255, "RPL_RELATIONS_BUFFER_COUNT": 1, "RPL_PARENTS_BUFFER_COUNT": 1,
}


def _source(repo, name, version, digest):
    folder = Path(repo) / "build/downloads/crates" / f"{name}-{version}"
    if folder.is_dir():
        return folder
    folder.parent.mkdir(parents=True, exist_ok=True)
    file = cas.download(f"https://static.crates.io/crates/{name}/{name}-{version}.crate", digest,
                        folder.parent / f"{name}-{version}.crate")
    with tempfile.TemporaryDirectory(dir=folder.parent) as tmp:
        with tarfile.open(file) as archive:
            archive.extractall(tmp, filter="data")
        try:
            (Path(tmp) / folder.name).rename(folder)
        except OSError:
            if not folder.is_dir():
                raise
    return folder


def flags(repo, rustc, *options):
    """What to add to a rustc command for `extern crate smoltcp`, built for `options` (a target, an optimization)."""
    repo, rustc, options = Path(repo).resolve(), str(rustc), [str(o) for o in options]
    key = hashlib.sha256(json.dumps([cas.tool_version(rustc), cas.sha256_file(__file__), options]).encode()).hexdigest()[:16]
    done = cas.cas_dir(repo, "ip", key)
    library = done / "libsmoltcp.rlib"
    if not library.is_file():
        with cas.cas_lock(done / ".lock"):
            if not library.is_file():
                _build(repo, rustc, options, done)
    return ["--extern", f"smoltcp={library}", "-L", f"dependency={done}"]


def _build(repo, rustc, options, done):
    with tempfile.TemporaryDirectory(dir=done) as tmp:
        tmp = Path(tmp)
        (tmp / "config.rs").write_text("".join(f"pub const {name}: usize = {value};\n" for name, value in ROOM.items()))
        for name, version, digest, edition, features, uses in CRATES:
            folder = _source(repo, name, version, digest)
            crate = name.replace("-", "_")
            subprocess.run([
                rustc, "--crate-type=rlib", "--crate-name", crate, f"--edition={edition}", "--cap-lints=allow",
                "-Cmetadata=violet-ip", *options, f"--remap-path-prefix={folder}=/violet-crates/{name}",
                *(x for feature in features for x in ("--cfg", f'feature="{feature}"')),
                *(x for use in uses for x in ("--extern", f"{use.replace('-', '_')}={tmp / ('lib' + use.replace('-', '_') + '.rlib')}")),
                "-L", f"dependency={tmp}", folder / "src/lib.rs", "-o", tmp / f"lib{crate}.rlib",
            ], check=True, env={**os.environ, "OUT_DIR": str(tmp)})
        # smoltcp last: with it the rest are there.
        for file in sorted(tmp.glob("*.rlib"), key=lambda file: file.name == "libsmoltcp.rlib"):
            os.replace(file, done / file.name)


if __name__ == "__main__":
    print(*flags(Path(__file__).resolve().parents[2], shutil.which("rustc"), *sys.argv[1:]))
