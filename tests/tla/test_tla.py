#!/usr/bin/env python3
"""The protocols that keep the phone safe, as TLA+ models (README.md). For each of them:

- the checker goes through every state of the model, and every promise holds in all of them;
- with any one protection taken out it objects, so a promise that holds is no accident;
- the shipped Rust does in each of these states what the model says (conform/).

Needs Java 11 or later and, the first time, the network for the checker (TLC, pinned below).
Models named on the command line run alone, and --all takes the larger ones too (minutes):
python3 tests/tla/test_tla.py --all Boot
"""
from concurrent.futures import ThreadPoolExecutor
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = ROOT / "build/tests/tla"
sys.path.insert(0, str(ROOT / "tools"))
import run_unit_tests  # noqa: E402  (its compile cache, and which rustc)

# TLC 2.19, MIT licence.
CHECKER = ("tla2tools-1.7.4.jar", "https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar",
           "936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88")


def names(words):
    return "{" + ", ".join(f'"{s}"' for s in words.split()) + "}"


def boot(play, offered, tries=7):
    return {"Play": str(play).upper(), "Tries": tries, "Offered": names(offered)}


def vault(free=2, most=4, raw_disk=False):
    return {"Passcodes": names("a b"), "Free": free, "Most": most, "RawDisk": str(raw_disk).upper()}


def packages(offered, crashes=2, raw_disk=False):
    return {"Offered": names(offered), "Crashes": crashes, "RawDisk": str(raw_disk).upper()}


def consent(wants, installs=0, locks=True):
    return {"Wants": names(wants), "Locks": str(locks).upper(), "Installs": installs}


def memory(has, pages=2):
    return {"Has": names(has), "Pages": pages}


