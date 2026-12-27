"""Build the open apps' file system image: a cpio "newc" archive that QEMU loads
at 0x4a000000 for the Open Runtime. Each folder in apps/open becomes /apps/NAME.
One with a Cargo.toml is a Rust app, built on Rust's standard library and
apps/lib/native. Any other's files are copied as they are.
"""
from pathlib import Path
from concurrent.futures import ThreadPoolExecutor
import glob
import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import threading

ROOT = Path(__file__).resolve().parents[1]
_TOOLS_DIR = str(Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)
import violet_build_cas as cas
import violet_toolchain as tc
LIMIT = 0x06000000

# Both phones' cores (and QEMU's) are Cortex-A53s: tune for them. NEON is part
# of the architecture (no feature to add); atomics stay ARMv8.0
# load/store-exclusive (no LSE, which the A53 lacks, and no run-time HWCAP
# probe), and the same for C (ring's).
CPU_FLAGS = ["-C", "target-cpu=cortex-a53", "-C", "target-feature=-outline-atomics"]
C_FLAGS = ["--target=aarch64-unknown-none-elf", "-march=armv8-a", "-mcpu=cortex-a53", "-mno-outline-atomics"]
# What apps are built for: Rust's port to a system that is only a set of
# functions, which apps/lib/native supplies.
NATIVE_TARGET = "aarch64-unknown-hermit"
NATIVE_FLAGS = ["--target", NATIVE_TARGET, "-Z", "build-std=std,panic_abort", "-Z", "build-std-features=compiler-builtins-mem"]


def check_arch():
    """Stop a build that asks for another architecture (as image/packages/violet_arch.py check)."""
    name = os.environ.get("VIOLET_ARCH") or "aarch64"
    if name != "aarch64":
        raise SystemExit(f"VIOLET_ARCH={name}: VioletOS apps are built for 64-bit ARM (aarch64) only; unset VIOLET_ARCH")


def toolchain():
    """The rustc the apps are built with: one whose toolchain has the standard
    library's source and a linker (Homebrew's Rust has the source alone)."""
    for rustc in tc.rustc_candidates(ROOT):
        if not tc._is_exe(rustc) or not (sysroot := tc.rust_sysroot(rustc)):
            continue
        if (sysroot / "lib/rustlib/src/rust/library/std").is_dir() and lld_for(sysroot, tc.rust_host(rustc), {}, rustc).is_file():
            return Path(rustc)
    raise SystemExit("No Rust with the standard library's source and rust-lld: python3 targets/qemu64/toolchain.py "
                     "(or rustup component add rust-src)")


def lld_for(sysroot, host, env=None, rustc=None):
    """The linker for the apps: the hermetic toolchain's ld.lld when using
    the hermetic rustc, otherwise the toolchain's rust-lld (adding sysroot/lib
    to DYLD_FALLBACK_LIBRARY_PATH when it dynamically links libLLVM)."""
    target_env = os.environ if env is None else env
    root = tc.find_toolchain_root(ROOT, target_env)
    hermetic_rustc = bool(root and rustc and Path(rustc).parent == Path(root) / "bin")
    if root and (hermetic_rustc or os.path.normpath(str(sysroot)) == os.path.normpath(str(root))):
        cand = Path(root) / "bin/ld.lld"
        if cand.is_file():
            return cand
    lib = str(Path(sysroot) / "lib")
    paths = [p for p in target_env.get("DYLD_FALLBACK_LIBRARY_PATH", "").split(":") if p]
    if lib not in paths:
        target_env["DYLD_FALLBACK_LIBRARY_PATH"] = ":".join(paths + [lib])
    return Path(sysroot) / "lib/rustlib" / host / "bin/rust-lld"


def _cargo_dev_profile_env(env):
    """In non-release builds, allow faster thin-LTO / multi-CGU codegen while preserving VIOLET_RELEASE=1 parity."""
    if env.get("VIOLET_RELEASE") != "1" and env.get("VIOLET_RELEASE_PARITY") != "1":
        env.setdefault("CARGO_PROFILE_RELEASE_LTO", "thin")
        env.setdefault("CARGO_PROFILE_RELEASE_CODEGEN_UNITS", "4")


