#!/usr/bin/env python3
"""Source checks for the Open Runtime's fault containment and the process
manager's frame rules (`make test-unit`; under a second, reads files only).

The behaviour is tested where it can run on the host: runtime/open/tests/
tcb_host.rs and memprot_host.rs, and the supervisor's part (when it starts the
runtime again, and where) in system/supervisor/test_supervisor.py. What
those cannot see is that the pieces stay joined across files that are built
only for the target: this pins those joins, so a later edit that undoes one
fails here instead of on a phone.
"""
import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
failures = []


def check(ok, what):
    if not ok:
        failures.append(what)


def before(text, first, second):
    """Both are there, `first` first."""
    return first in text and second in text and text.index(first) < text.index(second)


def source(path):
    return (REPO / path).read_text()


def code(text):
    """Rust source without its tests, comments or string contents."""
    text = text.split("#[cfg(test)]\nmod tests")[0]
    text = re.sub(r"//[^\n]*", "", text)
    return re.sub(r'"(?:[^"\\]|\\.)*"', '""', text)


def body(text, start):
    """The text of the item that begins at `start`, to its closing brace ("" if it is gone)."""
    if start not in text:
        check(False, f"not found: {start.strip()}")
        return ""
    at = text.index(start)
    depth, i = 0, text.index("{", at)
    while True:
        depth += {"{": 1, "}": -1}.get(text[i], 0)
        i += 1
        if depth == 0:
            return text[at:i]


# 1. The code that decides what survives a fault, and the frame ledger, cannot
#    themselves panic: no unwrap, expect, assertion or indexing that can fail.
for path in ["runtime/open/contain.rs"]:
    text = re.sub(r"#\[[^\]]*\]", "", code(source(path)))  # attributes are not indexing
    for bad in [".unwrap()", ".expect(", "panic!", "assert!", "assert_eq!", "unreachable!", "todo!", "unimplemented!", "["]:
        check(bad not in text, f"{path}: `{bad}` in code that runs while recovering from a fault")
frames = code(source("system/procmgr/frames.rs"))
for bad in [".unwrap()", ".expect(", "panic!", "assert!", "assert_eq!", "unreachable!", "todo!", "unimplemented!"]:
    check(bad not in frames, f"system/procmgr/frames.rs: `{bad}`")

# 2. The runtime asks which start this is before it touches anything else,
#    and puts itself where a warm start will find it.
mod = source("runtime/open/mod.rs")
run = body(mod, "pub fn run() -> ! {")
# The runtime is made in boot(), a function of its own (so the copy built on
# the stack does not stay under the event loop), which run() calls only after
# it has asked which start this is.
boot = body(mod, "fn boot() -> &'static mut Runtime {")
check(before(run, "contain::STATE.enter()", "boot()"), "mod.rs run(): contain::STATE.enter() must come before boot()")
for made in ["Log::init()", "heap::HEAP.add", "Runtime::new()"]:
    check(made in boot and made not in run, f"mod.rs: {made} belongs in boot(), after run() has entered")
check("#[inline(never)]\nfn boot()" in mod, "mod.rs boot(): never inlined into run(), whose frame stays for good")
check("contain::Entry::Boot => halt()" in run, "mod.rs run(): a fault during boot must stay down, suspended")
halt = body(mod, "fn halt() -> ! {")
check("sys::tcb_suspend(sys::SLOT_AUTHORITY)" in halt, "mod.rs halt(): suspends the runtime's own thread (not a yield spin)")
check(boot.rstrip().endswith("Box::leak(alloc::boxed::Box::new(rt))\n}"), "mod.rs boot(): the runtime is leaked onto the heap")
check(run.count("contain::STATE.settle(") == 1 and before(run, "boot()", "contain::STATE.settle("),
      "mod.rs run(): the runtime is leaked onto the heap, then settled")
check(run.rstrip().endswith("rt.run()\n}"), "mod.rs run(): ends in the event loop")

# 3. Work for an app is marked, and the mark is cleared after every fault handled.
handler = body(mod, "    fn handle_fault(&mut self")
check(before(handler, "contain::STATE.serve(index)", "match r.label"),
      "mod.rs handle_fault: serve(index) before the fault is handled")
calls = [m.end() for m in re.finditer(r"self\.handle_fault\(r\);", mod)]
check(len(calls) >= 2, "mod.rs: handle_fault call sites not found")
for at in calls:
    check(mod[at:at + 80].lstrip().startswith("contain::STATE.done();"), "mod.rs: contain::STATE.done() must follow every handle_fault(r)")
recover = body(mod, "    fn recover(&mut self")
check("contain::recover(self, served)" in recover, "mod.rs recover(): runs the shipped contain::recover (what tcb_host.rs tests)")
nothing = recover[recover.index("contain::Verdict::Nothing"):] if "contain::Verdict::Nothing" in recover else ""
check("halt()" in nothing, "mod.rs recover(): a fault outside any app's call stops the runtime")
check("self.k.replies" in recover, "mod.rs recover(): an empty MCS Reply slot is refilled from the reserved Reply untyped")
host = body(mod, "impl contain::Host for Runtime {")
check("self.reap(i)" in host and "memory::drop_slot(" in host and "Runtime::start_home(self, false)" in host,
      "mod.rs contain::Host: close reaps, revoke has the process manager drop the slot, and only Home is restarted (not the agent)")

