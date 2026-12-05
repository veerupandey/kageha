#!/usr/bin/env bash
# Package the verified Apple silicon release as a drag-install disk image.
set -euo pipefail
umask 022

usage() {
  cat <<'HELP'
Usage: scripts/package_macos_app.sh --archive PATH --output NEW_DIR --version X.Y.Z \
    [--ad-hoc | --notarize --qualification-receipt PATH]

Keep kageha-macos-arm64.tar.gz and its matching .sha256 file together.
--ad-hoc   Build a local test image that uses an ad-hoc app signature.
--notarize Sign and submit the distribution image to Apple's notary service.
           Use an archive built from the same clean, version-tagged checkout.
           Pass mac-browser-qualification.json from that release build's Actions artifact.
           Set KAGEHA_MACOS_SIGN_IDENTITY to a Developer ID Application
           certificate fingerprint and KAGEHA_MACOS_NOTARY_PROFILE to a
           notarytool Keychain profile.
HELP
}
fail() { printf 'Kageha macOS packaging: %s\n' "$*" >&2; exit 1; }

archive='' output='' version='' mode='' qualification_receipt=''
while (($#)); do
  case "$1" in
    --archive|--output|--version|--qualification-receipt)
      (($# > 1)) && [[ -n "$2" && "$2" != --* ]] || fail "$1 needs a value."
      case "$1" in
        --archive) archive=$2 ;;
        --output) output=$2 ;;
        --version) version=$2 ;;
        --qualification-receipt) qualification_receipt=$2 ;;
      esac
      shift 2 ;;
    --ad-hoc|--notarize)
      [[ -z "$mode" ]] || fail 'Select one signing mode.'
      mode=$1
      shift ;;
    -h|--help) usage; exit 0 ;;
    *) fail "Unknown argument: $1" ;;
  esac
done
[[ -n "$archive" && -n "$output" && -n "$mode" ]] || { usage >&2; exit 2; }
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail 'Use a version with three numeric components.'
if [[ "$mode" == --notarize ]]; then
  [[ -f "$qualification_receipt" && ! -L "$qualification_receipt" ]] ||
    fail 'Pass --qualification-receipt from the release build that qualified the Mac archive.'
elif [[ -n "$qualification_receipt" ]]; then
  fail '--qualification-receipt applies to --notarize.'
fi
[[ "$(uname -s)" == Darwin && "$(uname -m)" == arm64 ]] || fail 'Build on an Apple silicon Mac.'
command -v node >/dev/null 2>&1 || fail 'Install Node.js to run the packaged app check.'
native=kageha-macos-arm64
[[ "${archive##*/}" == "$native.tar.gz" && -f "$archive" && ! -L "$archive" ]] ||
  fail "Select the regular release file $native.tar.gz."
[[ -f "$archive.sha256" && ! -L "$archive.sha256" ]] || fail 'The matching .sha256 file is missing.'
[[ ! -e "$output" && ! -L "$output" ]] || fail 'Choose a new output directory.'
parent=$(cd -- "$(dirname -- "$output")" && pwd -P) || fail 'Create the parent of the output directory first.'
output="$parent/$(basename -- "$output")"
repo=$(cd -- "$(dirname -- "$0")/.." && pwd -P)

if [[ "$mode" == --notarize ]]; then
  signing_head=$(git -C "$repo" rev-parse --verify 'HEAD^{commit}') || fail 'Use a Git checkout to sign a release.'
  signing_changes=$(git -C "$repo" status --porcelain --untracked-files=normal)
fi