def ring_assembly(workspace, cargo, env, cc, ar, flags):
    """ring's own ARM64 assembly as a library, for the link of a workspace's apps (None if it has no ring).

    ring calls it on every ARM64 target, but its build script assembles it only for
    systems it has a name for, and ours (hermit) is not among them. The sources are the
    ELF ones it ships (pregenerated/*-linux64.S); nothing in them is Linux's."""
    found = subprocess.run([cargo, "metadata", "--locked", "--format-version", "1"], cwd=workspace,
                           env=env, check=True, stdout=subprocess.PIPE).stdout
    ring = next((p for p in json.loads(found)["packages"] if p["name"] == "ring"), None)
    if ring is None:
        return None
    source = Path(ring["manifest_path"]).parent
    files = [f for f in sorted((source / "pregenerated").glob("*-linux64.S")) if "armv8" in f.name or "armx" in f.name]
    if not files:
        raise SystemExit(f"{source}/pregenerated has no ARM64 assembly")
    # The names ring's Rust calls them by, as its build script gives them: some are
    # renamed, and every one has the version in front.
    renamed = dict(re.findall(r'\("(ecp_nistz256_\w+)", "(p256_\w+)"\)', (source / "build.rs").read_text()))
    names = sorted({n for f in files for n in re.findall(r"^\s*\.globl\s+(\w+)", f.read_text(), re.M)})
    library = Path(env["CARGO_TARGET_DIR"]) / f"libring-assembly-{ring['version']}.a"
    library.parent.mkdir(parents=True, exist_ok=True)
    # Made aside and put in place whole: another workspace, built beside this one, may be linking it.
    with tempfile.TemporaryDirectory(dir=library.parent, prefix="ring-assembly-") as work:
        work = Path(work)
        header = work / "ring_core_generated/prefix_symbols_asm.h"
        header.parent.mkdir()
        header.write_text("".join(f"#define {n} {ring['links']}_{renamed.get(n, n)}\n" for n in names))
        objects = [work / (f.stem + ".o") for f in files]
        for f, o in zip(files, objects):
            subprocess.run([cc, *flags, "-I", work, "-I", source / "include", "-c", f, "-o", o], check=True)
        subprocess.run([ar, "crsD", work / library.name, *objects], check=True)
        os.replace(work / library.name, library)
    return library