PLAY, PURE = True, False
# (model, constants): every promise, or those named after them, holds in every state.
HOLDS = [
    ("Boot", boot(PLAY, "next", 3)),
    ("Boot", boot(PLAY, "mine", 3)),
    ("Boot", boot(PLAY, "broken", 3)),
    ("Boot", boot(PURE, "mine", 3)),
    ("Boot", boot(PURE, "next twin", 3)),
    ("Boot", boot(PURE, "broken", 3)),
    ("Vault", vault()),
    ("Packages", packages("audio2 audio3 audio5")),
    ("Packages", packages("display3 display4 audio9")),
    ("Packages", packages("", raw_disk=True), "OnlySigned NotBelowFactory AlwaysRuns"),
    ("Consent", consent("notes_mic notes_screen")),
    ("Consent", consent("notes_mic", installs=1)),
    ("Memory", memory("file")),
    ("Memory", memory("mem screen")),
]
# With --all: the real number of tries, and more than one system at a time.
MORE = [
    ("Boot", boot(PLAY, "next")),
    ("Boot", boot(PLAY, "mine")),
    ("Boot", boot(PLAY, "next broken", 3)),
    ("Boot", boot(PLAY, "next forged twin", 3)),
    ("Boot", boot(PLAY, "mine theirs", 3)),
    ("Boot", boot(PLAY, "mine next", 3)),
    ("Boot", boot(PURE, "mine next")),
    ("Boot", boot(PURE, "mine theirs next", 3)),
    ("Boot", boot(PURE, "next broken factory")),
    ("Vault", vault(free=5, most=8)),
    ("Packages", packages("audio3 audio4 audio5", 5)),
    ("Packages", packages("display3 display4 audio3", 2)),
    ("Consent", consent("notes_mic notes_screen", installs=1)),
    ("Consent", consent("notes_mic notes_camera", installs=1)),
    ("Consent", consent("notes_mic notes_camera notes_screen music_mic", locks=False)),
    ("Memory", memory("file", 3)),
    ("Memory", memory("mem screen", 3)),
    ("Memory", memory("file mem screen")),
]
# (model, constants, what takes the place of what, the promise that must break)
BROKEN = [
    ("Boot", boot(PLAY, "next", 3), "GuardSteps", "OnlyWhole"),
    ("Boot", boot(PLAY, "mine", 3), "SwitchSteps_recordsFirst", "TryIsOnce"),
    ("Boot", boot(PURE, "mine", 3), "Permitted Approved", "OnlyTrusted"),
    ("Boot", boot(PURE, "mine next", 3), "Judged", "OnlyTrusted"),
    ("Boot", boot(PURE, "mine theirs", 3), "DoPut_keepsYes Approved", "OnlyTrusted"),
    ("Boot", boot(PURE, "forged", 3), "Judgement_ignoresSignature", "OnlyTrusted"),
    ("Boot", boot(PURE, "next factory", 3), "Judgement_ignoresVersion", "NoRollback"),
    ("Boot", boot(PURE, "next forged", 3), "DoWrite_keepsHash", "OnlyTrusted"),
    ("Boot", boot(PURE, "next", 3), "Settled DoHash_noFlush", "OnlyWhole"),
    ("Boot", boot(PLAY, "next", 3), "Proven", "WayBack"),
    ("Boot", boot(PLAY, "mine", 3), "OnlyTried", "TryIsOnce"),
    ("Boot", boot(PLAY, "next", 3), "Waits", "ProvenHasRun"),
    # Motorola's bootloader gives up on a phone whose every start is cut short: known, and not ours to change.
    ("Boot", boot(PLAY, "next", 3), "Patience", "AlwaysStarts"),
    ("Vault", vault(), "Opens", "KeyNeedsPasscode"),
    ("Vault", vault(), "Store_noFlush", "EveryTryCounted"),
    ("Vault", vault(), "Store_overTheNewest", "OldOrNew"),
    ("Vault", vault(), "Waiting", "WaitsKept"),
    ("Vault", vault(), "DoSetUsb", "UsbStaysOff"),
    ("Vault", vault(), "DoSetCode", "OldCodeIsGone"),
    ("Vault", vault(), "DoFormat", "ErasedIsGone"),
    # Who writes the raw disk puts an older count back: known (keys.rs).
    ("Vault", vault(raw_disk=True), "", "EveryTryCounted"),
    ("Packages", packages("audio9"), "Signed", "OnlySigned"),
    ("Packages", packages("", raw_disk=True), "Signed", "OnlySigned"),
    ("Packages", packages("", raw_disk=True), "AtLeast", "NotBelowFactory"),
    ("Packages", packages("audio2 audio3"), "Installs", "NoDowngrade"),
    ("Packages", packages("audio2 audio3"), "Record", "NoDowngrade"),
    ("Packages", packages("audio3"), "Target", "OldOrNew"),
    ("Packages", packages("audio3"), "Reads Commit", "OldOrNew"),
    ("Packages", packages("audio5"), "Busy", "AlwaysRuns"),
    ("Packages", packages("audio5"), "Rejects_never", "AlwaysRuns"),
    ("Packages", packages("audio3"), "Rejects_always", "NoDowngrade"),
    # A trial that the power cuts short, and who writes the raw disk: both known (README.md there).
    ("Packages", packages("audio5"), "Untried", "AlwaysRuns"),
    ("Packages", packages("audio3", raw_disk=True), "", "NoDowngrade"),
    ("Consent", consent("notes_mic notes_screen"), "Matches", "OnlyIfSaid"),
    ("Consent", consent("notes_mic notes_camera"), "Waiting Emptied", "OnlyIfSaid"),
    ("Consent", consent("notes_mic", installs=1), "Forgotten", "OnlyIfSaid"),
    ("Consent", consent("notes_screen"), "Unseen", "OnlySeenIfSaid"),
    ("Consent", consent("notes_mic"), "Counts", "OnlyWhatWasRead"),
    ("Consent", consent("notes_mic"), "Goes", "NothingOverTheLock"),
    ("Consent", consent("notes_mic"), "Over", "NobodyWaitsInVain"),
    ("Consent", consent("notes_mic"), "LastBrought", "DataComesIn"),
    ("Memory", memory(""), "Wiped", "OnlyItsBytes"),
    ("Memory", memory(""), "MayFork", "OnlyItsBytes"),
    ("Memory", memory("screen"), "Its Held", "OneAppEach"),
    ("Memory", memory("screen"), "Its", "FreeIsFree"),
    ("Memory", memory("screen"), "EndSteps", "FreeIsFree"),
    ("Memory", memory("screen"), "Hidden", "SeesScreens"),
    ("Memory", memory("mem"), "Unused", "FreeIsFree"),
    ("Memory", memory("mem"), "Last", "NothingIsLost"),
    ("Memory", memory("file"), "Copies", "FilesStay"),
    ("Memory", memory("file"), "Again", "FilesStay"),
]
# (model, constants, which code conform/ plays it against)
TABLES = [
    ("Boot", boot(PLAY, "next twin"), "boot-moto-g-play"),
    ("Boot", boot(PLAY, "mine"), "boot-moto-g-play"),
    ("Boot", boot(PURE, "next twin"), "boot-moto-g-pure"),
    ("Boot", boot(PURE, "mine"), "boot-moto-g-pure"),
    ("Vault", vault(free=5, most=7), "vault"),
    ("Packages", packages("audio2 audio3 audio5 audio9", 5), "packages"),
    ("Packages", packages("display3 display4", 5), "packages"),
    ("Consent", consent("notes_mic notes_screen", installs=1), "consent"),
    ("Consent", consent("notes_mic notes_camera notes_screen", locks=False), "consent"),
    ("Memory", memory("file"), "memory"),
    ("Memory", memory("mem", 3), "memory"),
    ("Memory", memory("screen", 3), "memory"),
]
# (model, constants, what takes the place of what, code): tables that are wrong, which conform/ must notice.
WRONG = [
    ("Boot", boot(PLAY, "factory", 3), "Waits", "boot-moto-g-play"),
    ("Boot", boot(PURE, "mine", 3), "Judged", "boot-moto-g-pure"),
    ("Vault", vault(), "DoSetUsb", "vault"),
    ("Packages", packages("audio3", 5), "Busy", "packages"),
    ("Consent", consent("notes_mic"), "Counts", "consent"),
    ("Memory", memory("mem"), "Last", "memory"),
]
# What conform/supervisor.c takes out of the supervisor, as it is.
SUPERVISOR = {
    "TYPES": ["enum {\n  BASE =", "enum {\n  LAUNCHER =", "struct package {", "struct archive {", "enum { FIRST_WORKER =", "enum { SENTINEL =",
              "enum { PROCMGR =", "enum { NET =", "enum { BT =", "enum { FILES =", "enum { FINGERPRINT =", "enum { GPU =", "enum { OPEN_WINDOW =",
              "enum { SIGNATURE =", "enum { CATALOG_LIMIT = 0x1f0000", "#define ABI_ARCH"],
    "CODE": ["unsigned crc32(", "static unsigned package_version(", "static unsigned code_bytes(", "static unsigned code_padding(",
             "static unsigned blank_pages(", "static unsigned image_bytes(", "static bool own_stack(", "static unsigned package_window(",
             "static bool valid_package(", "static bool parse(", "static bool valid_inbox(", "static bool update_catalog("],
}


