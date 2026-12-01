#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-resources -p kageha-harness
cargo build --locked -p kageha-harness -p kageha-loop --no-default-features
node crates/kageha-harness/tests/installed_e2e.mjs
