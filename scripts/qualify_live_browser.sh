#!/usr/bin/env bash
# Qualify the exact shipped archive, or build the current checkout for a nightly run.
set -euo pipefail
if [[ $# -ne 2 ]]; then
  echo "Usage: $0 <archive.tar.gz|--nightly> <report-directory>" >&2
  exit 2
fi
candidate="$1"
reports="$2"
case "$candidate" in /*|--nightly) ;; *) candidate="$PWD/$candidate" ;; esac
case "$reports" in /*) ;; *) reports="$PWD/$reports" ;; esac
cd "$(dirname "$0")/.."
mkdir -p "$reports"
prepare=$(mktemp -d)
trap 'rm -rf "$prepare"' EXIT
if [[ "$candidate" == "--nightly" ]]; then
  export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/browser-qualification}"
  scripts/package_release.sh "$prepare/package"
  set -- "$prepare"/package/kageha-macos-*.tar.gz
  [[ $# -eq 1 && -f "$1" ]]
  candidate="$1"
fi
archive_hash=$(shasum -a 256 "$candidate" | awk '{print $1}')
tar -xzf "$candidate" -C "$prepare"
set -- "$prepare"/kageha-*/bin/kageha-loop
[[ $# -eq 1 && -x "$1" ]]
revision=$(git rev-parse HEAD)
if ! IFS= read -r packaged_revision < "${1%/bin/*}/RELEASE-INFO" || [[ "$packaged_revision" != "revision=$revision" ]]; then
  echo 'The candidate archive must record the checkout revision used for qualification.' >&2
  exit 1
fi
export KAGEHA_LOOP_BIN="$1"
export KAGEHA_BROWSER_BIN="${1%/*}/kageha-browser"
export KAGEHA_TEST_RESOURCE_DIR="${1%/bin/*}/share/kageha"
chromium="${KAGEHA_TEST_MANAGED_BROWSER:-${KAGEHA_CHROMIUM:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}}"

node -e 'const fs=require("node:fs"); const [destination,commit,archiveSha256]=process.argv.slice(1); fs.writeFileSync(destination,JSON.stringify({commit,archiveSha256},null,2)+"\n",{flag:"wx"});' "$reports/candidate.json" "$revision" "$archive_hash"

CHROMIUM_BIN="$chromium" node crates/kageha-browser/tests/lean_browser_live.mjs
CHROMIUM_BIN="$chromium" node crates/kageha-browser/tests/shared_profiles.mjs
CHROMIUM_BIN="$chromium" node crates/kageha-browser/tests/dead_selected_tab.mjs
CHROMIUM_BIN="$chromium" node crates/kageha-browser/tests/http_api.mjs
CHROMIUM_BIN="$chromium" node crates/kageha-browser/tests/mcp.mjs
node crates/kageha-browser/tests/polling.mjs
KAGEHA_CHROMIUM="$chromium" node crates/kageha-loop/tests/lean_browser_e2e.mjs

node - "$reports/candidate.json" "$reports/receipt.json" <<'NODE'
const assert = require("node:assert/strict");
const fs = require("node:fs");
const candidate = require(process.argv[2]);
assert.match(candidate.commit, /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/);
assert.match(candidate.archiveSha256, /^[a-f0-9]{64}$/);
const receipt = {
  commit: candidate.commit,
  archiveSha256: candidate.archiveSha256,
  checks: [
    "lean_browser_live",
    "shared_profiles",
    "dead_selected_tab",
    "http_api",
    "mcp",
    "polling",
    "lean_browser_e2e",
  ],
  passed: true,
};
fs.writeFileSync(process.argv[3], JSON.stringify(receipt, null, 2) + "\n", { flag: "wx", mode: 0o600 });
NODE
