#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-workspace -p kageha-loop
cargo run --locked -p kageha-workspace --example shared_store
cargo build --locked -p kageha-loop --no-default-features
node crates/kageha-loop/tests/harness/shared_knowledge_e2e.mjs
npm --prefix frontend test -- --run src/components/Sidebar/KnowledgePanel.test.tsx
