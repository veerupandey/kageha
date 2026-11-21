#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-workspace -p kageha-runtime
cargo build --locked -p kageha-runtime -p kageha-workspace -p kageha-loop
cargo build --locked -p kageha-execution --example fixture
# The same manager must preserve the existing application's worker semantics.
node crates/kageha-loop/tests/harness/worker_worktrees_e2e.mjs
node crates/kageha-loop/tests/harness/project_brain_e2e.mjs
