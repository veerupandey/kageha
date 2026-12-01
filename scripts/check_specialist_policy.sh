#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-policy -p kageha-migration
cargo build --locked -p kageha-loop -p kageha-harness --no-default-features
node crates/kageha-harness/tests/document_migration_e2e.mjs
node crates/kageha-harness/tests/specialist_policy_e2e.mjs
