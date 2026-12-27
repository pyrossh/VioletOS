"""The supervisor (supervisor.rs) for a board: how an image compiles it, and what it wires.

`record` runs the same source on this machine, over a kernel that keeps a record of every
capability and mapping it is asked for (tests/record.rs), until the system would start. The
tools that check who may reach what read that: tools/cap_verify, targets/board/board.py.

    python3 system/supervisor/build.py fogona fogona_wlan daily_audio    a record, as JSON
"""
import json
import os
import platform
import re
import subprocess
import sys
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(REPO / "platform/sel4"), str(REPO / "tools")]
import sel4_numbers  # noqa: E402

SOURCE = Path("system/supervisor/supervisor.rs")
# Each board's own word for rustc, by its name in targets/board or its package target.
BOARDS = {"qemu64": None, "pixel": "pixel", "xt2163dl": "moto_g_pure", "fogona": "moto_g_play"}


def flags(board, options=()):
    """What tells rustc the board and the image's options, both by the names the source has."""
    return [f"--cfg={name}" for name in (BOARDS[board], *options) if name]


def command(board, options=()):
    """What an image's own rustc command goes on with: one object, from SOURCE."""
    return ["--crate-type=lib", "--crate-name=supervisor", "--emit=obj", *flags(board, options)]


def compile(run, rust, cc, incs, out, board, options=(), env=()):
    """supervisor.o in the image folder `out`: `rust` is the image's rustc command, `run` runs one there."""
    numbers = sel4_numbers.write(cc, incs, Path(out) / "sel4_numbers.rs")
    run([*rust, *command(board, options), REPO / SOURCE, "-o", "supervisor.o"],
        env={**os.environ, **dict(env), "VIOLET_SEL4_RS": str(numbers)})


def host_rustc():
    import violet_toolchain
    host = {"Darwin": "aarch64-apple-darwin", "Linux": "aarch64-unknown-linux-gnu"}[platform.system()]
    return os.environ.get("RUSTC") or violet_toolchain.find_rustc(host, repo=REPO) or "rustc"


class Pretend:
    """The supervisor of `tree` built for this machine, over the kernel of tests/record.rs. The
    images it stands for leave out the components with the identities in `without`. `level` is
    rustc's: 0 is the fastest for one record, 1 for many runs."""

    def __init__(self, board, options=(), env=(), without=(), tree=REPO, level=0):
        self.board, self.without = board, [str(id) for id in without]
        self.folder = tempfile.TemporaryDirectory(prefix="violet-record-")
        tree, rustc, work = Path(tree), str(host_rustc()), Path(self.folder.name)
        # Any numbers do: the pretend kernel is compiled with the same.
        few = {"BOOT_UNTYPEDS": 230, "RETYPE_MOST": 256, "MIN_UNTYPED_BITS": 4, "MAX_UNTYPED_BITS": 47, "ASID_POOL_BITS": 9, "CORES": 8, "FLAG_TIMER": 2}
        (work / "numbers.rs").write_text(sel4_numbers.constants({name: i + 1 for i, name in enumerate(sel4_numbers.NUMBERS)} | few))
        (work / "key.rs").write_text("pub const DEVELOPER_KEY: [u8; 65] = [4; 65];\n")
        env = {**os.environ, **dict(env), "VIOLET_SEL4_RS": str(work / "numbers.rs"), "VIOLET_DEVELOPER_KEY_RS": str(work / "key.rs")}
        rust = [rustc, "--edition=2021", "-Awarnings", f"-Copt-level={level}", "-Cdebuginfo=0", *flags(board, options), "--out-dir", str(work)]
        subprocess.run([*rust, "--crate-type=rlib", "--crate-name=supervisor", "--cfg=sel4_traced", "--cfg=sel4_clock", "-Cpanic=abort",
                        str(tree / SOURCE)], check=True, env=env)
        subprocess.run([*rust, "--extern", f"supervisor={work / 'libsupervisor.rlib'}", "-Cpanic=abort",
                        str(tree / "system/supervisor/tests/record.rs")], check=True, env=env)

    def _run(self, events):
        ran = subprocess.run([str(Path(self.folder.name) / "record"), self.board, events, *self.without], stdout=subprocess.PIPE, text=True)
        if ran.returncode:
            raise RuntimeError(f"the {self.board} supervisor stopped ({ran.returncode})\n{ran.stdout[-2000:]}")
        return ran.stdout

    def record(self):
        """Every object, capability and mapping when the system would start."""
        return json.loads(self._run("-"))

    def drive(self, *events):
        """What it does when these happen: see tests/record.rs."""
        with tempfile.NamedTemporaryFile("w", dir=self.folder.name) as file:
            file.write("\n".join(events) + "\n")
            file.flush()
            return self._run(file.name).splitlines()


def record(board, options=(), env=(), without=(), tree=REPO):
    """What the supervisor of `tree` asks of the kernel until the system would start."""
    return Pretend(board, options, env, without, tree).record()


def changed(work, *edits):
    """The sources again, in the empty folder `work`, but for `edits` of (path, old text, new
    text): what a test records to see that a mistake is noticed."""
    work, files = Path(work), {}
    for path, old, new in edits:
        text = files.get(path) or (REPO / path).read_text()
        if text.count(old) != 1:
            raise ValueError(f"{path} has {text.count(old)} times: {old}")
        files[path] = text.replace(old, new)
    # Those on the way are folders, not links: from a link, `..` leads back to the repository.
    folders = {parent for path in (SOURCE, *files) for parent in Path(path).parents}
    for folder in sorted(folders):
        (work / folder).mkdir(exist_ok=True)
        for child in (REPO / folder).iterdir():
            if (path := folder / child.name) not in folders and str(path) not in files:
                (work / path).symlink_to(child)
    for path, text in files.items():
        (work / path).write_text(text)
    return work


def constants(*names):
    """The whole numbers a source of the supervisor names: layout.rs, unless others are given."""
    found = {}
    for name in names or ("system/supervisor/layout.rs",):
        for key, value in re.findall(r"^\s*(?:pub )?const (\w+): \w+ = ([^;]+);", (REPO / name).read_text(), re.M):
            value = re.sub(r"\b(0x[0-9a-fA-F_]+|\d[\d_]*)\b", lambda m: str(int(m[1].replace("_", ""), 0)), value)
            for known in sorted(re.findall(r"[A-Z][A-Z0-9_]+", value), key=len, reverse=True):
                value = re.sub(rf"\b{known}\b", str(found.get(known, known)), value)
            if re.fullmatch(r"[\d\s+*/()<-]+", value):
                found[key] = eval(value.replace("/", "//"), {"__builtins__": {}})
    return found


def components():
    """Every component's name, by its identity (layout.rs). The apps of the first catalogs have none."""
    text = (REPO / "system/supervisor/layout.rs").read_text().split("// ---- The components ----", 1)[1].split("pub const TOTAL", 1)[0]
    names = {int(value): name for name, value in re.findall(r"^pub const (\w+): usize = (\d+);", text, re.M) if name not in ("COUNT", "FIRST_WORKER")}
    first = int(re.search(r"FIRST_WORKER: usize = (\d+);", text)[1])
    lanes = {name: value for value, name in names.items()}
    return {i: f"APP_{i}" for i in range(1, first)} | names | {first + lane - lanes["TOUCH"]: f"WORKER_{names[lane]}" for lane in range(lanes["TOUCH"], lanes["PACKAGES"] + 1)}


if __name__ == "__main__":
    json.dump(record(sys.argv[1], sys.argv[2:]), sys.stdout, indent=1)
