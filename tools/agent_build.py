#!/usr/bin/env python3
"""The Violet Agent's app workspace: where Codex writes and builds the apps a
user asks for on the phone (docs/agent-protocol.md, companion/mac).

    python3 tools/agent_build.py setup [DIR]   # create or refresh it, warm the build cache
    python3 tools/agent_build.py build NAME    # build DIR/apps/NAME for the phone

`setup` copies tools/agent-workspace (the recipe in AGENTS.md and the build
script), two working examples (Stopwatch, as apps/example, and Tally, the
design's reference) and the crates the apps may use into DIR (default
build/agent-workspace), then builds one once so later builds reuse the compiled violet crate. `build` works
offline and writes only inside DIR, so it runs inside Codex's workspace-write
sandbox. It prints a JSON line: the program's path, size and build time.

An app's manifest.txt (next to its app.txt) says what it may use on the
phone ("caps: net mic camera audio-out bluetooth llm"; runtime/open/policy.rs;
raw "hci" is for the boot image's apps only). The
program at `path` then ends with it (the manifest, its length, "VMF1"),
which the phone splits off at install.

Without one the app gets only its own /data, the screen and touch. Net, the
microphone, the camera and the Agent's model (llm) are asked of the user the
first time the app uses them.

Every app is a Rust crate, built for the phone's architecture: AArch64 by
default, VIOLET_ARCH=aarch32 for the 32-bit system (tools/build_initfs.py
ARCHES). A python/NAME folder an older workspace holds stays where it is, but
no longer builds: rewrite it in Rust as apps/NAME.
"""
import fcntl
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
import build_initfs  # noqa: E402
import elf_check  # noqa: E402
import violet_toolchain as tc  # noqa: E402

DEFAULT = ROOT / "build/agent-workspace"
TEMPLATE = ROOT / "tools/agent-workspace"


def environment(work, *, target_flags=False):
    arch = build_initfs.arch_of()
    a = build_initfs.ARCHES[arch]
    target = a["target"]
    rustc, lld = build_initfs.toolchain(target)
    cargo = tc.find_cargo(rustc, repo=ROOT)
    if cargo is None:
        raise SystemExit("Install cargo alongside rustc")
    clang = tc.find_llvm_bin("clang", repo=ROOT)
    ar = tc.find_llvm_bin("llvm-ar", repo=ROOT)
    if clang is None or ar is None:
        raise SystemExit("Install the hermetic toolchain or Android NDK (its clang builds ring)")
    key = target.replace("-", "_")
    env = tc.apply_build_env(
        os.environ,
        arch=arch,
        rust_target=target,
        repo=ROOT,
        cargo_home=work / ".cargo-home",
    )
    env.update({
        f"CC_{key}": str(clang),
        f"AR_{key}": str(ar),
        f"CFLAGS_{key}": a["cflags"],
        f"CARGO_TARGET_{key.upper()}_LINKER": str(lld),
        "CARGO_TARGET_DIR": str(work / "target"),
        "CARGO_HOME": str(work / ".cargo-home"),
        "RUSTC": str(rustc),
        "VIOLET_HOST_RUSTC": str(rustc),
        "TMPDIR": str(work / "target/tmp"),
    })
    if target_flags:
        # The target's link inputs live in the phone's own workspace. Keep
        # Application Support paths intact when Cargo passes them to rustc.
        seal = build_initfs.relro_seal(work / "target" / target / "relro-seal.o", arch=arch) if build_initfs.pie() else None
        flags = ["-C", "linker-flavor=ld.lld", *a["cpu"], *build_initfs.pie_flags(rustc, seal=seal, arch=arch)]
        env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(map(str, flags))
    (work / "target/tmp").mkdir(parents=True, exist_ok=True)
    return cargo, env, arch