def java():
    """A Java that runs, or None. (The one in macOS's /usr/bin only says where to get one.)"""
    home = os.environ.get("JAVA_HOME")
    for java in (home and f"{home}/bin/java", shutil.which("java"), "/opt/homebrew/opt/openjdk/bin/java"):
        if java and Path(java).exists() and subprocess.run([java, "-version"], capture_output=True).returncode == 0:
            return java
    return None


def checker():
    """The pinned checker, downloaded once."""
    name, url, digest = CHECKER
    jar = ROOT / "build/sel4/downloads" / name
    if not jar.exists():
        jar.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=jar.parent) as tmp:
            subprocess.run(["curl", "-fLsS", "--retry", "2", url, "-o", f"{tmp}/jar"], check=True, capture_output=True, text=True)
            Path(tmp, "jar").replace(jar)
    if hashlib.sha256(jar.read_bytes()).hexdigest() != digest:
        jar.unlink()
        raise SystemExit(f"{url} is not the pinned file (SHA-256 {digest})")
    return jar


def spec(model):
    return (HERE / f"{model}.tla").read_text()


def promises(model):
    """What the model's "The promises" section defines."""
    section = spec(model).split("\\* The promises\n")[1].split("\n-----")[0]
    return re.findall(r"^(\w+) ==", section, re.M)


def variants(model):
    """The operators at its end that are broken on purpose, by the one each stands in for."""
    names = re.findall(r"^(\w+_\w+)(?:\(.*?\))? +==", spec(model).split("Broken on purpose")[1], re.M)
    return {name: name.split("_")[0] for name in names}


def stands_in(model, wanted):
    """"A B_x" as {operator: its broken form}; A alone when it has only one."""
    known = variants(model)
    found = {}
    for word in wanted.split():
        [name] = [n for n in known if word in (n, known[n])]
        found[known[name]] = name
    return found


