#!/usr/bin/env bash
# Host tests for the supervisor's package verifier (verify.rs), with the phone's
# cryptography (services/crypto) and packages signed by image/packages/sign.py
# through openssl. Run by `make test-unit`; takes a few seconds the first time.
set -euo pipefail
cd "$(dirname "$0")/../.."
RUSTC="${HOST_RUSTC:-rustc}"
out=build/tests/signing
mkdir -p "$out"
read -ra crypto <<<"$(HOST_RUSTC="$RUSTC" python3 services/crypto/build_crypto.py)"
rm -rf "$out/fixtures"
python3 image/packages/test_package_format.py --fixtures "$out/fixtures"
VIOLET_PACKAGE_KEYS_RS="$PWD/$out/fixtures/package_keys.rs" "$RUSTC" --edition=2021 --test -O \
  system/package-manager/verify.rs -o "$out/verify_test" "${crypto[@]}"
VPK_FIXTURES="$out/fixtures" "$out/verify_test"
