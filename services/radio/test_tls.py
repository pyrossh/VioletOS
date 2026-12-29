#!/usr/bin/env python3
"""Radio's TLS client (tls/) against OpenSSL, on this computer's loopback.

First its own tests (tls/tests/host.rs), with certificates made here. Then the client as a program
(tls/tests/client.rs) against servers that OpenSSL runs: one for each suite, some that ask for a certificate,
and some that it must refuse. Part of `make test-unit`.

    python3 services/radio/test_tls.py [FOLDER]
"""
import os
import re
import shutil
import socket
import ssl
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = Path(sys.argv[1] if len(sys.argv) > 1 else ROOT / "build/tests/radio-tls").resolve()
PKI = OUT / "pki"
RUSTC = os.environ.get("HOST_RUSTC", "rustc")
HOST = "www.uuidgenerator.net"
UUID = "3f2b8c1e-9a4d-4c7b-8e21-0d5f6a7b8c9d"
# OpenSSL's names, by the number a handshake has.
SUITES = {
    "c02b": "ECDHE-ECDSA-AES128-GCM-SHA256", "c02f": "ECDHE-RSA-AES128-GCM-SHA256",
    "c02c": "ECDHE-ECDSA-AES256-GCM-SHA384", "c030": "ECDHE-RSA-AES256-GCM-SHA384",
    "c023": "ECDHE-ECDSA-AES128-SHA256", "c027": "ECDHE-RSA-AES128-SHA256",
    "c009": "ECDHE-ECDSA-AES128-SHA", "c013": "ECDHE-RSA-AES128-SHA",
    "c00a": "ECDHE-ECDSA-AES256-SHA", "c014": "ECDHE-RSA-AES256-SHA",
    "009c": "AES128-GCM-SHA256", "009d": "AES256-GCM-SHA384", "003c": "AES128-SHA256", "002f": "AES128-SHA", "0035": "AES256-SHA",
}
# More than one record holds.
PAGE = "".join(f"{number:07d}\n" for number in range(5000))


def sh(*args, **kw):
    return subprocess.run([str(a) for a in args], check=True, capture_output=True, **kw).stdout


def libre():
    """Whether the openssl here is macOS's own, a LibreSSL."""
    return b"LibreSSL" in sh("openssl", "version")