def run(java, jar, model, constants, wanted=None, broken=(), table=False, short=False):
    """One run of the checker: (the promise that broke or None, distinct states, its output)."""
    # A short run ends before Java's second compiler has paid for itself.
    how = ["-XX:+UseSerialGC", "-XX:TieredStopAtLevel=1"] if short else ["-XX:+UseParallelGC", "-XX:ParallelGCThreads=2"]
    module = f"{model}Table" if table else model
    config = ["SPECIFICATION TSpec", "VIEW Same", "INVARIANT Emit"] if table else [
        "SPECIFICATION Spec", "VIEW Apart", *(f"INVARIANT {p}" for p in (wanted.split() if wanted else promises(model)))]
    config += [f"CONSTANT {k} = {v}" for k, v in constants.items()]
    config += [f"CONSTANT {k} <- {v}" for k, v in dict(broken).items()]
    with tempfile.TemporaryDirectory(prefix="tla-") as tmp:
        for path in HERE.glob("*.tla"):
            shutil.copy(path, tmp)
        Path(tmp, f"{module}.cfg").write_text("\n".join(config) + "\n")
        done = subprocess.run(
            [java, *how, "-Xmx2g", f"-Djava.io.tmpdir={tmp}", "-cp", str(jar), "tlc2.TLC",
             "-workers", "1" if table or short else "2", "-nowarning", "-deadlock", "-difftrace", module],
            cwd=tmp, capture_output=True, text=True)
    out = done.stdout + done.stderr
    states = re.findall(r"^\d+ states generated, (\d+) distinct states found, 0 states left", out, re.M)
    objection = re.search(r"^Error: Invariant (\w+) is violated", out, re.M)
    if objection:
        return objection[1], None, out
    if done.returncode != 0 or "No error has been found" not in out or not states:
        return "the checker failed", None, out
    return None, int(states[-1]), out


def item(source, start):
    """The one item of a C file that begins so, to its closing brace and the end of that line."""
    [at] = [m.start() for m in re.finditer("^" + re.escape(start), source, re.M)]
    if start.startswith("#"):
        return source[at:source.index("\n", at) + 1]
    depth, end = 0, source.index("{", at)
    while True:
        depth += {"{": 1, "}": -1}.get(source[end], 0)
        end += 1
        if depth == 0:
            return source[at:source.index("\n", end) + 1]


def harness():
    """conform/, built from the shipped sources."""
    source = (ROOT / "system/supervisor/supervisor.c").read_text()
    parts = {name: "".join(item(source, start) for start in items) for name, items in SUPERVISOR.items()}
    glue = HERE / "conform/supervisor.c"
    # Its name says what is in it, so that the compile cache does not take an old one for it.
    stem = OUT / ("supervisor-" + hashlib.sha256("".join([glue.read_text(), *parts.values()]).encode()).hexdigest()[:16])
    if not stem.with_suffix(".o").exists():
        for name, text in parts.items():
            Path(f"{stem}-{name}.h").write_text(text)
        defines = [f'-D{name}="{stem}-{name}.h"' for name in parts]
        subprocess.run(["cc", "-std=gnu11", "-O2", "-Wall", "-Werror", "-Wno-unused-function", "-DVIOLET_QEMU", *defines, "-c", glue, "-o", f"{stem}.tmp.o"],
                       check=True)
        Path(f"{stem}.tmp.o").replace(stem.with_suffix(".o"))
    rustc = run_unit_tests.resolve_rustc(os.environ.get("HOST_RUSTC"))
    out = OUT / "conform"
    subprocess.run([sys.executable, ROOT / "tools/run_unit_tests.py", "--cas-rustc", out, "--", "--edition=2021", "-O", "--crate-name", "conform",
                    "-C", f"link-arg={stem.with_suffix('.o')}", HERE / "conform/main.rs"], check=True, cwd=ROOT,
                   env={**os.environ, "HOST_RUSTC": str(rustc), "VIOLET_PACKAGE_KEYS_RS": str(HERE / "conform/keys.rs")})
    return out


def show(model, constants, broken=""):
    return " ".join([model, *(f"{k}={v}" for k, v in constants.items()), *(["without", broken] if broken else [])])


