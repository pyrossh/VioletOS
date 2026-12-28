#!/usr/bin/env bash
# Host tests for full-system updates: the supervisor's manifest check
# (ota.rs) with the phone's cryptography (services/crypto) and manifests signed
# through openssl, the bundle and QEMU bootloader tools, the slot metadata
# codec (targets/moto-g-pure/slot.rs), Storage's slot writer and the update
# staging path policy. Run by
# `make test-unit`; a few seconds.
set -euo pipefail
cd "$(dirname "$0")/../.."
RUSTC="${HOST_RUSTC:-rustc}"
out=build/tests/ota
mkdir -p "$out"
read -ra crypto <<<"$(HOST_RUSTC="$RUSTC" python3 services/crypto/build_crypto.py)"
python3 tools/test_ota_bundle.py
rm -rf "$out/fixtures"
python3 tools/test_ota_bundle.py --fixtures "$out/fixtures"
VIOLET_PACKAGE_KEYS_RS="$PWD/$out/fixtures/package_keys.rs" "$RUSTC" --edition=2021 --test -O \
  system/package-manager/test_ota.rs -o "$out/manifest_test" "${crypto[@]}"
OTA_FIXTURES="$out/fixtures" "$out/manifest_test"
"$RUSTC" --edition=2021 --test -O targets/moto-g-pure/test_slot.rs -o "$out/slot_test"
"$out/slot_test"
"$RUSTC" --edition=2021 --test -O services/storage/tests/slotwrite_host.rs -o "$out/slotwrite_test"
"$out/slotwrite_test"
# Where Settings and the Agent stage update pieces: theirs alone (runtime/open/update.rs).
"$RUSTC" --edition=2021 --test -O runtime/open/tests/ota_staging_host.rs -o "$out/staging_test"
"$out/staging_test"
