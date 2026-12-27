# BoringTun 0.7.1, its protocol core

Source: https://crates.io/crates/boringtun/0.7.1 (https://github.com/cloudflare/boringtun), BSD-3-Clause: [LICENSE-BORINGTUN](../../LICENSE-BORINGTUN), which the image carries.

`src` holds the files of the published crate that WireGuard for VioletOS uses, as they are but for one addition: `sleepyinstant/mod.rs` takes the standard library's clock where there is neither Unix nor Windows, as in a native app ([lib/native](../../../../lib/native/README.md)). Left out are its tunnel device and its C and Java bindings; `Cargo.toml` leaves out what only those need.