def certificates():
    """An authority `root` and what it signed, others that it did not, and clients' own: each as .pem and .der, its
    key as .key, .key.der (as SEC 1 or PKCS #1) and .pkcs8.der."""
    done = PKI / "done"
    if done.exists() and time.time() - done.stat().st_mtime < 5 * 86400 and done.stat().st_mtime > Path(__file__).stat().st_mtime:
        return
    shutil.rmtree(PKI, ignore_errors=True)
    PKI.mkdir(parents=True)
    authority = "basicConstraints=critical,CA:TRUE{}\nkeyUsage=critical,keyCertSign\n"
    server = "basicConstraints=CA:FALSE\nsubjectAltName=DNS:{}\n"
    client = "extendedKeyUsage=clientAuth\n"
    (PKI / "root.cnf").write_text("[req]\ndistinguished_name=dn\n[dn]\n[ca]\n" + authority.format(""))

    # It writes a key in its older form without being asked.
    old = libre()

    def key(name, kind):
        bits, kind = {"rsa1024": ("1024", "rsa")}.get(kind, ("2048", kind))
        if kind == "rsa":
            sh("openssl", "genrsa", "-out", PKI / f"{name}.key", bits)
        else:
            sh("openssl", "ecparam", "-name", kind, "-genkey", "-noout", "-out", PKI / f"{name}.key")
        sh("openssl", "rsa" if kind == "rsa" else "ec", "-in", PKI / f"{name}.key", *(["-traditional"] if kind == "rsa" and not old else []),
           "-outform", "DER", "-out", PKI / f"{name}.key.der")
        sh("openssl", "pkcs8", "-topk8", "-nocrypt", "-in", PKI / f"{name}.key", "-outform", "DER", "-out", PKI / f"{name}.pkcs8.der")

    def der(name):
        sh("openssl", "x509", "-in", PKI / f"{name}.pem", "-outform", "DER", "-out", PKI / f"{name}.der")

    def root(name, kind, subject):
        key(name, kind)
        sh("openssl", "req", "-x509", "-new", "-sha256", "-key", PKI / f"{name}.key", "-subj", subject, "-days", "7",
           "-config", PKI / "root.cnf", "-extensions", "ca", "-out", PKI / f"{name}.pem")
        der(name)

    def signed(name, kind, by, extensions, digest="-sha256", subject=None):
        key(name, kind)
        (PKI / f"{name}.ext").write_text(extensions)
        sh("openssl", "req", "-new", "-key", PKI / f"{name}.key", "-subj", f"/CN={subject or name}", "-out", PKI / f"{name}.csr")
        sh("openssl", "x509", "-req", "-in", PKI / f"{name}.csr", "-CA", PKI / f"{by}.pem", "-CAkey", PKI / f"{by}.key",
           "-set_serial", str(abs(hash(name)) + 1), "-days", "7", digest, "-extfile", PKI / f"{name}.ext", "-out", PKI / f"{name}.pem")
        der(name)

    small = "prime256v1"
    root("root", "rsa", "/O=Violet test/CN=root")
    root("stranger", small, "/O=Violet test/CN=stranger")
    root("impostor", small, "/O=Violet test/CN=root")
    # As the real site has it: an authority with a P-384 key, and SHA-384.
    signed("between", "secp384r1", "root", authority.format(""))
    signed("ec", small, "between", server.format(HOST) + "keyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n", "-sha384")
    signed("rsa", "rsa", "root", server.format(HOST))
    signed("child", small, "rsa", server.format(HOST))
    signed("last", small, "root", authority.format(",pathlen:1"), "-sha512")
    signed("below", small, "last", authority.format(",pathlen:0"))
    signed("deep", small, "below", server.format(HOST), "-sha224")
    signed("under", small, "below", authority.format(""))
    signed("deeper", small, "under", server.format(HOST))
    signed("wrongname", small, "root", server.format("elsewhere.test"))
    signed("unknown", small, "stranger", server.format(HOST))
    signed("forged", small, "impostor", server.format(HOST))
    signed("strange", small, "root", server.format(HOST) + "1.2.3.4=critical,ASN1:UTF8String:what\n")
    # What a careful authority would not sign with, or for.
    signed("old", small, "root", server.format(HOST), "-sha1")
    signed("oldec", small, "between", server.format(HOST), "-sha1")
    signed("short", "rsa1024", "root", server.format(HOST))
    # Authorities for other names only, and for people only: neither says that it is critical.
    signed("branch", small, "root", authority.format("") + "nameConstraints=permitted;DNS:branch.test\n")
    signed("abroad", small, "branch", server.format(HOST))
    signed("people", small, "root", authority.format("") + "extendedKeyUsage=clientAuth\n")
    signed("person", small, "people", server.format(HOST))
    signed("servers", small, "root", authority.format("") + "extendedKeyUsage=clientAuth,serverAuth\n")
    signed("server", small, "servers", server.format(HOST))
    signed("star", small, "root", "subjectAltName=DNS:*.wild.test,DNS:exact.test\n")
    signed("client-ec", small, "root", client, subject="phone")
    signed("client-p384", "secp384r1", "root", client, subject="phone")
    signed("client-rsa", "rsa", "root", client, subject="phone")
    (PKI / "chain.pem").write_text((PKI / "ec.pem").read_text() + (PKI / "between.pem").read_text())
    done.touch()


def build():
    """The tests, and the client as a program."""
    sys.path.insert(0, str(ROOT / "services/crypto"))
    from build_crypto import flags
    linked = flags(ROOT, RUSTC, "-O")

    def one(source, *options):
        sh(RUSTC, "--edition=2021", "-O", *options, "-Adead_code", *linked, ROOT / f"services/radio/tls/tests/{source}.rs", "-o", OUT / source)

    with ThreadPoolExecutor(2) as pool:
        list(pool.map(lambda job: one(*job), [("host", "--test"), ("client",)]))


