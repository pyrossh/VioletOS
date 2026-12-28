#!/usr/bin/env bash
# Host tests for verified boot: the loader's check (verified.rs) against the
# phone's cryptography (services/crypto) and manifests signed through openssl, the
# manifest tool and the bootloader model's rollback floor. Run by
# `make test-unit`; a few seconds. Everything is written under
# build/tests/bootchain, so it runs beside any other test.
set -euo pipefail
cd "$(dirname "$0")/../.."
RUSTC="${HOST_RUSTC:-rustc}"
out=build/tests/bootchain
mkdir -p "$out"
read -ra crypto <<<"$(HOST_RUSTC="$RUSTC" python3 services/crypto/build_crypto.py)"
python3 tools/test_boot_manifest.py
rm -rf "$out/fixtures"
python3 tools/test_boot_manifest.py --fixtures "$out/fixtures"
VIOLET_PACKAGE_KEYS_RS="$PWD/$out/fixtures/package_keys.rs" "$RUSTC" --edition=2021 --test -O \
  boot/loader/test_verified.rs -o "$out/verified_test" "${crypto[@]}"
BOOT_FIXTURES="$out/fixtures" "$out/verified_test"
