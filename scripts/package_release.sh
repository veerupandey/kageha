#!/usr/bin/env bash
# Build a relocatable native archive from this checkout.
set -euo pipefail
cd "$(dirname "$0")/.."
revision=$(git rev-parse HEAD)
tag=$(git describe --tags --exact-match "$revision" 2>/dev/null || true)
checkout_changes=$(git status --porcelain --untracked-files=normal)
checkout_state=clean
if [[ -n "$checkout_changes" ]]; then checkout_state=dirty; fi
out=${1:-dist}
mkdir -p "$out"
out=$(cd "$out" && pwd)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
os=$(uname -s)
arch=$(uname -m)
case "$os" in Darwin) platform=macos ;; Linux) platform=linux ;; *) echo "Unsupported OS: $os" >&2; exit 1 ;; esac
case "$arch" in arm64|aarch64) arch=arm64 ;; x86_64) arch=x64 ;; *) echo "Unsupported architecture: $arch" >&2; exit 1 ;; esac
name="kageha-$platform-$arch"
root="$stage/$name"
mkdir -p "$root/bin" "$root/share/kageha/webui"
printf 'revision=%s\ntag=%s\ntarget=%s\ncheckout=%s\n' \
  "$revision" "$tag" "$platform-$arch" "$checkout_state" > "$root/RELEASE-INFO"
if [[ "$os" == Darwin ]]; then
  cargo build --locked --release -p kageha-loop --features computer --bin kageha --bin kageha-loop
  cargo build --locked --release -p kageha-browser --bin kageha-browser
else
  cargo build --locked --release -p kageha-loop -p kageha-browser --bin kageha --bin kageha-loop --bin kageha-browser
fi
npm --prefix frontend ci
KAGEHA_RELEASE_NOTICES=1 npm --prefix frontend run build -- --outDir "$root/share/kageha/webui" --sourcemap false
for bin in kageha kageha-loop kageha-browser; do
  install -m 755 "${CARGO_TARGET_DIR:-target}/release/$bin" "$root/bin/$bin"
done
if [[ "$os" == Linux ]]; then
  cargo build --locked --release -p kageha-computer --bin kageha-computer
  install -m 755 "${CARGO_TARGET_DIR:-target}/release/kageha-computer" "$root/bin/"
  if command -v gcc >/dev/null 2>&1 && pkg-config --exists gtk+-3.0 webkit2gtk-4.1 x11 2>/dev/null; then
    gcc -O2 crates/kageha-computer/native/linux_overlay.c -o "$root/bin/kageha-linux-overlay" $(pkg-config --cflags --libs gtk+-3.0 webkit2gtk-4.1 x11)
  fi
fi
# Use the same checkout for Rust, the UI, and the tracked resources.
git ls-files -z -- resources/models.yaml resources/skills |
  COPYFILE_DISABLE=1 tar -c --null -T - |
  tar -x --strip-components 1 -C "$root/share/kageha"
install -m 755 packaging/start "$root/start"
install -m 644 LICENSE README.md SECURITY.md "$root/"
install -m 644 crates/kageha-loop/assets/carousel/OFL-Source*.txt "$root/"
mkdir -p "$root/docs/assets"
install -m 644 docs/assets/{kageha-system-map.excalidraw,kageha-system-map.svg} "$root/docs/assets/"
for media in docs/assets/kageha-demo.gif docs/assets/kageha-demo.mp4 docs/assets/kageha-hero.png docs/assets/kageha-demo-question.png docs/assets/kageha-demo-verify.png; do
  if [[ -f "$media" ]]; then install -m 644 "$media" "$root/docs/assets/"; fi
done
install -m 644 docs/{AGENTS,ARCHITECTURE,BROWSER,CAPABILITY_DISCOVERY,CHANNELS,CODEX_RUNTIME,KNOWN_LIMITATIONS,LINUX_DEPLOYMENT,MIGRATION,PERSISTENCE,SETUP,USAGE}.md "$root/docs/"
if [[ "$os" == Darwin ]]; then
  cp "$root/start" "$root/Start Kageha.command"
  cp "$root/start" "$root/Sign in.command"
  mkdir -p "$root/share/kageha/linux"
  install -m 755 packaging/linux/kageha-linux-session "$root/share/kageha/linux/"
else
  mkdir -p "$root/share/kageha/linux"
  install -m 644 packaging/linux/kageha.service packaging/linux/kageha.nginx.conf "$root/share/kageha/linux/"
  install -m 755 packaging/linux/kageha-linux-session "$root/bin/"
fi
node scripts/prepare_release_guides.mjs "$root"
node scripts/prepare_release_guides.mjs "$root" --check
node scripts/release_notices.mjs "$root"
"$root/bin/kageha" doctor --resources "$root/share/kageha"
COPYFILE_DISABLE=1 tar -czf "$stage/$name.tar.gz" -C "$stage" "$name"
(cd "$stage" && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256")
mv "$stage/$name.tar.gz" "$stage/$name.tar.gz.sha256" "$out/"
printf 'Built %s/%s.tar.gz\n' "$out" "$name"