def setup(work):
    work.mkdir(parents=True, exist_ok=True)
    for f in TEMPLATE.iterdir():
        dest = work / f.name
        if f.is_file():
            shutil.copy2(f, dest)
    (work / "apps").mkdir(exist_ok=True)
    # What earlier versions of this tool generated for Python apps.
    for old in ("python/tally", "pylib"):
        shutil.rmtree(work / old, ignore_errors=True)
    (work / "violet.py").unlink(missing_ok=True)
    # The design skill every app goes through (.agents/skills, where coding agents look for skills).
    skills = work / ".agents/skills"
    shutil.rmtree(skills, ignore_errors=True)
    shutil.copytree(TEMPLATE / ".agents/skills", skills)
    # Full-stack apps: the backend template deploy_backend puts on Chariot.
    servers = work / "servers/example"
    shutil.rmtree(servers, ignore_errors=True)
    shutil.copytree(TEMPLATE / "servers/example", servers)
    rust_server = work / "servers/rust-example"
    shutil.copytree(TEMPLATE / "servers/rust-example", rust_server, dirs_exist_ok=True)
    host_py = tc.workspace_python(ROOT)
    for command in ("build", "build-server", "release"):
        script = work / command
        script.write_text(script.read_text().replace("@ROOT@", str(ROOT)).replace("@PYTHON@", host_py))
        script.chmod(0o755)
    example = work / "apps/example"
    if example.exists():
        shutil.rmtree(example)
    shutil.copytree(ROOT / "tools/agent-example/stopwatch", example)
    toml = (example / "Cargo.toml").read_text().replace('name = "stopwatch"', 'name = "example"')
    (example / "Cargo.toml").write_text(toml)
    (example / "app.txt").write_text("Example\n")
    add_tally(ROOT / "tools/agent-example/tally", work)
    violet_literal = json.dumps(str(ROOT / "apps/lib/violet"))
    cargo_toml = (work / "Cargo.toml").read_text().replace('"@VIOLET@"', violet_literal).replace("@VIOLET@", str(ROOT / "apps/lib/violet"))
    (work / "Cargo.toml").write_text(cargo_toml)
    # The crates violet needs, from the image build's or toolchain's registry, so builds run offline.
    home = work / ".cargo-home"
    if not home.exists():
        src = tc.find_cargo_home(ROOT)
        if src and src.exists():
            resolved = src.resolve()
            if sys.platform == "darwin":
                subprocess.run(["/bin/cp", "-RHc", str(resolved), str(home)], check=True)
                subprocess.run(["/bin/chmod", "-R", "u+w", str(home)], check=False)
            else:
                shutil.copytree(resolved, home, symlinks=True)
        else:
            home.mkdir()
    cargo, env, _ = environment(work)
    lock = work / "Cargo.lock"
    if not lock.exists() and (ROOT / "apps/Cargo.lock").exists():
        shutil.copy2(ROOT / "apps/Cargo.lock", lock)
    subprocess.run([cargo, "fetch"], cwd=work, env=env, check=True)
    if os.environ.get("VIOLET_TRIAL_AGENT"):
        name = os.environ["VIOLET_TRIAL_APP"]
        if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,11}", name):
            raise SystemExit("invalid trial app name")
        # Only this app's own sources and build recipe belong in its repository.
        (work / ".gitignore").write_text(
            "/*\n!/.gitignore\n!/README.md\n" + "".join(
                f"!/{group}/\n/{group}/*\n!/{group}/{name}/\n"
                for group in ("apps", "servers")
            ) + "**/target/\n"
        )
        (work / "README.md").write_text(
            f"# {name}\n\nBuild the server with `./build-server {name} ARCH`. "
            "Submit its output with `./release BINARY --channel CHANNEL` using this app's grant. "
            f"Build the client with `VIOLET_APP_BASE_URL=URL ./build {name}`.\n"
        )
        subprocess.run([sys.executable, ROOT / "tools/chariot-host/build_server.py", "--prepare",
                        work, os.environ["VIOLET_TRIAL_ARCH"]], check=True)
        subprocess.run(["git", "init", "-q", str(work)], check=True)
        subprocess.run([cargo, "fetch", "--locked", "--manifest-path", rust_server / "Cargo.toml"],
                       cwd=work, env=env, check=True)
    return build(work, "example")


def add_tally(source, work):
    """The design's reference app, unless the workspace has an app of that name (the owner's own, perhaps)."""
    if source.is_dir() and not (work / "apps/tally").exists():
        shutil.copytree(source, work / "apps/tally")


