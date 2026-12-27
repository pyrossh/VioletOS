# `tools/cap_verify` — seL4 Capability-Graph & Authority-Confinement Verifier (Moto G Play 2024 / `fogona`)

It answers one question about the Moto G Play 2024 (`fogona`, eight cores): with the capabilities the supervisor hands out, who can reach what, directly or through others? It needs Python and `rustc`, and nothing else.

## How It Works

The graph comes from the shipped supervisor, not from a model of it. [system/supervisor/build.py](../../system/supervisor/build.py) `record` compiles `supervisor.rs` with [this board's part](../../targets/moto-g-play-2024/supervisor.rs) for the host and runs it, over a kernel that makes nothing and notes what it is asked for ([record.rs](../../system/supervisor/tests/record.rs)): every object, capability, mapping, priority and core. [extract.py](extract.py) turns that record into a graph:

1. A node for each process with its CSpace, VSpace and thread, a node for each object, and an edge for each way a process has to an object, with its rights and badge. Pages that the same processes map alike, one after the other, are one object.
2. A name for each object from its place: the physical address the board has it at (`PLACES`), or the address [layout.rs](../../system/supervisor/layout.rs) gives it in a process.
3. The `OPEN_APP` processes that `PROCMGR` makes while the phone runs: pages from the untypeds it was given for them, kernel objects from its kernel memory, and a badged `Write|GrantReply` copy of `fault_ep`.

A profile (`full`, `governor`, `daily`, `minimal`) is a set of the image's build options.

## Formal Authority Propagation (`verify.py`)

`compute_authority_closure()` computes the **exact least fixpoint** over `(subject, authority, object)` under standard seL4 access-control propagation rules (capDL / `l4v/proof/access-control/Access.thy` Take-Grant semantics) with shortest derivation witnesses:

- **P1a (`IPC-Grant-Send`) & P1b (`IPC-Grant-CallReply`):** `Write + Grant` on an Endpoint to a `Read` holder transfers capabilities in both directions (on seL4 non-MCS, `Call` with `Grant` mints a `Grant`-bearing Reply cap). `GrantReply` *without* `Grant` transfers only data, never capabilities.
- **P2a (`CNode-Take`) & P2b (`CNode-Insert`):** `Read`/`Control` on another component's CNode reads its caps; `Write`/`Control` inserts caps.
- **P3 (`TCB-Control`):** `Control` on another component's TCB inherits its authorities.
- **P4 (`VSpace-Control`, conservative):** `Write`/`Control` on another component's VSpace conservatively models execution-integrity influence (e.g., `PROCMGR`'s `PM_SLOT_FILES_PD`).
- **P5 (`Untyped-Overlap`):** `Retype` on an Untyped whose physical range overlaps any physical object grants `Read`/`Write` on that object.

## What Is Proved

