# Cryptography

The crate `crypto` ([lib.rs](lib.rs)): SHA-1 and SHA-2, HMAC, AES (one block, GCM, CBC), P-256 and P-384 (signatures and Diffie-Hellman) and RSA. The loaders and the supervisor check the system and its packages with it, the Sentinel its companion's signatures, the Moto G Play's graphics service its shaders, Bluetooth pairs with it, and Radio's [TLS client](../radio/README.md#the-tls-client) stands on it.

The hashes, AES and the curves are the [RustCrypto](https://github.com/RustCrypto) libraries, in their portable form, whose time does not depend on a secret. Ours are only RSA ([rsa.rs](rsa.rs)), the opening of CBC records in constant time ([cipher.rs](cipher.rs)), and the last step of a signature check ([curve.rs](curve.rs)), which needs half the stack of the library's.

[crates.json](crates.json) lists the libraries, 39 with what they stand on, each with its version, its SHA-256 and what is compiled of it. [tools/crates.py](../../tools/crates.py) downloads them from crates.io, checks them and compiles them with the rustc of the program that uses them; no Cargo is needed. Their licences are MIT or Apache 2.0 (`subtle`: BSD); [services/LICENSES.txt](../LICENSES.txt) has the notices, and a phone has it in `/etc/licenses`: add to it what you add here. For a newer version, change [Cargo.toml](Cargo.toml) and run `python3 tools/crates.py services/crypto`.

A build adds `build_crypto.flags(repo, rustc)` to its rustc command, or `files` to its linker's; a shell script takes what `python3 services/crypto/build_crypto.py` prints. `make test-unit` runs [tests.rs](tests.rs) (the standards' own examples).
