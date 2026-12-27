# Native apps

A native app is a VioletOS app with no Linux in it. It is the same Rust source as before, with Rust's own standard library, built for a target that expects no particular kernel. It asks the Open Runtime for what it needs with seL4 calls, not with Linux system calls.

Every app in [apps/Cargo.toml](../../Cargo.toml) is one but those `LINUX_APPS` in [build_initfs.py](../../../tools/build_initfs.py) names, which are still built as Linux programs and run beside them: Ladybird, WireGuard, a test and a demo.

## How it works

```
 app: std::fs, std::thread, std::time ...       unmodified, compiled from the toolchain's source
   │  sys_open, sys_spawn2, sys_futex_wait ...  what std asks of `aarch64-unknown-hermit`
 this crate (abi.rs, net.rs, thread.rs, heap.rs, start.rs)
   │  seL4_Call on the thread's own endpoint: an operation and three arguments, in registers
 Open Runtime: runtime/arch/native.rs makes it the dispatcher's own call
      syscall.rs: the policy, Violet Shield, waits and freezing, the same code for every app
```

- **The protocol** is one file, [native_ops.rs](../../../runtime/arch/native_ops.rs), which both sides include. An operation that is not in it is refused: a native app has no signals, `fork` or `exec`.
- **The target.** `aarch64-unknown-hermit` is Rust's port to the Hermit unikernel. Its standard library calls some thirty C functions and assumes nothing else, so supplying those is enough. Hermit itself is not used, and Rust is not changed.
- **Building** needs the standard library's source (`python3 targets/qemu64/toolchain.py` adds it) and Cargo's `-Z build-std`, which the pinned release takes with `RUSTC_BOOTSTRAP=1`. `build_native` in build_initfs.py does it.
- **Encryption.** `ring` calls its ARM64 assembly here but does not build it for this target, whose name it does not know. `ring_assembly` in build_initfs.py assembles the sources `ring` ships, under the names `ring` gives them.
- **Hardening** is what every app has: a position-independent program, at a random address, whose constant tables are read-only before `main`. [elf_check.py](../../../tools/elf_check.py) checks it when the image is built.

## What is different for an app

The standard library's Hermit port compiles a few things that then always fail (`fs::rename`, `fs::remove_dir_all`, `fs::canonicalize`, `File::set_len`, `File::try_clone`) or stop the program (`std::process::id`, `std::env::temp_dir`). For those VioletOS has, apps use `violet::os` ([os.rs](../violet/src/os.rs)), which works in every build of an app: `rename`, `pid`, and devices (`open_nonblocking`, `readable`, `speaker`). [test_native_apps.py](../../../tools/test_native_apps.py) refuses the others in an app's code.

Sockets are `std::net`, TCP and UDP. A name is looked up by asking the runtime's own resolver, as every app does. `peek` is refused: the runtime cannot leave data where it was.

## Tests

- [runtime/arch/tests/host.rs](../../../runtime/arch/tests/host.rs): what each operation becomes and how it is answered.
- [wire.rs](src/wire.rs): socket addresses and the resolver's packets, on the host.
- [nativestd](../../../targets/qemu/abi-test-apps/nativestd/src/main.rs), in `make test-system`: threads, locks, thread-local variables, files, clocks, the heap and sockets on the real kernel.
