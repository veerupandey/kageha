#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
component_bin="$CARGO_TARGET_DIR/debug"
export KAGEHA_LOOP_BIN="$component_bin/kageha-loop"
cargo test --locked -p kageha-execution -p kageha-core -p kageha-runtime -p kageha-models -p kageha-workspace --features kageha-runtime/sqlite -p kageha-loop
cargo test --locked -p xtask
cargo run --locked -p xtask -- boundaries
cargo build --locked -p kageha-loop -p kageha-workspace -p kageha-runtime
cargo build --locked -p kageha-core --features sqlite --bin kageha-agent-profiles
node crates/kageha-core/tests/agents_repository_e2e.mjs
cargo build --locked -p kageha-execution --example fixture
KAGEHA_LOOP_BIN="$component_bin/kageha-loop" node crates/kageha-loop/tests/native_adapters_e2e.mjs
node crates/kageha-loop/tests/team_work_log_e2e.mjs
KAGEHA_LOOP_BIN="$component_bin/kageha-loop" node crates/kageha-loop/tests/webui_runtime_e2e.mjs
KAGEHA_LOOP_BIN="$component_bin/kageha-loop" node crates/kageha-loop/tests/model_catalog_e2e.mjs
KAGEHA_LOOP_BIN="$component_bin/kageha-loop" node crates/kageha-loop/tests/runtime_supervision_e2e.mjs