def native_env(workspace=ROOT / "apps"):
    """Cargo and its environment to build this workspace with NATIVE_FLAGS: Rust's own standard
    library, compiled here from the toolchain's source, on the start code and system functions of
    apps/lib/native. ring, under rustls, compiles C with clang + llvm-ar.

    `-Z build-std` is a nightly flag of Cargo; RUSTC_BOOTSTRAP lets the pinned release take it.
    Only the standard library uses unstable features, as it does in every Rust release."""
    rustc = toolchain()
    sysroot = Path(cas.rust_sysroot(rustc))
    host = next(l.split()[1] for l in cas.tool_version(rustc, "-vV").splitlines() if l.startswith("host:"))
    env = dict(os.environ)
    lld = lld_for(sysroot, host, env=env, rustc=rustc)
    cargo = tc.find_cargo(rustc, repo=ROOT, env=env)
    if cargo is None:
        raise SystemExit("Install cargo alongside rustc")
    clang = tc.find_llvm_bin("clang", repo=ROOT, env=env)
    ar = tc.find_llvm_bin("llvm-ar", repo=ROOT, env=env)
    if clang is None or ar is None:
        raise SystemExit("Install the hermetic toolchain or Android NDK (its clang builds ring for the Rust apps)")
    key = NATIVE_TARGET.replace("-", "_")
    from plain_path import plain
    default_ch = tc.find_cargo_home(ROOT, env=env)
    if "CARGO_HOME" not in env:
        if default_ch and tc.is_writable_dir(default_ch):
            env["CARGO_HOME"] = str(default_ch)
        elif default_ch:
            cas_ch = cas.cas_dir(ROOT, "cargo-home")
            if cas.cas_writable(cas_ch) and not (cas_ch / "registry").is_dir():
                cas.apfs_clone_tree(default_ch.resolve(), cas_ch)
                if sys.platform == "darwin":
                    subprocess.run(["/bin/chmod", "-R", "u+w", str(cas_ch)], check=False)
            env["CARGO_HOME"] = str(cas_ch)
        else:
            env["CARGO_HOME"] = str(ROOT / "build/cargo-home")
    cargo_home = env["CARGO_HOME"]
    target_dir = ROOT / "build/open-cargo"
    if not tc.is_writable_dir(target_dir):
        target_dir = cas.cas_dir(ROOT, "open-cargo")
    # ring's C is built as for a machine with no system, which ring has a name for: no headers but its own.
    c_flags = [C_FLAGS[0], "-ffreestanding", "-DRING_CORE_NOSTDLIBINC=1", *C_FLAGS[1:],
               *cas.c_remap_flags(plain(ROOT), plain(target_dir), cargo_home=str(plain(cargo_home)))]
    env.update({
        f"CC_{key}": str(clang),
        f"AR_{key}": str(ar),
        f"CFLAGS_{key}": " ".join(c_flags),
        f"CARGO_TARGET_{key.upper()}_LINKER": str(lld),
        "CARGO_TARGET_DIR": str(target_dir),
        "RUSTC": str(rustc),
        "VIOLET_HOST_RUSTC": str(rustc),
    })
    host_cc, sdk = tc.find_host_cc_linker(repo=ROOT, env=env)
    if host_cc:
        env.setdefault("CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER", str(host_cc))
        if sdk and not env.get("SDKROOT"):
            env["SDKROOT"] = str(sdk)
    tc_root = tc.find_toolchain_root(ROOT, env)
    tc._prepend_path(env, [Path(tc_root) / "bin" if tc_root else None, rustc.parent, clang.parent])
    _cargo_dev_profile_env(env)
    assembly = ring_assembly(workspace, cargo, env, str(clang), str(ar), c_flags)
    # No unwind tables: the apps abort on a panic (tools/no-unwind.ld).
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(map(str, [
        *CPU_FLAGS, "-C", "link-arg=-zrelro", "-C", f"link-arg=-T{ROOT / 'tools/no-unwind.ld'}",
        *(["-C", f"link-arg={assembly}"] if assembly else []),
        *cas.rust_remap_flags(ROOT, target_dir, cargo_home=cargo_home, sysroot=str(sysroot)),
    ]))
    env["RUSTC_BOOTSTRAP"] = "1"
    return cargo, env


def build_native(folders, features=()):
    """Build these apps; answers the folder their programs are in."""
    cargo, env = native_env()
    subprocess.run([cargo, "build", "--release", *NATIVE_FLAGS, "--features", ",".join(["violet/image-fonts", *features]),
                    *[arg for folder in sorted(folders) for arg in ("-p", cargo_package(folder))]],
                   cwd=ROOT / "apps", env=env, check=True)
    return Path(env["CARGO_TARGET_DIR"]) / NATIVE_TARGET / "release"


def cargo_package(folder):
    """Resolve a build target even if its desktop fixture shares the app ID."""
    manifest = (folder / "Cargo.toml").read_text()
    section = manifest.split("[package]", 1)[1].split("[", 1)[0]
    return re.search(r'^name\s*=\s*"([^"]+)"', section, re.M).group(1)


def speaker_aec_enabled(board, skip=()):
    """Echo cancellation in the Agent, for the board whose speaker reference it knows."""
    return board == "play" and "agent" not in skip


def build_wireguard(folder):
    """The VPN: its own Cargo workspace, with BoringTun."""
    cargo, env = native_env(folder)
    subprocess.run([cargo, "build", "--release", "--locked", *NATIVE_FLAGS, "--bin", "wireguard",
                    "--features", "violet/image-fonts"], cwd=folder, env=env, check=True)
    return Path(env["CARGO_TARGET_DIR"]) / NATIVE_TARGET / "release/wireguard"


