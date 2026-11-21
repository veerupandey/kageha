#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-workspace
cargo test --locked -p kageha-loop worker_manager_preserves_source_scope
cargo build --locked -p kageha-loop --no-default-features
node crates/kageha-loop/tests/harness/worker_worktrees_e2e.mjs
node crates/kageha-loop/tests/harness/project_brain_e2e.mjs
