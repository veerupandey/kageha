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
export KAGEHA_EVAL_REPORT_DIR="$reports"
export KAGEHA_EVAL_MODEL=gpt-codex-6-luna
export KAGEHA_EVAL_PARALLEL="${KAGEHA_EVAL_PARALLEL:-3}"
prepare=$(mktemp -d)
trap 'rm -rf "$prepare"' EXIT
if [[ "$candidate" == "--nightly" ]]; then
  export KAGEHA_EVAL_ACTIVE_SECONDS=480
  export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/browser-qualification}"
  scripts/package_release.sh "$prepare/package"
  set -- "$prepare"/package/kageha-macos-*.tar.gz
  [[ $# -eq 1 && -f "$1" ]]
  candidate="$1"
else
  export KAGEHA_EVAL_ACTIVE_SECONDS=135
fi
archive_hash=$(shasum -a 256 "$candidate" | awk '{print $1}')
tar -xzf "$candidate" -C "$prepare"
set -- "$prepare"/kageha-*/bin/kageha-loop
[[ $# -eq 1 && -x "$1" ]]
export KAGEHA_LOOP_BIN="$1"
export KAGEHA_BROWSER_BIN="${1%/*}/kageha-browser"
export KAGEHA_TEST_RESOURCE_DIR="${1%/bin/*}/share/kageha"
export KAGEHA_EVAL_MODELS_FILE="${1%/bin/*}/share/kageha/models.yaml"
node -e 'const fs=require("node:fs"); const [destination,commit,archiveSha256]=process.argv.slice(1); fs.writeFileSync(destination,JSON.stringify({commit,archiveSha256},null,2)+"\n",{flag:"wx"});' "$reports/candidate.json" "$(git rev-parse HEAD)" "$archive_hash"
node crates/kageha-loop/tests/browser_recovery_matrix.mjs --heldout-combobox
node - "$reports/report.json" <<'NODE'
const assert = require("node:assert/strict");
const report = require(process.argv[2]);
assert(report.finishedAt && report.heldout && report.runs.length === 5);
for (const trial of report.runs) {
  const m = trial.metrics;
  assert(m?.verified && m.saves === 1 && m.readbacks === 1 && m.matchingValues,
    `Failed qualification for ${trial.variant} seed ${trial.seed}`);
  assert(!m.wrongTab && !m.duplicate && !m.unprovedSuccess && m.modelFallbacks.length === 0);
}
NODE