def fetch(chain, key, ciphers, *words, answer=None, client=None, curve=None):
    """Serves one connection: the client's (exit code, output), and the name in the certificate it showed."""
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.maximum_version = ssl.TLSVersion.TLSv1_2
    context.set_ciphers(ciphers)
    context.load_cert_chain(PKI / chain, PKI / key)
    if curve:
        context.set_ecdh_curve(curve)
    if client:
        context.load_verify_locations(PKI / "root.pem")
        context.verify_mode = ssl.CERT_REQUIRED
    listener = socket.create_server(("127.0.0.1", 0))
    listener.settimeout(10)
    seen = []

    def serve():
        try:
            raw, _ = listener.accept()
            raw.settimeout(10)
            with context.wrap_socket(raw, server_side=True) as peer:
                seen.append(peer.getpeercert())
                request = b""
                while not request.endswith(b"\r\n\r\n" if answer else b"ping\n"):
                    piece = peer.recv(4096)
                    if not piece:
                        return
                    request += piece
                if answer and not request.startswith(b"GET /api/version4 HTTP/1.1\r\n"):
                    return
                peer.sendall((answer or PAGE).encode())
                peer.unwrap()
        except (OSError, ssl.SSLError):
            pass

    thread = threading.Thread(target=serve, daemon=True)
    thread.start()
    result = subprocess.run([OUT / "client", str(listener.getsockname()[1]), PKI / "root.der", *words], capture_output=True, text=True, timeout=20)
    thread.join(10)
    listener.close()
    return result.returncode, result.stdout, seen


