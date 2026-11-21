#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-core --features sqlite
cargo test --locked -p kageha-loop --lib
cargo build --locked -p kageha-loop
cargo build --locked -p kageha-core --features sqlite --bin kageha-agent-profiles
KAGEHA_TEST_PROFILE_REPOSITORY=1 KAGEHA_LOOP_BIN="$CARGO_TARGET_DIR/debug/kageha-loop" node crates/kageha-loop/tests/webui_runtime_e2e.mjs
KAGEHA_LOOP_BIN="$CARGO_TARGET_DIR/debug/kageha-loop" node crates/kageha-loop/tests/native_adapters_e2e.mjs
