#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-execution -p kageha-runtime-service
cargo build --locked -p kageha-runtime-service -p kageha-loop
node crates/kageha-runtime-service/tests/hooks_e2e.mjs
KAGEHA_LOOP_BIN="$CARGO_TARGET_DIR/debug/kageha-loop" node crates/kageha-harness/tests/hooks_e2e.mjs
