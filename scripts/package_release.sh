#!/usr/bin/env bash
# Build a relocatable native archive from this checkout.
set -euo pipefail
cd "$(dirname "$0")/.."
revision=$(git rev-parse HEAD)
tag=$(git describe --tags --exact-match "$revision" 2>/dev/null || true)
checkout_state=clean
if [[ -n "$(git status --porcelain --untracked-files=normal)" ]]; then checkout_state=dirty; fi
out=${1:-dist}
mkdir -p "$out"
out=$(cd "$out" && pwd)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
os=$(uname -s)
arch=$(uname -m)
case "$os" in Darwin) platform=macos ;; Linux) platform=linux ;; *) echo "Unsupported OS: $os" >&2; exit 1 ;; esac
target=${CARGO_BUILD_TARGET:-}
case "$platform:$target" in
  *:) ;;
  linux:x86_64-unknown-linux-gnu) arch=x86_64 ;;
  linux:aarch64-unknown-linux-gnu) arch=arm64 ;;
  *) echo "Unsupported release target: $target on $platform" >&2; exit 1 ;;
esac
case "$arch" in arm64|aarch64) arch=arm64 ;; x86_64) arch=x64 ;; *) echo "Unsupported architecture: $arch" >&2; exit 1 ;; esac
release_dir="${CARGO_TARGET_DIR:-target}${target:+/$target}/release"
name="kageha-$platform-$arch"
root="$stage/$name"
mkdir -p "$root/bin" "$root/share/kageha/webui"
printf 'revision=%s\ntag=%s\ntarget=%s\ncheckout=%s\n' \
  "$revision" "$tag" "$platform-$arch" "$checkout_state" > "$root/RELEASE-INFO"
cargo build --locked --release -p kageha-harness -p kageha-loop -p kageha-workspace -p kageha-browser -p kageha-runtime-service \
  --bin kageha --bin kageha-loop --bin kageha-shell-service --bin kageha-browser --bin kageha-runtime-service
npm --prefix frontend ci
KAGEHA_RELEASE_NOTICES=1 npm --prefix frontend run build -- --outDir "$root/share/kageha/webui" --sourcemap false
for bin in kageha kageha-loop kageha-shell-service kageha-browser kageha-runtime-service; do
  install -m 755 "$release_dir/$bin" "$root/bin/$bin"
done
if [[ "$os" == Linux ]]; then
  cargo build --locked --release -p kageha-computer --bin kageha-computer
  install -m 755 "$release_dir/kageha-computer" "$root/bin/"
fi
# Only version-controlled resources belong in the distribution.
git archive HEAD:resources models.yaml skills | tar -x -C "$root/share/kageha"
install -m 755 packaging/start "$root/start"
install -m 644 LICENSE README.md "$root/"
install -m 644 crates/kageha-loop/assets/carousel/OFL-Source*.txt "$root/"
mkdir -p "$root/docs/assets"
install -m 644 docs/assets/kageha-browser-demo.png docs/assets/kageha-personal-demo.png \
  docs/assets/kageha-system-map.svg docs/assets/kageha-system-map.excalidraw "$root/docs/assets/"
install -m 644 docs/LINUX_DEPLOYMENT.md "$root/docs/"
if [[ "$os" == Darwin ]]; then
  cargo build --locked --release -p kageha-computer --bin kageha-computer
  mkdir -p "$root/share/kageha/macos"
  crates/kageha-computer/scripts/package_macos.sh \
    --binary "$(cd "$release_dir" && pwd)/kageha-computer" \
    --output "$root/share/kageha/macos/Kageha Computer.app" --ad-hoc
  cp "$root/start" "$root/Start Kageha.command"
  cp "$root/start" "$root/Sign in.command"
else
  mkdir -p "$root/share/kageha/linux"
  install -m 644 packaging/linux/kageha.service packaging/linux/kageha.nginx.conf "$root/share/kageha/linux/"
  install -m 755 packaging/linux/kageha-linux-session "$root/bin/"
fi
node scripts/release_notices.mjs "$root"
"$root/bin/kageha" doctor --resources "$root/share/kageha"
COPYFILE_DISABLE=1 tar -czf "$stage/$name.tar.gz" -C "$stage" "$name"
(cd "$stage" && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256")
mv "$stage/$name.tar.gz" "$stage/$name.tar.gz.sha256" "$out/"
printf 'Built %s/%s.tar.gz\n' "$out" "$name"
