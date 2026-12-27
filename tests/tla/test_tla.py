#!/usr/bin/env python3
"""The protocols that keep the phone safe, as TLA+ models (README.md). For each of them:

- the checker goes through every state of the model, and every promise holds in all of them;
- with any one protection taken out it objects, so a promise that holds is no accident;
- the shipped Rust does in each of these states what the model says (conform/).

Phone.tla puts them together, on the wiring that the supervisor's source gives the phone's parts
(wiring.py): what is lost if one of them is in evil hands. README.md has its answer as a table.

Needs Java 11 or later and, the first time, the network for the checker (TLC, pinned below).
What the checker said is kept in build/tests/tla/said by what it was asked (the model's text, the
constants), so only a model that changed is checked again; the shipped code is run every time.
Models named on the command line run alone, and --all takes the larger ones too (minutes):
python3 tests/tla/test_tla.py --all Boot
"""
from concurrent.futures import ThreadPoolExecutor
import gzip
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
SAID = OUT / "said"
sys.path.insert(0, str(ROOT / "tools"))
import run_unit_tests  # noqa: E402  (its compile cache, and which rustc)
import wiring  # noqa: E402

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


def calls(has, threads=2):
    return {"Has": names(has), "Threads": threads}


def window(has, most=3):
    return {"Has": names(has), "Most": most}


def phone(taken="", cellular=False, fingers=False):
    return {"Taken": names(taken), "Cellular": str(cellular).upper(), "Fingers": str(fingers).upper()}


WIRED = wiring.wiring()
PARTS = WIRED[0]
# Whoever has one of the first has everything; who has all of the second has nothing.
KEEPERS = "DISPLAY GPU STORAGE TOUCH"
IDLE = "FINGERPRINT LAUNCHER PACKAGES POWER WATCH WIFI WORKER_DISPLAY WORKER_PACKAGES WORKER_POWER WORKER_STORAGE WORKER_TOUCH"