stage=$(mktemp -d "$parent/.kageha-macos.XXXXXXXX")
mountpoint="$stage/mounted"
cleanup() {
  if [[ -d "$mountpoint" && "$(/usr/bin/stat -f %d "$mountpoint")" != "$(/usr/bin/stat -f %d "$stage")" ]]; then
    /usr/bin/hdiutil detach "$mountpoint" -quiet || {
      printf 'Could not detach the test image. Staging retained at %s\n' "$stage" >&2
      return
    }
  fi
  rm -rf "$stage"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP

cp -c "$archive" "$stage/$native.tar.gz"
archive_checksum=$(cd "$stage" && /usr/bin/shasum -a 256 "$native.tar.gz")
printf '%s\n' "$archive_checksum" | cmp -s - "$archive.sha256" ||
  fail 'Release checksum did not match the archive and its filename.'
if [[ "$mode" == --notarize ]]; then
  cp -c "$qualification_receipt" "$stage/qualification.json"
  if ! node - "$stage/qualification.json" "${archive_checksum%% *}" "$signing_head" <<'NODE'
const [file, archiveSha256, revision] = process.argv.slice(2);
try {
  const receipt = JSON.parse(require('node:fs').readFileSync(file, 'utf8'));
  if (receipt?.passed !== true || receipt.archiveSha256 !== archiveSha256 || receipt.revision !== revision) {
    process.exitCode = 1;
  }
} catch {
  process.exitCode = 1;
}
NODE
  then
    fail 'The Mac browser qualification receipt must record a passing run for this archive and checkout.'
  fi
fi
/usr/bin/tar -tzf "$stage/$native.tar.gz" > "$stage/archive-files"
while IFS= read -r entry; do
  case "$entry" in "$native"|"$native/"*) ;; *) fail 'The release archive has an unexpected root.' ;; esac
  case "/$entry/" in *'/../'*|*'/./'*) fail 'The release archive has an invalid file path.' ;; esac
done < "$stage/archive-files"
/usr/bin/tar -xzf "$stage/$native.tar.gz" --no-same-owner --no-same-permissions -C "$stage"
payload="$stage/$native"
[[ -d "$payload" ]] || fail 'The release archive has no payload directory.'
symlink=$(find "$payload" -type l -print -quit) || fail 'Could not inspect the extracted release archive.'
[[ -z "$symlink" ]] || fail 'The release archive contains an unexpected symbolic link.'

launcher="$repo/packaging/macos/Launcher.swift"
if [[ "$mode" == --notarize ]]; then
  info="$payload/RELEASE-INFO"
  [[ -f "$info" ]] || fail 'The archive is missing RELEASE-INFO. Rebuild it from the release tag.'
  {
    IFS= read -r revision &&
    IFS= read -r tag &&
    IFS= read -r target &&
    IFS= read -r checkout
  } < "$info" || fail 'The archive has incomplete RELEASE-INFO.'
  [[ "$checkout" == checkout=clean ]] || fail 'Build the archive from a clean release checkout before notarizing.'
  [[ "$target" == target=macos-arm64 ]] || fail 'The archive must record target=macos-arm64.'
  [[ "$revision" =~ ^revision=([0-9a-f]{40}|[0-9a-f]{64})$ ]] ||
    fail 'The archive must record its Git revision in RELEASE-INFO.'
  [[ "$revision" == "revision=$signing_head" ]] || fail 'The archive revision does not match the signing checkout HEAD.'
  [[ "$tag" == tag=* ]] || fail 'The archive must record its release tag in RELEASE-INFO.'
  tag=${tag#tag=}
  case "$tag" in
    "$version"|"v$version"|"$version-"?*|"v$version-"?*) ;;
    *) fail 'The archive tag does not match the requested app version.' ;;
  esac
  git -C "$repo" check-ref-format "refs/tags/$tag" ||
    fail 'The archive records an invalid Git tag.'
  tag_commit=$(git -C "$repo" rev-parse --verify "refs/tags/$tag^{commit}" 2>/dev/null) ||
    fail 'The archive release tag is missing from the signing checkout.'
  [[ "$tag_commit" == "$signing_head" ]] || fail 'The archive tag does not point to the signing checkout HEAD.'
  [[ -z "$signing_changes" ]] || fail 'The signing checkout must be clean before notarizing.'
  launcher="$stage/Launcher.swift"
  git -C "$repo" show "$signing_head:packaging/macos/Launcher.swift" > "$launcher" ||
    fail 'The release tag does not contain the Mac launcher.'

  identity=${KAGEHA_MACOS_SIGN_IDENTITY:-}
  profile=${KAGEHA_MACOS_NOTARY_PROFILE:-}
  [[ "$identity" =~ ^[A-Fa-f0-9]{40}$ && -n "$profile" ]] ||
    fail 'Set a Developer ID Application fingerprint and a notarytool Keychain profile.'
  signer=$(/usr/bin/security find-identity -v -p codesigning |
    awk -v fingerprint="$identity" 'toupper($2) == toupper(fingerprint) && /"Developer ID Application:/')
  [[ "$signer" =~ \(([A-Z0-9]{10})\) ]] ||
    fail 'The selected Developer ID Application certificate and private key are unavailable.'
  team=${BASH_REMATCH[1]}
  identifier=ai.kageha.app
  title=Kageha
  image=$native.dmg
  sign=(--force --sign "$identity" --timestamp --options runtime)
