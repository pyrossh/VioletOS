"""How the kernel's differences from upstream seL4 are checked against aarch64/delta.json.

VioletOS does not run a verified seL4 configuration (README.md). What it can
do is keep the list of differences exact: delta.json names every upstream file
the build changes, every file it adds, every source in this repository that
enters the kernel (with its SHA-256) and every build option it sets, with its
value. The tree comparison checks content, not only names: a changed file must
be exactly the pinned upstream file with the listed patch or script applied,
and an added file must be exactly its listed source.

aarch64/build.py runs these checks on every kernel build and, with --check,
against the repository alone.
"""
import ast
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]


def ignored(relative):
    # Byte-code caches written when the kernel's own Python tools run.
    return "__pycache__" in relative.split("/") or relative.endswith(".pyc")


def archive_hashes(archive):
    """{path: sha256} of the pinned source archive, without its top directory."""
    hashes = {}
    with tarfile.open(archive) as tar:
        for member in tar:
            name = member.name.split("/", 1)[1] if "/" in member.name else ""
            if not name or name == "pax_global_header":
                continue
            if member.isfile():
                hashes[name] = hashlib.sha256(tar.extractfile(member).read()).hexdigest()
            elif member.issym() or member.islnk():
                hashes[name] = "link:" + member.linkname
    return hashes


def tree_hashes(root):
    hashes = {}
    root = Path(root)
    for directory, folders, files in os.walk(root):
        # A link to a directory is an entry of its own (os.walk does not follow it).
        for name in files + [f for f in folders if (Path(directory) / f).is_symlink()]:
            path = Path(directory) / name
            relative = path.relative_to(root).as_posix()
            if ignored(relative):
                continue
            if path.is_symlink():
                hashes[relative] = "link:" + os.readlink(path)
            else:
                hashes[relative] = hashlib.sha256(path.read_bytes()).hexdigest()
    return hashes


def expected_hashes(manifest, archive, repo=REPO, derived=None):
    """{path: sha256} of what every changed and added file must contain.

    A changed file is the pinned upstream file after the patch or script named
    by its "from" has run on a pristine copy, here, in a scratch directory. An
    added file is its "from" source in this repository, or the upstream file
    named by "copy_of". `derived` gives the hash of a file the build derives
    from something outside the repository (the handset's base device tree,
    decompiled from the factory boot image); without it such a file must be
    its "from".
    """
    repo, expected = Path(repo), {}
    by_origin = {}
    for path, entry in manifest["changed"].items():
        by_origin.setdefault(entry.get("from"), []).append(path)
    wanted = {p for paths in by_origin.values() for p in paths}
    copies = {entry["copy_of"] for entry in manifest["added"].values() if entry.get("copy_of")}
    with tempfile.TemporaryDirectory() as scratch, tarfile.open(archive) as tar:
        scratch = Path(scratch)
        for member in tar:
            name = member.name.split("/", 1)[1] if "/" in member.name else ""
            if member.isfile() and name in wanted | copies:
                data = tar.extractfile(member).read()
                if name in copies:
                    expected["upstream:" + name] = hashlib.sha256(data).hexdigest()
                if name in wanted:
                    (scratch / name).parent.mkdir(parents=True, exist_ok=True)
                    (scratch / name).write_bytes(data)
        for origin, paths in by_origin.items():
            source = repo / origin if origin else None
            if not source or not source.is_file() or any(not (scratch / p).is_file() for p in paths):
                continue  # source_errors and tree_errors report a missing origin or upstream file
            if origin.endswith(".patch"):
                command = ["git", "apply", str(source.resolve())]
            else:
                command = [sys.executable, str(source.resolve()), str(scratch)]
            # GIT_CEILING_DIRECTORIES: the scratch directory is never inside a repository.
            result = subprocess.run(command, cwd=scratch, capture_output=True, text=True,
                                    env={**os.environ, "GIT_CEILING_DIRECTORIES": str(scratch.parent)})
            if result.returncode:
                raise SystemExit(f"{origin} does not apply to the pinned upstream files: {result.stderr.strip()}")
            for path in paths:
                expected[path] = hashlib.sha256((scratch / path).read_bytes()).hexdigest()
    for path, entry in manifest["added"].items():
        if derived and path in derived:
            expected[path] = derived[path]
        elif entry.get("copy_of"):
            expected[path] = expected.get("upstream:" + entry["copy_of"], "missing upstream")
        elif entry.get("from") and (repo / entry["from"]).is_file():
            expected[path] = hashlib.sha256((repo / entry["from"]).read_bytes()).hexdigest()
    return {path: digest for path, digest in expected.items() if not path.startswith("upstream:")}


