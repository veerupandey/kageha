#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-workspace -p kageha-migration -p kageha-harness
cargo build --locked -p kageha-loop -p kageha-harness --no-default-features
node crates/kageha-harness/tests/projects_e2e.mjs
node crates/kageha-harness/tests/project_migration_e2e.mjs
node crates/kageha-harness/tests/project_brain_e2e.mjs
