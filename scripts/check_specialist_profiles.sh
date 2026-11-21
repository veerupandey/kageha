#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-core -p kageha-workspace -p kageha-models -p kageha-execution -p kageha-runtime
cargo run --locked -p kageha-core --example profiles
cargo build --locked -p kageha-runtime -p kageha-loop
cargo build --locked -p kageha-execution --example fixture
node crates/kageha-runtime/tests/profiles_e2e.mjs
KAGEHA_LOOP_BIN="$CARGO_TARGET_DIR/debug/kageha-loop" node crates/kageha-loop/tests/webui_runtime_e2e.mjs
KAGEHA_LOOP_BIN="$CARGO_TARGET_DIR/debug/kageha-loop" node crates/kageha-loop/tests/harness/specialist_policy_e2e.mjs