PLAY, PURE = True, False
# (model, constants): every promise, or those named after them, holds in every state.
HOLDS = [
    ("Boot", boot(PLAY, "next", 3)),
    ("Boot", boot(PLAY, "mine", 2)),
    ("Boot", boot(PLAY, "broken", 3)),
    ("Boot", boot(PURE, "mine", 3)),
    ("Boot", boot(PURE, "next twin", 3)),
    ("Boot", boot(PURE, "broken", 3)),
    ("Vault", vault()),
    ("Packages", packages("audio2 audio3")),
    ("Packages", packages("audio3 audio5")),
    ("Packages", packages("display3 display4 audio9", 1)),
    ("Packages", packages("", 1, raw_disk=True), "OnlySigned NotBelowFactory AlwaysRuns"),
    ("Consent", consent("notes_mic notes_screen")),
    ("Consent", consent("notes_mic", installs=1)),
    ("Memory", memory("file")),
    ("Memory", memory("mem")),
    ("Memory", memory("screen")),
    ("Calls", calls("failures")),
    ("Calls", calls("pages")),
    ("Calls", calls("own")),
    ("Window", window("")),
    ("Window", window("lies faults")),
    ("Phone", phone()),
    ("Phone", phone(IDLE)),
    # All but four of the phone's parts at once, and every app.
    ("Phone", phone(" ".join(sorted(PARTS - set(KEEPERS.split())))), "PasscodeStays LockHolds OffMeansOff OnlyYourSystem"),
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
    ("Packages", packages("audio2 audio3 audio5")),
    ("Packages", packages("audio3 audio4 audio5", 5)),
    ("Packages", packages("", raw_disk=True), "OnlySigned NotBelowFactory AlwaysRuns"),
    ("Packages", packages("display3 display4 audio3", 2)),
    ("Consent", consent("notes_mic notes_screen", installs=1)),
    ("Consent", consent("notes_mic notes_camera", installs=1)),
    ("Consent", consent("notes_mic notes_camera notes_screen music_mic", locks=False)),
    ("Memory", memory("file", 3)),
    ("Memory", memory("mem screen", 3)),
    ("Memory", memory("file mem screen")),
    ("Calls", calls("own failures")),
    ("Calls", calls("own pages")),
    ("Calls", calls("pages failures")),
    ("Calls", calls("pages failures", 3)),
    ("Window", window("lies faults", 6)),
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
    ("Calls", calls(""), "Badge", "RightProgram"),
    ("Calls", calls(""), "Dropped", "EndedIsOver"),
    ("Calls", calls("failures"), "Sweeps", "EndedIsOver"),
    ("Calls", calls("failures"), "Closes_never", "NobodyWaitsInVain"),
    ("Calls", calls("failures"), "Closes_onlyTheCaller", "EveryProgramRuns"),
    ("Calls", calls("failures"), "Done", "OthersUnharmed"),
    ("Calls", calls("own"), "Forged", "NothingIsLost"),
    ("Calls", calls("pages"), "Fits", "RightAnswer"),
    ("Window", window("lies"), "Takes", "OnlyAsked"),
    ("Window", window("lies"), "Asking", "OnlyAsked"),
    ("Window", window("lies"), "Marks", "NotTwice"),
    ("Window", window("lies"), "TakesBack", "FailedIsFailed"),
    ("Window", window("lies"), "GoesBy", "OwnAnswer"),
    ("Window", window("lies"), "Serving", "OwnAnswer"),
    ("Window", window("lies faults"), "Again", "OneAtATime"),
    ("Window", window("lies"), "HandOver", "SeesTheLatest"),
    ("Window", window("lies"), "Look", "SeesTheLatest"),
    ("Window", window("lies"), "Take", "SeesTheLatest"),
    ("Window", window(""), "Hears", "Served"),
    ("Phone", phone(), "PadStaysInside", "PasscodeStays"),
    ("Phone", phone("RUNTIME"), "FingerOnItsScreen", "PasscodeStays"),
    ("Phone", phone("RUNTIME"), "RuntimeOnlyRings", "FilesApart"),
    ("Phone", phone(), "TriesRunOut", "LockHolds"),
    ("Phone", phone(), "DataNeedPasscode", "OffMeansOff"),
    ("Phone", phone(), "PowersAreAsked", "NobodyListens"),
    ("Phone", phone(), "ReadFirst", "NobodyListens"),
    ("Phone", phone(), "NotOverTheLock", "NobodyListens"),
    ("Phone", phone(), "ScreensAreAsked", "ScreensApart"),
    ("Phone", phone(), "CableIsOff", "ScreensApart"),
    ("Phone", phone(), "OwnFilesOnly", "FilesApart"),
    ("Phone", phone(), "OwnMemoryOnly", "FilesApart"),
    ("Phone", phone(), "SystemsAreJudged", "OnlyYourSystem"),
    ("Phone", phone(), "ServicesAreJudged", "OnlyYourSystem"),
    ("Phone", phone(), "ChipIsTheSystems", "OnlyYourSystem"),
    # Two that are known (README.md): mobile data's mover, and a lock that opens to a finger.
    ("Phone", phone("RADIO", cellular=True), "", "OnlyYourSystem"),
    ("Phone", phone("OPEN_RT", fingers=True), "", "LockHolds"),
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
    ("Calls", calls("failures"), "calls"),
    ("Calls", calls("own"), "calls"),
    ("Calls", calls("own pages failures", 1), "calls"),
    ("Window", window("lies faults"), "window"),
]
MORE_TABLES = [
    ("Calls", calls("own failures"), "calls"),
    ("Calls", calls("pages failures"), "calls"),
]
# (model, constants, what takes the place of what, code): tables that are wrong, which conform/ must notice.
WRONG = [
    ("Boot", boot(PLAY, "factory", 3), "Waits", "boot-moto-g-play"),
    ("Boot", boot(PURE, "mine", 3), "Judged", "boot-moto-g-pure"),
    ("Vault", vault(), "DoSetUsb", "vault"),
    ("Packages", packages("audio3", 5), "Busy", "packages"),
    ("Consent", consent("notes_mic"), "Counts", "consent"),
    ("Memory", memory("mem"), "Last", "memory"),
    ("Calls", calls("failures"), "Closes_onlyTheCaller", "calls"),
    ("Window", window("lies"), "Take", "window"),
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
# What conform/calls.rs takes out of the Open Runtime, as it is: items, methods and, of two more, some lines.
RUNTIME, SYSCALL = "runtime/open/mod.rs", "runtime/open/syscall.rs"
CALLS = [
    ("#[derive(Clone)]", RUNTIME, "pub enum Wait {"),
    ("", RUNTIME, "impl Wait {"),
    ("", RUNTIME, "pub struct Thread {"),
    ("", RUNTIME, "fn badge("),
    ("", RUNTIME, "impl contain::Host for Runtime {"),
    ("", SYSCALL, "pub enum Outcome {"),
    ("impl Runtime {", RUNTIME, *(f"    {f}(" for f in ["pub fn next_thread", "pub fn spawn64", "fn release_objects", "pub fn wake", "fn handle_fault", "fn park_fault", "fn recover"])),
    ("", SYSCALL, "    fn finish(", "    fn exit_thread("),
    ("    fn page_ins(&mut self) {", RUNTIME, "        for w in memory::pagein::poll() {"),
    ("    }\n    pub fn reap(&mut self, index: usize) {", RUNTIME, "        let Some(mut app) = self.apps[index].take() else { return };",
     "        for t in &app.threads {\n            if t.alive {\n                sys::tcb_suspend(", "        self.release_objects(index, core::mem::take(&mut app.space.object_slots));"),
]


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
    return (HERE / f"{model}.tla").read_text() if model != "Wiring" else wiring.module(*WIRED)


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


def ask(java, jar, model, constants, wanted=None, broken=(), table=False, short=False, wired=None):
    """What the checker says: (the promise that broke or None, distinct states, its output, seconds or None if it had said so before).
    `wired`: another text for the module Wiring."""
    module = f"{model}Table" if table else model
    config = ["SPECIFICATION TSpec", "VIEW Same", "INVARIANT Emit"] if table else [
        "SPECIFICATION Spec", "VIEW Apart", *(f"INVARIANT {p}" for p in (wanted.split() if wanted else promises(model)))]
    config += [f"CONSTANT {k} = {v}" for k, v in constants.items()]
    config += [f"CONSTANT {k} <- {v}" for k, v in dict(broken).items()]
    # It gets to see nothing else, so its answer depends on nothing else.
    given = {f"{module}.cfg": "\n".join(config) + "\n", **{f"{m}.tla": spec(m) for m in {model, module}}}
    if "EXTENDS Wiring" in given[f"{model}.tla"]:
        given["Wiring.tla"] = wired or spec("Wiring")
    options = ["-nowarning", "-deadlock", "-difftrace"]
    before = SAID / (hashlib.sha256(repr((CHECKER, sorted(given.items()), options)).encode()).hexdigest() + ".gz")
    if before.exists():
        os.utime(before)
        out, seconds = gzip.decompress(before.read_bytes()).decode(), None
    else:
        # A short run ends before Java's second compiler has paid for itself.
        how = ["-XX:+UseSerialGC", "-XX:TieredStopAtLevel=1"] if short else ["-XX:+UseParallelGC", "-XX:ParallelGCThreads=2"]
        began = time.monotonic()
        with tempfile.TemporaryDirectory(prefix="tla-") as tmp:
            for name, text in given.items():
                Path(tmp, name).write_text(text)
            done = subprocess.run([java, *how, "-Xmx2g", f"-Djava.io.tmpdir={tmp}", "-cp", str(jar), "tlc2.TLC",
                                   "-workers", "1" if table or short else "2", *options, module], cwd=tmp, capture_output=True, text=True)
        out, seconds = done.stdout + done.stderr, time.monotonic() - began
    objection = re.search(r"^Error: Invariant (\w+) is violated", out, re.M)
    states = re.findall(r"^\d+ states generated, (\d+) distinct states found, 0 states left", out, re.M)
    if not objection and not ("No error has been found" in out and states):
        return "the checker failed", None, out, seconds
    if seconds is not None:
        with tempfile.NamedTemporaryFile(dir=SAID, delete=False) as new:
            new.write(gzip.compress(out.encode(), 1))
        Path(new.name).replace(before)
    return objection and objection[1], states and int(states[-1]), out, seconds


def item(source, start):
    """The one item of a source file that begins so, to its closing brace and the end of that line, or its one line."""
    [at] = [m.start() for m in re.finditer("^" + re.escape(start), source, re.M)]
    line = source[at:source.index("\n", at) + 1]
    if start.startswith("#") or line.endswith(";\n"):
        return line
    depth, end = 0, source.index("{", at)
    while True:
        depth += {"{": 1, "}": -1}.get(source[end], 0)
        end += 1
        if depth == 0:
            return source[at:source.index("\n", end) + 1]


def kept(name, *texts):
    """Where these texts are kept for the build: a name that says what is in it, so that no cache takes an old one for it."""
    return OUT / f"{name}-{hashlib.sha256(''.join(texts).encode()).hexdigest()[:16]}"


def harness():
    """conform/, built from the shipped sources."""
    calls = "".join("\n".join([before, *(item((ROOT / file).read_text(), start) for start in starts)]) for before, file, *starts in CALLS) + "    }\n}\n"
    runtime = kept("runtime", calls).with_suffix(".rs")
    runtime.write_text(calls)
    # Without its header, which cannot stand inside a module, and with the atomics of conform/window.rs.
    header, atomics, rest = (ROOT / "services/storage/turn.rs").read_text().partition("use core::sync::atomic::{AtomicU32, Ordering::*};\n")
    turn = kept("turn", rest).with_suffix(".rs")
    turn.write_text("use core::sync::atomic::Ordering::*;\n" + rest)
    if not atomics or re.search(r"^(?!//!)", header.rstrip("\n"), re.M) or "sync" in rest:
        raise AssertionError("turn.rs begins in a way that conform/window.rs does not know")
    source = (ROOT / "system/supervisor/supervisor.c").read_text()
    parts = {name: "".join(item(source, start) for start in items) for name, items in SUPERVISOR.items()}
    glue = HERE / "conform/supervisor.c"
    # (no stack protector, as in the supervisor: Ubuntu's compiler has it on, and Rust links without what it needs)
    flags = ["-std=gnu11", "-O2", "-Wall", "-Werror", "-Wno-unused-function", "-fno-stack-protector", "-DVIOLET_QEMU"]
    stem = kept("supervisor", *flags, glue.read_text(), *parts.values())
    if not stem.with_suffix(".o").exists():
        for name, text in parts.items():
            Path(f"{stem}-{name}.h").write_text(text)
        defines = [f'-D{name}="{stem}-{name}.h"' for name in parts]
        subprocess.run(["cc", *flags, *defines, "-c", glue, "-o", f"{stem}.tmp.o"], check=True)
        Path(f"{stem}.tmp.o").replace(stem.with_suffix(".o"))
    rustc = run_unit_tests.resolve_rustc(os.environ.get("HOST_RUSTC"))
    out = OUT / "conform"
    subprocess.run([sys.executable, ROOT / "tools/run_unit_tests.py", "--cas-rustc", out, "--", "--edition=2021", "-O", "--crate-name", "conform",
                    "-C", f"link-arg={stem.with_suffix('.o')}", HERE / "conform/main.rs"], check=True, cwd=ROOT,
                   env={**os.environ, "HOST_RUSTC": str(rustc), "VIOLET_PACKAGE_KEYS_RS": str(HERE / "conform/keys.rs"), "VIOLET_CALLS_RS": str(runtime), "VIOLET_TURN_RS": str(turn)})
    return out


def before_december():
    """The wiring as it was until December 2026: Runtime's touch worker called Touch itself, and heard the passcode being typed."""
    now, then = "procs[lane == TOUCH ? DISPLAY : lane].ep", "procs[lane].ep"
    before, source, after = (ROOT / "system/supervisor/supervisor.c").read_text().partition(now)
    with tempfile.TemporaryDirectory() as tmp:
        Path(tmp, "supervisor.c").write_text(before + (source and then) + after)
        return wiring.module(*wiring.wiring(Path(tmp, "supervisor.c")))


def show(model, constants, broken=""):
    return " ".join([model, *(f"{k}={v}" for k, v in constants.items()), *(["without", broken] if broken else [])])


LOSSES = "passcode lock cold files screens typing microphone camera location network system".split()


def costs(out):
    """README.md's table, from what PhoneTable printed."""
    lost = {part: set() for part in PARTS - {"OPEN_APP"}}
    for part, what in re.findall(r'^"<<\\"(\w+)\\", \\"(\w+)\\">>"$', out, re.M):
        lost[part].add(what)
    rows = {}
    for part in sorted(lost):
        rows.setdefault(tuple(x for x in LOSSES if x in lost[part]), []).append(f"`{part}`")
    return ["| In evil hands | What that costs |", "|:--|:--|"] + [
        f"| {' '.join(rows[what])} | {'everything' if len(what) == len(LOSSES) else ', '.join(what) or 'nothing'} |"
        for what in sorted(rows, key=lambda what: (-len(what), rows[what]))]


def took(seconds):
    return "known" if seconds is None else f"{seconds:.1f} s"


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
        SAID.mkdir(parents=True, exist_ok=True)
        more = "--all" in sys.argv
        mine = [[r for r in runs if not only or r[0] in only] for runs in (HOLDS + MORE * more, BROKEN, TABLES + MORE_TABLES * more, WRONG)]
        # A run takes two cores for some seconds; other tests run beside this one.
        with ThreadPoolExecutor(max(2, (os.cpu_count() or 4) // 3)) as pool:
            built = pool.submit(harness)
            cls.tables = [(r, pool.submit(cls.play, built, *r)) for r in mine[2]]
            cls.wrong = [(r, pool.submit(cls.play, built, r[0], r[1], r[3], stands_in(r[0], r[2]))) for r in mine[3]]
            cls.holds = [(r, pool.submit(ask, cls.java, cls.jar, *r)) for r in mine[0]]
            cls.broken = [(r, pool.submit(ask, cls.java, cls.jar, r[0], r[1], r[3], stands_in(r[0], r[2]), short=True)) for r in mine[1]]
            cls.costs = cls.unknown = None
            if not only or "Phone" in only:
                cls.costs = pool.submit(ask, cls.java, cls.jar, "Phone", phone(), table=True)
                cls.unknown = pool.submit(ask, cls.java, cls.jar, "Phone", phone(), short=True, wired=before_december())
        built.result()
        for old in SAID.iterdir():
            if time.time() - old.stat().st_mtime > 30 * 86400:   # (used ones were touched)
                old.unlink(missing_ok=True)

    @classmethod
    def play(cls, built, model, constants, code, broken=()):
        """Print the model's table and have the shipped code play it."""
        objection, _, out, seconds = ask(cls.java, cls.jar, model, constants, broken=broken, table=True)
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
                print(f"{show(model, constants)}: {held} promises hold in {states:,} states ({took(seconds)})")

    def test_no_promise_holds_without_its_protection(self):
        for (model, constants, broken, promise), result in self.broken:
            objection, _, out, seconds = result.result()
            with self.subTest(show(model, constants, broken)):
                self.assertEqual(objection, promise, out[-6000:])
                print(f"{show(model, constants, broken)}: breaks {promise} ({took(seconds)})")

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
                print(f"{show(model, constants)}: {out.strip()} ({took(seconds)})")

    def test_the_comparison_notices_a_wrong_model(self):
        for (model, constants, broken, code), result in self.wrong:
            objection, out, _ = result.result()
            with self.subTest(show(model, constants, broken)):
                self.assertEqual(objection, "the shipped code differs", out[-6000:])

    def test_what_each_part_costs_is_what_the_readme_says(self):
        if not self.costs:
            self.skipTest("not one of the models asked for")
        objection, states, out, seconds = self.costs.result()
        self.assertIsNone(objection, out[-6000:])
        table = "\n".join(costs(out))
        self.assertIn(f"\n\n{table}\n\n", (HERE / "README.md").read_text(), f"README.md should say:\n{table}\n")
        print(f"Phone: what each of {len(PARTS) - 1} parts costs, in {states:,} states ({took(seconds)})")

    def test_a_channel_nobody_has_looked_at_stops_the_checker(self):
        if not self.unknown:
            self.skipTest("not one of the models asked for")
        objection, _, out, _ = self.unknown.result()
        self.assertEqual(objection, "the checker failed")
        self.assertRegex(out, r'"new here:",\s+\{[^}]*"TOUCH_for_WORKER_TOUCH"')

    def test_the_whole_phone_names_what_it_rests_on(self):
        """Phone.tla uses or sets aside every promise of the other models, and the tests it names are there."""
        text = spec("Phone")
        for model in sorted({r[0] for r in HOLDS} - {"Phone"}):
            named = " ".join(re.findall(rf"^\\\* {model}: (.*)$", text, re.M)).split()
            self.assertEqual(sorted(named), sorted(promises(model)), model)
        tests = re.findall(r"^\\\* (\S+\.rs) (\w+)$", text, re.M)
        self.assertGreaterEqual(len(tests), 6)
        for file, name in tests:
            self.assertRegex((ROOT / file).read_text(), rf"#\[test\]\s+fn {name}\(", file)


ONLY = [a for a in sys.argv[1:] if (HERE / f"{a}.tla").exists()]
if __name__ == "__main__":
    unittest.main(argv=[a for a in sys.argv if a not in ONLY and a != "--all"])
