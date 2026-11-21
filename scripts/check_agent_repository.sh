#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-core --features sqlite
cargo run --locked -p kageha-core --features sqlite --example repository
cargo test --locked -p kageha-loop agent_export
cargo test --locked -p kageha-runtime persistent_profile_changes
cargo build --locked -p kageha-core --features sqlite --bin kageha-agent-profiles
cargo build --locked -p kageha-runtime -p kageha-loop
cargo build --locked -p kageha-execution --example fixture
node crates/kageha-core/tests/agents_repository_e2e.mjs
KAGEHA_TEST_PROFILE_REPOSITORY=1 node crates/kageha-runtime/tests/profiles_e2e.mjs
KAGEHA_TEST_PROFILE_REPOSITORY=1 KAGEHA_LOOP_BIN="$CARGO_TARGET_DIR/debug/kageha-loop" node crates/kageha-loop/tests/webui_runtime_e2e.mjs