def tree_errors(manifest, pristine, tree, expected=None):
    """Differences between a prepared kernel tree and upstream that delta.json does not list.

    With `expected` (expected_hashes), the content of each listed file is
    checked too: being listed does not let a file hold anything else.
    """
    changed = {p for p in pristine if p in tree and tree[p] != pristine[p]}
    added = set(tree) - set(pristine)
    removed = {p for p in pristine if p not in tree and not ignored(p)}
    errors = []
    for path in sorted(changed - set(manifest["changed"])):
        errors.append(f"upstream file changed but not listed: {path}")
    for path in sorted(set(manifest["changed"]) - changed):
        errors.append(f"listed as changed but identical to upstream (or missing): {path}")
    for path in sorted(added - set(manifest["added"])):
        errors.append(f"file added to the kernel tree but not listed: {path}")
    for path in sorted(set(manifest["added"]) - added):
        errors.append(f"listed as added but absent (or present upstream): {path}")
    for path in sorted(removed):
        errors.append(f"upstream file removed: {path}")
    if expected is not None:
        for group, present in (("changed", changed), ("added", added)):
            for path, entry in manifest[group].items():
                origin = entry.get("copy_of") or entry.get("from") or "its origin"
                if path not in present:
                    continue  # reported above
                if path not in expected:
                    errors.append(f"listed as {group} but nothing says what it must contain: {path}")
                elif tree[path] != expected[path]:
                    errors.append(f"listed as {group} but its content is not what {origin} produces: {path}")
    return errors


def patch_targets(text):
    return sorted(set(re.findall(r"^\+\+\+ b/(\S+)", text, re.M)))


def build_options(text):
    """Every -D option a kernel build script passes to the kernel's CMake, with how it is set.

    {name: ("value", literal)} for "-DName=literal", and {name: ("expression",
    source)} for "-DName=" + expression. A second setting of an option, or one
    written any other way, raises ValueError: it could not be compared.
    """
    tree = ast.parse(text)
    options, computed = {}, set()

    def note(name, how):
        if name in options:
            raise ValueError(f"-D{name} is set twice")
        options[name] = how

    for node in ast.walk(tree):
        if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add) and isinstance(node.left, ast.Constant) \
                and isinstance(node.left.value, str) and re.fullmatch(r"-D\w+=", node.left.value):
            computed.add(id(node.left))
            note(node.left.value[2:-1], ("expression", ast.unparse(node.right)))
    for node in ast.walk(tree):
        if isinstance(node, ast.Constant) and isinstance(node.value, str) and node.value.startswith("-D") and id(node) not in computed:
            match = re.fullmatch(r"-D(\w+)=(.+)", node.value)
            if not match:
                raise ValueError(f"a CMake option written in a form the delta check cannot read: {node.value!r}")
            note(match[1], ("value", match[2]))
    return options


def option_errors(manifest, text):
    """Do the options a kernel build script sets match delta.json, names and values?"""
    try:
        options = build_options(text)
    except (SyntaxError, ValueError) as exc:
        return [f"the kernel build script: {exc}"]
    errors = []
    if sorted(options) != sorted(manifest["options"]):
        errors.append(f"kernel build options {sorted(options)} differ from delta.json's {sorted(manifest['options'])}")
    for name, (kind, actual) in sorted(options.items()):
        entry = manifest["options"].get(name)
        if entry is None:
            continue
        # A constant is compared with "value"; a computed one with "expression"
        # (its source text), and "value" then describes it in words.
        if ("expression" in entry) != (kind == "expression"):
            errors.append(f"kernel build option {name}: build.py sets a {kind} ({actual}), delta.json records the other kind")
        elif entry.get(kind) != actual:
            errors.append(f"kernel build option {name} is {actual} in build.py, {entry.get(kind)} in delta.json")
    return errors


