# Rules

What this fork of VioletOS is, and what it is not. These are the owner's decisions. They hold for every change and for everything merged from upstream, which does not follow all of them.

If another document says something else, this one wins. To change a rule, change it here first, with the owner's yes.

## In short

| No | Instead |
| --- | --- |
| x86, 32-bit | ARM64 only |
| Linux programs | VioletOS's own apps, straight on seL4 |
| Python, scripts or C in apps | Rust |
| A lone program as an app | A bundle |
| A Mac app, an app creator, a Studio | The phone |
| A new C library | A Rust one, or our own Rust |
| GPL code | MIT, but for the one folder named below |

## The machine

1. **ARM64 (AArch64) only.** No x86 and no 32-bit: not for the system, its apps or its tests, and not for the computer that builds it. Do not add another architecture, or a second code path for one. A build that asks for another stops.
2. **Two supported phones**: the Moto G Pure (`ellis`) and the Moto G Play 2024 (`fogona`). A change to a shared service has to work on both.
3. **The Pixel 10a is an experiment.** Its image is started from memory only and never written to a phone.
4. **No phone is erased or unlocked** unless its owner asks for it at that time. A new image is tried without touching what is stored, wherever the phone allows it.

## The language

5. **Rust, for everything on the phone**: services, drivers, loaders, apps, games and the browser. New code is Rust.
6. **What is not Rust, on purpose:**
   - the seL4 kernel, and the few files compiled into it (see The kernel);
   - the first instructions of a loader or a program, in assembly, where Rust cannot run yet;
   - the C and assembly inside `ring`, the Rust library the apps' HTTPS uses;
   - tests that compare our Rust with the C it replaced, and experiments under `tools/vulkan` and `spikes`, none of which is on a phone.

   Do not make this list longer. Making it shorter is welcome.
7. **Python is for the computer**: building, testing and tools. None of it goes on the phone.
8. **For outside libraries, take a Rust one if there is a good one**, as with smoltcp (network) and RustCrypto (cryptography). If there is none, write a small one. Do not link a C library. What we wrote ourselves for security, Radio's TLS client and Wi-Fi handshake, nobody outside has reviewed: say so where it matters.

## Apps

9. **No Linux programs.** No Linux system calls, no musl or glibc, no layer that imitates them. A program that makes a Linux call is closed. Apps are [native](apps/lib/native/README.md): Rust with its standard library, over VioletOS's own calls.
10. **Compiled Rust only.** No interpreter, no script apps, and no SDK for another language.
11. **An app is installed as a bundle**, whichever way it comes: the Store, a paired computer or USB. A lone program from an earlier system stays listed so that it can be removed or replaced, and does not start.

## The kernel

12. **The kernel is seL4, in C.** No other kernel for now, neither one in Rust from elsewhere nor one of our own (decided December 29, 2026). [rel4-integral](https://github.com/reL4team2/rel4-integral) is the nearest in Rust, but its Rust code has no licence, and it has no GICv3, which our boards need. rel4-lab has no ARM64, and rust-micro has no licence and only the other kind of scheduling (MCS).
13. **Learn from [rust-sel4](https://github.com/seL4/rust-sel4) and Microkit, do not adopt Microkit.** It fixes all programs when the system is built and needs a kernel with MCS; ours starts and stops apps on a kernel without it.

## The computer

14. **No Mac app.** The Violet Agent app for the Mac, with its app creator and Studio, was removed (`companion/mac`) and does not come back. What stays: Agent on the phone, the iPhone companion (`companion/ios`) and the relay (`tools/chariot-relay`).

## Licences

15. **MIT.** The GPL is only in `targets/pixel-10a/emulator`, as QEMU is GPL: copy nothing from that folder into the rest.
16. **No code without a licence**, and none under one that would change ours. Add the notice of every library that goes on the phone.

## How we work

17. **On `main`, in the one main folder.** No extra worktrees and no feature branches. This replaces the worktree rule in [AGENTS.md](AGENTS.md). Look at `git status` first: someone else's unfinished work is not to be overwritten.
18. **Finished work goes to the fork.** Never with `--force`. No pull request to upstream unless the owner asks for one.
19. **Merging upstream**: take its fixes and features, and leave out what these rules rule out: the Mac app, Linux support, Python or C apps, C libraries, other architectures. The merge commit says what was left out.
20. **Tested before it is pushed**: `make test-local`, and what AGENTS.md says about where tests go. Say plainly what was not tried, above all on a real phone.
