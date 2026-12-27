# Native apps

A native app is a VioletOS app with no Linux in it. It is the same Rust source as before, with Rust's own standard library, built for a target that expects no particular kernel. It asks the Open Runtime for what it needs with seL4 calls, not with Linux system calls.

The apps move over one at a time. `NATIVE_APPS` in [build_initfs.py](../../../tools/build_initfs.py) lists those that have; the rest are still built as Linux programs and run beside them. `VIOLET_NATIVE_APPS=calculator,notes` builds another set (`VIOLET_NATIVE_APPS=` none).

## How it works

```
 app: std::fs, std::thread, std::time ...       unmodified, compiled from the toolchain's source
   │  sys_open, sys_spawn2, sys_futex_wait ...  what std asks of `aarch64-unknown-hermit`
 this crate (abi.rs, thread.rs, heap.rs, start.rs)
   │  seL4_Call on the thread's own endpoint: an operation and three arguments, in registers
 Open Runtime: runtime/arch/native.rs makes it the dispatcher's own call
      syscall.rs: the policy, Violet Shield, waits and freezing, the same code for every app
```

- **The protocol** is one file, [native_ops.rs](../../../runtime/arch/native_ops.rs), which both sides include. An operation that is not in it is refused: a native app has no signals, `fork` or `exec`.
- **The target.** `aarch64-unknown-hermit` is Rust's port to the Hermit unikernel. Its standard library calls some thirty C functions and assumes nothing else, so supplying those is enough. Hermit itself is not used, and Rust is not changed.
- **Building** needs the standard library's source (`python3 targets/qemu64/toolchain.py` adds it) and Cargo's `-Z build-std`, which the pinned release takes with `RUSTC_BOOTSTRAP=1`. `build_native` in build_initfs.py does it.
- **Hardening** is what every app has: a position-independent program, at a random address, whose constant tables are read-only before `main`. [elf_check.py](../../../tools/elf_check.py) checks it when the image is built.

## What is different for an app

The standard library's Hermit port refuses a few things as unsupported: `fs::rename`, `fs::remove_dir_all`, `fs::canonicalize`, `File::set_len`, `File::try_clone`, `std::process::id` and `std::process::Command`. For those VioletOS has, [os.rs](src/os.rs) has a function (`rename`, `set_len`, `pid`, and a device's `ioctl` and shared memory). There are no sockets yet: `sys_socket` and the rest of them come with the first app that needs the network.

## Tests

- [runtime/arch/tests/host.rs](../../../runtime/arch/tests/host.rs): what each operation becomes and how it is answered.
- [nativestd](../../../targets/qemu/abi-test-apps/nativestd/src/main.rs), in `make test-system`: threads, locks, thread-local variables, files, clocks and the heap on the real kernel.
