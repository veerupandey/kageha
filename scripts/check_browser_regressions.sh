#!/usr/bin/env bash
# Deterministic browser and approval checks. The fixture supplies the model.
set -euo pipefail
cd "$(dirname "$0")/.."
source "$PWD/scripts/rust_acceptance_env.sh"
if [[ -z "${KAGEHA_LOOP_BIN:-}" || -z "${KAGEHA_BROWSER_BIN:-}" || -z "${KAGEHA_RUNTIME_BIN:-}" ]]; then
  cargo build --locked -p kageha-loop -p kageha-browser -p kageha-runtime-service --bins
  export KAGEHA_LOOP_BIN="$CARGO_TARGET_DIR/debug/kageha-loop"
  export KAGEHA_BROWSER_BIN="$CARGO_TARGET_DIR/debug/kageha-browser"
  export KAGEHA_RUNTIME_BIN="$CARGO_TARGET_DIR/debug/kageha-runtime-service"
fi
for suite in profile-permissions panel-steering tab-lifecycle recovery-guidance; do
  node crates/kageha-loop/tests/webui_browser_e2e.mjs "--$suite"
done
for suite in searchable-select late-saved-proof form-handoff submission-review ashby-submission; do
  node crates/kageha-loop/tests/webui_browser_e2e.mjs --private-only "--$suite"
done
node crates/kageha-loop/tests/webui_browser_e2e.mjs --private-only --durable-handoff --restart-handoff-host
managed_browser="${KAGEHA_TEST_MANAGED_BROWSER:-${KAGEHA_CHROMIUM:-${CHROMIUM_BIN:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}}}"
CHROMIUM_BIN="$managed_browser" node crates/kageha-browser/tests/dead_selected_tab.mjs
CHROMIUM_BIN="$managed_browser" node crates/kageha-browser/bench/upload-recovery.mjs
KAGEHA_TEST_MANAGED_BROWSER="$managed_browser" node crates/kageha-loop/tests/browser_two_draft_restart_e2e.mjs
KAGEHA_TEST_MANAGED_BROWSER="$managed_browser" node crates/kageha-loop/tests/browser_two_draft_restart_e2e.mjs --reject-form-reload
node crates/kageha-loop/tests/research_recovery_e2e.mjs
KAGEHA_RESEARCH_BRIDGE=1 node crates/kageha-loop/tests/research_recovery_e2e.mjs
for suite in webui_credentials account_access account_mcp; do
  node "crates/kageha-loop/tests/${suite}_e2e.mjs"
done
node crates/kageha-loop/tests/account_mcp_e2e.mjs --outlook
for scenario in independent stall restart; do
  KAGEHA_DENIAL_CASE="$scenario" node crates/kageha-runtime-service/tests/approvals_e2e.mjs --unchanged-denial
done