def build_ladybird(folder):
    """The Ladybird browser: its own Cargo workspace on Ladybird's Rust HTML parser, fetched at
    a pinned commit."""
    sys.path.insert(0, str(ROOT / "tools"))
    import fetch_ladybird
    checkout = fetch_ladybird.main()
    version = next(line.split('"')[1] for line in (checkout / "rust-toolchain.toml").read_text().splitlines()
                   if line.strip().startswith("channel"))
    cargo, env = native_env(folder)
    if tc.rust_version(env["RUSTC"]) < tuple(int(n) for n in version.split(".")):
        raise SystemExit(f"Ladybird needs Rust {version} or later")
    # The flags that keep this checkout's path out of the program, and names for the crates
    # beside it, through RUSTC_WRAPPER: Cargo would hash what it is given here into
    # `-C metadata`, and with it the order of the symbols.
    flags = env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")
    remap = [f for f in flags if f.startswith("--remap-path-prefix=")]
    env.update({
        "CARGO_TARGET_DIR": str(ROOT / "build/ladybird-cargo"),
        "CARGO_ENCODED_RUSTFLAGS": "\x1f".join(f for f in flags if f not in remap),
        "RUSTC_WRAPPER": str(ROOT / "tools/rustc_wrapper.py"),
        "VIOLET_RUSTC_REMAP": "\x1f".join(remap),
        "VIOLET_RUSTC_CANONICAL_CRATES": "ak,libweb_html_tokenizer,violet,ladybird",
    })
    if "DYLD_FALLBACK_LIBRARY_PATH" in env:
        env["VIOLET_RUSTC_DYLD"] = env["DYLD_FALLBACK_LIBRARY_PATH"]
    subprocess.run([cargo, "build", "--release", "--locked", *NATIVE_FLAGS, "--bin", "ladybird"], cwd=folder, env=env, check=True)
    return ROOT / "build/ladybird-cargo" / NATIVE_TARGET / "release/ladybird"


def root_certificates():
    """The build machine's trusted roots, extracted canonically for determinism."""
    override = os.environ.get("VIOLET_SSL_CERTS")
    if override:
        p = Path(override)
        if not p.is_file():
            raise SystemExit(f"VIOLET_SSL_CERTS: {p} not found")
        raw = p.read_bytes()
    else:
        keychain = Path("/System/Library/Keychains/SystemRootCertificates.keychain")
        if keychain.exists():
            st = keychain.stat()
            cache_key = hashlib.sha256(f"macos-kc-v1\0{st.st_size}\0{st.st_mtime_ns}".encode()).hexdigest()[:16]
            cached = cas.cas_dir(ROOT, "initfs") / f"ca-{cache_key}.crt"
            if cached.is_file():
                return cached.read_bytes()
            pem = subprocess.run(["security", "find-certificate", "-a", "-p", str(keychain)],
                                 capture_output=True, check=True).stdout
            if pem.count(b"BEGIN CERTIFICATE") > 50:
                raw = pem
            else:
                raw = b""
        else:
            raw = b""
            for bundle in ("/etc/ssl/certs/ca-certificates.crt", "/etc/ssl/cert.pem"):
                if Path(bundle).is_file():
                    raw = Path(bundle).read_bytes()
                    break
    # Canonicalize by sorting unique PEM blocks so iteration order never varies.
    blocks = sorted(set(re.findall(
        rb"-----BEGIN CERTIFICATE-----\s+.*?-----END CERTIFICATE-----\s*",
        raw, re.S,
    )))
    out = b"".join(b.rstrip() + b"\n" for b in blocks) if blocks else raw
    if not override:
        keychain = Path("/System/Library/Keychains/SystemRootCertificates.keychain")
        if keychain.exists():
            st = keychain.stat()
            cache_key = hashlib.sha256(f"macos-kc-v1\0{st.st_size}\0{st.st_mtime_ns}".encode()).hexdigest()[:16]
            cas_initfs = cas.cas_dir(ROOT, "initfs")
            cached = cas_initfs / f"ca-{cache_key}.crt"
            if cas.cas_writable(cas_initfs):
                tmp = cached.with_name(f".{cached.name}.{os.getpid()}.{threading.get_ident()}.tmp")
                try:
                    tmp.write_bytes(out)
                    os.replace(tmp, cached)
                except OSError:
                    pass
                finally:
                    tmp.unlink(missing_ok=True)
    return out