def refresh_sdk(template, work):
    """Refresh the generated SDK at its current checkout path, leaving phone projects intact."""
    has_native = (ROOT / "apps/lib/violet").is_dir() and (template / "Cargo.toml").is_file()
    manifest = None
    if has_native:
        original = os.path.relpath(ROOT / "apps/lib/violet", template)
        violet_json = json.dumps(str(ROOT / "apps/lib/violet"))
        manifest = (template / "Cargo.toml").read_text().replace(
            f'path = "{original}"', "path = " + violet_json).replace('path = "@VIOLET@"', "path = " + violet_json)
        manifest = re.sub(
            r'(violet\s*=\s*\{\s*path\s*=\s*)"(?:[^"\\]|\\.)*"',
            lambda m: m.group(1) + violet_json,
            manifest,
        )
    add_tally(template / "apps/tally", work)
    host_py = tc.workspace_python(ROOT)
    paths = ("build", "build-server", "release", "AGENTS.md", "DESIGN.md",
             *sorted(str(f.relative_to(template)) for f in (template / ".agents/skills").rglob("*") if f.is_file()))
    if has_native:
        paths = ("Cargo.toml", *paths)
    for path in paths:
        src, dest = template / path, work / path
        if not src.is_file():
            continue
        if dest.parent.is_symlink() or dest.is_symlink():
            raise ValueError(f"Expected a regular workspace SDK path: {dest}")
        if path == "Cargo.toml" and manifest is not None:
            data = manifest.encode()
        elif path in ("build", "build-server", "release"):
            data = src.read_text().replace("@ROOT@", str(ROOT)).replace("@PYTHON@", host_py).encode()
        else:
            data = src.read_bytes()
        if dest.is_file() and dest.read_bytes() == data and dest.stat().st_mode == src.stat().st_mode:
            continue
        dest.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(dir=dest.parent, delete=False) as out:
            pending = Path(out.name)
            try:
                out.write(data)
                out.flush()
                pending.chmod(src.stat().st_mode & 0o777)
                pending.replace(dest)
            finally:
                pending.unlink(missing_ok=True)


def clone_workspace(template, work, legacy=None):
    """Install a tenant workspace atomically. Clone immutable starter bytes on APFS.
    A legacy workspace is copied only for the explicitly identified original phone."""
    if work.is_symlink():
        raise ValueError("The phone workspace must be a directory in its profile.")
    if work.is_dir():
        refresh_sdk(template, work)
        return
    work.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=work.parent, prefix=".workspace-") as staging:
        scratch = Path(staging) / "workspace"
        if sys.platform == "darwin":
            subprocess.run(["/bin/cp", "-cR", str(template), str(scratch)], check=True)
        else:
            shutil.copytree(template, scratch, symlinks=True)
        refresh_sdk(template, scratch)
        if legacy and legacy.is_dir():
            # Keep the existing user's projects; today's SDK and warmed compiler
            # cache come from the clean template, even for the migrating phone.
            # python/ holds apps from before Rust became the only language: kept to rewrite from.
            for folder in ("apps", "python", "servers", "github"):
                source = legacy / folder
                if source.is_dir() and not source.is_symlink():
                    shutil.copytree(source, scratch / folder, dirs_exist_ok=True, symlinks=True)
        try:
            scratch.rename(work)
        except OSError:
            if not work.is_dir() or work.is_symlink():
                raise


def endpoint_url(work=None, app=None, name=None):
    url = os.environ.get("VIOLET_APP_BASE_URL")
    if not url and app is not None:
        url_file = app / "backend_url.txt"
        if url_file.is_file():
            url = url_file.read_text().strip() or None
    if not url and work is not None and name:
        deployment = work / "servers" / name / "deployment.json"
        if deployment.is_file():
            try:
                meta = json.loads(deployment.read_text())
            except ValueError:
                meta = {}
            if isinstance(meta, dict) and isinstance(meta.get("url"), str):
                url = meta["url"].strip() or None
    if url is not None:
        # This value becomes a string literal in the client. Allow an HTTPS
        # origin and plain route segments, with no credentials, query or escape.
        if not re.fullmatch(r"https://[a-zA-Z0-9.-]+(?::[0-9]{1,5})?(?:/[a-zA-Z0-9._~-]+)*/?", url):
            raise SystemExit("VIOLET_APP_BASE_URL must be an HTTPS app route")
        return url.rstrip("/")


def with_manifest(app, program):
    """The program as the phone installs it: with the app's manifest at the end, if it has one."""
    manifest = app / build_initfs.MANIFEST
    if not manifest.exists():
        return program
    return build_initfs.envelope(manifest.read_text(), program)


