#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
cargo test --locked -p kageha-knowledge -p kageha-migration -p kageha-harness
cargo run --locked -p kageha-knowledge --example shared_store
cargo build --locked -p kageha-loop -p kageha-harness --no-default-features
node crates/kageha-harness/tests/shared_knowledge_e2e.mjs
node crates/kageha-harness/tests/knowledge_migration_e2e.mjs
node crates/kageha-harness/tests/workspace_knowledge_migration_e2e.mjs
npm --prefix frontend test -- --run src/components/Sidebar/KnowledgePanel.test.tsx