class Models(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        only = [name for name in ONLY if name]
        cls.java = java()
        missing = None if cls.java else "no Java (11 or later) to run the TLA+ checker"
        try:
            cls.jar = checker() if cls.java else None
        except (OSError, subprocess.CalledProcessError) as error:
            missing = f"the TLA+ checker is not here and cannot be downloaded ({getattr(error, 'stderr', None) or error})"
        if missing and os.environ.get("GITHUB_ACTIONS"):
            raise AssertionError(f"{missing}: CI has both, and must not leave this out")
        if missing:
            raise unittest.SkipTest(missing)
        OUT.mkdir(parents=True, exist_ok=True)
        mine = [[r for r in runs if not only or r[0] in only] for runs in (HOLDS + (MORE if "--all" in sys.argv else []), BROKEN, TABLES, WRONG)]
        # A run takes two cores for some seconds; other tests run beside this one.
        with ThreadPoolExecutor(max(2, (os.cpu_count() or 4) // 3)) as pool:
            built = pool.submit(harness)
            cls.tables = [(r, pool.submit(cls.play, built, *r)) for r in mine[2]]
            cls.wrong = [(r, pool.submit(cls.play, built, r[0], r[1], r[3], stands_in(r[0], r[2]))) for r in mine[3]]
            cls.holds = [(r, pool.submit(cls.timed, *r)) for r in mine[0]]
            cls.broken = [(r, pool.submit(cls.timed, r[0], r[1], r[3], stands_in(r[0], r[2]), short=True)) for r in mine[1]]
        built.result()

    @classmethod
    def timed(cls, *args, **more):
        began = time.monotonic()
        return (*run(cls.java, cls.jar, *args, **more), time.monotonic() - began)

    @classmethod
    def play(cls, built, model, constants, code, broken=()):
        """Print the model's table and have the shipped code play it."""
        objection, states, out, seconds = cls.timed(model, constants, broken=broken, table=True)
        if objection:
            return objection, out, seconds
        with tempfile.NamedTemporaryFile("w", dir=OUT, suffix=".table") as table:
            table.write(out)
            table.flush()
            built.exception()
            done = subprocess.run([OUT / "conform", code, table.name], capture_output=True, text=True)
        return (None if done.returncode == 0 else "the shipped code differs"), done.stdout + done.stderr, seconds

    def test_every_promise_holds_in_every_state(self):
        for (model, constants, *some), result in self.holds:
            objection, states, out, seconds = result.result()
            with self.subTest(show(model, constants)):
                self.assertIsNone(objection, out[-6000:])
                held = len(some[0].split() if some else promises(model))
                print(f"{show(model, constants)}: {held} promises hold in {states:,} states ({seconds:.1f} s)")

    def test_no_promise_holds_without_its_protection(self):
        for (model, constants, broken, promise), result in self.broken:
            objection, _, out, seconds = result.result()
            with self.subTest(show(model, constants, broken)):
                self.assertEqual(objection, promise, out[-6000:])
                print(f"{show(model, constants, broken)}: breaks {promise} ({seconds:.1f} s)")

    def test_every_broken_form_is_used_and_every_promise_can_break(self):
        for model in {r[0] for r, _ in self.broken}:
            used = {name for r, _ in self.broken if r[0] == model for name in stands_in(model, r[2]).values()}
            self.assertEqual(set(variants(model)), used, model)
            self.assertEqual(set(promises(model)), {r[3] for r, _ in self.broken if r[0] == model}, model)

    def test_the_shipped_code_does_what_the_model_says(self):
        for (model, constants, code), result in self.tables:
            objection, out, seconds = result.result()
            with self.subTest(show(model, constants)):
                self.assertIsNone(objection, out[-6000:])
                print(f"{show(model, constants)}: {out.strip()} ({seconds:.1f} s for the table)")

    def test_the_comparison_notices_a_wrong_model(self):
        for (model, constants, broken, code), result in self.wrong:
            objection, out, _ = result.result()
            with self.subTest(show(model, constants, broken)):
                self.assertEqual(objection, "the shipped code differs", out[-6000:])


ONLY = [a for a in sys.argv[1:] if (HERE / f"{a}.tla").exists()]
if __name__ == "__main__":
    unittest.main(argv=[a for a in sys.argv if a not in ONLY and a != "--all"])