# 4. Frames are named in one place. Only the process manager turns a pool page
#    into an app mapping, only after the ledger agreed, and only the runtime's
#    boot says which pages are the apps'.
open_dir = REPO / "runtime/open"
procmgr = source("system/procmgr/procmgr.rs")
for f in sorted(open_dir.glob("*.rs")):
    text = code(f.read_text())
    if f.name not in ("pool.rs", "sys.rs"):
        check(not re.search(r"\bpage_map\(", text), f"runtime/open/{f.name}: maps a page itself (only procmgr.rs and the pool may)")
    if f.name != "pool.rs":
        check(not re.search(r"\bpool\.cap\(", text), f"runtime/open/{f.name}: names a pool page capability (only procmgr.rs may)")
pm = code(procmgr)
check(len(re.findall(r"\bpool\.cap\(", pm)) == 2 and "pool.cap(" in body(procmgr, "    fn map_claimed(")
      and "pool.cap(" in body(procmgr, "    pub fn map_shared("),
      "procmgr.rs: pool page capabilities are copied in map_claimed and (shared objects' pages) map_shared only")
shared = body(procmgr, "    pub fn map_shared(")
check(before(shared, "ledger().map_shared(index)", "pool.cap(index)"), "procmgr.rs map_shared: the ledger takes only a shared object's page, first")
check(len(re.findall(r"\bmap_claimed\(", pm)) == 2, "procmgr.rs: map_claimed is called from map only")
mapper = body(procmgr, "    pub fn map(&mut self")
check(before(mapper, "ledger().claim(self.pd, index)", "self.map_claimed("), "procmgr.rs map: the ledger is asked first")
check("va >= self.layout.user_top" in mapper and "ledger().release(self.pd, index)" in mapper, "procmgr.rs map: app addresses only; a failed mapping lets the page go")
check("ledger().release(self.pd, page.pool)" in body(procmgr, "    fn unmap_page("), "procmgr.rs unmap_page: releases the page in the ledger")
check(len(re.findall(r"\bpool\.give_back\(", pm)) == 2 and "pool.give_back(" in body(procmgr, "fn give(pool")
      and before(body(procmgr, "fn give_shared(pool"), "ledger().unmap_shared(index)", "pool.give_back("),
      "procmgr.rs: pages go back to the pool only through give(), which keeps a held page out, and give_shared(), after a shared page's last mapping")
check(len(re.findall(r"\bpool\.take\(", pm)) == 1 and "pool.take(" in body(procmgr, "fn fresh(pool"),
      "procmgr.rs: pages come from the pool only through fresh(), which passes over a held page before any write")
check("frames::Frames::new(0, 0)" in body(procmgr, "#[cfg(not(test))]\npub fn ledger()"), "procmgr.rs: the runtime's ledger starts closed")
# The ledger is the process manager's (system/procmgr): its range is set once,
# when the Open Runtime says boot is over (SEAL), and after that no IMAGE.
pm = source("system/procmgr/process.rs")
check(len(re.findall(r"ledger\(\)\.limit\(", code(pm))) == 1 and "(SEAL, Some(s)) =>" in pm and "!sealed && image_va == 0" in pm,
      "system/procmgr/process.rs: the apps' page range is set once, at SEAL, and no image is taken after it")
check(len(re.findall(r"memory::seal\(\)", code(mod))) == 1 and "memory::seal()" in body(mod, "    fn new() -> Result<Runtime, i32> {"),
      "mod.rs: boot is sealed once, at boot")
for f in sorted(open_dir.glob("*.rs")):
    check("ledger().limit(" not in code(f.read_text()), f"runtime/open/{f.name}: changes which pages apps may map")

# 5. The CPU load meters' pages: where the supervisor's thread on core n writes is where Power
#    reads it.
meter = source("targets/moto-g-pure/load_meter.rs")
sensors = source("targets/moto-g-pure/sensors.rs")
check("place(PAGE_VA + 0xf00 + 0x20 * core as u64)" in meter and "pub const METER_OFFSET: usize = 0xf00;" in sensors
      and "pub const METER_STRIDE: usize = 0x20;" in sensors,
      "load_meter.rs and sensors.rs: core n's meter at 0xf00 + 0x20 n in Power's status page")
fields = re.findall(r"^    (\w+): (\w+),$", body(meter, "struct Counters {"), re.M)
check(fields == [("sequence", "u32"), ("runs", "u32"), ("window", "u64"), ("busy", "u64")],
      "load_meter.rs: the page is sequence, runs, window, busy (sensors.rs meter_read)")

if failures:
    print("\n".join("FAIL " + f for f in failures))
    sys.exit(1)
print("open containment, frame rules and load meters: source checks ok")
