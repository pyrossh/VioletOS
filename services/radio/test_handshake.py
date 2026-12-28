"""How the phone agrees on keys with an access point (handshake/), against another side in Python.

This side is written from IEEE 802.11 with Python's hashlib and hmac and an AES of its own, so it shares no
code with the phone's. As the access point it covers every way a phone joins: a password (PSK, PSK-SHA256)
with and without management frame protection (802.11w: the IGTK in message 3), and those join.rs hands a
PMK to: SAE (00-0F-AC:8, with the PMKID message 1 names, its RSN Extension element for hash-to-element, and
Transition Disable) and 802.1X (:1 and :5). As a phone it joins the Moto G Pure's own network. It also works
out the two protected frames that targets/moto-g-pure/pmf.rs's host tests have.
"""
import ctypes as c
import hashlib
import hmac
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "services/crypto"))
import build_crypto

MAC = bytes.fromhex("020000000001")
AP = bytes.fromhex("020000000002")
NONCE = bytes(range(32))
PMK = hashlib.pbkdf2_hmac("sha1", b"test passphrase", b"fixture", 4096, 32)
GTK = bytes(range(16))
IGTK = bytes(range(0x40, 0x50))
IPN = bytes.fromhex("0a0b0c000000")


def times(a, b):
    """The product of two bytes in AES's field."""
    out = 0
    while b:
        out ^= a * (b & 1)
        a, b = (a << 1) ^ (0x11b if a & 0x80 else 0), b >> 1
    return out


def substitute(byte):
    """AES's S-box: the byte's inverse, and what FIPS 197 does to its bits."""
    inverse = next((x for x in range(256) if times(byte, x) == 1), 0)
    out = 0x63
    for turn in range(5):
        out ^= (inverse << turn | inverse >> 8 - turn) & 255
    return out


SBOX = [substitute(byte) for byte in range(256)]


def round_keys(key):
    words = [list(key[i:i + 4]) for i in range(0, 16, 4)]
    constant = 1
    for i in range(4, 44):
        word = words[-1]
        if i % 4 == 0:
            word = [SBOX[byte] for byte in word[1:] + word[:1]]
            word[0] ^= constant
            constant = times(constant, 2)
        words.append([a ^ b for a, b in zip(words[-4], word)])
    return [sum(words[i:i + 4], []) for i in range(0, 44, 4)]


def mix(state, factors):
    """Each column times a matrix whose rows are `factors`, each turned by one more."""
    return [times(state[i], factors[0]) ^ times(state[i - i % 4 + (i + 1) % 4], factors[1]) ^
            times(state[i - i % 4 + (i + 2) % 4], factors[2]) ^ times(state[i - i % 4 + (i + 3) % 4], factors[3])
            for i in range(16)]


def aes(key, block):
    """AES-128 of one block (FIPS 197)."""
    keys = round_keys(key)
    state = [a ^ b for a, b in zip(block, keys[0])]
    for turn in range(1, 11):
        state = [SBOX[state[(i + 4 * (i % 4)) % 16]] for i in range(16)]
        if turn < 10:
            state = mix(state, (2, 3, 1, 1))
        state = [a ^ b for a, b in zip(state, keys[turn])]
    return bytes(state)


def aes_back(key, block):
    """The same steps undone."""
    keys = round_keys(key)
    state = block
    for turn in range(10, 0, -1):
        state = [a ^ b for a, b in zip(state, keys[turn])]
        if turn < 10:
            state = mix(state, (14, 11, 13, 9))
        state = [SBOX.index(state[(i - 4 * (i % 4)) % 16]) for i in range(16)]
    return bytes(a ^ b for a, b in zip(state, keys[0]))


