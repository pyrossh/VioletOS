# VioletOS Formal Verification Architecture (Moto G Play 2024 / `fogona`)

VioletOS combines **three complementary, source-driven formal verification layers** targeting the actual shipped code for Moto G Play 2024 (`fogona`, 8-core AArch64 seL4):

1. **System-wide seL4 Capability-Graph & Authority-Confinement Verification (`tools/cap_verify/`)** — parses the real C supervisor wiring (`targets/moto-g-play-2024/fogona_supervisor.h`, `system/supervisor/supervisor.c`, `system/supervisor/timekeeper_thread.h`, and platform headers), computes the exact least fixpoint of seL4 Take-Grant authority propagation, proves hardware-isolation and secret-confidentiality theorems, and exports a standard AArch64 CapDL specification (`tools/cap_verify/fogona.cdl`).
2. **Component-level Rust Enforcement-Boundary Verification (`tests/formal/`, detailed in `docs/rust-formal-proofs.md`)** — imports the real shipped `system/compositor/scene.rs`, `system/procmgr/frames.rs`, and `runtime/open/vma.rs` directly via `#[path]` and verifies trusted UI band/cover/touch-routing invariants, physical frame single-ownership/accounting, and W^X + 64 KiB window invariants via exhaustive finite-domain proofs, unbounded-depth BFS state-space model checking, and `#[cfg(kani)]` symbolic harnesses.
3. **Protocol and Whole-Phone Verification in TLA+ (`tests/tla/`, detailed in [`tests/tla/README.md`](../tests/tla/README.md))** — models the protocols between those services (updates, the passcode and its key, service packages, permission questions, app memory, system calls, the apps' way to the flash), checks them in every order of requests, crashes and power cuts, and plays the shipped code through the same states. A last model joins them on Layer 1's wiring and says what is lost if a given part is in evil hands.

Together, Layer 1 proves that the **seL4 capability topology** makes untrusted code (`OpenRuntime` and dynamically spawned `OPEN_APP` processes) incapable of bypassing the trusted enforcement services (`Display`, `Storage`, `Sentinel`, `Touch`, `ProcMgr`, `Fingerprint`), Layer 2 proves that the **core enforcement algorithms inside those trusted services** uphold their security invariants across all reachable states, and Layer 3 checks that **what several of them do together, over time**, keeps the passcode, the data and the system safe.

---

## Layer 1: seL4 Capability Confinement (`tools/cap_verify/`)

### Source-Driven Extraction (Zero Drift)

Instead of verifying a hand-written model that can drift from the C supervisor, `tools/cap_verify/extract.py`:
- Preprocesses the actual C sources with exact Fogona feature flags (`FOGONA_WLAN_LOADER`, `FOGONA_DAILY_AUDIO`, `FOGONA_FP_SERVICE`, `FOGONA_GPU`, `VIOLET_QEMU=1`, `VIOLET_FOGONA=1`, `CONFIG_KERNEL_MCS=0`, `VIOLET_MOTO=0`), supporting `full`, `daily`, and `minimal` profiles.
- Extracts all `enum` constants, `#define` addresses, static device/pool/SMC tables (`fg_low_devices[]`, `fg_gpu_low_devices[]`, `fg_ram_devices[]`, `fg_pool[]`, `fp_smc_caps[]`), and helper implementations (`grant()`, `give_open()`, `give_pm()`, `map_shared()`, `map_lane()`, `share_with_open()`, `share_with_open_attrs()`, `surface()`, `open_surface()`, `camera_frames()`).
- Symbolically executes `wire()` and its Fogona wiring callees (`fogona_wire_devices`, `fogona_map_devices`, `fogona_open_memory`, `fogona_display_map`, `procmgr_setup`, `open_runtime`, `workers`, `timekeeper_*`), deriving framebuffer (`FG_PA_FB`, `FG_PA_FB1`), `/apps` initfs, and GPU DRAM/pool ranges directly from parsed C loop bounds and mapping calls, while recording exact `file:line` provenance and SHA-256 hashes of all parsed C sources.
- Models dynamic `OPEN_APP` processes explicitly (pages retyped solely from `PROCMGR`'s `fg_pool[]`, kernel objects from `PM_SLOT_KERNEL`, badged `Write|GrantReply` on `fault_ep`).

On `fogona-full`, this extracts **28 components**, **437 kernel/physical objects**, and **648 capability edges**.

### Exact Authority Fixpoint & Theorems

`tools/cap_verify/verify.py` computes the exact least fixpoint of seL4 access-control propagation (matching seL4 capDL / `l4v/proof/access-control/Access.thy`: `IPC-Grant-Send`, `IPC-Grant-CallReply`, `CNode-Take`, `CNode-Insert`, `TCB-Control`, conservative `VSpace-Control`, and `Untyped-Overlap`) with shortest derivation witnesses:

| Theorem | Formal Property Verified | Status (`fogona-full`) |
| :--- | :--- | :--- |
| **A** | **Exclusive hardware MMIO ownership:** Every MMIO page in `fg_low_devices[]` (55), `fg_gpu_low_devices[]` (7), and Radio/Supervisor MMIO has at most one non-supervisor owner (with audited RO-only sharing of MDSS `INTF_1` `0x05e6b000`) and zero cross-owner PA overlaps. | **PASS** (96 MMIO regions) |
| **B** | **Scanout integrity (`FG_PA_FB` & `FG_PA_FB1`):** Only `DISPLAY` and `SUPERVISOR` have `Write` authority to both double-buffered scanout framebuffers (`0x5c000000..0x5c47ffff` and `0x5c600000..0x5ca7ffff`); `OPEN_RT` and `OPEN_APP` have zero direct or transitive `Read`/`Write` authority; `DISPLAY` maps both 8 MiB `open_surface` buffers read-only. This is about programs: the graphics chip draws into the framebuffers too, on the `GPU` service's word alone (Hardware DMA, below). | **PASS** (3 FB objects, 2 surfaces) |
| **C** | **Passcode, root-key & biometric confidentiality:** `OPEN_RT`, `OPEN_APP`, and `PROCMGR` have zero direct or transitive `Read`/`Write`/`Control` authority to `FG_PA_ROOT_KEY` (`0xc5013000`, strictly RO in `STORAGE` + `SENTINEL`), Touch SPI (`FG_PA_QUP_SPI0`) & GPIO80 (`FG_PA_TLMM_GPIO80`), Touch mailbox (`FG_PA_TOUCH_MBOX`), Touch's endpoint and report ring, Display↔Storage passcode page (`0x0d320000`/`0x09810000`), UFSHCI (`0x04804000`) & UFS DMA, Sentinel private heap/image, BT sealing key (`STORAGE_BT_KEY`), SMC capabilities (`seL4_CapSMC`), and Fingerprint GPIOs / `FG_PA_FP_TA` / `FG_PA_FP_SHM` / template DB window. Each has no other owners than the few it is for. What passes between `FILES` and `STORAGE` (the window and its page, `0x0d300000` and `0x0d310000`) is mapped by these two only, and `RUNTIME`, which makes the calls between them, has no way to it. | **PASS** (26 sensitive objects across 16 categories, and those two) |
| **D1** | **No `Grant` on trusted-service IPC endpoints:** Zero `grant()`-minted service endpoints held by `OPEN_RT` (`RUNTIME`, `DISPLAY`, `SENTINEL`, `PROCMGR`, `NET`, `BT`, `FILES`, `GPU`, `life`) carry `seL4_CapRights_Grant`. | **PASS** |
| **D** | **No capability smuggling across untrusted boundary (strict, all endpoints):** Zero IPC endpoints shared between `OPEN_RT`/`OPEN_APP` and any trusted service carry `seL4_CapRights_Grant` in either direction. | **PASS** (57 cross-boundary edges; fixed in `supervisor.c`) |
| **E** | **Physical region disjointness:** All 219 extracted physical regions (MMIO, DRAM, FB/FB1, pstore log, WLAN/ADSP, Camera, GPU DRAM, FP TA/SHM, `/apps`, surfaces, and 6 `fg_pool[]` pieces totaling 2.0 GiB) are pairwise disjoint. | **PASS** |

### CapDL Bridge (`tools/cap_verify/fogona.cdl`)

`tools/cap_verify/capdl.py` emits a valid AArch64 CapDL (`.cdl`) specification directly from the extracted graph, with 100% referential integrity (all 437 objects declared, all referenced targets valid, zero unresolved `0x0` VAs, and source SHA-256 provenance recorded in the header).

---

## Layer 2: Pure-Rust Enforcement Boundaries (`tests/formal/`)

See [`docs/rust-formal-proofs.md`](rust-formal-proofs.md) for the complete theorem list, BFS state-space counts, Kani harnesses, and witnesses covering:
- **`system/compositor/scene.rs`:** Trusted UI band partition, overflow-free `Scene::submit`, lock-screen/cover blocking, `Damage::add` closure, and 128-state / 10,880-transition complete BFS touch-routing confidentiality.
- **`system/procmgr/frames.rs`:** 400-state / 28,400-transition complete BFS ownership partitioning, `SHARED`/`SEALED`/`ORPHAN`/`SEALED_ORPHAN` isolation, exact 12-bit refcount saturation, and accounting invariants.
- **`runtime/open/vma.rs`:** Hardware W^X backstop over all $2^{32}$ inputs, 825-state non-JIT BFS, and 5,913-state / 1.48M-transition JIT BFS W^X + 64 KiB non-mixing verification (0 mixed-window transitions).

---

## Layer 3: Protocols in Every Order (`tests/tla/`)

Layers 1 and 2 look at the wiring and at single pieces of code. What goes wrong between them is an order of events: a second manifest between the check and the switch, a power cut between two writes, a passcode still being checked as the screen turns off. Eight TLA+ models cover that. For each, `tests/tla/test_tla.py` has the checker (TLC) go through every state, and shows that a promise breaks once its protection is taken out. It then plays the shipped code through the states of the first seven. [`tests/tla/README.md`](../tests/tla/README.md) lists the models, the code each is compared with, and what they leave out.

- **`Boot`:** which system starts, whoever sends one: only a trusted one, whole, never older than one that has proven itself, and there is always one to go back to.
- **`Vault`:** the data's key is there only after the passcode, and every wrong try is on the disk before the next.
- **`Packages`:** only signed services run, none older than one that has run well, and a crash or a power cut leaves a set that runs.
- **`Consent`:** an app has a permission only if the person said yes to that very question, once it could be read, and never over the lock.
- **`Memory`:** an app sees its own pages and those it shares, even with the Open Runtime taken over.
- **`Calls`:** a system call is the program's that sent it, it gets its answer, and a failing Open Runtime harms no other program.
- **`Window`:** Storage does what the file bridge asks as it was asked, once or not at all, and the bridge knows which, whatever Runtime does, which carries the calls between them. The two run on different cores, so the model also says which writes of the one the other is sure to see.
- **`Phone`:** all of it together. It takes who can reach whom from Layer 1 (`tests/tla/wiring.py`) and builds on the promises of the seven models above. For each of the 26 parts that could be taken over it says what that would cost. Only four (`DISPLAY`, `STORAGE`, `TOUCH`, `GPU`) can cost the passcode, the lock, the data of a phone that was off, or which system starts; all the others at once cannot.

---

## Real Security & Invariant Bugs Found and Fixed

Formal verification uncovered **eleven concrete, reproducible bugs**, all now fixed and guarded by regression proofs or tests. Findings 4 to 11 came from the TLA+ models, or from writing them down. Their fixes are tested on the host and the images boot in QEMU; none was tried on a phone yet.

### Finding 1 (Capability Layer — Fixed): Over-Broad `Grant` Right on `fault_ep`
- **Location:** `system/supervisor/supervisor.c` (`procmgr_setup`).
- **Original Issue:** `give_open(OPEN_SLOT_FAULT_EP, fault_ep)` and `give_pm(PM_SLOT_FAULT_EP, fault_ep)` copied `fault_ep` using `seL4_AllRights` (`Read | Write | Grant | GrantReply`), placing `seL4_CapRights_Grant` on an IPC endpoint shared across the `OPEN_RT` ↔ `PROCMGR` trust boundary (and giving `PROCMGR` an unnecessary `Read` right).
- **Fix Applied:** Replaced those copies with attenuated unbadged `seL4_CNode_Copy` calls using exact minimal rights:
  - `OPEN_SLOT_FAULT_EP`: `seL4_CapRights_new(1, 0, 1, 1)` (`Read | Write | GrantReply`, no `Grant` — supports fault `Recv` plus MCS `mint_into(..., FAULT_EP_RIGHTS)`).
  - `PM_SLOT_FAULT_EP`: `seL4_CapRights_new(1, 0, 0, 1)` (`Write | GrantReply`, no `Read`, no `Grant` — supports minting badged `FAULT_EP_RIGHTS` caps into app CNodes).
- **Verification:** `python3 -m tools.cap_verify --profile full` now exits `0` with all 6 theorems (A, B, C, D1, D, E) passing; `test_mutation_fault_ep_all_rights_regression_caught` guards against re-introducing `seL4_AllRights`.

### Finding 2 (Rust Frame Ledger — Fixed): Missing Reserved-Owner Guard in `Frames::release`
- **Location:** `system/procmgr/frames.rs` (`Frames::release`, detailed in `docs/rust-formal-proofs.md`).
- **Original Issue:** `Frames::release` lacked the `owner == 0 || owner >= SEALED_ORPHAN` guard present in `claim`, allowing reserved shared owners (`SHARED`, `SEALED`, etc.) to underflow refcounts or desync `shared`/`sealed` accounting if ever passed.

### Finding 3 (Rust VMA Policy — Fixed): `mprotect` Stripping `PROT_JIT` Breaks 64 KiB Non-Mixing
- **Location:** `runtime/open/vma.rs` (`vma::refuses`) + `procmgr.rs::Space::protect` (detailed in `docs/rust-formal-proofs.md`).
- **Original Issue:** Calling `mprotect(PROT_READ|PROT_EXEC)` spanning a `JIT|RX` region when `jit_only` was false stripped `PROT_JIT` and bypassed `refuses`, breaking `!vma::mixed(&vmas)` (strict 4 KiB W^X held throughout).

### Finding 4 (Protocol — Fixed): Storage Switched to a Manifest Nobody Had Judged
- **Location:** `services/storage/slotwrite.rs`; model `Boot`.
- **Original Issue:** The supervisor reads an update's manifest, judges it and asks for the switch in separate messages, and the File Bridge is served in between. It could send another manifest for the same image. The switch compared only the image, so Storage wrote a manifest nobody had judged, and a yes to *trying* a system could become an install.
- **Fix Applied:** Storage remembers that the manifest it holds is the one the supervisor read. A new one forgets that, and the switch is refused.

### Finding 5 (Protocol — Fixed): A Slot That Had Never Started Was Marked as Proven
- **Location:** `targets/moto-g-play-2024/slot_health.rs`; model `Boot`.
- **Original Issue:** With the same system in both slots, Storage took the one that waits for its first start for the running one, marked it healthy, and the bootloader would not have gone back had it failed.
- **Fix Applied:** A slot that still has all its tries, beside a proven one with the same image, is neither marked nor taken for the running one.

### Finding 6 (Protocol — Fixed): A Second Package During a Trial Overwrote the Way Back
- **Location:** `system/supervisor/supervisor.c`, `system/package-manager/verify.rs`; model `Packages`.
- **Original Issue:** While a new catalog runs on trial, the one to go back to is in the other bank, and a second install wrote over exactly that. If the new one crashed as well, nothing that had ever run was left.
- **Fix Applied:** Nothing is installed or removed during a trial.

### Finding 7 (Protocol — Fixed): The Phone Came Up Without Its Data
- **Location:** `runtime/open/trusted_ui.rs`, `sysui.rs`; model `Consent`.
- **Original Issue:** What Display reported as the screen went off was dropped. With the power key pressed while the passcode was being checked, the data opened and nobody heard of it until the next restart. An answer collected late could also have counted for the same app's next question.
- **Fix Applied:** Every report is kept until it has been acted on, and an answer counts only for the question Display was last told to show.

### Finding 8 (Protocol — Fixed): A Program Without a Thread Stayed Behind
- **Location:** `runtime/open/contain.rs`, `mod.rs`; model `Calls`.
- **Original Issue:** If the Open Runtime failed while it started a program for another, the new one stayed in the table with nothing running, and held an app's place for good.
- **Fix Applied:** Recovery closes a program that has no thread that was started.

### Finding 9 (Whole Phone — Fixed): Any App Could Command the Moto G Play's Graphics Chip
- **Location:** `services/gpu/proto.rs`, `runtime/open/gpu.rs`; found while writing down who reaches what for `Phone`.
- **Original Issue:** An app could open `/dev/dri/renderD128` without a permission and give the chip commands of its own. They reach every picture and the lock screen, and the chip's own page tables were within their reach, so any memory of the phone was.
- **Fix Applied:** Only the `GPU` service writes commands. `/dev/dri/renderD128` is closed to every app, `/dev/violet/gpu` takes whole drawing requests that the service checks, and the page tables are out of the chip's map.

### Finding 10 (Whole Phone — Fixed): Runtime Could Hear the Passcode Being Typed
- **Location:** `system/supervisor/supervisor.c` (`workers`), `system/compositor/server.rs`; found the same way.
- **Original Issue:** One of Runtime's workers could ask Touch where the finger is at any time, on the passcode pad too.
- **Fix Applied:** Touch answers Display alone, and Display tells the worker only while a built-in screen is on the glass. Theorem C and `Phone` both notice if that changes back.

### Finding 11 (Whole Phone — Fixed): Runtime Could Put One App's Program in Another's Place
- **Location:** `runtime/open/data.rs`, `services/storage/storage.rs`, `runtime/open/appstore.rs`; found the same way.
- **Original Issue:** The file bridge asks Storage for the installed apps' sectors through Runtime. The programs' directory is sealed, but Runtime said which sectors to read, and a directory without a seal was taken if it was newer, for the sake of systems from before the seal. So in evil hands Runtime could have the directory read out of an app's own bytes, and another program then stood in place of an installed app's, with its files and permissions (`an_apps_own_bytes_are_not_taken_for_the_directory` tries it; on the code before, the swap succeeds). Requests, answers and sectors also went through the same 64 KiB, with nothing that tied an answer to its request.
- **Fix Applied:** What is asked, what came of it and whose turn it is lie in a page of their own that only `FILES` and `STORAGE` have (`services/storage/turn.rs`). Runtime's call only wakes Storage. A directory without a seal is never taken. `Window` goes through every order of it, `a_runtime_that_lies_can_only_make_requests_fail` tries it with the shipped code at both ends, and Theorem C notices if anybody else gets the page.

---

## Trust Boundary & Remaining Assumptions

| Component / Layer | Verification Status | Remaining Assumption |
| :--- | :--- | :--- |
| **8-core SMP seL4 17.0.0 kernel (`fogona`)** | [seL4 proofs](../tools/cap_verify/README.md#sel4-proof-coverage) check kernel properties for specific configurations. | The patched Fogona SMP build falls outside that coverage and must enforce the modeled capability rules. |
| **Supervisor root task (`supervisor.c`, `fogona_supervisor.h`)** | Static capability topology extracted & proved by `tools/cap_verify/` | Trusted to execute `wire()` faithfully and not leak root caps at runtime. |
| **Hardware DMA / SMMU** | Outside the CPU-MMU capability graph; read, not proved | Chips that copy memory by themselves are held by their IOMMU entries. The loader sets those of the screen engine, the camera, Wi-Fi, sound and mobile data's first stream, and checks that a stream without an entry is refused; storage (UFS) and USB rest on what the bootloader left. The graphics chip has an IOMMU of its own, which the `GPU` service holds: with it goes all memory. **Open:** in a build with mobile data, that chip's other two streams (`0x141`, `0x142`) go past the IOMMU (`fogona_ipa_smmu_map`), so `RADIO` has to be trusted like `GPU` there. |
| **Installed apps' programs** | Directory sealed; their way from `STORAGE` to `FILES` verified in Layers 1 and 3 | `FILES` brings the programs to the Open Runtime, so it is trusted with what the installed apps have. A program is checked against the directory when it is loaded, and a bundle 64 KiB at a time whenever it is read, except one packed with `vbundle.py --whole-hash`: that one is checked once, before it is mounted. |
| **Multi-hop data declassifiers** | Verified zero direct/transitive authority bypass | `STORAGE` (via `FILES`) and `SENTINEL` (via `SENTINEL_REPLY`) are trusted not to leak raw `FG_PA_ROOT_KEY` bytes in IPC replies; `DISPLAY` is trusted to route touches per `scene.rs` (proved in Layer 2). |
| **Dynamic app memory & W^X** | `PROCMGR` static caps verified in Layer 1; `frames.rs` & `vma.rs` proved in Layer 2 | `procmgr.rs` glue checked by `tools/test_open_contain.py` and `runtime/open/tests/test_page_rights.py`. |

---

## Running All Formal Verification Checks

All three formal verification layers run automatically inside the existing `make test-unit` target (and GitHub Actions CI, following `AGENTS.md`). To run each layer directly:

```bash
# Run the full host unit + formal verification suite (same entry point as CI):
make test-unit

# Or run each formal verification layer directly:
# 1. seL4 capability-confinement unit + live C-source mutation tests (24 tests, pure Python stdlib)
python3 -m unittest -v tools/cap_verify/test_cap_verify.py

# 2. Full Fogona capability report (exits 0; all 6 theorems A/B/C/D1/D/E pass)
python3 -m tools.cap_verify --profile full

# 3. Rust formal proof suite (14 exhaustive proofs + unbounded-depth BFS model checks)
cargo test --release --tests --manifest-path tests/formal/Cargo.toml

# 4. The TLA+ models, and the shipped code against them (needs Java; --all takes the larger ones too)
python3 tests/tla/test_tla.py

# 5. Existing VioletOS source-level confinement & page-rights checks
python3 tools/test_open_contain.py
python3 -m unittest runtime/open/tests/test_page_rights.py
```
