"""Rust libraries from crates.io for the programs that rustc builds here without Cargo.

A list of crates (a JSON file, or rows in Python) says of each its version, its SHA-256, and how it is
compiled. Each is downloaded once, checked, and compiled by the rustc that compiles its user: no Cargo,
and no build script runs. `python3 tools/crates.py FOLDER` writes FOLDER/crates.json from
FOLDER/Cargo.toml, with Cargo: do that to take a newer version of one. That file's
[package.metadata.crates] can have `cfg` for all of them, and name those that are then not needed.
"""
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import violet_build_cas as cas

FIELDS = ("name", "version", "sha256", "edition", "features", "uses", "cfg")


def rows(path):
    return [tuple(row[field] for field in FIELDS) for row in json.loads(Path(path).read_text())]


def source(repo, name, version, digest):
    """The folder of a crate, downloaded and checked."""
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


def build(repo, rustc, crates, options, files=None):
    """The folder with these crates as libraries, compiled with `options` (a target, an optimization).

    A crate's `uses` are libraries by name, or `its name for it=library`; those come before it in the
    list. `files` go where a build script would have written them."""
    repo, options, files = Path(repo).resolve(), [str(option) for option in options], files or {}

    def make(tmp):
        for name, text in files.items():
            (tmp / name).write_text(text)
        built = {}

        def library(name, version, digest, edition, features, uses, cfg):
            uses = [use.partition("=")[::2] if "=" in use else (use, use) for use in uses]
            for _, used in uses:
                built[used].result()
            folder, crate = source(repo, name, version, digest), name.replace("-", "_")
            _rustc(repo, rustc, crate, folder / "src/lib.rs", tmp, [
                f"--edition={edition}", "--cap-lints=allow", *options, *(x for flag in cfg for x in ("--cfg", flag)),
                *(x for feature in features for x in ("--cfg", f'feature="{feature}"')), "-L", f"dependency={tmp}",
                *(x for use, used in uses for x in ("--extern", f"{use}={tmp / f'lib{used}.rlib'}")),
            ])

        with ThreadPoolExecutor(os.cpu_count() or 1) as pool:
            for crate in crates:
                built[crate[0].replace("-", "_")] = pool.submit(library, *crate)
        for future in built.values():
            future.result()
    return _once(repo, rustc, [crates, options, files], make)


def own(repo, rustc, name, main, libraries, options):
    """The folder with a crate of ours, which uses the libraries in a folder that `build` made."""
    options, main = [str(option) for option in options], Path(main).resolve()

    def make(tmp):
        _rustc(repo, rustc, name, main, tmp, [
            "--edition=2021", *options, *externs(libraries),
        ])
    return _once(repo, rustc, [name, libraries.name, options, [cas.sha256_file(file) for file in sorted(main.parent.glob("*.rs"))]], make)


def externs(libraries):
    """What a rustc command adds to use every library in such a folder."""
    return ["-L", f"dependency={libraries}", *(x for file in sorted(libraries.glob("*.rlib")) for x in ("--extern", f"{file.stem[3:]}={file}"))]


def _once(repo, rustc, about, make):
    """The folder that `make` filled for the same request, before or now."""
    key = hashlib.sha256(json.dumps([cas.tool_version(str(rustc)), cas.sha256_file(__file__), about]).encode()).hexdigest()[:16]
    done = cas.cas_dir(repo, "crates", key)
    if not (done / "done").is_file():
        with cas.cas_lock(done / ".lock"):
            if not (done / "done").is_file():
                with tempfile.TemporaryDirectory(dir=done) as tmp:
                    make(Path(tmp))
                    for file in Path(tmp).glob("*.rlib"):
                        os.replace(file, done / file.name)
                (done / "done").touch()
    return done


def _rustc(repo, rustc, crate, main, out, arguments):
    if subprocess.run([rustc, "--crate-type=rlib", "--crate-name", crate, "-Cmetadata=violet", *arguments,
                       *cas.rust_remap_flags(repo, sysroot=cas.rust_sysroot(rustc)), f"--remap-path-prefix={main.parent}=/violet-crates/{crate}",
                       main, "-o", out / f"lib{crate}.rlib"],
                      env={**os.environ, "OUT_DIR": str(out)}).returncode:
        raise SystemExit(f"{crate}: not compiled")


def _table(folder):
    """What Cargo would do to build a package's dependencies for a phone: the rows of `build`."""
    import tomllib
    folder = Path(folder)
    with tempfile.TemporaryDirectory() as tmp:
        graph = json.loads(subprocess.run(
            ["cargo", "build", "--release", "--target=aarch64-unknown-none", "--unit-graph", "-Zunstable-options",
             "--manifest-path", folder / "Cargo.toml"],
            check=True, stdout=subprocess.PIPE, env={**os.environ, "RUSTC_BOOTSTRAP": "1", "CARGO_TARGET_DIR": tmp}).stdout)
    ours = tomllib.loads((folder / "Cargo.toml").read_text())["package"].get("metadata", {}).get("crates", {})
    lock = {(p["name"], p["version"]): p.get("checksum") for p in tomllib.loads((folder / "Cargo.lock").read_text())["package"]}
    units, seen, found = graph["units"], set(), []

    def visit(index):
        unit = units[index]
        if index in seen:
            return
        seen.add(index)
        uses = []
        for use in unit["dependencies"]:
            library, called = units[use["index"]]["target"], use["extern_crate_name"]
            if "lib" in library["kind"] and library["name"] not in ours.get("without", ()):
                visit(use["index"])
                uses.append(library["name"] if called == library["name"] else f"{called}={library['name']}")
        if unit["pkg_id"].startswith("registry+"):
            name, version = unit["pkg_id"].rsplit("#", 1)[1].split("@")
            found.append({"name": name, "version": version, "sha256": lock[name, version], "edition": int(unit["target"]["edition"]),
                          "features": sorted(unit["features"]), "uses": sorted(uses), "cfg": ours.get("cfg", [])})
    for root in graph["roots"]:
        visit(root)
    return found


if __name__ == "__main__":
    folder = Path(sys.argv[1])
    table = _table(folder)
    (folder / "crates.json").write_text("[\n" + ",\n".join(" " + json.dumps(row) for row in table) + "\n]\n")
    print(f"{folder / 'crates.json'}: {len(table)} crates")
