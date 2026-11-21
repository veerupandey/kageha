#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-workspace -p kageha-execution
cargo test --locked -p kageha-runtime --test fanout
cargo run --locked -p kageha-workspace --example hooks
cargo build --locked -p kageha-loop --no-default-features
node crates/kageha-loop/tests/harness/worktrees_e2e.mjs
node crates/kageha-loop/tests/harness/hooks_e2e.mjs
node crates/kageha-loop/tests/harness/project_brain_e2e.mjs
npm --prefix frontend test -- --run src/components/Sidebar/WorktreesPanel.test.tsx