else
  identifier=ai.kageha.app.local-test
  title='Kageha Local Test'
  image=$native-local-test.dmg
  sign=(--force --sign - --timestamp=none --options runtime)
fi

app="$stage/image/Kageha.app"
contents="$app/Contents"
macos="$contents/MacOS"
resources="$contents/Resources"
helpers="$contents/Helpers"
mkdir -p "$macos" "$helpers"
mv "$payload" "$resources"
mv "$resources/bin" "$stage/native-bin"
mkdir "$resources/bin"
binaries=(kageha kageha-loop kageha-shell-service kageha-browser kageha-runtime-service)
for name in "${binaries[@]}"; do
  binary="$stage/native-bin/$name"
  [[ -f "$binary" && -x "$binary" && "$(/usr/bin/file -b "$binary")" == 'Mach-O 64-bit executable arm64'* ]] ||
    fail "Expected Apple silicon executable bin/$name."
  installed=$name
  # The app launcher and Rust CLI need distinct names on case-insensitive volumes.
  if [[ "$name" == kageha ]]; then installed=kageha-cli; fi
  mv "$binary" "$macos/$installed"
  ln -s "../../MacOS/$installed" "$resources/bin/$name"
  /usr/bin/codesign "${sign[@]}" --identifier "$identifier.$name" "$macos/$installed"
done
rmdir "$stage/native-bin" || fail 'The native release contains unexpected entries in bin/.'

helper_name='Kageha Computer.app'
helper_resource="$resources/share/kageha/macos/$helper_name"
helper="$helpers/$helper_name"
[[ -d "$helper_resource" && "$(/usr/bin/plutil -extract CFBundleIdentifier raw -o - "$helper_resource/Contents/Info.plist")" == ai.kageha.computer ]] ||
  fail 'The release archive does not contain the expected Kageha Computer helper.'
/usr/bin/codesign --verify --strict "$helper_resource"
mv "$helper_resource" "$helper"
ln -s "../../../../Helpers/$helper_name" "$helper_resource"
/usr/bin/codesign "${sign[@]}" "$helper"
/usr/bin/codesign --verify --strict "$helper"

/usr/bin/xcrun swiftc -O -framework AppKit -target arm64-apple-macos14.0 \
  "$launcher" -o "$macos/Kageha"
favicon="$resources/share/kageha/webui/favicon.svg"
[[ -f "$favicon" ]] || fail 'The release archive is missing the Kageha favicon.'
iconset="$stage/Kageha.iconset"
mkdir "$iconset"
for size in 16 32 128 256 512; do
  /usr/bin/sips -s format png -z "$size" "$size" "$favicon" \
    --out "$iconset/icon_${size}x${size}.png" >/dev/null
  retina=$((size * 2))
  /usr/bin/sips -s format png -z "$retina" "$retina" "$favicon" \
    --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
