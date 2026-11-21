#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-core -p kageha-workspace
cargo build --locked -p kageha-loop --no-default-features
node crates/kageha-loop/tests/harness/specialist_policy_e2e.mjs
