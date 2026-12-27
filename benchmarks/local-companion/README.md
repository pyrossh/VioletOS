# Violet companion local coding benchmarks

Inkling 2 Mini with nanoattention completed all three harder builds on an M4 Pro Mac mini. Qwen packaged all three, but none finished the independent event-loop checks. These results support trying Inkling in a disposable companion integration. The measured entry point was a standalone coding harness.

## Results

Each cell gives warm elapsed seconds from task submission to the first passing build, or the elapsed time when a failed run ended. Each model attempted each task once, one model at a time. A passing run had to write the files, call the real Violet Python builder and pass the behavior checks. Models could repair their code using the tool output. No model weights are needed to replay the submissions.

| Synthetic build | Inkling 2 Mini, nanoattention | Qwen3.5-35B-A3B-4bit, MLX |
| --- | ---: | ---: |
| Counter with saved state | Fail 274.44 | Fail 70.78 |
| Silent playlist controller | Pass 9.83 | Fail 137.21 |
| Persistent FIFO outbox | Pass 12.00 | Pass 12.39 |
| Stock reservation desk | Pass 32.34 | Fail 120.58 |
| Ledger with persistent undo/redo | Pass 66.04 | Fail 143.06 |
| Ticket dispatch with lost acknowledgements | Pass 67.33 | Fail 185.64 |

Qwen built the better counter. Its counting, undo and persistence worked when the audit allowed the label and value on separate lines. Its Undo label clipped. Inkling placed the tap regions one row too low. Both outboxes handled the queue semantics, and both attempted audio despite the silent-app instruction. Inkling saved the whole queue state together. Qwen used three writes.

The harder round required separate domain and UI source files. The harness assembled them into the single script consumed by the Violet packager. Inkling repaired missing imports on the last two tasks. Qwen first packaged stock, ledger and dispatch at 55.48, 96.16 and 79.56 seconds. Its stock and ledger failed to consume the input sequence; dispatch timed out. A separate holdout exercised both alternating journal slots, a second tap sequence, relaunch, and migration of legacy dispatch data. All three final Inkling packages passed. Journal slot *names* were not graded: Inkling used journal_a and journal_b on two apps. All scores describe synthetic checks on the Mac, including simulated power loss and delivery acknowledgements.

## Evidence

The [first round](ladder/) and [harder round](hard/) contain identical prompts for both models, final submitted sources, independent judges and per-turn JSONL records. The summary rows include first edit, first packaging and elapsed time. The hard-round clock used a 12-turn limit and a 160-second soft budget checked between turns. The first round used 240 seconds. Original time limits allowed an in-flight request or build to finish. Paths and incidental macOS cache diagnostics in traces have been normalized. Historical driver snapshots preserve the original experiment structure.

The [baseline directory](baseline/) contains earlier exploratory runs with different prompts, tools and timing boundaries:

| Earlier run | Observed outcome |
| --- | --- |
| Terra Fast / Codex CLI | Tap game 20.48 s, music app 24.62 s, mock Chariot app 35.28 s. Three concurrent runs with an existing CLI profile. |
| Qwen / original scoped tools | Empty-file Tap Tally, revision and mock install passed in 38.26 s; another run exhausted its turn budget. Separate 256-token coding probes measured 89.7 and 90.5 generated tokens/s. |
| Inkling IQ4_NL / Codex CLI | Stream interrupted around 14m25s. Saved game passed independent gameplay verification after the run. |
| Inkling / Aider | oMLX finished in 179.59 s and passed gameplay. Nanoattention finished in 212.05 s with no visible frames. A 53.88 s repair passed gameplay, but the launcher title still failed. Main coding responses measured 50.4 and 67.6 decode tokens/s respectively. |
| Inkling / custom tools | oMLX verified the tap game at 54.59 s and mock installed at 78.03 s, exhausting its 18 turns before revision. Nanoattention verified at 64.26 s, mock installed at 67.03 s and finished the revision at 72.34 s. |

Earlier baselines use mocked phone, install, deployment or publication boundaries where applicable. Historical scripts are text snapshots with normalized paths. Runtime logs, model reasoning, personal profiles and caches are excluded.

## Replay

These runs built Python apps, which VioletOS no longer runs: apps are written in Rust. The submissions, prompts, judges and records stay here as evidence. The runner that replayed them (`run.py`), and the Python builder it called, are in the repository's history up to commit f463ad0a:

```sh
git worktree add ../violetos-python-bench f463ad0a
```

Its README has the replay and generate commands. The original machine had a 14-core M4 Pro and 64 GiB unified memory. The original builder checkout was c83b09147d9eab0a2b497d626c9d2228e26e43f8. Replaying or regenerating measures a new run.

[suite/runner.py](suite/runner.py) measured the Mac app's own builder (`companion/mac/violet_builder`) on 42 Rust apps. That builder went with the Mac app in December 2026, so running this needs a checkout from before (`fa1cc415`). Start the companion's local model, then:

```sh
python3 benchmarks/local-companion/suite/runner.py --split train --port 8080
```
