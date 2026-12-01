#!/usr/bin/env bash
# Bundle the single-owner phone gateway and both web interfaces for Linux.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $(uname -s) == Darwin ]]; then
  # Keep Linux build products and dependencies off the working tree.
  out=${1:-dist}
  mkdir -p "$out"
  out=$(cd "$out" && pwd)
  scratch=$(docker volume create)
  trap 'docker volume rm "$scratch" >/dev/null' EXIT
  mount=(--rm -v "$scratch:/src" -w /src)
  node_image=node:24-bookworm-slim
  git ls-files -z --cached --others --exclude-standard -- \
    Cargo.toml Cargo.lock crates xtask frontend resources integrations/{channels,personal,whatsapp-qr} \
    scripts/package_personal_linux.sh packaging/linux/kageha-linux-session LICENSE |
    while IFS= read -r -d '' path; do
      if [[ -f $path || -L $path ]]; then printf '%s\0' "$path"; fi
    done | COPYFILE_DISABLE=1 tar --no-xattrs --no-acls --no-fflags --no-recursion --null -T - -cf - |
    docker run "${mount[@]}" -i "$node_image" tar xf -
  docker run "${mount[@]}" --cpus 4 --memory 4g --memory-swap 4g \
    -e CARGO_BUILD_JOBS=4 rust:1.100-bookworm cargo build --locked --release \
    -p kageha-loop -p kageha-browser -p kageha-workspace -p kageha-personal
  docker run "${mount[@]}" --cpus 2 --memory 2g --memory-swap 2g -v "$out:/release" \
    "$node_image" bash -ec '
      npm --prefix frontend ci
      npm --prefix frontend run build
      npm --prefix frontend run build:personal
      for app in personal whatsapp-qr; do npm --prefix "integrations/$app" ci --omit=dev; done
      bash scripts/package_personal_linux.sh --package-built /release
    '
  exit
fi
if [[ $(uname -s) != Linux ]]; then
  echo "Run inside a Linux builder with Node.js 24 and Rust stable." >&2
  exit 1
fi
mode=build
if [[ ${1:-} == --package-built ]]; then mode=assemble; shift; fi
out=${1:-dist}
case "$(uname -m)" in
  aarch64) arch=arm64 ;;
  x86_64) arch=x64 ;;
  *) echo "Unsupported Linux architecture" >&2; exit 1 ;;
esac
name="kageha-personal-linux-$arch"
mkdir -p "$out"
out=$(cd "$out" && pwd)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
root="$stage/$name"
mkdir -p "$root"/{target/release,integrations,frontend,resources}
if [[ $mode == build ]]; then
  cargo build --locked --release -p kageha-loop -p kageha-browser -p kageha-workspace -p kageha-personal
  npm --prefix frontend ci
  npm --prefix frontend run build
  npm --prefix frontend run build:personal
  for app in personal whatsapp-qr; do npm --prefix "integrations/$app" ci --omit=dev; done
fi
for bin in kageha-loop kageha-browser kageha-shell-service kageha-personal; do
  install -m 755 "${KAGEHA_RELEASE_DIR:-${CARGO_TARGET_DIR:-target}/release}/$bin" "$root/target/release/"
done
for ui in dist dist-personal; do
  test -s "frontend/$ui/index.html"
  cp -R "frontend/$ui" "$root/frontend/"
done
cp -R resources/models.yaml resources/skills "$root/resources/"
cp LICENSE "$root/"
install -D -m 755 packaging/linux/kageha-linux-session "$root/packaging/linux/kageha-linux-session"
install -D -m 644 integrations/channels/whatsapp.mjs "$root/integrations/channels/whatsapp.mjs"
for app in personal whatsapp-qr; do
  src="integrations/$app"
  dest="$root/$src"
  mkdir -p "$dest"
  # An installed or paired instance belongs outside the distribution.
  cp -R "$src"/{node_modules,package.json,package-lock.json} "$dest/"
  for file in "$src"/*.mjs; do
    case "$file" in */test.mjs|*.test.mjs|*/browser-acceptance.mjs) continue ;; esac
    install -m 644 "$file" "$dest/"
  done
done
cp integrations/personal/README.md "$root/integrations/personal/"
tar -czf "$stage/$name.tar.gz" -C "$stage" "$name"
(cd "$stage" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
mv "$stage/$name.tar.gz" "$stage/$name.tar.gz.sha256" "$out/"
