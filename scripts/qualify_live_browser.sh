#!/usr/bin/env bash
# Qualify the exact shipped archive, or build the current checkout for a nightly run.
set -euo pipefail
mode=live-browser
if [[ "${1:-}" == --preflight-only ]]; then
  mode=preflight-only
  shift
fi
if [[ $# -ne 2 ]]; then
  echo "Usage: $0 [--preflight-only] <kageha-macos-arm64.tar.gz|--nightly> <report-directory>" >&2
  exit 2
fi
fail() { printf '%s\n' "$*" >&2; exit 1; }
candidate="$1"
reports="$2"
case "$candidate" in /*|--nightly) ;; *) candidate="$PWD/$candidate" ;; esac
case "$reports" in /*) ;; *) reports="$PWD/$reports" ;; esac
cd "$(dirname "$0")/.."
revision=$(git rev-parse --verify 'HEAD^{commit}')
check_checkout() {
  local changes
  changes=$(git status --porcelain --untracked-files=normal) || fail 'Could not inspect the qualification checkout.'
  [[ -z "$changes" && "$(git rev-parse --verify 'HEAD^{commit}')" == "$revision" ]] ||
    fail 'Use a clean and unchanged checkout for browser qualification.'
}
check_checkout
[[ ! -e "$reports/report.json" && ! -L "$reports/report.json" ]] || fail 'Use a fresh report directory.'
export KAGEHA_EVAL_REPORT_DIR="$reports"
export KAGEHA_EVAL_MODEL=gpt-codex-6-luna
export KAGEHA_EVAL_PARALLEL="${KAGEHA_EVAL_PARALLEL:-3}"
prepare=$(mktemp -d)
trap 'rm -rf "$prepare"' EXIT
name=kageha-macos-arm64
if [[ "$candidate" == "--nightly" ]]; then
  [[ "$(uname -s):$(uname -m)" == Darwin:arm64 ]] || fail 'Build the nightly archive on an Apple silicon Mac.'
  export KAGEHA_EVAL_ACTIVE_SECONDS=480
  export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/browser-qualification}"
  scripts/package_release.sh "$prepare/package"
  candidate="$prepare/package/$name.tar.gz"
else
  export KAGEHA_EVAL_ACTIVE_SECONDS=135
fi
[[ "${candidate##*/}" == "$name.tar.gz" && -f "$candidate" && ! -L "$candidate" ]] ||
  fail "Select the regular release archive $name.tar.gz."
[[ -f "$candidate.sha256" && ! -L "$candidate.sha256" ]] || fail 'Keep the original .sha256 sidecar beside the archive.'
archive="$prepare/$name.tar.gz"
cp "$candidate" "$archive"
checksum=$(cd "$prepare" && shasum -a 256 "$name.tar.gz")
printf '%s\n' "$checksum" | cmp -s - "$candidate.sha256" || fail 'Archive checksum or sidecar filename does not match.'
archive_hash=${checksum%% *}
tar -xOf "$archive" "$name/RELEASE-INFO" > "$prepare/info" || fail 'Archive RELEASE-INFO is missing.'
{
  IFS= read -r archive_revision && IFS= read -r tag &&
  IFS= read -r target && IFS= read -r checkout &&
  ! IFS= read -r extra && [[ -z "$extra" ]]
} < "$prepare/info" || fail 'Archive RELEASE-INFO has an unexpected format.'
[[ "$archive_revision" == "revision=$revision" ]] || fail 'Archive revision does not match qualification checkout HEAD.'
[[ "$tag" == tag=* && "$target" == target=macos-arm64 ]] || fail 'Archive RELEASE-INFO must specify the macos-arm64 target.'
[[ "$checkout" == checkout=clean ]] || fail 'Archive RELEASE-INFO must record a clean source checkout.'
tar -xzf "$archive" --no-same-owner --no-same-permissions -C "$prepare"
export KAGEHA_LOOP_BIN="$prepare/$name/bin/kageha-loop"
export KAGEHA_BROWSER_BIN="$prepare/$name/bin/kageha-browser"
export KAGEHA_TEST_RESOURCE_DIR="$prepare/$name/share/kageha"
export KAGEHA_EVAL_MODELS_FILE="$KAGEHA_TEST_RESOURCE_DIR/models.yaml"
for binary in "$KAGEHA_LOOP_BIN" "$KAGEHA_BROWSER_BIN"; do
  [[ -f "$binary" && -x "$binary" && ! -L "$binary" ]] || fail "Missing packaged executable: ${binary##*/}."
  case "$(file -b "$binary")" in
    'Mach-O 64-bit '*arm64*executable*|'Mach-O 64-bit '*executable*arm64*) ;;
    *) fail "Expected a macOS arm64 executable: ${binary##*/}." ;;
  esac
done
[[ -r "$KAGEHA_EVAL_MODELS_FILE" ]] || fail 'Packaged models.yaml is missing.'
check_checkout
mkdir -p "$reports"
node - "$reports/candidate.json" "${archive_revision#revision=}" "$archive_hash" "$mode" "${tag#tag=}" <<'NODE'
const fs = require("node:fs");
const [destination, commit, archiveSha256, mode, tag] = process.argv.slice(2);
const candidate = {commit, archiveSha256, mode, tag, target: "macos-arm64", checkout: "clean"};
fs.writeFileSync(destination, JSON.stringify(candidate, null, 2) + "\n", {flag: "wx"});
NODE
if [[ "$mode" == preflight-only ]]; then
  printf 'Archive provenance verified. Live browser qualification remains pending.\n'
  exit 0
fi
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
