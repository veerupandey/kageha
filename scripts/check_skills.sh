#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-workspace
cargo run --locked -p kageha-workspace --example embed
cargo build --locked -p kageha-loop --no-default-features
node crates/kageha-loop/tests/harness/skills_e2e.mjs
