#!/usr/bin/env bash
# VSP1 companion pairing (docs/shield-pairing.md): the reference's self-test,
# then the phone's side (services/sentinel/pairing.rs) with the Sentinel's
# real verifier (services/crypto) against the reference's messages. Seconds; part of
# `make test-unit`. Works in its own directory under build/tests/frontier.
set -euo pipefail
cd "$(dirname "$0")/../.."
RUSTC="${HOST_RUSTC:-rustc}"
out=build/tests/frontier/pairing
mkdir -p "$out"
read -ra crypto <<<"$(HOST_RUSTC="$RUSTC" python3 services/crypto/build_crypto.py)"
python3 tools/shield-trainer/pairing.py selftest
python3 tools/shield-trainer/pairing.py fixtures "$out/vectors.txt"
"$RUSTC" --edition=2021 --test -O tools/shield-trainer/test_pairing.rs -o "$out/pairing_test" "${crypto[@]}"
VSP1_FIXTURES="$out/vectors.txt" "$out/pairing_test"
