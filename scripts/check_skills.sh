#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-skills
cargo run --locked -p kageha-skills --example embed
cargo build --locked -p kageha-loop --no-default-features
node crates/kageha-harness/tests/skills_e2e.mjs