/usr/bin/iconutil -c icns "$iconset" -o "$resources/Kageha.icns"
cat > "$contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>$identifier</string>
  <key>CFBundleName</key><string>Kageha</string>
  <key>CFBundleDisplayName</key><string>$title</string>
  <key>CFBundleExecutable</key><string>Kageha</string>
  <key>CFBundleIconFile</key><string>Kageha.icns</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
</dict>
</plist>
PLIST
/usr/bin/plutil -lint "$contents/Info.plist"
/usr/bin/codesign "${sign[@]}" "$app"
/usr/bin/codesign --verify --deep --strict "$app"
ln -s /Applications "$stage/image/Applications"
/usr/bin/hdiutil create -quiet -srcfolder "$stage/image" -volname "$title" -format UDZO "$stage/$image"

if [[ "$mode" == --notarize ]]; then
  details=$(/usr/bin/codesign --display --verbose=4 "$app" 2>&1)
  [[ "$details" == *'Authority=Developer ID Application:'* && "$details" == *"TeamIdentifier=$team"* ]] ||
    fail 'The app signature is missing the selected Developer ID team.'
  helper_team=$(/usr/bin/codesign --display --verbose=4 "$helper" 2>&1 | sed -n 's/^TeamIdentifier=//p')
  [[ "$helper_team" == "$team" ]] || fail 'The Computer helper signature belongs to a different team.'
  /usr/bin/codesign --sign "$identity" --timestamp --identifier "$identifier.disk-image" "$stage/$image"
  /usr/bin/codesign --verify --strict "$stage/$image"
fi

if [[ "$mode" == --notarize ]]; then
  /usr/bin/xcrun notarytool submit "$stage/$image" --keychain-profile "$profile" \
    --wait --timeout 20m --output-format json > "$stage/notary.json" || {
      cat "$stage/notary.json" >&2
      fail 'Notarization did not complete.'
    }
  status=$(/usr/bin/plutil -extract status raw -o - "$stage/notary.json")
  [[ "$status" == Accepted ]] || { cat "$stage/notary.json" >&2; fail 'Apple did not accept notarization.'; }
  printf 'Apple notarization accepted (%s).\n' "$(/usr/bin/plutil -extract id raw -o - "$stage/notary.json")"
  /usr/bin/xcrun stapler staple "$stage/$image"
  /usr/bin/xcrun stapler validate "$stage/$image"
  /usr/sbin/spctl --assess --type open --context context:primary-signature --verbose "$stage/$image"
fi
rm -rf -- "$stage/image"

# Exercise an installed copy from the final image, including the staple when present.
mkdir "$mountpoint" "$stage/installed"
installed="$stage/installed/Kageha.app"
/usr/bin/hdiutil attach -quiet -readonly -nobrowse -mountpoint "$mountpoint" "$stage/$image"
[[ "$(readlink "$mountpoint/Applications")" == /Applications ]] || fail 'The image is missing the Applications shortcut.'
/usr/bin/ditto "$mountpoint/Kageha.app" "$installed"
/usr/bin/hdiutil detach "$mountpoint" -quiet
/usr/bin/codesign --verify --deep --strict "$installed"
installed_helper="$installed/Contents/Helpers/$helper_name"
[[ "$(/usr/bin/plutil -extract CFBundleIdentifier raw -o - "$installed_helper/Contents/Info.plist")" == ai.kageha.computer ]] ||
  fail 'The installed Computer helper has a different bundle identifier.'
[[ "$(readlink "$installed/Contents/Resources/share/kageha/macos/$helper_name")" == "../../../../Helpers/$helper_name" ]] ||
  fail 'The installed Computer helper is not linked from the archive resource path.'
KAGEHA_TEST_HTTPS=0 node "$repo/packaging/check-release.mjs" "$installed"

(
  cd "$stage"
  /usr/bin/shasum -a 256 "$image" > "$image.sha256"
)
mkdir "$output"
mv "$stage/$image" "$stage/$image.sha256" "$output/"
printf 'Built %s/%s\n' "$output" "$image"