def build(work, name):
    # runtime/open/appstore.rs NEW_NAME: /data/NAME.KEY must fit Storage's 16 characters.
    if not re.fullmatch(r"[a-z0-9_-]{1,12}", name):
        raise SystemExit(f"app name {name!r}: up to 12 of a-z 0-9 _ - (the phone keeps /data/NAME.KEY in 16 characters)")
    app = work / "apps" / name
    if not (app / build_initfs.MANIFEST).exists():
        for filename in ("manifest.yaml", "manifest.yml"):
            candidate = app / filename
            if candidate.is_file() and re.search(r"^\s*caps\s*:", candidate.read_text(), re.MULTILINE):
                raise SystemExit(f"Put the app capabilities in {app / build_initfs.MANIFEST} before building; {filename} is ignored.")
    if not (app / "Cargo.toml").is_file():
        if (work / "python" / name / "main.py").is_file():
            raise SystemExit(f"python/{name} is a Python app, and VioletOS apps are written in Rust: rewrite it as apps/{name} (AGENTS.md)")
        raise SystemExit(f"no app at {app} (make apps/{name}/Cargo.toml and src/main.rs)")
    cargo, env, arch = environment(work, target_flags=True)
    if (url := endpoint_url(work, app, name)) is not None:
        env["VIOLET_APP_BASE_URL"] = url
    target = build_initfs.ARCHES[arch]["target"]
    start = time.monotonic()
    r = subprocess.run([cargo, "build", "--offline", "--profile", "agent", "--target", target, "-p", name],
                       cwd=work, env=env, capture_output=True, text=True)
    seconds = round(time.monotonic() - start, 1)
    if r.returncode:
        sys.stderr.write(r.stderr[-6000:])
        print(json.dumps({"ok": False, "name": name, "seconds": seconds}))
        return 1
    out = work / "target" / target / "agent" / name
    # The same gate as the system image: a position-independent program the
    # phone's loader takes (W^X, code in its own pages, relocations it can apply).
    try:
        elf_check.check({name: out.read_bytes()}, allow_fixed=elf_check.fixed_allowed(), arch=arch)
    except SystemExit as e:
        sys.stderr.write(f"{e}\n")
        print(json.dumps({"ok": False, "name": name, "seconds": seconds}))
        return 1
    if (app / build_initfs.MANIFEST).exists():
        # Cargo's own output stays as it is; the phone gets the program with its manifest.
        packed = work / "target/agent-out" / name
        packed.parent.mkdir(parents=True, exist_ok=True)
        try:
            packed.write_bytes(with_manifest(app, out.read_bytes()))
        except SystemExit as e:
            sys.stderr.write(f"{e}\n")
            print(json.dumps({"ok": False, "name": name, "seconds": seconds}))
            return 1
        out = packed
    title = (app / "app.txt").read_text().strip() if (app / "app.txt").exists() else name.title()
    print(json.dumps({"ok": True, "name": name, "title": title, "path": str(out), "bytes": out.stat().st_size, "seconds": seconds,
                      "arch": arch}))
    return 0


def main():
    args = sys.argv[1:]
    if not args or args[0] not in ("setup", "warm", "build", "clone"):
        raise SystemExit(__doc__)
    if args[0] == "clone":
        if len(args) not in (3, 4):
            raise SystemExit("usage: agent_build.py clone TEMPLATE WORKSPACE [LEGACY]")
        template = Path(args[1]).resolve()
        with template.with_suffix(".lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_SH)
            return clone_workspace(template, Path(args[2]).absolute(),
                                   Path(args[3]).resolve() if len(args) == 4 else None)
    if args[0] == "warm":
        template = Path(args[1]).resolve()
        template.parent.mkdir(parents=True, exist_ok=True)
        # Other companion profiles may warm or clone the same checkout concurrently.
        with template.with_suffix(".lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            return setup(template)
    if args[0] == "setup":
        work = Path(args[1]).resolve() if len(args) > 1 else DEFAULT
        return setup(work)
    if len(args) < 2:
        raise SystemExit("usage: agent_build.py build NAME [DIR]")
    work = Path(args[2]).resolve() if len(args) > 2 else Path(os.environ.get("VIOLET_AGENT_WORKSPACE", Path.cwd())).resolve()
    return build(work, args[1])


if __name__ == "__main__":
    sys.exit(main())
