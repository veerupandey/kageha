#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if [[ $# -gt 1 || $# -eq 1 && "$1" != --audit-only ]]; then
  printf 'Usage: %s [--audit-only]\n' "$0" >&2
  exit 2
fi
cargo run --locked -p xtask -- cutover-audit |
  node -e 'const audit=JSON.parse(require("fs").readFileSync(0,"utf8")); console.log(JSON.stringify(audit,null,2)); if (!audit.python_free_backend_ready) process.exit(1)'
if [[ $# -eq 0 ]]; then
  cargo test --locked -p kageha-runtime -p kageha-models -p kageha-workspace -p xtask
fi