| Theorem | Property | Current Result (`fogona-full`) |
| :--- | :--- | :--- |
| **A** | **Exclusive hardware MMIO ownership:** every page of device registers has at most one non-supervisor owner (with audited RO-only sharing of MDSS `INTF_1` `0x05e6b000`). | **PASS** (74 regions of registers checked) |
| **B** | **Scanout integrity (both framebuffers):** only `DISPLAY` and `SUPERVISOR` have `Write` authority to `0x5c000000..0x5c47ffff` and `0x5c600000..0x5ca7ffff`; `OPEN_RT`/`OPEN_APP` have zero direct or transitive access; `DISPLAY` maps `open_surface` RO. | **PASS** (2 framebuffers, the surfaces) |
| **C** | **Passcode, root-key & biometric confidentiality:** `OPEN_RT`, `OPEN_APP`, and `PROCMGR` have zero direct or transitive `Read`/`Write`/`Control` authority to the device root key (strictly RO in `STORAGE` + `SENTINEL`), Touch SPI/GPIO/mbox, Touch's endpoint and report ring, Display↔Storage passcode page, UFSHCI + UFS DMA, Sentinel private heap, BT sealing key, SMC caps, and Fingerprint MMIO/TA/SHM/DB window. No other component than each one's owners has any either: only `DISPLAY` can ask `TOUCH` where the finger is, so a passcode typed on its pad passes `TOUCH`, `DISPLAY` and `STORAGE` only. And only `FILES` and `STORAGE` map the window and the page in which the one asks for sectors and files and the other brings them: `RUNTIME`, which makes the calls between them, has no way to either. | **PASS** (29 sensitive objects across 16 categories, and those two) |
| **D1** | **No `Grant` on trusted-service IPC endpoints:** zero service endpoints (`RUNTIME`, `DISPLAY`, `SENTINEL`, `PROCMGR`, `NET`, `BT`, `FILES`, `GPU`, `life`) carry `seL4_CapRights_Grant`. | **PASS** |
| **D** | **No capability smuggling across untrusted boundary (strict, all endpoints):** zero IPC endpoints shared between `OPEN_RT`/`OPEN_APP` and any trusted service carry `seL4_CapRights_Grant`. | **PASS** (64 cross-boundary edges checked) |
| **E** | **Physical region disjointness:** all 123 physical regions (registers, memory, framebuffers, Wi-Fi, Camera, the GPU, Fingerprint, `/apps`, the surfaces, the apps' 2 GiB) are pairwise disjoint. | **PASS** |

### Real Bug Found & Fixed: Over-Broad `Grant` Right on `fault_ep`

The first run of this verifier found that the supervisor gave the endpoint of the apps' faults to `OPEN_RT` and to `PROCMGR` with every right (`Read | Write | Grant | GrantReply`).

- `PROCMGR` only makes badged send-only copies for app threads (`Write | GrantReply`); it never needs `Read` or `Grant`.
- `OPEN_RT` receives faults (`Read`); it never needs `Grant`.
- Now ([wiring.rs](../../system/supervisor/wiring.rs) `procmgr`) the one has everything but `Grant`, the other neither `Read` nor `Grant`, and `test_a_grant_on_the_endpoint_of_faults` sees that Theorem D fails if that changes back.

## Usage

Run from the repository root:

```bash
# 0. Runs automatically inside the existing host test target (and CI):
make test-unit

# 1. This folder's tests: every profile, and records with a leak put in, which must fail
python3 tools/cap_verify/test_cap_verify.py

# 2. The verifier (full: Wi-Fi, sound, fingerprints and the GPU)
python3 -m tools.cap_verify --profile full

# 3. Check other build profiles (daily / minimal) and dump boundary edges
python3 -m tools.cap_verify --profile daily --dump-graph
python3 -m tools.cap_verify --profile minimal
# The development image whose GPU service sets its own clock
python3 -m tools.cap_verify --profile governor

# 4. Regenerate the CapDL (.cdl) artifact and JSON report
python3 -m tools.cap_verify --profile full \
  --capdl tools/cap_verify/fogona.cdl \
  --json /tmp/fogona-cap-report.json

# 5. Another checkout's sources
python3 -m tools.cap_verify --tree /path/to/VioletOS
```

## seL4 proof coverage

The [seL4 proofs](https://github.com/seL4/l4v) use Isabelle/HOL to check kernel properties such as functional correctness for [specific configurations](https://docs.sel4.systems/projects/sel4/verified-configurations.html). `cap_verify` checks the VioletOS capability graph using seL4 access-control rules.

The [Fogona build](../../targets/moto-g-play-2024/build.py) runs seL4 17.0.0 on eight AArch64 cores with SMC calls enabled and two local patches (`ellis-timer`, `fogona-reset`). The upstream proofs do not cover this configuration. The graph results depend on this kernel enforcing the modeled capability rules.

## Remaining Trust Assumptions

1. **Supervisor root task (`bootstrap`):** Trusted to do on the phone what it does on the host, hold initial untypeds/SMC/IRQControl, and not leak root capabilities at runtime.
2. **Hardware DMA / SMMU confinement:** seL4 capabilities confine CPU MMU accesses. DMA isolation for Adreno 610 (`kgsl-smmu CB0`), Camera (`TFE0 RDI0`), UFSHCI, WLAN/ADSP, and DWC3 USB relies on bootloader/TZ SMMU programming.
3. **Trusted service logic & declassifiers:** Multi-hop data flow from the device root key to `OPEN_RT` is mediated by trusted services `STORAGE` (via `FILES`) and `SENTINEL` (via `SENTINEL_REPLY`); trusted UI touch/band enforcement and `PROCMGR` frame/W^X invariants are verified separately in `tests/formal/`.