# An app's manifest: what it may use (runtime/open/policy.rs). "caps:" names
# capabilities, "data:" files directly in /data it shares, "why:" why it asks
# for them in its own words (a sentence Studio's prompt prints under the
# question: runtime/open/sysui.rs `manifest_why`); '#' starts a comment.
# An app without one gets only its own /data, the screen and touch.
MANIFEST = "manifest.txt"
CAPS = ("net", "audio-out", "mic", "bluetooth", "camera", "hci", "wifi-admin", "system", "install-apps", "biometrics", "location", "llm", "usb-serial")
SHARE = re.compile(r"[A-Za-z0-9_-][A-Za-z0-9._-]{0,22}")
SERVE = ("apps", "lan")
WHY = 96


def read_manifest(text, where, others=()):
    """The manifest's lines, checked: a typo here would silently take a power
    away (or, in a shared name, hand another app's files out), so it fails the build."""
    out = []
    for n, line in enumerate(text.splitlines(), 1):
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        key, sep, rest = line.partition(":")
        words = rest.replace(",", " ").split()
        if not sep or key.strip() not in ("caps", "data", "tmp", "serve", "why"):
            raise SystemExit(f"{where}:{n}: expected 'caps: ...', 'data: ...', 'tmp: ...', 'serve: ...' or 'why: ...'")
        if key.strip() == "why":
            # as written (its commas too): what Display's prompt type has, ASCII, ’ and ·
            why = " ".join(rest.split())
            bad = sorted({c for c in why if not (" " <= c <= "~" or c in "\u2019\u00b7")})
            if not why or bad or len(why) > WHY:
                raise SystemExit(f"{where}:{n}: why: is one sentence of at most {WHY} characters in ASCII, ’ and · (got {bad or len(why)})")
            out.append(f"why: {why}")
            continue
        if key.strip() == "serve":
            # Who its sockets serve (runtime/open/loopback.rs serve_words):
            # other apps over loopback, and the network on the wildcard.
            bad = [w for w in words if w not in SERVE]
            if bad:
                raise SystemExit(f"{where}:{n}: unknown serve: words {bad} (known: {' '.join(SERVE)})")
        elif key.strip() == "caps":
            bad = [w for w in words if w not in CAPS]
            if bad:
                raise SystemExit(f"{where}:{n}: unknown capabilities {bad} (known: {' '.join(CAPS)})")
        elif key.strip() == "tmp":
            # Reserved /tmp names (.NAME and .NAME.*): only image apps that list them.
            bad = [w for w in words if not (w.startswith(".") and SHARE.fullmatch(w[1:]))]
            if bad:
                raise SystemExit(f"{where}:{n}: a tmp: name starts with '.' (got {bad})")
        else:
            for w in words:
                owner = w.split(".", 1)[0]
                if not SHARE.fullmatch(w) or owner in others:
                    raise SystemExit(f"{where}:{n}: cannot share /data/{w} (a hidden name, a path, or another app's own)")
        out.append(f"{key.strip()}: {' '.join(words)}")
    return out


def pack_manifests(apps):
    """/apps/.manifests: "@NAME", then that app's checked manifest lines."""
    names = {a.name for a in apps}
    text = ""
    for a in sorted(apps, key=lambda a: a.name):
        m = a / MANIFEST
        if m.exists():
            lines = read_manifest(m.read_text(), m, names - {a.name})
            text += f"@{a.name}\n" + "".join(line + "\n" for line in lines)
    return text


def envelope(manifest_text, program):
    """An Agent-built program with its manifest after it (the manifest, its
    u16 LE length, "VMF1"), as runtime/open/policy.rs `envelope` reads it.
    At the end, so the program still starts as itself."""
    import struct
    body = "".join(line + "\n" for line in read_manifest(manifest_text, "manifest")).encode()
    return program + body + struct.pack("<H", len(body)) + b"VMF1"


def entry(name, data, mode, mtime=0):
    name = name.encode() + b"\0"
    fields = [0, mode, 0, 0, 1, mtime, len(data), 0, 0, 0, 0, len(name), 0]
    head = b"070701" + b"".join(b"%08x" % f for f in fields)
    blob = head + name
    blob += bytes(-len(blob) % 4) + data
    return blob + bytes(-len(blob) % 4)


