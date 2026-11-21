#!/usr/bin/env bash
# Keep the newest KEEP deploy backups under the live Kageha state dir; list the rest.
# Dry run by default. Pass --apply to delete. Usage: prune_live_backups.sh [--apply] [KEEP]
set -euo pipefail
apply=false; [[ "${1:-}" == --apply ]] && { apply=true; shift; }
keep="${1:-10}"
dir="${KAGEHA_BACKUPS:-$HOME/.kageha/rust-native-browser-live/backups}"
[[ -d "$dir" ]] || { echo "No backups dir: $dir"; exit 0; }
ls -1t "$dir" | tail -n +"$((keep + 1))" | while IFS= read -r name; do
  if $apply; then rm -rf -- "${dir:?}/$name" && echo "removed $name"; else du -sh -- "$dir/$name"; fi
done
$apply || echo "Dry run: kept newest $keep in $dir. Re-run with --apply to delete the entries above."
