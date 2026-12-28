"""The TCP/IP library of the handsets' Radio (ip/): smoltcp, in Rust, and the six small crates it needs.

tools/crates.py downloads each from crates.io, checks it against its SHA-256 and compiles it with the rustc
that compiles Radio. `flags` gives what a rustc command adds to use it.
"""
from pathlib import Path
import shutil
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tools"))
import crates

# In this order: name, version, SHA-256 of the crate file, edition, features, the crates it uses, cfg.
CRATES = (
    ("bitflags", "1.3.2", "bef38d45163c2f1dde094a7dfd33ccf595c92905c8f8f4fdc18d06fb1037718a", 2018, (), (), ()),
    ("byteorder", "1.5.1", "34fb07aac3b9f547c7af8dc897dfe73c10847b6c71130c364bdd7891d979c816", 2021, (), (), ()),
    ("cfg-if", "1.0.5", "4e7648175b45a9a48536d676f68d918270699102aa8dab5496df06904c914600", 2018, (), (), ()),
    ("managed", "0.8.0", "0ca88d725a0a943b096803bd34e73a4437208b6077654cc4ecb2947a5f91618d", 2015, ("map",), (), ()),
    ("stable_deref_trait", "1.2.1", "6ce2be8dc25455e1f91df71bfa12ad37d7af1092ae736f3a6cd0e37bc7810596", 2015, (), (), ()),
    ("hash32", "0.3.1", "47d60b12902ba28e2730cd37e95b8c9223af2808df9e902d4df49588d1470606", 2021, (), ("byteorder",), ()),
    ("heapless", "0.9.4", "411fdef4df93751117bd9ef8caa0e7f99c65dafec5bd84313eb8e2fdd75e32f2", 2021, (),
     ("hash32", "stable_deref_trait"), ()),
    ("smoltcp", "0.14.0", "b6f8b28ad56c6e35524a37dd492af5d1a47e31e1a4d175cd12f89c075f01980f", 2024,
     # Radio does Ethernet, ARP and UDP itself. socket-udp is for the answer to a closed port,
     # medium-ethernet for the form of a DHCP message.
     ("socket", "medium-ip", "medium-ethernet", "proto-ipv4", "proto-ipv6", "proto-dhcpv4", "proto-dns",
      "auto-icmp-echo-reply", "socket-tcp", "socket-tcp-reno", "socket-udp"),
     ("bitflags", "byteorder", "cfg_if", "heapless", "managed"), ()),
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


def flags(repo, rustc, *options):
    """What to add to a rustc command for `extern crate smoltcp`, built for `options` (a target, an optimization)."""
    config = "".join(f"pub const {name}: usize = {value};\n" for name, value in ROOM.items())
    done = crates.build(repo, rustc, CRATES, options, {"config.rs": config})
    return ["--extern", f"smoltcp={done / 'libsmoltcp.rlib'}", "-L", f"dependency={done}"]


if __name__ == "__main__":
    print(*flags(Path(__file__).resolve().parents[2], shutil.which("rustc"), *sys.argv[1:]))
