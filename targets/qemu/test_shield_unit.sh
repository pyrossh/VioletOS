#!/usr/bin/env bash
# Host tests for Violet Shield's policy, on-device scorer and the Sentinel's
# VSH1 verifier, with the phone's cryptography (services/crypto) and envelopes signed by
# tools/shield-trainer/vsh1.py. (The policy and scorer tests alone need none of
# that and also run in `make test-unit`.)
set -euo pipefail
cd "$(dirname "$0")/../.."
PY="${SHIELD_PYTHON:-build/shield/venv/bin/python}"
RUSTC="${HOST_RUSTC:-rustc}"
out=build/tests/shield; mkdir -p "$out"
read -ra crypto <<<"$(HOST_RUSTC="$RUSTC" python3 services/crypto/build_crypto.py)"
key="$out/test-key.pem"
[[ -f "$key" ]] || openssl ecparam -name prime256v1 -genkey -noout -out "$key"
"$PY" tools/shield-trainer/vsh1.py fixtures "$key" "$out/fixtures.txt"
cat > "$out/shield_test.rs" <<'RS'
#![no_std]
extern crate alloc;
extern crate std;
#[path = "../../../runtime/open/policy.rs"] mod policy;
#[path = "../../../runtime/open/shield.rs"] mod shield;
#[path = "../../../runtime/open/scorer_model.rs"] mod scorer_model;
#[path = "../../../runtime/open/scorer.rs"] mod scorer;
#[path = "../../../runtime/open/scorer_replay.rs"] mod scorer_replay;
#[path = "../../../services/sentinel/mod.rs"] mod sentinel;
RS
"$RUSTC" --edition=2021 --test -O -A dead_code "$out/shield_test.rs" -o "$out/shield_test" "${crypto[@]}"
VSH1_FIXTURES="$out/fixtures.txt" "$out/shield_test"