def release_gate(files):
    """tools/elf_check.py over every ELF file in the image ({name: (bytes,
    mode)}), wherever it is; raises SystemExit for any it refuses.

    Every ELF file must be an AArch64 program that the checker reads, or the
    build stops: an unread one would ship with no W^X, PIE or RELRO check."""
    sys.path.insert(0, str(ROOT / "tools"))
    import elf_check
    elves = {name: data for name, (data, _) in files.items() if data[:4] == b"\x7fELF"}
    unread = refused_by_class(elves, elf_check.inspect)
    if unread:
        raise SystemExit("the release gate (tools/elf_check.py) cannot check these files, "
                         "so the image is not built:\n  " + "\n  ".join(unread))
    elf_check.check(elves)


def refused_by_class(elves, inspect):
    """"name: why" for each ELF file that is not an AArch64 one, or that `inspect` cannot read."""
    import struct
    out = []
    for name, data in sorted(elves.items()):
        if len(data) < 20 or data[4:6] != b"\x02\x01" or struct.unpack_from("<H", data, 18)[0] != 183:
            out.append(f"{name}: not a little-endian AArch64 ELF file")
        elif inspect(data) is None:
            out.append(f"{name}: tools/elf_check.py does not read it")
    return out


def main(out, compress=False, skip=(), board=None):
    """compress=True writes "VGZ1", the gzip length, then the gzip of the
    archive (the handset carries it compressed in its boot image's ramdisk).
    `board` ("play" or "pure", else VIOLET_WHATS_NEW_BOARD) is the handset whose features of
    "What's new" are packed; without one the notes are packed whole (QEMU)."""
    check_arch()
    out = Path(out)
    work = out.parent / "initfs-build"
    work.mkdir(parents=True, exist_ok=True)
    files = {}
    # VIOLET_OPEN_EXTRA_APPS adds folders of apps (the Violet Shield demo adds
    # apps/shield-demo); VIOLET_OPEN_SKIP leaves out more apps by name.
    folders = [ROOT / "apps/open"] + [Path(d) for d in os.environ.get("VIOLET_OPEN_EXTRA_APPS", "").split(":") if d]
    skip = set(skip) | {n for n in os.environ.get("VIOLET_OPEN_SKIP", "").split(",") if n}
    apps = sorted((a for d in folders for a in d.iterdir()), key=lambda a: a.name)
    fonts = ROOT / "apps/lib/violet/fonts"
    # each font with the outlines no system text reaches emptied (tools/font_trim.py): every
    # application parses the outlines of the fonts it draws with when it starts
    sys.path.insert(0, str(ROOT / "tools"))
    from font_trim import trim as trim_font
    font_trim_sha = cas.sha256_file(ROOT / "tools/font_trim.py")
    glyphs_h_sha = cas.sha256_file(ROOT / "src/glyphs.h") if (ROOT / "src/glyphs.h").is_file() else ""
    font_assets = [asset for asset in sorted(fonts.rglob("*")) if asset.is_file()]

    def _load_asset(asset):
        data = asset.read_bytes()
        if asset.suffix == ".ttf":
            fkey = hashlib.sha256(f"{font_trim_sha}\0{glyphs_h_sha}\0{cas.sha256_bytes(data)}".encode()).hexdigest()[:16]
            cas_initfs = cas.cas_dir(ROOT, "initfs")
            cf = cas_initfs / f"font-{fkey}.ttf"
            if cf.is_file():
                data = cf.read_bytes()
            else:
                data = trim_font(data)
                if cas.cas_writable(cas_initfs):
                    tmp = cf.with_name(f".{cf.name}.{os.getpid()}.{threading.get_ident()}.tmp")
                    try:
                        tmp.write_bytes(data)
                        os.replace(tmp, cf)
                    except OSError:
                        pass
                    finally:
                        tmp.unlink(missing_ok=True)
        return f"etc/fonts/{asset.relative_to(fonts)}", (data, 0o100444)

    release_strict = os.environ.get("VIOLET_RELEASE") == "1"

    active_apps = [a for a in apps if a.is_dir() and a.name not in skip and
                   (a.name != "wireguard" or board == "play")]
    if speaker_aec_enabled(board, skip):
        files["etc/licenses/speexdsp.txt"] = ((ROOT / "apps/open/agent/vendor/speexdsp/COPYING").read_bytes(), 0o100444)
    standalone = {"ladybird", "wireguard"}
    crates = [a for a in active_apps if (a / "Cargo.toml").exists() and a.name not in standalone]

    def _build_one(app):
        if app.name == "wireguard":
            return {f"apps/{app.name}": (build_wireguard(app).read_bytes(), 0o100755)}
        if app.name == "ladybird":
            try:
                return {f"apps/{app.name}": (build_ladybird(app).read_bytes(), 0o100755)}
            except (SystemExit, subprocess.CalledProcessError) as e:
                if release_strict:
                    raise
                print(f"skipping ladybird: {e}", file=sys.stderr)
                return {}
        return {f"apps/{app.name}/{path.relative_to(app)}":
                (path.read_bytes(), 0o100755 if os.access(path, os.X_OK) else 0o100644)
                for path in sorted(app.rglob("*")) if path.is_file() and path != app / MANIFEST}

    with ThreadPoolExecutor(min(8, os.cpu_count() or 1)) as pool:
        certs_fut = pool.submit(root_certificates)
        font_futs = [pool.submit(_load_asset, asset) for asset in font_assets]
        app_futs = [pool.submit(_build_one, app) for app in active_apps if app not in crates]

        for ff in font_futs:
            k, v = ff.result()
            files[k] = v
        if any(a.name == "wireguard" for a in active_apps):
            files["etc/wireguard-license"] = ((ROOT / "apps/open/wireguard/LICENSE-BORINGTUN").read_bytes(), 0o100444)
        # (8 Dec) the marker pictures, flattened (tools/import_faceplate.py marks): read at start, as the fonts
        for asset in sorted((ROOT / "apps/lib/violet/marks").glob("*.bin")):
            files[f"etc/marks/{asset.name}"] = (asset.read_bytes(), 0o100444)

        for af in app_futs:
            files.update(af.result())
        if crates:
            built_in = build_native(crates, ["agent/speaker-aec"] if speaker_aec_enabled(board, skip) else [])
            for app in crates:
                files[f"apps/{app.name}"] = ((built_in / cargo_package(app)).read_bytes(), 0o100755)
    if board == "play" and (meter := os.environ.get("VIOLET_METER_DIR")):
        meter = Path(meter).resolve()
        cargo, env = native_env(meter)
        subprocess.run([cargo, "build", "--release", "--locked", *NATIVE_FLAGS, "--features", "violet/image-fonts"],
                       cwd=meter, env=env, check=True)
        binary = Path(env["CARGO_TARGET_DIR"]) / NATIVE_TARGET / "release/meter"
        files["apps/meter"] = (binary.read_bytes(), 0o100755)
        files["etc/cell-meter"] = (b"1", 0o100444)
    # Ship the handoff's offline region by default: Lastbook's own map set, the centre of
    # Berlin (Faceplate round 23). A regional Lastbook import can replace it without changing
    # the apps (VIOLET_LASTBOOK_MAP: a .vmap, or a Lastbook map database that is packed here;
    # empty ships no map). Every map is OpenStreetMap data under the ODbL: its notice ships
    # beside it, always, whichever map it is.
    map_file = os.environ.get("VIOLET_LASTBOOK_MAP", "" if "maps" in skip else ROOT / "apps/lib/atlas/maps/berlin.vmap")
    if map_file:
        from pack_lastbook import pack
        src = Path(map_file)
        if src.suffix != ".vmap":
            packed = work / "region.vmap"
            pack(src, packed)
            src = packed
        notice = ROOT / "apps/lib/atlas/maps/NOTICE"
        if not notice.is_file():
            raise SystemExit(f"{notice} is missing: a map is never shipped without its notice")
        files["etc/lastbook-map.vmap"] = (src.read_bytes(), 0o100444)
        files["etc/lastbook-map-notice"] = (notice.read_bytes(), 0o100444)
    # Name lookups go to the Open Runtime's own DNS answerer; certificates for TLS.
    files["etc/resolv.conf"] = (b"nameserver 10.0.0.53\noptions attempts:2 timeout:2\n", 0o100644)
    files["etc/hosts"] = (b"127.0.0.1 localhost\n", 0o100644)
    files["etc/nsswitch.conf"] = (b"hosts: files dns\n", 0o100644)
    files["etc/ssl/certs/ca-certificates.crt"] = (certs_fut.result(), 0o100644)
    # Bake OS git commit SHA for Phone Twin base_commit identification (zero Rust rebuild cost).
    base_commit = os.environ.get("VIOLET_BASE_COMMIT", "").strip()
    if not base_commit:
        try:
            r = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"], capture_output=True, text=True, timeout=5)
            if r.returncode == 0 and r.stdout.strip():
                base_commit = r.stdout.strip()
        except Exception:
            base_commit = ""
    if base_commit:
        files["etc/violet-commit"] = (f"{base_commit}\n".encode(), 0o100444)
    # Optional "What's new" release notes for Home (never fails a build if absent). A handset's
    # image has only its board's features: the phone itself cannot tell which handset it is.
    wn_override = os.environ.get("VIOLET_WHATS_NEW_FILE", "").strip()
    sys_ver = os.environ.get("VIOLET_SYSTEM_VERSION", "").strip()
    wn_path = Path(wn_override) if wn_override else (ROOT / "image/whats-new" / f"v{sys_ver}.json" if sys_ver else None)
    if wn_path is not None and wn_path.is_file():
        import whats_new_shared
        wn_board = board or os.environ.get("VIOLET_WHATS_NEW_BOARD", "").strip() or None
        files["etc/whats-new.json"] = (whats_new_shared.pack_for_board(wn_path.read_bytes(), wn_board), 0o100444)
    built = lambda name: f"apps/{name}" in files or any(k.startswith(f"apps/{name}/") for k in files)
    titles = [f"{a.name}\t{(a / 'app.txt').read_text().strip()}" for a in apps
              if (a / "app.txt").exists() and built(a.name)]
    if "etc/cell-meter" in files:
        titles.append("meter\tMeter")
    files["apps/.home"] = ("\n".join(titles).encode() + b"\n", 0o100644)
    files["apps/.manifests"] = (pack_manifests([a for a in apps if a.is_dir() and built(a.name)]).encode(), 0o100644)
    # The loader refuses programs that break W^X: fail here, not on the phone.
    # The release gate: every program is position-independent, so its code
    # moves on every start, and seals its RELRO.
    release_gate(files)
    blob = bytearray()
    dirs = sorted({str(Path(p).parent) for p in files if str(Path(p).parent) != "."} |
                  {str(q) for p in files for q in Path(p).parents if str(q) != "."})
    for d in dirs:
        blob += entry(d, b"", stat.S_IFDIR | 0o755)
    for name, (data, mode) in sorted(files.items()):
        blob += entry(name, data, mode)
    blob += entry("TRAILER!!!", b"", 0)
    if len(blob) > LIMIT:
        raise SystemExit(f"open apps image is {len(blob)} bytes; the window holds {LIMIT}")
    if compress:
        import gzip, struct
        try:
            from zopfli.gzip import compress as pack_gzip
            # Firmware and the catalog share the space below the stock device tree.
            # Keep the existing gzip wire format and spend the extra work on the host.
            packed = pack_gzip(bytes(blob), numiterations=2)
        except ModuleNotFoundError:
            packed = gzip.compress(bytes(blob), compresslevel=9, mtime=0)
        blob = b"VGZ1" + struct.pack("<I", len(packed)) + packed
    out_bytes = bytes(blob)
    if not out.is_file() or out.read_bytes() != out_bytes:
        tmp_out = out.with_name(f".{out.name}.{os.getpid()}.tmp")
        tmp_out.write_bytes(out_bytes)
        os.replace(tmp_out, out)
    print(f"open apps image: {len(files)} files, {len(out_bytes)} bytes -> {out}")


if __name__ == "__main__":
    import argparse
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("out", nargs="?")
    ap.add_argument("--gzip", action="store_true")
    args = ap.parse_args()
    main(Path(args.out or ROOT / "build/sel4/qemu-aarch64/initfs.cpio"), compress=args.gzip)