def ccm(key, nonce, about, plain):
    """AES-CCM with a tag of 8 bytes and 2 for the length (RFC 3610), of less than 65280 bytes."""
    def pieces(data):
        return [data[i:i + 16].ljust(16, b"\0") for i in range(0, len(data), 16)]
    def xor(a, b):
        return bytes(x ^ y for x, y in zip(a, b))
    state = bytes(16)
    for block in pieces(b"\x59" + nonce + struct.pack(">H", len(plain))) + \
            pieces(struct.pack(">H", len(about)) + about) + pieces(plain):
        state = aes(key, xor(state, block))
    stream = [aes(key, b"\x01" + nonce + struct.pack(">H", n)) for n in range(len(plain) // 16 + 2)]
    return xor(plain, b"".join(stream[1:])), xor(state, stream[0])[:8]


def rsne(akm, caps, group_management=False):
    """An RSN element: CCMP-128 group and pairwise, one AKM, capabilities."""
    body = bytes.fromhex("0100000fac040100000fac040100000fac") + bytes([akm]) + struct.pack("<H", caps)
    if group_management:
        body += bytes.fromhex("0000000fac06")  # no PMKIDs, BIP-CMAC-128
    return bytes([48, len(body)]) + body


def cmac(key, message):
    """AES-CMAC (RFC 4493)."""
    def double(block):
        n = int.from_bytes(block, "big") << 1
        return ((n & ((1 << 128) - 1)) ^ (0x87 if n >> 128 else 0)).to_bytes(16, "big")
    k1 = double(aes(key, bytes(16)))
    blocks = [message[i:i + 16] for i in range(0, len(message), 16)] or [b""]
    last = blocks.pop()
    if len(last) == 16:
        last = bytes(a ^ b for a, b in zip(last, k1))
    else:
        last = bytes(a ^ b for a, b in zip(last + b"\x80" + bytes(15 - len(last)), double(k1)))
    state = bytes(16)
    for block in blocks + [last]:
        state = aes(key, bytes(a ^ b for a, b in zip(state, block)))
    return state


def wrap(kek, plain):
    """RFC 3394 key wrap."""
    blocks = [plain[i:i + 8] for i in range(0, len(plain), 8)]
    iv = bytes([0xa6]) * 8
    for cycle in range(6):
        for i, block in enumerate(blocks):
            enc = aes(kek, iv + block)
            t = cycle * len(blocks) + i + 1
            iv = (int.from_bytes(enc[:8], "big") ^ t).to_bytes(8, "big")
            blocks[i] = enc[8:]
    return iv + b"".join(blocks)


def unwrap(kek, wrapped):
    """The other way round."""
    iv, blocks = wrapped[:8], [wrapped[i:i + 8] for i in range(8, len(wrapped), 8)]
    for cycle in range(5, -1, -1):
        for i in range(len(blocks) - 1, -1, -1):
            t = cycle * len(blocks) + i + 1
            dec = aes_back(kek, (int.from_bytes(iv, "big") ^ t).to_bytes(8, "big") + blocks[i])
            iv, blocks[i] = dec[:8], dec[8:]
    assert iv == bytes([0xa6]) * 8
    return b"".join(blocks)


SHA256_AKMS = (5, 6, 8)


def ptk(akm, snonce, pmk=PMK):
    context = b"".join(sorted([MAC, AP]) + sorted([snonce, NONCE]))
    label = b"Pairwise key expansion"
    if akm in SHA256_AKMS:
        # IEEE 802.11 KDF-SHA-256-384: counter, label, context, length in bits.
        out = b"".join(hmac.digest(pmk, struct.pack("<H", i) + label + context + struct.pack("<H", 384), "sha256")
                       for i in (1, 2))
    else:
        out = b"".join(hmac.digest(pmk, label + b"\0" + context + bytes([i]), "sha1") for i in range(3))
    return out[:16], out[16:32], out[32:48]


def mic(akm, kck, packet):
    # AES-128-CMAC for the SHA-256 key managements (SAE's is "AKM-defined", the same).
    return cmac(kck, packet) if akm in SHA256_AKMS else hmac.digest(kck, packet, "sha1")[:16]


def pmkid_of(akm, pmk):
    """The PMKID an authenticator derives for a PMK (IEEE 802.11-2020 12.7.1.3)."""
    data = b"PMK Name" + AP + MAC
    return hmac.digest(pmk, data, "sha256" if akm in SHA256_AKMS else "sha1")[:16]


def key_frame(info, replay, nonce, data=b"", kck=None, akm=2):
    body = bytearray(struct.pack(">BHHQ", 2, info, 16, replay) + nonce +
                     bytes(48) + struct.pack(">H", len(data)) + data)
    packet = bytearray(struct.pack(">BBH", 2, 3, len(body)) + body)
    if kck:
        packet[81:97] = mic(akm, kck, bytes(packet))
    return bytes(packet)


def third_data(ap_rsne, rsnxe=b"", gtk=(1, GTK), igtk=None, more=b""):
    """Key data as an access point sends it: its elements, the GTK (key ID, key) and the IGTK (key ID,
    packet number, key), filled up to 8 bytes."""
    data = ap_rsne + rsnxe + bytes.fromhex("dd16000fac01") + bytes([gtk[0], 0]) + gtk[1]
    if igtk:
        data += bytes.fromhex("dd1c000fac09") + bytes([igtk[0], 0]) + igtk[1] + igtk[2]
    data += more + b"\xdd"
    return data + bytes(-len(data) % 8)


class Phone:
    """The library."""

    def __init__(self, path):
        self.lib = lib = c.CDLL(str(path))
        for name in ("station_open", "host_start", "host_hear", "host_poll"):
            getattr(lib, name).restype = c.c_bool
        lib.sent.restype = c.c_size_t
        lib.station_disable.restype = c.c_uint8
        lib.host_report.restype = c.c_uint32
        self.out = c.create_string_buffer(2048)

    def open(self, akm, mfp, pmk, ap_rsne, ap_rsnxe, ours, rsnxe):
        elements = [x for e in (ap_rsne, ap_rsnxe, ours, rsnxe) for x in (e, c.c_size_t(len(e)))]
        return self.lib.station_open(c.c_uint8(akm), c.c_bool(mfp != 0), MAC, AP, pmk, *elements)

    def hear(self, frame):
        return self.lib.station_hear(frame, c.c_size_t(len(frame)))

    def host_hear(self, frame, now=0):
        return self.lib.host_hear(frame, c.c_size_t(len(frame)), now)

    def sent(self):
        size = self.lib.sent(self.out)
        return self.out.raw[:size]

    def key(self, number):
        """How often key `number` was installed (6: the pairwise one), and the last with its packet number."""
        times = self.lib.installed(c.c_size_t(number), self.out)
        return times, self.out.raw[:16 if number == 6 else 22] if times else b""

    def no_key(self):
        return all(self.key(number)[0] == 0 for number in range(7))


def signed(akm, kck, frame):
    """The frame without its MIC, which is right."""
    bare = frame[:81] + bytes(16) + frame[97:]
    assert frame[81:97] == mic(akm, kck, bare)
    return bare


def handshake(phone, akm, mfp, pmk=PMK, pmkid=None, h2e=False, transition_disable=False, beacon_rsnxe=b""):
    """The four-way exchange with key management `akm` (2 PSK, 6 PSK-SHA256, 8 SAE, 1 or 5 802.1X) and
    management frame protection `mfp` (0 off, 1 optional, 2 required). With SAE and 802.1X message 1 names
    the PMK (`pmkid`: SAE's, else the one derived from the PMK). `h2e`: SAE by hash-to-element, with RSN
    Extension elements. `transition_disable`: message 3 carries Transition Disable for WPA3-Personal.
    `beacon_rsnxe`: the access point's beacon has this RSN Extension element (and message 3 carries it, as
    hostapd's does) although the station sends none."""
    # Key descriptor: AES-128-CMAC, HMAC-SHA1, or AKM-defined (0) for SAE.
    version = 0 if akm == 8 else 3 if akm in SHA256_AKMS else 2
    caps = {0: 0, 1: 0x80, 2: 0xc0}[mfp]
    ap_rsne = rsne(akm, caps)
    ours = rsne(akm, caps, group_management=mfp != 0)
    rsnxe = bytes([244, 1, 0x20]) if h2e else b""
    ap_rsnxe = rsnxe or beacon_rsnxe
    igtk = (4, IPN, IGTK) if mfp else None
    names = akm in (1, 5, 8)
    first = key_frame(0x0088 | version, 1, NONCE,
                      bytes.fromhex("dd14000fac04") + (pmkid or pmkid_of(akm, pmk)) if names else b"")

    def begin():
        assert phone.open(akm, mfp, pmk, ap_rsne, ap_rsnxe, ours, rsnxe)
        assert phone.hear(first) == 0
        second = phone.sent()
        assert second[5:7] == bytes([1, 8 | version]) and second[99:] == ours + rsnxe, second[99:].hex()
        kck, kek, tk = ptk(akm, second[17:49], pmk)
        signed(akm, kck, second)
        return kck, kek, tk

    # What a message 3 must not be, even with the right MIC: without the beacon's elements, with others, in
    # the clear, without the Install bit, with another nonce, a short GTK or none. The link ends, without a
    # key and without an answer.
    good = third_data(ap_rsne, ap_rsnxe, igtk=igtk)
    other = bytearray(ap_rsne)
    other[-2] ^= 0x40
    wrong = {
        "no RSN element": (third_data(b"", ap_rsnxe, igtk=igtk), 0x13c8, NONCE),
        "another RSN element": (third_data(bytes(other), ap_rsnxe, igtk=igtk), 0x13c8, NONCE),
        "another RSN Extension element":
            (third_data(ap_rsne, b"" if ap_rsnxe else bytes([244, 1, 0x10]), igtk=igtk), 0x13c8, NONCE),
        "not encrypted": (good, 0x03c8, NONCE),
        "not to be installed": (good, 0x1388, NONCE),
        "another nonce": (good, 0x13c8, bytes(32)),
        "a short GTK": (third_data(ap_rsne, ap_rsnxe, (1, GTK[:5]), igtk), 0x13c8, NONCE),
        "no GTK": (ap_rsne + ap_rsnxe + b"\xdd" + bytes(-(len(ap_rsne + ap_rsnxe) + 1) % 8), 0x13c8, NONCE),
    }
    for name, (data, info, nonce) in wrong.items():
        kck, kek, _ = begin()
        frame = key_frame(info | version, 2, nonce, wrap(kek, data) if info & 0x1000 else data, kck, akm)
        assert (phone.hear(frame), phone.no_key(), phone.sent()) == (-1, True, b""), name
        assert phone.hear(first) == -1, "it is over"

    kck, kek, tk = begin()
    more = bytes.fromhex("dd05506f9a2001") if transition_disable else b""  # the Wi-Fi Alliance's KDE
    wrapped = wrap(kek, third_data(ap_rsne, ap_rsnxe, igtk=igtk, more=more))
    third = key_frame(0x13c8 | version, 2, NONCE, wrapped, kck, akm)
    bad = bytearray(third)
    bad[81] ^= 1
    assert phone.hear(bytes(bad)) == -2 and phone.no_key()
    assert phone.hear(third) == 1
    assert phone.lib.station_disable() == (1 if transition_disable else 0)
    keys = {number: phone.key(number) for number in range(7)}
    none = (0, b"")
    assert keys == {0: none, 1: (1, GTK + bytes(6)), 2: none, 3: none,
                    4: (1, IGTK + IPN) if mfp else none, 5: none, 6: (1, tk)}
    fourth = phone.sent()
    assert fourth[5:7] == bytes([3, 8 | version]) and fourth[9:17] == third[9:17]
    signed(akm, kck, fourth)
    # The link is up. Key frames that anyone in range can send are rejected (-2) without ending it (-1):
    # Radio drops them and stays joined.
    forged = {
        "message 1 replayed": first,
        "message 3 replayed": third,
        "wrong MIC, new counter": key_frame(0x13c8 | version, 9, NONCE, wrapped, bytes(16), akm),
        "no MIC, encrypted data": key_frame(0x12c8 | version, 9, NONCE, wrapped),
        "request bit": key_frame(0x0888 | version, 9, NONCE),
        "no ack bit": key_frame(0x0008 | version, 9, NONCE),
        "SMK bit": key_frame(0x2088 | version, 9, NONCE),
        "another descriptor version": key_frame(0x0088 | 1, 9, NONCE),
        "key data longer than the frame": key_frame(0x0088 | version, 9, NONCE)[:-2] + b"\xff\xff",
    }
    for name, frame in forged.items():
        assert phone.hear(frame) == -2, name
    # Neither do a truncated one, another EAPOL type, and a message 1 with a new counter (it has no MIC: it
    # is answered, and the message 3 that would have to follow is one the forger cannot make).
    for frame in [first[:50], bytes([2, 0]) + first[2:], key_frame(0x0088 | version, 10, bytes(range(32, 64)))]:
        assert phone.hear(frame) == 0
    assert keys == {number: phone.key(number) for number in range(7)}
    # Message 3 again with the next counter, as when message 4 was lost: an answer, and no key again.
    phone.sent()
    assert phone.hear(key_frame(0x13c8 | version, 3, NONCE, wrapped, kck, akm)) == 1
    signed(akm, kck, phone.sent())
    assert keys == {number: phone.key(number) for number in range(7)}
    # The access point's next keys for the group: a GTK and, with 802.11w, an IGTK, with other key IDs.
    new = (5, bytes(6), bytes(range(0x60, 0x70))) if mfp else None
    data = third_data(b"", gtk=(2, bytes(range(16, 32))), igtk=new)
    assert phone.hear(key_frame(0x1380 | version, 4, bytes(32), wrap(kek, data), kck, akm)) == 1
    signed(akm, kck, phone.sent())
    keys[2] = (1, bytes(range(16, 32)) + bytes(6))
    if mfp:
        keys[5] = (1, new[2] + new[1])
    assert keys == {number: phone.key(number) for number in range(7)}


def refused(phone):
    """No link for unknown key managements, for SAE without frame protection, and for a beacon that said
    nothing."""
    plain = rsne(2, 0)
    for akm, mfp, theirs in [(3, 0, plain), (0, 0, plain), (18, 2, plain), (8, 0, plain), (2, 0, b"")]:
        assert not phone.open(akm, mfp, PMK, theirs, b"", plain, b"")


def own_network(phone):
    """The Moto G Pure as the access point, for a phone in Python (the addresses the other way round, which
    the keys do not tell)."""
    ours = rsne(2, 0)
    assert phone.lib.host_start(AP, MAC, PMK, 0)

    def first(counter):
        frame = phone.sent()
        assert frame[:17] == struct.pack(">BBHBHHQ", 2, 3, 95, 2, 0x008a, 16, counter) and frame[49:] == bytes(50)
        return frame[17:49]
    anonce = first(1)
    assert phone.lib.host_poll(1000, 1000) and first(2) == anonce, "sent again, with the next number"
    context = lambda snonce: b"".join(sorted([MAC, AP]) + sorted([snonce, anonce]))
    snonce = bytes(range(0x20, 0x40))
    out = b"".join(hmac.digest(PMK, b"Pairwise key expansion\0" + context(snonce) + bytes([i]), "sha1") for i in range(3))
    kck, kek, tk = out[:16], out[16:32], out[32:48]
    # Another password; an old number; and an answer to the first packet, though the second went too.
    assert phone.host_hear(key_frame(0x010a, 2, snonce, ours, bytes(16))) and phone.sent() == b""
    assert phone.host_hear(key_frame(0x010a, 3, snonce, ours, kck)) and phone.sent() == b""
    assert phone.lib.host_report() == 1 | 2 << 4 | 2 << 8 | 1 << 16
    assert phone.host_hear(key_frame(0x010a, 1, snonce, ours, kck), 1500)

    def third(counter):
        frame = phone.sent()
        assert frame[4:17] == struct.pack(">BHHQ", 2, 0x13ca, 16, counter) and frame[17:49] == anonce
        signed(2, kck, frame)
        data = unwrap(kek, frame[99:])
        # The RSN element of the beacon, and a GTK with key ID 1.
        assert data[:22] == ours and data[22:30] == bytes.fromhex("dd16000fac010100") and data[46:] == b"\xdd\0"
        return data[30:46]
    gtk = third(3)
    assert phone.lib.host_poll(2499, 1000) and phone.sent() == b""
    assert phone.lib.host_poll(2500, 1000) and third(4) == gtk
    # Without the Secure bit it is not the last packet.
    assert phone.host_hear(key_frame(0x010a, 4, bytes(32), b"", kck)) and phone.no_key()
    assert phone.host_hear(key_frame(0x030a, 4, bytes(32), b"", kck)) and phone.key(6) == (1, tk)
    assert phone.lib.host_report() & 15 == 3 and phone.lib.host_poll(99999, 1000) and phone.sent() == b""


def protected_frame_vectors():
    """The vectors in pmf.rs."""
    # The inputs of the IEEE 802.11 BIP example (a broadcast Deauthentication frame).
    igtk = bytes.fromhex("4ea9543e09cf2b1eca66ffc58bdecbcf")
    header = bytes.fromhex("c0000000ffffffffffff0200000000000200000000000900")
    body = bytes.fromhex("0200") + bytes.fromhex("4c1004000400000000000000000000000000")
    assert cmac(igtk, header[:2] + header[4:22] + body)[:8].hex() == BIP_MIC
    # An SA Query response from 02:00:00:00:01:00 to 02:00:00:00:00:00, PN 1.
    tk = bytes.fromhex("66ed21042f9f26d7115706e40414cf2e")
    header = bytes.fromhex("d0400000" "020000000000" "020000000100" "020000000000" "0000")
    about = header[:2] + header[4:22] + bytes(2)
    nonce = b"\x10" + header[10:16] + (1).to_bytes(6, "big")
    assert b"".join(ccm(tk, nonce, about, bytes.fromhex("08013412"))).hex() == SA_QUERY


# The same constants as in pmf.rs (bip_matches..., protected_sa_query_matches...).
BIP_MIC = "48dfbfa7b8278872"
SA_QUERY = "c9d7367a93b7955b0c12e982"


def primitives():
    """This side's own, against their standards: FIPS 197, RFC 4493, RFC 3394 and RFC 3610."""
    key = bytes(range(16))
    block = bytes.fromhex("00112233445566778899aabbccddeeff")
    assert aes(key, block).hex() == "69c4e0d86a7b0430d8cdb78070b4c55a"
    assert cmac(bytes.fromhex("2b7e151628aed2a6abf7158809cf4f3c"), b"").hex() == "bb1d6929e95937287fa37d129b756746"
    assert wrap(key, block).hex() == "1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5"
    assert unwrap(key, wrap(key, block)) == block
    sealed = ccm(bytes(range(0xc0, 0xd0)), bytes.fromhex("00000003020100a0a1a2a3a4a5"), bytes(range(8)), bytes(range(8, 31)))
    assert b"".join(sealed).hex() == "588c979a61c663d2f066d0c2c0f989806d5f6b61dac38417e8d12cfdf926e0"


def test(phone):
    primitives()
    for akm, mfp in [(2, 0), (2, 1), (2, 2), (6, 0), (6, 1), (6, 2)]:
        handshake(phone, akm, mfp)
    # WPA3-Personal: SAE's PMK and PMKID (IEEE 802.11-2020 Annex J.10's).
    sae_pmk = bytes.fromhex("4e4dfab1a2dd8ac1a91790f953faaa452ae5c6873ab75b63605ba663f8a7fe59")
    sae_pmkid = bytes.fromhex("8747a600eea3f9f22475df58ca1e5498")
    for mfp, h2e, td in [(1, False, False), (2, False, True), (2, True, False)]:
        handshake(phone, 8, mfp, sae_pmk, sae_pmkid, h2e, td)
    # 802.1X: the first half of an MSK as the PMK.
    msk_pmk = bytes(range(0x80, 0xa0))
    for akm, mfp in [(1, 0), (1, 1), (5, 2)]:
        handshake(phone, akm, mfp, msk_pmk)
    # An access point whose beacon has an RSN Extension element (here protected TWT, not hash-to-element)
    # puts it in message 3 for every station.
    for akm, mfp, pmk, pmkid in [(2, 0, PMK, None), (8, 1, sae_pmk, sae_pmkid), (5, 2, msk_pmk, None)]:
        handshake(phone, akm, mfp, pmk, pmkid, beacon_rsnxe=bytes([244, 1, 0x10]))
    refused(phone)
    own_network(phone)
    protected_frame_vectors()


if __name__ == "__main__":
    rustc = os.environ.get("HOST_RUSTC", "rustc")
    with tempfile.TemporaryDirectory() as tmp:
        library = Path(tmp) / "handshake.so"
        subprocess.run([rustc, "--edition=2021", "--crate-type=cdylib", "--crate-name=handshake", "-O",
                        *build_crypto.flags(ROOT, rustc, "-O"), ROOT / "services/radio/handshake/tests/library.rs",
                        "-o", library], check=True)
        test(Phone(library))
    print("The 4-way handshake in every way a phone joins and as an access point, new keys for the group, wrong "
          "MICs, contents and replays, and forged key frames on a link passed")