def material(*options, extended=True):
    """The key material (RFC 5705) that OpenSSL's own server and the client get for the same purpose, with or without
    the extended master secret (`s_server -no_ems` is newer than the OpenSSL that Ubuntu 24.04 has; the setting is not)."""
    config = PKI / f"server-{extended}.cnf"
    config.write_text("openssl_conf=a\n[a]\nssl_conf=b\n[b]\nsystem_default=c\n[c]\nOptions=" + ("" if extended else "-") + "ExtendedMasterSecret\n")
    listener = socket.create_server(("127.0.0.1", 0))
    port = listener.getsockname()[1]
    listener.close()
    server = subprocess.Popen(["openssl", "s_server", "-accept", f"127.0.0.1:{port}", "-naccept", "1", "-tls1_2", "-cert", PKI / "rsa.pem", "-key", PKI / "rsa.key",
                               "-keymatexport", "client EAP encryption", "-keymatexportlen", "64", *options],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=dict(os.environ, OPENSSL_CONF=str(config)))
    said = ""
    while "ACCEPT" not in said:
        line = server.stdout.readline()
        if not line:
            raise SystemExit(f"openssl s_server: {said}")
        said += line
    client = subprocess.Popen([OUT / "client", str(port), PKI / "root.der", HOST, "all"], stdout=subprocess.PIPE, text=True)
    while "ping" not in said:
        line = server.stdout.readline()
        if not line:
            break
        said += line
    # Q ends it.
    said += server.communicate("Q\n", timeout=10)[0]
    ours = client.communicate(timeout=10)[0].split("\n")[0]
    theirs = re.search(r"Keying material: ([0-9A-F]+)", said)
    session = sh("openssl", "sess_id", "-noout", "-text", input=said[said.index("-----BEGIN SSL"):].encode())
    return ours, theirs and theirs[1], b"Extended master secret: yes" in session


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    with ThreadPoolExecutor(2) as pool:
        list(pool.map(lambda job: job(), (certificates, build)))
    subprocess.run([OUT / "host", "-q"], check=True, env=dict(os.environ, TLS_PKI=str(PKI)))
    failed = []

    def check(name, got, wanted):
        if got != wanted:
            failed.append(name)
            print(f"FAIL {name}: got {str(got)[:300]}")

    def session(number, client=None, curve=None):
        ecdsa = "ECDSA" in SUITES[number]
        own = [PKI / f"{client}.der", PKI / f"{client}.key.der"] if client else []
        code, said, seen = fetch("chain.pem" if ecdsa else "rsa.pem", "ec.key" if ecdsa else "rsa.key", SUITES[number], HOST, "all", *own, client=client, curve=curve)
        check(f"{SUITES[number]}, {curve or 'any curve'}, with {client or 'no certificate'}", (code, said[-len(PAGE):]), (0, PAGE))
        if client:
            check(f"{SUITES[number]}: whose certificate the server saw", [dict(part[0] for part in one["subject"]) for one in seen], [{"commonName": "phone"}])

    def refused(name, chain, key, why, words=(HOST, "all"), **how):
        code, said, _ = fetch(chain, key, how.pop("ciphers", "ALL"), *words, **how)
        check(name, (code, said.strip()), (1, why))

    def page(name, wanted, answer=UUID, chain="rsa.pem", key="rsa.key", ciphers="ECDHE-RSA-AES128-GCM-SHA256", head=None):
        head = f"Content-Length: {len(answer)}\r\n" if head is None else head
        code, said, _ = fetch(chain, key, ciphers, "uuid", answer=f"HTTP/1.1 200 OK\r\n{head}Connection: close\r\n\r\n{answer}")
        check(f"the page: {name}", (code, said.strip()), (0, UUID) if wanted else (1, ""))

    size = len(UUID)
    jobs = [
        *(lambda number=number: session(number) for number in SUITES),
        *(lambda number=number, client=client, curve=curve: session(number, client, curve) for number, client, curve in (
            ("c02b", "client-ec", "prime256v1"), ("c02f", "client-p384", "secp384r1"), ("c030", "client-rsa", "prime256v1"), ("c027", "client-p384", "secp384r1"), ("0035", "client-ec", None), ("009d", "client-rsa", None))),
        # Why, as `Session::error` has it: its own alert, or 256 and the server's.
        lambda: refused("a certificate for another name", "wrongname.pem", "wrongname.key", "42"),
        lambda: refused("a certificate from an unknown authority", "unknown.pem", "unknown.key", "48"),
        lambda: refused("a certificate from an authority of the same name", "forged.pem", "forged.key", "48"),
        lambda: refused("a client's certificate", "client-ec.pem", "client-ec.key", "43", ("phone", "all")),
        lambda: refused("a server that insists on a certificate", "rsa.pem", "rsa.key", str(256 + 40), client=True),
        lambda: refused("a server without a suite in common", "rsa.pem", "rsa.key", str(256 + 40), ciphers="ECDHE-RSA-CHACHA20-POLY1305"),
        lambda: page("RSA", True),
        lambda: page("a P-256 key under a P-384 authority", True, chain="chain.pem", key="ec.key", ciphers=SUITES["c02b"]),
        lambda: page("a server that has other suites first", True, ciphers="ECDHE-RSA-CHACHA20-POLY1305:ECDHE-RSA-AES256-GCM-SHA384:ECDHE-RSA-AES128-GCM-SHA256:AES128-SHA"),
        lambda: page("only suites it does not offer", False, ciphers="ECDHE-RSA-AES256-GCM-SHA384:ECDHE-RSA-AES128-SHA:AES128-SHA:AES128-GCM-SHA256"),
        lambda: page("another name", False, chain="wrongname.pem", key="wrongname.key", ciphers=SUITES["c02b"]),
        lambda: page("an unknown authority", False, chain="unknown.pem", key="unknown.key", ciphers=SUITES["c02b"]),
        lambda: page("a new line after it", True, UUID + "\r\n"),
        lambda: page("no length", True, head=""),
        lambda: page("in chunks", True, f"5\r\n{UUID[:5]}\r\n{size - 5:X}\r\n{UUID[5:]}\r\n0\r\n\r\n", head="Transfer-Encoding: chunked\r\n"),
        lambda: page("a chunk that is too long", False, f"FF\r\n{UUID}\r\n0\r\n\r\n", head="Transfer-Encoding: chunked\r\n"),
        lambda: page("chunks and a length", False, head=f"Transfer-Encoding: chunked\r\nContent-Length: {size}\r\n"),
        lambda: page("two lengths", False, head=f"Content-Length: {size}\r\ncontent-length: {size}\r\n"),
        lambda: page("less than its length", False, head=f"Content-Length: {size + 1}\r\n"),
        lambda: page("no UUID", False, "not a uuid"),
        lambda: page("a UUID that is not random", False, UUID.replace("-4c", "-1c")),
        lambda: page("headers of 15 KB", True, head=f"X: {'x' * 15000}\r\nContent-Length: {size}\r\n"),
        lambda: page("headers without end", False, head=f"X: {'x' * 17000}\r\nContent-Length: {size}\r\n"),
    ]
    with ThreadPoolExecutor(8) as pool:
        list(pool.map(lambda job: job(), jobs))
    # LibreSSL's server is told in other words, and takes no extended master secret.
    exports = () if libre() else (((), True), ((), False), (("-cipher", "AES256-GCM-SHA384"), True))
    for options, extended in exports:
        ours, theirs, secret = material(*options, extended=extended)
        check(f"key material {options}, extended {extended}", (len(ours), ours, secret), (128, theirs, extended))
    if failed:
        sys.exit("Radio's TLS client: FAILED")
    print(f"Radio's TLS client: {len(jobs) + len(exports)} connections to OpenSSL as they should be")


if __name__ == "__main__":
    main()
