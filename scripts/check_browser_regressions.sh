#!/usr/bin/env bash
# Deterministic lean browser regression checks (real Chromium + real kageha-browser + real kageha-loop).
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
if [[ -z "${KAGEHA_LOOP_BIN:-}" || -z "${KAGEHA_BROWSER_BIN:-}" ]]; then
  cargo build --locked -p kageha-loop -p kageha-browser --bins
  export KAGEHA_LOOP_BIN="$CARGO_TARGET_DIR/debug/kageha-loop"
  export KAGEHA_BROWSER_BIN="$CARGO_TARGET_DIR/debug/kageha-browser"
fi
managed_browser="${KAGEHA_TEST_MANAGED_BROWSER:-${KAGEHA_CHROMIUM:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}}"
CHROMIUM_BIN="$managed_browser" node crates/kageha-browser/tests/lean_browser_live.mjs
CHROMIUM_BIN="$managed_browser" node crates/kageha-browser/tests/shared_profiles.mjs
CHROMIUM_BIN="$managed_browser" node crates/kageha-browser/tests/dead_selected_tab.mjs
KAGEHA_CHROMIUM="$managed_browser" node crates/kageha-loop/tests/lean_browser_e2e.mjs
for suite in account_access account_mcp; do
  KAGEHA_TEST_CHROMIUM="$managed_browser" node "crates/kageha-loop/tests/${suite}_e2e.mjs"
done
KAGEHA_TEST_CHROMIUM="$managed_browser" node crates/kageha-loop/tests/account_mcp_e2e.mjs --outlook