def verified_settings(texts):
    """{option: value} that a verified configuration file sets, given its
    includes' text first and its own last (a later set wins, as FORCE does)."""
    settings = {}
    for text in texts:
        for name, quoted, bare in re.findall(r'^set\(\s*(\w+)\s+(?:"([^"]*)"|(\S+))\s+CACHE', text, re.M):
            settings[name] = quoted or bare
    return settings


def cache_settings(text):
    """{option: value} of a kernel build directory's CMakeCache.txt."""
    return {name: value for name, value in re.findall(r"^(\w+):\w+=(.*)$", text, re.M)}


def configuration_errors(manifest, verified, cache):
    """Does the built configuration differ from the nearest verified one in
    exactly the ways delta.json's nearest_verified records? `verified` is
    verified_settings of that configuration, `cache` the build's cache_settings.
    Options under build_variants are free: a build that sets them is further
    from the verified configuration, as their entries say."""
    near = manifest["nearest_verified"]
    differences, variants, beyond = near["differences"], near.get("build_variants", {}), near.get("beyond", {})
    errors = []
    if manifest.get("verified_configuration") is not False:
        errors.append("delta.json must say verified_configuration: false")
    if not verified:
        errors.append(f"{near['config']} sets nothing: is it the configuration upstream ships?")
    for name, want in sorted(verified.items()):
        have = cache.get(name, "absent")
        recorded = differences.get(name)
        if recorded is None:
            if have != want and name not in variants:
                errors.append(f"{name} is {have} in this build and {want} in {near['config']}: not listed under nearest_verified")
        elif recorded.get("verified") != want:
            errors.append(f"{name}: {near['config']} sets {want}, delta.json says {recorded.get('verified')}")
        elif recorded.get("violetos") != have:
            errors.append(f"{name} is {have} in this build, delta.json says {recorded.get('violetos')}")
        elif have == want:
            errors.append(f"{name} is listed as a difference but is {want} in both")
        elif not recorded.get("proof"):
            errors.append(f"{name}: nothing says what the difference does to the proofs")
    for name in sorted(set(differences) - set(verified)):
        errors.append(f"{name} is listed as a difference but {near['config']} does not set it")
    for name, value in sorted(beyond.items()):
        if name in verified:
            errors.append(f"{name} is listed under beyond but {near['config']} sets it")
        if cache.get(name, "absent") != value:
            errors.append(f"{name} is {cache.get(name, 'absent')} in this build, delta.json's nearest_verified says {value}")
        if name not in manifest["options"]:
            errors.append(f"{name} is listed under beyond but is not a build option of delta.json")
    return errors


def archive_texts(archive, names):
    """The text of the named files of the pinned source archive, in order."""
    found = {}
    with tarfile.open(archive) as tar:
        for member in tar:
            name = member.name.split("/", 1)[1] if "/" in member.name else ""
            if name in names and member.isfile():
                found[name] = tar.extractfile(member).read().decode()
    missing = [n for n in names if n not in found]
    if missing:
        raise SystemExit(f"the pinned upstream archive has no {', '.join(missing)}")
    return [found[n] for n in names]


def smc_sites(disassembly):
    """Functions of a disassembled kernel that contain an SMC instruction."""
    sites, symbol = set(), None
    for line in disassembly.splitlines():
        label = re.match(r"^[0-9a-f]+ <([^>]+)>:", line)
        if label:
            symbol = label[1]
        elif re.search(r"\tsmc\b", line):
            sites.add(symbol)
    return sites


def smc_errors(manifest, disassembly):
    allowed = set(manifest["smc"]["functions"])
    return [f"SMC instruction outside the listed stubs: in {name}" for name in sorted(map(str, smc_sites(disassembly) - allowed))]


def nearest_table(manifest):
    """The Markdown table README.md carries of the differences from the nearest
    verified configuration, generated so it cannot drift (aarch64/build.py --table)."""
    near = manifest["nearest_verified"]
    rows = [["Option", near["config"].rsplit("/", 1)[-1], "VioletOS", "What the difference does to the proofs"], ["---"] * 4]
    rows += [[f"`{n}`", e["verified"], e["violetos"], e["proof"]] for n, e in near["differences"].items()]
    return "\n".join("| " + " | ".join(row) + " |" for row in rows)
