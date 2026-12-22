#!/bin/sh
# Kageha installer — detects OS/architecture, downloads & verifies the matching
# release (or builds from source), installs a `kageha` command, and checks local
# readiness.
#
# Quick install:
#   curl -fsSL https://raw.githubusercontent.com/veerupandey/kageha/main/install.sh | sh
#
# Run `./install.sh --help` for options.
set -eu

DEFAULT_REPO='veerupandey/kageha'
REPO=${KAGEHA_REPO:-$DEFAULT_REPO}
API_BASE=${KAGEHA_API_BASE:-https://api.github.com}
VERSION=${KAGEHA_VERSION:-}
PRERELEASE=${KAGEHA_PRERELEASE:-0}
INSTALL_DIR=${KAGEHA_INSTALL_DIR:-"${XDG_DATA_HOME:-$HOME/.local/share}/kageha"}
BIN_DIR=${KAGEHA_BIN_DIR:-"$HOME/.local/bin"}
APP_DIR=${KAGEHA_APP_DIR:-}
ARCHIVE_PATH=''
SHA256_PATH=''
FROM_SOURCE=0
NO_DMG=0
AUTO_OPEN=0
UNINSTALL=0
CHECK_ONLY=0
YES=0
CONFIGURE_LLM=0
LLM_ONLY=0
SKIP_LLM=0
LLM_PROVIDER=${KAGEHA_LLM_PROVIDER:-}
LLM_BASE_URL=${KAGEHA_LLM_BASE_URL:-}
LLM_PROTOCOL=${KAGEHA_LLM_PROTOCOL:-}
LLM_MODEL=${KAGEHA_LLM_MODEL:-}
LLM_API_KEY=${KAGEHA_LLM_API_KEY:-}
LLM_TEST=0
LLM_CONFIGURED=0

# --- Formatting helpers -------------------------------------------------------

USE_COLOR=0
if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
  USE_COLOR=1
fi

c_bold='' c_dim='' c_green='' c_yellow='' c_red='' c_cyan='' c_reset=''
if [ "$USE_COLOR" -eq 1 ]; then
  c_bold=$(printf '\033[1m')
  c_dim=$(printf '\033[2m')
  c_green=$(printf '\033[32m')
  c_yellow=$(printf '\033[33m')
  c_red=$(printf '\033[31m')
  c_cyan=$(printf '\033[36m')
  c_reset=$(printf '\033[0m')
fi

info()  { printf '%s==>%s %s\n' "$c_cyan$c_bold" "$c_reset" "$*"; }
ok()    { printf '  %s[ok]%s   %s\n' "$c_green" "$c_reset" "$*"; }
warn()  { printf '  %s[warn]%s %s\n' "$c_yellow" "$c_reset" "$*" >&2; }
err()   { printf '%serror:%s %s\n' "$c_red$c_bold" "$c_reset" "$*" >&2; }
die()   { err "$*"; exit 1; }

usage() {
  cat <<'EOF'
Usage: install.sh [OPTIONS]

Detect your operating system and architecture, download and SHA-256 verify the
matching Kageha release, install it cleanly, and check local readiness.

Options:
  -v, --version TAG      Install a specific release tag (e.g. v0.3.1)
      --prerelease       Include prereleases when resolving the latest version
      --repo OWNER/REPO  GitHub repository (default: veerupandey/kageha)
      --install-dir DIR  Install location for release bundles
                         (default: ${XDG_DATA_HOME:-~/.local/share}/kageha)
      --bin-dir DIR      Directory for the `kageha` launcher command
                         (default: ~/.local/bin)
      --app-dir DIR      macOS .app directory when installing from .dmg
                         (default: /Applications if writable, else ~/Applications)
      --archive PATH     Install from a local kageha-*.tar.gz archive
      --sha256 PATH      Explicit .sha256 checksum file for --archive
      --no-dmg           On macOS, install the .tar.gz bundle instead of .dmg
      --from-source      Build and install from a local or cloned checkout
      --open             Start Kageha and open the workspace after installing
      --check-only       Only detect OS/architecture and check readiness
      --uninstall        Remove installed Kageha binaries (keeps ~/.kageha-local)
  -y, --yes              Non-interactive mode (skip confirmation prompts)
  -h, --help             Show this help message

Optional LLM setup options:
      --configure-llm    Run the interactive LLM provider setup after installing
      --llm-only         Configure an LLM on an existing install (skip download)
      --skip-llm         Skip the optional interactive LLM setup prompt
      --llm-provider ID  Provider name (openai, anthropic, gemini, ollama,
                         openrouter, custom, ...)
      --llm-base-url URL Base URL for an OpenAI- or Anthropic-compatible endpoint
                         (e.g. http://127.0.0.1:11434/v1 or https://openrouter.ai/api/v1)
      --llm-protocol P   Protocol for compatible endpoint: openai_compat (default),
                         openai_responses, or anthropic_compat
      --llm-model ID     Model ID to register and set as default
      --llm-api-key KEY  API key (prefer KAGEHA_LLM_API_KEY env var for safety)
      --llm-test         Send a live test request to verify the configured model

Environment variables:
  KAGEHA_REPO, KAGEHA_VERSION, KAGEHA_PRERELEASE, KAGEHA_INSTALL_DIR,
  KAGEHA_BIN_DIR, KAGEHA_APP_DIR, KAGEHA_DATA_DIR, KAGEHA_GITHUB_TOKEN,
  KAGEHA_LLM_PROVIDER, KAGEHA_LLM_BASE_URL, KAGEHA_LLM_PROTOCOL,
  KAGEHA_LLM_MODEL, KAGEHA_LLM_API_KEY

Examples:
  curl -fsSL https://raw.githubusercontent.com/veerupandey/kageha/main/install.sh | sh
  curl -fsSL https://raw.githubusercontent.com/veerupandey/kageha/main/install.sh | sh -s -- --configure-llm
  KAGEHA_LLM_API_KEY="sk-..." curl -fsSL https://raw.githubusercontent.com/veerupandey/kageha/main/install.sh | sh -s -- \
    --llm-provider openrouter --llm-base-url https://openrouter.ai/api/v1 --llm-model openai/gpt-4.1
  ./install.sh --from-source
  ./install.sh --uninstall
EOF
}

# --- Argument parsing ---------------------------------------------------------

while [ $# -gt 0 ]; do
  case "$1" in
    -v|--version)
      [ $# -ge 2 ] || die "$1 requires a value"
      VERSION=$2; shift 2 ;;
    --prerelease)
      PRERELEASE=1; shift ;;
    --repo)
      [ $# -ge 2 ] || die "$1 requires a value"
      REPO=$2; shift 2 ;;
    --install-dir)
      [ $# -ge 2 ] || die "$1 requires a value"
      INSTALL_DIR=$2; shift 2 ;;
    --bin-dir)
      [ $# -ge 2 ] || die "$1 requires a value"
      BIN_DIR=$2; shift 2 ;;
    --app-dir)
      [ $# -ge 2 ] || die "$1 requires a value"
      APP_DIR=$2; shift 2 ;;
    --archive)
      [ $# -ge 2 ] || die "$1 requires a value"
      ARCHIVE_PATH=$2; shift 2 ;;
    --sha256)
      [ $# -ge 2 ] || die "$1 requires a value"
      SHA256_PATH=$2; shift 2 ;;
    --no-dmg)
      NO_DMG=1; shift ;;
    --from-source)
      FROM_SOURCE=1; shift ;;
    --open)
      AUTO_OPEN=1; shift ;;
    --check-only)
      CHECK_ONLY=1; shift ;;
    --uninstall)
      UNINSTALL=1; shift ;;
    --configure-llm)
      CONFIGURE_LLM=1; shift ;;
    --llm-only)
      LLM_ONLY=1; shift ;;
    --skip-llm)
      SKIP_LLM=1; shift ;;
    --llm-provider)
      [ $# -ge 2 ] || die "$1 requires a value"
      LLM_PROVIDER=$2; shift 2 ;;
    --llm-base-url)
      [ $# -ge 2 ] || die "$1 requires a value"
      LLM_BASE_URL=$2; shift 2 ;;
    --llm-protocol)
      [ $# -ge 2 ] || die "$1 requires a value"
      LLM_PROTOCOL=$2; shift 2 ;;
    --llm-model)
      [ $# -ge 2 ] || die "$1 requires a value"
      LLM_MODEL=$2; shift 2 ;;
    --llm-api-key)
      [ $# -ge 2 ] || die "$1 requires a value"
      LLM_API_KEY=$2; shift 2 ;;
    --llm-test)
      LLM_TEST=1; shift ;;
    -y|--yes)
      YES=1; shift ;;
    -h|--help)
      usage; exit 0 ;;
    *)
      die "Unknown option: $1 (run with --help for usage)" ;;
  esac
done

if [ ! -t 0 ]; then
  YES=1
fi

# --- Cleanup trap -------------------------------------------------------------

TMP_DIR=''
DMG_MOUNT=''
SETUP_HOST_PID=''

stop_setup_host() {
  if [ -n "$SETUP_HOST_PID" ]; then
    kill "$SETUP_HOST_PID" 2>/dev/null || true
    wait "$SETUP_HOST_PID" 2>/dev/null || true
    SETUP_HOST_PID=''
  fi
}

cleanup() {
  stop_setup_host
  if [ -n "$DMG_MOUNT" ] && [ -d "$DMG_MOUNT" ]; then
    /usr/bin/hdiutil detach "$DMG_MOUNT" -quiet 2>/dev/null || true
  fi
  if [ -n "$TMP_DIR" ] && [ -d "$TMP_DIR" ]; then
    rm -rf "$TMP_DIR"
  fi
}
trap cleanup EXIT INT TERM HUP

make_tmp_dir() {
  if [ -z "$TMP_DIR" ]; then
    TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/kageha-install.XXXXXXXX")
    chmod 700 "$TMP_DIR"
  fi
}

# --- Platform detection -------------------------------------------------------

PLATFORM=''
ARCH=''
TARGET=''
RAW_OS=''
RAW_ARCH=''
IS_WSL=0
GLIBC_VER=''
GLIBC_WARN=0
PREBUILT_SUPPORTED=0

detect_glibc() {
  if [ -n "${KAGEHA_TEST_GLIBC:-}" ]; then
    GLIBC_VER=$KAGEHA_TEST_GLIBC
    return 0
  fi
  if command -v ldd >/dev/null 2>&1; then
    ver=$(ldd --version 2>&1 | head -n 1 | sed -n 's/.* \([0-9][0-9]*\.[0-9][0-9]*\).*/\1/p')
    if [ -n "$ver" ]; then
      GLIBC_VER=$ver
    fi
  fi
}

version_lt() {
  # Returns 0 if $1 < $2 for X.Y dotted integers.
  a_maj=${1%%.*}
  a_min=${1#*.}; a_min=${a_min%%.*}
  b_maj=${2%%.*}
  b_min=${2#*.}; b_min=${b_min%%.*}
  [ "$a_maj" -lt "$b_maj" ] && return 0
  [ "$a_maj" -gt "$b_maj" ] && return 1
  [ "$a_min" -lt "$b_min" ]
}

detect_platform() {
  RAW_OS=${KAGEHA_TEST_OS:-$(uname -s)}
  RAW_ARCH=${KAGEHA_TEST_ARCH:-$(uname -m)}

  case "$RAW_OS" in
    Darwin)
      PLATFORM='macos'
      case "$RAW_ARCH" in
        arm64|aarch64)
          ARCH='arm64'
          PREBUILT_SUPPORTED=1
          ;;
        x86_64|amd64)
          rosetta=${KAGEHA_TEST_ROSETTA:-}
          if [ -z "$rosetta" ] && command -v sysctl >/dev/null 2>&1; then
            rosetta=$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)
          fi
          if [ "$rosetta" = '1' ]; then
            ARCH='arm64'
            PREBUILT_SUPPORTED=1
            info 'Detected Apple silicon Mac running under Rosetta 2; selecting native macos-arm64.'
          else
            ARCH='x64'
            PREBUILT_SUPPORTED=0
          fi
          ;;
        *)
          die "Unsupported macOS architecture: $RAW_ARCH"
          ;;
      esac
      ;;
    Linux)
      PLATFORM='linux'
      if [ -r /proc/version ] && grep -qiE 'microsoft|wsl' /proc/version 2>/dev/null; then
        IS_WSL=1
      fi
      case "$RAW_ARCH" in
        x86_64|amd64)
          ARCH='x64'
          PREBUILT_SUPPORTED=1
          ;;
        aarch64|arm64)
          ARCH='arm64'
          PREBUILT_SUPPORTED=0
          ;;
        *)
          die "Unsupported Linux architecture: $RAW_ARCH"
          ;;
      esac
      detect_glibc
      if [ -n "$GLIBC_VER" ] && version_lt "$GLIBC_VER" '2.39'; then
        GLIBC_WARN=1
      fi
      ;;
    MINGW*|MSYS*|CYGWIN*)
      err 'Native Windows builds are not available yet.'
      printf '\n' >&2
      printf 'Recommended: install Kageha inside WSL2 (Ubuntu 24.04) and run:\n' >&2
      printf '  curl -fsSL https://raw.githubusercontent.com/%s/main/install.sh | sh\n' "$REPO" >&2
      exit 1
      ;;
    *)
      die "Unsupported operating system: $RAW_OS"
      ;;
  esac

  TARGET="${PLATFORM}-${ARCH}"
}

# --- HTTP & Checksum helpers --------------------------------------------------

HAVE_HTTP=''
detect_http_client() {
  if command -v curl >/dev/null 2>&1; then
    HAVE_HTTP='curl'
  elif command -v wget >/dev/null 2>&1; then
    HAVE_HTTP='wget'
  else
    die 'Either curl or wget is required to download Kageha.'
  fi
}

http_get() {
  url=$1
  out=$2
  detect_http_client
  if [ "$HAVE_HTTP" = 'curl' ]; then
    if [ -n "${KAGEHA_GITHUB_TOKEN:-}" ]; then
      curl -fsSL --retry 3 --retry-delay 1 \
        -H "Authorization: Bearer $KAGEHA_GITHUB_TOKEN" \
        -H 'Accept: application/vnd.github+json' \
        -o "$out" "$url"
    else
      curl -fsSL --retry 3 --retry-delay 1 \
        -H 'Accept: application/vnd.github+json' \
        -o "$out" "$url"
    fi
  else
    if [ -n "${KAGEHA_GITHUB_TOKEN:-}" ]; then
      wget -q --tries=3 \
        --header="Authorization: Bearer $KAGEHA_GITHUB_TOKEN" \
        --header='Accept: application/vnd.github+json' \
        -O "$out" "$url"
    else
      wget -q --tries=3 \
        --header='Accept: application/vnd.github+json' \
        -O "$out" "$url"
    fi
  fi
}

compute_sha256() {
  file=$1
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print $1}'
  elif command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 "$file" | awk '{print $NF}'
  else
    die 'No SHA-256 tool found (expected sha256sum, shasum, or openssl).'
  fi
}

verify_sha256() {
  file=$1
  checksum_file=$2
  expected=$(awk 'NF >= 1 { print tolower($1); exit }' "$checksum_file")
  case "$expected" in
    *[!0-9a-f]*|'')
      die "Invalid SHA-256 checksum file: $checksum_file"
      ;;
  esac
  if [ "${#expected}" -ne 64 ]; then
    die "Invalid SHA-256 digest length in $checksum_file"
  fi
  actual=$(compute_sha256 "$file" | tr 'A-F' 'a-f')
  if [ "$actual" != "$expected" ]; then
    die "SHA-256 mismatch for $(basename "$file") (expected $expected, got $actual)"
  fi
  ok "Verified SHA-256 for $(basename "$file")"
}

# --- GitHub release resolution (no jq/python needed) --------------------------

# Extract fields from a GitHub release JSON file using POSIX awk.
# Prints: "<tag>\t<asset_name>\t<download_url>" lines for assets matching prefix.
extract_release_assets() {
  json_file=$1
  awk '
    {
      # Tokenize key/value pairs robustly regardless of pretty-printing.
      line = $0
      while (match(line, /"(tag_name|draft|prerelease|browser_download_url)"[ \t]*:[ \t]*("[^"]*"|true|false)/)) {
        tok = substr(line, RSTART, RLENGTH)
        line = substr(line, RSTART + RLENGTH)
        if (tok ~ /^"tag_name"/) {
          val = tok
          sub(/^"tag_name"[ \t]*:[ \t]*"/, "", val)
          sub(/"$/, "", val)
          tag = val
          draft = "false"
          prerelease = "false"
        } else if (tok ~ /^"draft"/) {
          draft = (tok ~ /true$/) ? "true" : "false"
        } else if (tok ~ /^"prerelease"/) {
          prerelease = (tok ~ /true$/) ? "true" : "false"
        } else if (tok ~ /^"browser_download_url"/) {
          url = tok
          sub(/^"browser_download_url"[ \t]*:[ \t]*"/, "", url)
          sub(/"$/, "", url)
          if (draft != "true" && tag != "") {
            name = url
            sub(/^.*\//, "", name)
            printf "%s\t%s\t%s\t%s\n", tag, prerelease, name, url
          }
        }
      }
    }
  ' "$json_file"
}

RESOLVED_TAG=''
RESOLVED_ASSET_NAME=''
RESOLVED_ASSET_URL=''
RESOLVED_SHA_URL=''

pick_asset_from_list() {
  asset_list=$1
  want_dmg=$2
  archive_name="kageha-${TARGET}.tar.gz"
  dmg_name="kageha-${TARGET}.dmg"

  # Iterate tags in order of appearance (GitHub returns newest first).
  tags=$(awk -F '\t' '!seen[$1]++ { print $1 }' "$asset_list")
  for t in $tags; do
    if [ "$want_dmg" -eq 1 ]; then
      dmg_url=$(awk -F '\t' -v t="$t" -v n="$dmg_name" '$1==t && $3==n { print $4; exit }' "$asset_list")
      dmg_sha=$(awk -F '\t' -v t="$t" -v n="${dmg_name}.sha256" '$1==t && $3==n { print $4; exit }' "$asset_list")
      if [ -n "$dmg_url" ] && [ -n "$dmg_sha" ]; then
        RESOLVED_TAG=$t
        RESOLVED_ASSET_NAME=$dmg_name
        RESOLVED_ASSET_URL=$dmg_url
        RESOLVED_SHA_URL=$dmg_sha
        return 0
      fi
    fi
    arc_url=$(awk -F '\t' -v t="$t" -v n="$archive_name" '$1==t && $3==n { print $4; exit }' "$asset_list")
    arc_sha=$(awk -F '\t' -v t="$t" -v n="${archive_name}.sha256" '$1==t && $3==n { print $4; exit }' "$asset_list")
    if [ -n "$arc_url" ] && [ -n "$arc_sha" ]; then
      RESOLVED_TAG=$t
      RESOLVED_ASSET_NAME=$archive_name
      RESOLVED_ASSET_URL=$arc_url
      RESOLVED_SHA_URL=$arc_sha
      return 0
    fi
  done
  return 1
}

resolve_release() {
  make_tmp_dir
  want_dmg=0
  if [ "$PLATFORM" = 'macos' ] && [ "$NO_DMG" -eq 0 ]; then
    want_dmg=1
  fi

  json="$TMP_DIR/release.json"
  assets="$TMP_DIR/assets.tsv"

  if [ -n "$VERSION" ]; then
    info "Looking up release ${VERSION} in ${REPO}..."
    api_url="${API_BASE}/repos/${REPO}/releases/tags/${VERSION}"
    http_get "$api_url" "$json" || die "Release '${VERSION}' was not found in ${REPO}."
    extract_release_assets "$json" > "$assets"
    pick_asset_from_list "$assets" "$want_dmg" || \
      die "Release '${VERSION}' does not contain a matching ${TARGET} asset with a .sha256 checksum."
    return 0
  fi

  if [ "$PRERELEASE" -eq 0 ]; then
    info "Looking up latest release in ${REPO}..."
    if http_get "${API_BASE}/repos/${REPO}/releases/latest" "$json" 2>/dev/null; then
      extract_release_assets "$json" > "$assets"
      if pick_asset_from_list "$assets" "$want_dmg"; then
        return 0
      fi
    fi
    warn 'No stable release found with a matching asset; checking recent prereleases...'
  else
    info "Looking up latest release (including prereleases) in ${REPO}..."
  fi

  http_get "${API_BASE}/repos/${REPO}/releases?per_page=15" "$json" || \
    die "Could not query GitHub releases for ${REPO}. Check your internet connection or use --from-source."
  extract_release_assets "$json" > "$assets"
  pick_asset_from_list "$assets" "$want_dmg" || \
    die "No published release in ${REPO} contains a ${TARGET} download yet. Try --from-source."
}

# --- Archive & macOS .dmg installation ----------------------------------------

validate_archive_entries() {
  archive=$1
  expected_root=$2
  list_file="$TMP_DIR/tar-entries.txt"
  tar -tzf "$archive" > "$list_file"
  while IFS= read -r entry; do
    case "$entry" in
      /*|*/../*|*/..|../*|..)
        die "Refusing to extract archive with unsafe path: $entry"
        ;;
      "$expected_root"|"$expected_root/"*) ;;
      *)
        die "Refusing to extract archive with unexpected entry '$entry' (expected under '$expected_root/')"
        ;;
    esac
  done < "$list_file"
}

write_cli_wrapper() {
  mode=$1   # 'bundle' or 'macos-app'
  target_ref=$2
  escaped_ref=$(printf '%s' "$target_ref" | sed "s/'/'\\\\''/g")

  mkdir -p "$BIN_DIR"
  wrapper="$BIN_DIR/kageha"
  tmp_wrapper="$TMP_DIR/kageha-wrapper"

  if [ "$mode" = 'macos-app' ]; then
    cat > "$tmp_wrapper" <<EOF
#!/bin/sh
# Installed by Kageha install.sh — manages Kageha.app and its bundled CLI.
set -eu
APP_PATH='${escaped_ref}'
RESOURCES="\$APP_PATH/Contents/Resources"
if [ ! -d "\$APP_PATH" ]; then
  echo "Kageha.app not found at \$APP_PATH. Re-run install.sh to reinstall." >&2
  exit 1
fi
case "\${1:-open}" in
  open)
    shift 2>/dev/null || true
    exec /usr/bin/open -a "\$APP_PATH" "\$@"
    ;;
  start|token|doctor)
    exec "\$RESOURCES/start" "\$@"
    ;;
  up|migrate)
    exec "\$RESOURCES/bin/kageha" "\$@"
    ;;
  version)
    if [ -f "\$RESOURCES/RELEASE-INFO" ]; then cat "\$RESOURCES/RELEASE-INFO"; else echo 'unknown'; fi
    ;;
  path)
    printf '%s\n' "\$APP_PATH"
    ;;
  -h|--help|help)
    cat <<'HELP'
Usage: kageha [COMMAND]

Commands:
  open      Start Kageha and open the workspace in your browser (default)
  start     Start Kageha in the foreground (headless / terminal mode)
  token     Print the local Kageha access token
  doctor    Verify bundled binaries, web UI, sandbox, and model catalog
  version   Print installed release metadata
  path      Print the installation path
  up        Run the kageha host directly with custom flags
  migrate   Import legacy Kageha data
HELP
    ;;
  *)
    exec "\$RESOURCES/start" "\$@"
    ;;
esac
EOF
  else
    cat > "$tmp_wrapper" <<EOF
#!/bin/sh
# Installed by Kageha install.sh — manages the local Kageha bundle.
set -eu
CURRENT='${escaped_ref}'
if [ ! -x "\$CURRENT/start" ]; then
  echo "Kageha installation not found at \$CURRENT. Re-run install.sh to reinstall." >&2
  exit 1
fi
case "\${1:-open}" in
  open)
    shift 2>/dev/null || true
    exec "\$CURRENT/start" open "\$@"
    ;;
  start|token|doctor)
    exec "\$CURRENT/start" "\$@"
    ;;
  up|migrate)
    exec "\$CURRENT/bin/kageha" "\$@"
    ;;
  version)
    if [ -f "\$CURRENT/RELEASE-INFO" ]; then cat "\$CURRENT/RELEASE-INFO"; else echo 'unknown'; fi
    ;;
  path)
    printf '%s\n' "\$CURRENT"
    ;;
  -h|--help|help)
    cat <<'HELP'
Usage: kageha [COMMAND]

Commands:
  open      Start Kageha and open the workspace in your browser (default)
  start     Start Kageha in the foreground (headless / terminal mode)
  token     Print the local Kageha access token
  doctor    Verify bundled binaries, web UI, sandbox, and model catalog
  version   Print installed release metadata
  path      Print the installation path
  up        Run the kageha host directly with custom flags
  migrate   Import legacy Kageha data
HELP
    ;;
  *)
    exec "\$CURRENT/start" "\$@"
    ;;
esac
EOF
  fi

  chmod 755 "$tmp_wrapper"
  mv "$tmp_wrapper" "$wrapper"
  ok "Installed launcher command at $wrapper"
}

install_tarball() {
  archive=$1
  release_label=$2

  expected_root="kageha-${TARGET}"

  info "Validating and extracting $(basename "$archive")..."
  validate_archive_entries "$archive" "$expected_root"

  stage="$TMP_DIR/extract"
  mkdir -p "$stage"
  tar -xzf "$archive" -C "$stage"
  payload="$stage/$expected_root"
  [ -x "$payload/start" ] && [ -x "$payload/bin/kageha" ] || \
    die 'Extracted archive is missing start or bin/kageha.'

  # Run bundled doctor check before swapping into place.
  info 'Verifying bundled binaries and resources (doctor)...'
  "$payload/start" doctor >/dev/null || die 'Bundled doctor check failed.'
  ok 'Bundled binaries and resources passed doctor check'

  # Sanitize release label for directory name.
  safe_label=$(printf '%s' "$release_label" | sed 's/[^A-Za-z0-9._-]/_/g')
  [ -n "$safe_label" ] || safe_label='local'

  releases_dir="$INSTALL_DIR/releases"
  dest="$releases_dir/$safe_label"
  mkdir -p "$releases_dir"

  if [ -d "$dest" ]; then
    backup="$releases_dir/.${safe_label}.old.$$"
    mv "$dest" "$backup"
    if mv "$payload" "$dest"; then
      rm -rf "$backup"
    else
      mv "$backup" "$dest"
      die "Failed to update $dest"
    fi
  else
    mv "$payload" "$dest"
  fi

  # Atomically update `current` symlink.
  ln -sfn "$dest" "$INSTALL_DIR/current"
  ok "Installed Kageha bundle to $dest"

  write_cli_wrapper 'bundle' "$INSTALL_DIR/current"
}

install_macos_dmg() {
  dmg=$1
  if [ -z "$APP_DIR" ]; then
    if [ -w /Applications ]; then
      APP_DIR='/Applications'
    else
      APP_DIR="$HOME/Applications"
      mkdir -p "$APP_DIR"
    fi
  else
    mkdir -p "$APP_DIR"
  fi

  DMG_MOUNT="$TMP_DIR/dmg-mount"
  mkdir -p "$DMG_MOUNT"
  info "Mounting $(basename "$dmg")..."
  /usr/bin/hdiutil attach "$dmg" -nobrowse -readonly -mountpoint "$DMG_MOUNT" -quiet

  src_app="$DMG_MOUNT/Kageha.app"
  [ -d "$src_app" ] || die 'Disk image does not contain Kageha.app.'

  target_app="$APP_DIR/Kageha.app"
  staged_app="$APP_DIR/.Kageha.app.new.$$"
  rm -rf "$staged_app"
  info "Installing Kageha.app into $APP_DIR..."
  /usr/bin/ditto "$src_app" "$staged_app"

  if [ -d "$target_app" ]; then
    old_app="$APP_DIR/.Kageha.app.old.$$"
    rm -rf "$old_app"
    mv "$target_app" "$old_app"
    if mv "$staged_app" "$target_app"; then
      rm -rf "$old_app"
    else
      mv "$old_app" "$target_app"
      die "Failed to replace $target_app"
    fi
  else
    mv "$staged_app" "$target_app"
  fi

  /usr/bin/hdiutil detach "$DMG_MOUNT" -quiet || true
  DMG_MOUNT=''
  ok "Installed $target_app"

  if [ -x "$target_app/Contents/Resources/start" ]; then
    "$target_app/Contents/Resources/start" doctor >/dev/null || \
      warn 'Bundled doctor check reported an issue; run `kageha doctor` for details.'
  fi

  write_cli_wrapper 'macos-app' "$target_app"
}

# --- Source build mode --------------------------------------------------------

build_and_install_from_source() {
  info 'Checking build prerequisites for --from-source...'
  missing=''
  for tool in git cargo node npm; do
    if ! command -v "$tool" >/dev/null 2>&1; then
      missing="$missing $tool"
    fi
  done
  if [ -n "$missing" ]; then
    die "Missing required build tools:${missing}. Install stable Rust, Node.js 24, Git, and OpenSSL."
  fi

  node_major=$(node -p 'process.versions.node.split(".")[0]' 2>/dev/null || echo 0)
  if [ "$node_major" -lt 22 ]; then
    warn "Detected Node.js $(node -v). Kageha recommends Node.js 24."
  fi

  make_tmp_dir
  src_dir=''
  if [ -f ./Cargo.toml ] && [ -x ./scripts/package_release.sh ]; then
    src_dir=$(pwd)
    info "Using local Kageha checkout at $src_dir"
  else
    src_dir="$TMP_DIR/src"
    clone_url="https://github.com/${REPO}.git"
    info "Cloning ${clone_url}..."
    if [ -n "$VERSION" ]; then
      git clone --depth 1 --branch "$VERSION" "$clone_url" "$src_dir"
    else
      git clone --depth 1 "$clone_url" "$src_dir"
    fi
  fi

  out_dir="$TMP_DIR/dist"
  mkdir -p "$out_dir"
  info 'Building Kageha release bundle (this takes a few minutes on the first build)...'
  (cd "$src_dir" && ./scripts/package_release.sh "$out_dir")

  built_archive=$(ls "$out_dir"/kageha-*.tar.gz 2>/dev/null | head -n 1 || true)
  [ -f "$built_archive" ] || die 'Source build did not produce a kageha-*.tar.gz archive.'
  if [ -f "${built_archive}.sha256" ]; then
    verify_sha256 "$built_archive" "${built_archive}.sha256"
  fi
  rev=$(git -C "$src_dir" rev-parse --short HEAD 2>/dev/null || echo 'source')
  install_tarball "$built_archive" "source-${rev}"
}

# --- Uninstall ----------------------------------------------------------------

do_uninstall() {
  info 'Uninstalling Kageha...'
  removed=0

  if [ -f "$BIN_DIR/kageha" ]; then
    rm -f "$BIN_DIR/kageha"
    ok "Removed $BIN_DIR/kageha"
    removed=1
  fi
  if [ -d "$INSTALL_DIR" ]; then
    rm -rf "$INSTALL_DIR"
    ok "Removed $INSTALL_DIR"
    removed=1
  fi
  if [ "$PLATFORM" = 'macos' ]; then
    for candidate in "${APP_DIR:-/Applications}/Kageha.app" "$HOME/Applications/Kageha.app"; do
      if [ -d "$candidate" ]; then
        rm -rf "$candidate"
        ok "Removed $candidate"
        removed=1
      fi
    done
  fi

  if [ "$removed" -eq 0 ]; then
    info 'No installed Kageha files were found.'
  fi
  printf '\n'
  printf 'Your chats, workspaces, and settings in %s were preserved.\n' "${KAGEHA_DATA_DIR:-$HOME/.kageha-local}"
  printf 'Delete that directory manually if you want a complete wipe.\n'
}

# --- Environment readiness checks --------------------------------------------

check_readiness() {
  printf '\n'
  info 'Environment readiness check (optional capabilities):'

  # 1. Chrome / Chromium for managed browser
  chrome=''
  for candidate in \
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' \
    '/Applications/Comet.app/Contents/MacOS/Comet' \
    '/Applications/Brave Browser.app/Contents/MacOS/Brave Browser' \
    /usr/bin/google-chrome \
    /usr/bin/google-chrome-stable \
    /usr/bin/chromium \
    /usr/bin/chromium-browser; do
    if [ -x "$candidate" ]; then
      chrome=$candidate
      break
    fi
  done
  if [ -n "$chrome" ]; then
    ok "Browser automation ready ($chrome)"
  else
    warn 'Chrome/Chromium not found — install Google Chrome or Chromium to enable the Browser panel.'
  fi

  # 2. Linux-specific checks
  if [ "$PLATFORM" = 'linux' ]; then
    if [ "$GLIBC_WARN" -eq 1 ]; then
      warn "Detected glibc $GLIBC_VER (prebuilt Linux binary targets Ubuntu 24.04 / glibc 2.39). Use --from-source if startup fails."
    elif [ -n "$GLIBC_VER" ]; then
      ok "glibc $GLIBC_VER"
    fi

    if command -v bwrap >/dev/null 2>&1; then
      true_bin='/usr/bin/true'
      [ -x /bin/true ] && true_bin='/bin/true'
      if bwrap --ro-bind / / "$true_bin" 2>/dev/null; then
        ok 'Shell sandbox ready (bubblewrap)'
      else
        warn 'bubblewrap is installed but unprivileged user namespaces are restricted (common on Ubuntu 24.04+ AppArmor).'
      fi
    else
      warn 'bubblewrap (bwrap) not found — install for sandboxed shell execution: sudo apt install bubblewrap'
    fi

    if [ -n "${WAYLAND_DISPLAY:-}" ]; then
      if command -v wl-copy >/dev/null 2>&1; then
        ok 'Wayland clipboard ready (wl-copy)'
      else
        warn 'wl-copy not found — install wl-clipboard so `kageha open` auto-copies your login token.'
      fi
    elif [ -n "${DISPLAY:-}" ]; then
      if command -v xclip >/dev/null 2>&1; then
        ok 'X11 clipboard ready (xclip)'
      else
        warn 'xclip not found — install xclip so `kageha open` auto-copies your login token.'
      fi
    fi

    if [ "$IS_WSL" -eq 1 ]; then
      warn 'WSL detected — open http://127.0.0.1:8788 from your Windows browser and run `kageha token` to sign in.'
    fi
  fi

  # 3. Codex CLI (optional provider)
  if command -v codex >/dev/null 2>&1; then
    ok 'Codex CLI detected (can connect ChatGPT / Codex in Settings -> Models)'
  else
    printf '  %s[info]%s Codex CLI not installed (optional; you can use OpenAI, Anthropic, Gemini, or compatible API keys).\n' "$c_dim" "$c_reset"
  fi
}

check_path_hint() {
  case ":${PATH:-}:" in
    *":$BIN_DIR:"*)
      return 0
      ;;
  esac

  printf '\n'
  warn "$BIN_DIR is not in your PATH."
  shell_name=$(basename "${SHELL:-sh}")
  case "$shell_name" in
    zsh)  rc_file='~/.zshrc' ;;
    bash) rc_file='~/.bashrc' ;;
    fish)
      printf '  Run:  fish_add_path %s\n' "$BIN_DIR"
      return 0
      ;;
    *)    rc_file='~/.profile' ;;
  esac
  printf '  Add it with:\n'
  printf '    export PATH="%s:$PATH"\n' "$BIN_DIR"
  printf '  To persist it in %s:\n' "$rc_file"
  printf '    printf '\''\\nexport PATH="%s:$PATH"\\n'\'' >> %s\n' "$BIN_DIR" "$rc_file"
}

print_next_steps() {
  installed_mode=$1
  printf '\n'
  printf '%sKageha is installed!%s\n' "$c_green$c_bold" "$c_reset"
  printf '\n'
  printf 'Next steps:\n'
  if [ "$installed_mode" = 'macos-app' ]; then
    printf '  1. Start Kageha:  open Kageha from Applications, or run %skageha open%s\n' "$c_bold" "$c_reset"
  elif [ "$PLATFORM" = 'linux' ] && [ -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then
    printf '  1. Start Kageha:  %skageha start%s  (then run %skageha token%s in a second terminal)\n' "$c_bold" "$c_reset" "$c_bold" "$c_reset"
  else
    printf '  1. Start Kageha:  %skageha open%s  (or %skageha start%s for headless mode)\n' "$c_bold" "$c_reset" "$c_bold" "$c_reset"
  fi
  if [ "$LLM_CONFIGURED" -eq 1 ]; then
    printf '  2. Your LLM provider is ready! Manage or add more models anytime in Settings -> Models.\n'
  else
    printf '  2. Connect a model in Settings -> Models (or re-run with %s--llm-only --configure-llm%s).\n' "$c_bold" "$c_reset"
  fi
  printf '  3. Check health anytime with:  %skageha doctor%s\n' "$c_bold" "$c_reset"
  if [ "$PLATFORM" = 'macos' ] && [ "$installed_mode" = 'bundle' ]; then
    printf '\n'
    printf '  Note: macOS preview archives use ad-hoc signing. If macOS shows a security alert,\n'
    printf '  see https://support.apple.com/en-us/102445\n'
  fi
}

# --- Optional LLM configuration (uses Kageha's native /api/provider-setup) ----

json_escape() {
  printf '%s' "$1" | awk '
    BEGIN { ORS = "" }
    {
      if (NR > 1) printf "\\n"
      n = length($0)
      for (i = 1; i <= n; i++) {
        ch = substr($0, i, 1)
        if (ch == "\\") printf "\\\\"
        else if (ch == "\"") printf "\\\""
        else if (ch == "\t") printf "\\t"
        else if (ch == "\r") printf "\\r"
        else printf "%s", ch
      }
    }
  '
}

json_extract_string() {
  json_file=$1
  field=$2
  awk -v key="$field" '
    {
      line = $0
      pat = "\"" key "\"[ \t]*:[ \t]*\"([^\"\\\\]|\\\\.)*\""
      if (match(line, pat)) {
        val = substr(line, RSTART, RLENGTH)
        sub("^\"[^\"]*\"[ \t]*:[ \t]*\"", "", val)
        sub(/"$/, "", val)
        print val
        exit
      }
    }
  ' "$json_file"
}

json_extract_ids() {
  json_file=$1
  awk '
    {
      line = $0
      while (match(line, /"id"[ \t]*:[ \t]*"([^"\\]|\\.)*"/)) {
        val = substr(line, RSTART, RLENGTH)
        line = substr(line, RSTART + RLENGTH)
        sub(/^"id"[ \t]*:[ \t]*"/, "", val)
        sub(/"$/, "", val)
        print val
      }
    }
  ' "$json_file"
}

resolve_installed_start() {
  mode=$1
  if [ "$mode" = 'macos-app' ] && [ -n "$APP_DIR" ] && [ -x "$APP_DIR/Kageha.app/Contents/Resources/start" ]; then
    printf '%s' "$APP_DIR/Kageha.app/Contents/Resources/start"
    return 0
  fi
  if [ -x "$INSTALL_DIR/current/start" ]; then
    printf '%s' "$INSTALL_DIR/current/start"
    return 0
  fi
  if [ "$PLATFORM" = 'macos' ]; then
    for candidate in "${APP_DIR:-/Applications}/Kageha.app/Contents/Resources/start" "$HOME/Applications/Kageha.app/Contents/Resources/start"; do
      if [ -x "$candidate" ]; then
        printf '%s' "$candidate"
        return 0
      fi
    done
  fi
  return 1
}

SETUP_ADDR=''
SETUP_COOKIES=''

start_setup_host() {
  start_bin=$1
  command -v curl >/dev/null 2>&1 || die 'curl is required for CLI LLM configuration (you can still configure models in Settings -> Models).'
  make_tmp_dir

  ready_file="$TMP_DIR/setup-ready.addr"
  host_log="$TMP_DIR/setup-host.log"
  no_browser="$TMP_DIR/no-browser"
  mkdir -p "$no_browser"
  rm -f "$ready_file"

  KAGEHA_WEBUI_PORT=0 \
  KAGEHA_LOCAL_READY_FILE="$ready_file" \
  KAGEHA_BROWSER_STATE_DIR="$no_browser" \
  KAGEHA_DISABLE_LOCAL_CODEX=1 \
  "$start_bin" start >"$host_log" 2>&1 &
  SETUP_HOST_PID=$!

  waited=0
  SETUP_ADDR=''
  while [ "$waited" -lt 75 ]; do
    if ! kill -0 "$SETUP_HOST_PID" 2>/dev/null; then
      warn 'Temporary Kageha host exited while starting for LLM setup.'
      tail -n 10 "$host_log" >&2 || true
      SETUP_HOST_PID=''
      return 1
    fi
    if [ -s "$ready_file" ] && IFS= read -r SETUP_ADDR <"$ready_file" && [ -n "$SETUP_ADDR" ]; then
      break
    fi
    sleep 0.2 2>/dev/null || sleep 1
    waited=$((waited + 1))
  done

  if [ -z "$SETUP_ADDR" ]; then
    warn 'Timed out waiting for local Kageha host during LLM setup.'
    stop_setup_host
    return 1
  fi

  # Sign in locally using the generated access token (passed via 0600 temp file).
  token=$("$start_bin" token 2>/dev/null || true)
  if [ -z "$token" ]; then
    warn 'Could not read local Kageha access token.'
    stop_setup_host
    return 1
  fi

  login_form="$TMP_DIR/login.form"
  SETUP_COOKIES="$TMP_DIR/cookies.txt"
  (umask 077; printf 'token=%s' "$token" > "$login_form"; : > "$SETUP_COOKIES")

  login_code=$(curl -sS --max-time 10 \
    -o /dev/null -w '%{http_code}' \
    -c "$SETUP_COOKIES" \
    -H 'Content-Type: application/x-www-form-urlencoded' \
    --data-binary "@$login_form" \
    "http://${SETUP_ADDR}/login" || echo 000)
  rm -f "$login_form"

  if [ "$login_code" != '303' ] && [ "$login_code" != '200' ]; then
    warn "Local Kageha sign-in returned HTTP ${login_code} during LLM setup."
    stop_setup_host
    return 1
  fi
  return 0
}

kageha_api_post() {
  route=$1
  req_file=$2
  resp_file=$3
  http_code=$(curl -sS --max-time 45 \
    -b "$SETUP_COOKIES" \
    -H "Origin: http://${SETUP_ADDR}" \
    -H 'Content-Type: application/json' \
    --data-binary "@$req_file" \
    -o "$resp_file" \
    -w '%{http_code}' \
    "http://${SETUP_ADDR}${route}" || echo 000)
  if [ "$http_code" != '200' ]; then
    api_err=$(json_extract_string "$resp_file" 'error' || true)
    if [ -n "$api_err" ]; then
      err "Provider setup failed (${route}, HTTP ${http_code}): ${api_err}"
    else
      err "Provider setup failed (${route}, HTTP ${http_code})."
    fi
    return 1
  fi
  return 0
}

discover_endpoint_models() {
  base_url=$1
  protocol=$2
  api_key=$3
  out_ids=$4

  req="$TMP_DIR/discover.json"
  resp="$TMP_DIR/discover-resp.json"
  esc_base=$(json_escape "$base_url")
  esc_proto=$(json_escape "$protocol")
  esc_key=$(json_escape "$api_key")
  (umask 077; printf '{"base_url":"%s","protocol":"%s","api_key":"%s"}' "$esc_base" "$esc_proto" "$esc_key" > "$req")

  http_code=$(curl -sS --max-time 15 \
    -b "$SETUP_COOKIES" \
    -H "Origin: http://${SETUP_ADDR}" \
    -H 'Content-Type: application/json' \
    --data-binary "@$req" \
    -o "$resp" \
    -w '%{http_code}' \
    "http://${SETUP_ADDR}/api/provider-setup/discover" || echo 000)
  rm -f "$req"

  if [ "$http_code" = '200' ]; then
    json_extract_ids "$resp" > "$out_ids"
    [ -s "$out_ids" ] && return 0
  fi

  # Fallback for endpoints or earlier Kageha builds (e.g. v0.2.0): query /models directly.
  clean_base=$(printf '%s' "$base_url" | sed 's|/*$||; s|/chat/completions$||; s|/responses$||; s|/messages$||')
  if [ "$protocol" = 'anthropic_compat' ]; then
    case "$clean_base" in
      */v1) models_url="${clean_base}/models" ;;
      *)    models_url="${clean_base}/v1/models" ;;
    esac
  else
    models_url="${clean_base}/models"
  fi

  hdr_file="$TMP_DIR/discover.hdr"
  (
    umask 077
    : > "$hdr_file"
    if [ "$protocol" = 'anthropic_compat' ]; then
      printf 'anthropic-version: 2023-06-01\n' >> "$hdr_file"
      [ -n "$api_key" ] && printf 'x-api-key: %s\n' "$api_key" >> "$hdr_file"
    elif [ -n "$api_key" ]; then
      printf 'Authorization: Bearer %s\n' "$api_key" >> "$hdr_file"
    fi
  )

  direct_code=$(curl -sS --max-time 15 \
    -H "@$hdr_file" \
    -o "$resp" \
    -w '%{http_code}' \
    "$models_url" 2>/dev/null || echo 000)
  rm -f "$hdr_file"

  if [ "$direct_code" = '200' ]; then
    json_extract_ids "$resp" > "$out_ids"
    [ -s "$out_ids" ] && return 0
  fi
  return 1
}

probe_endpoint_direct() {
  base_url=$1
  protocol=$2
  model=$3
  api_key=$4

  clean_base=$(printf '%s' "$base_url" | sed 's|/*$||')
  probe_req="$TMP_DIR/probe-req.json"
  probe_hdr="$TMP_DIR/probe.hdr"
  probe_resp="$TMP_DIR/probe-resp.json"
  esc_model=$(json_escape "$model")

  case "$protocol" in
    openai_responses)
      case "$clean_base" in */responses) probe_url=$clean_base ;; *) probe_url="${clean_base}/responses" ;; esac
      (umask 077; printf '{"model":"%s","input":"Reply OK.","max_output_tokens":8}' "$esc_model" > "$probe_req")
      ;;
    anthropic_compat)
      case "$clean_base" in */messages) probe_url=$clean_base ;; */v1) probe_url="${clean_base}/messages" ;; *) probe_url="${clean_base}/v1/messages" ;; esac
      (umask 077; printf '{"model":"%s","max_tokens":8,"messages":[{"role":"user","content":"Reply OK."}]}' "$esc_model" > "$probe_req")
      ;;
    *)
      case "$clean_base" in */chat/completions) probe_url=$clean_base ;; *) probe_url="${clean_base}/chat/completions" ;; esac
      (umask 077; printf '{"model":"%s","max_tokens":8,"messages":[{"role":"user","content":"Reply OK."}]}' "$esc_model" > "$probe_req")
      ;;
  esac

  (
    umask 077
    printf 'Content-Type: application/json\n' > "$probe_hdr"
    if [ "$protocol" = 'anthropic_compat' ]; then
      printf 'anthropic-version: 2023-06-01\n' >> "$probe_hdr"
      [ -n "$api_key" ] && printf 'x-api-key: %s\n' "$api_key" >> "$probe_hdr"
    elif [ -n "$api_key" ]; then
      printf 'Authorization: Bearer %s\n' "$api_key" >> "$probe_hdr"
    fi
  )

  probe_code=$(curl -sS --max-time 30 \
    -H "@$probe_hdr" \
    --data-binary "@$probe_req" \
    -o "$probe_resp" \
    -w '%{http_code}' \
    "$probe_url" 2>/dev/null || echo 000)
  rm -f "$probe_req" "$probe_hdr" "$probe_resp"
  [ "$probe_code" = '200' ]
}

configure_llm_apply() {
  start_bin=$1
  provider=$2
  base_url=$3
  protocol=$4
  model=$5
  api_key=$6
  run_test=$7

  start_setup_host "$start_bin" || return 1

  req="$TMP_DIR/llm-req.json"
  resp="$TMP_DIR/llm-resp.json"
  configured_model_id=''

  if [ -n "$base_url" ]; then
    [ -n "$provider" ] || provider='custom'
    [ -n "$protocol" ] || protocol='openai_compat'
    case "$protocol" in
      openai_compat|openai_responses|anthropic_compat) ;;
      *)
        stop_setup_host
        die "Unsupported --llm-protocol '${protocol}'. Expected openai_compat, openai_responses, or anthropic_compat."
        ;;
    esac

    if [ -z "$model" ]; then
      info "Discovering models from ${base_url}..."
      disc_ids="$TMP_DIR/discovered-models.txt"
      if discover_endpoint_models "$base_url" "$protocol" "$api_key" "$disc_ids"; then
        model=$(head -n 1 "$disc_ids")
        ok "Discovered model: ${model}"
      else
        stop_setup_host
        die 'Could not auto-discover models from endpoint; pass --llm-model MODEL_ID.'
      fi
    fi

    esc_prov=$(json_escape "$provider")
    esc_proto=$(json_escape "$protocol")
    esc_base=$(json_escape "$base_url")
    esc_model=$(json_escape "$model")
    esc_key=$(json_escape "$api_key")
    (umask 077; printf '{"provider_name":"%s","protocol":"%s","base_url":"%s","api_key":"%s","models":["%s"]}' \
      "$esc_prov" "$esc_proto" "$esc_base" "$esc_key" "$esc_model" > "$req")

    info "Connecting ${provider} (${protocol}) at ${base_url}..."
    if ! kageha_api_post '/api/provider-setup/connect' "$req" "$resp"; then
      rm -f "$req"
      stop_setup_host
      return 1
    fi
    rm -f "$req"

    configured_model_id=$(json_extract_string "$resp" 'id' || true)
    [ -n "$configured_model_id" ] || configured_model_id="${provider}/${model}"
    ok "Connected model ${configured_model_id}"

    # Set as default model for new chats.
    esc_id=$(json_escape "$configured_model_id")
    (umask 077; printf '{"default":"%s"}' "$esc_id" > "$req")
    if kageha_api_post '/api/provider-setup/roles' "$req" "$resp"; then
      ok "Set default chat model to ${configured_model_id}"
    fi
    rm -f "$req"
  else
    case "$provider" in
      openai|anthropic|gemini|commandcode|zai) ;;
      '')
        stop_setup_host
        die 'Specify --llm-provider (openai, anthropic, gemini, commandcode, zai) or --llm-base-url for a custom endpoint.'
        ;;
      *)
        stop_setup_host
        die "Custom provider '${provider}' requires --llm-base-url (e.g. https://openrouter.ai/api/v1)."
        ;;
    esac
    if [ -z "$api_key" ]; then
      stop_setup_host
      die "An API key is required for '${provider}'. Set KAGEHA_LLM_API_KEY or pass --llm-api-key."
    fi

    esc_prov=$(json_escape "$provider")
    esc_key=$(json_escape "$api_key")
    (umask 077; printf '{"provider":"%s","api_key":"%s","verify":false}' "$esc_prov" "$esc_key" > "$req")
    info "Saving ${provider} API key in Kageha's local credential store..."
    if ! kageha_api_post '/api/provider-setup/key' "$req" "$resp"; then
      rm -f "$req"
      stop_setup_host
      return 1
    fi
    rm -f "$req"
    ok "Saved ${provider} API key"

    if [ -n "$model" ]; then
      configured_model_id=$model
      esc_id=$(json_escape "$model")
      (umask 077; printf '{"default":"%s"}' "$esc_id" > "$req")
      if kageha_api_post '/api/provider-setup/roles' "$req" "$resp"; then
        ok "Set default chat model to ${model}"
      fi
      rm -f "$req"
    fi
  fi

  if [ "$run_test" -eq 1 ] && [ -n "$configured_model_id" ]; then
    info "Testing live completion with ${configured_model_id}..."
    esc_id=$(json_escape "$configured_model_id")
    (umask 077; printf '{"model_id":"%s","make_default":true,"detailed":true}' "$esc_id" > "$req")
    test_passed=0
    if kageha_api_post '/api/provider-setup/test' "$req" "$resp"; then
      if grep -q '"ok"[[:space:]]*:[[:space:]]*true' "$resp"; then
        test_passed=1
      elif [ -n "$base_url" ] && grep -qi 'blocking execution threads' "$resp"; then
        if probe_endpoint_direct "$base_url" "$protocol" "$model" "$api_key"; then
          test_passed=1
        fi
      fi
    fi
    if [ "$test_passed" -eq 1 ]; then
      ok "Live model test succeeded for ${configured_model_id}"
    else
      test_err=$(json_extract_string "$resp" 'error' || true)
      warn "Model saved, but live test failed: ${test_err:-check credentials and endpoint}"
    fi
    rm -f "$req"
  fi

  stop_setup_host
  LLM_CONFIGURED=1
  return 0
}

prompt_read() {
  prompt_label=$1
  default_val=${2:-}
  if [ -n "$default_val" ]; then
    printf '%s [%s]: ' "$prompt_label" "$default_val" >/dev/tty
  else
    printf '%s: ' "$prompt_label" >/dev/tty
  fi
  IFS= read -r answer </dev/tty || answer=''
  if [ -z "$answer" ]; then
    answer=$default_val
  fi
  printf '%s' "$answer"
}

prompt_secret() {
  prompt_label=$1
  printf '%s: ' "$prompt_label" >/dev/tty
  if command -v stty >/dev/null 2>&1; then
    stty -echo </dev/tty 2>/dev/null || true
    IFS= read -r secret_val </dev/tty || secret_val=''
    stty echo </dev/tty 2>/dev/null || true
    printf '\n' >/dev/tty
  else
    IFS= read -r secret_val </dev/tty || secret_val=''
  fi
  printf '%s' "$secret_val"
}

configure_llm_interactive() {
  start_bin=$1
  if [ ! -r /dev/tty ]; then
    die 'Interactive LLM setup requires a terminal (/dev/tty). For headless setup, pass --llm-provider / --llm-base-url / --llm-model.'
  fi
  make_tmp_dir

  printf '\n' >/dev/tty
  info 'Optional LLM provider setup (you can also configure or change this anytime in Settings -> Models):'
  printf '  1) OpenAI-compatible endpoint (Ollama, vLLM, OpenRouter, LiteLLM, custom gateway)\n' >/dev/tty
  printf '  2) OpenAI API key\n' >/dev/tty
  printf '  3) Anthropic API key\n' >/dev/tty
  printf '  4) Anthropic-compatible endpoint\n' >/dev/tty
  printf '  5) Gemini API key (image generation / Gemini)\n' >/dev/tty
  printf '  6) Skip for now\n' >/dev/tty
  choice=$(prompt_read 'Select an option (1-6)' '6')

  sel_provider=''
  sel_base=''
  sel_proto=''
  sel_model=''
  sel_key=''
  sel_test=0

  case "$choice" in
    1|4)
      if [ "$choice" = '1' ]; then
        sel_proto='openai_compat'
        default_name='custom'
        default_url='http://127.0.0.1:11434/v1'
      else
        sel_proto='anthropic_compat'
        default_name='custom-anthropic'
        default_url='https://api.anthropic.com'
      fi
      sel_provider=$(prompt_read 'Provider name (lowercase letters, digits, hyphens)' "$default_name")
      sel_base=$(prompt_read 'Base URL' "$default_url")
      if [ "$choice" = '1' ]; then
        proto_choice=$(prompt_read 'API format (openai_compat or openai_responses)' 'openai_compat')
        sel_proto=$proto_choice
      fi
      sel_key=$(prompt_secret 'API key (leave blank if not required, e.g. local Ollama)')

      # Try auto-discovering models using Kageha's native discovery endpoint.
      discovered_list="$TMP_DIR/interactive-models.txt"
      if start_setup_host "$start_bin"; then
        if discover_endpoint_models "$sel_base" "$sel_proto" "$sel_key" "$discovered_list"; then
          printf '\nDiscovered models:\n' >/dev/tty
          awk 'NR <= 15 { printf "  %d) %s\n", NR, $0 }' "$discovered_list" >/dev/tty
          first_model=$(head -n 1 "$discovered_list")
          pick=$(prompt_read 'Model number or exact model ID' "$first_model")
          case "$pick" in
            *[!0-9]*|'') sel_model=$pick ;;
            *)
              picked=$(awk -v n="$pick" 'NR == n { print; exit }' "$discovered_list")
              sel_model=${picked:-$pick}
              ;;
          esac
        fi
        stop_setup_host
      fi

      if [ -z "$sel_model" ]; then
        sel_model=$(prompt_read 'Model ID (e.g. gpt-4.1, qwen2.5:14b)')
      fi
      [ -n "$sel_model" ] || { warn 'No model ID entered; skipping LLM setup.'; return 0; }

      test_ans=$(prompt_read 'Send a quick test request now? (y/N)' 'N')
      case "$test_ans" in y|Y|yes|YES) sel_test=1 ;; esac
      ;;
    2)
      sel_provider='openai'
      sel_key=$(prompt_secret 'OpenAI API key')
      [ -n "$sel_key" ] || { warn 'No API key entered; skipping LLM setup.'; return 0; }
      ;;
    3)
      sel_provider='anthropic'
      sel_key=$(prompt_secret 'Anthropic API key')
      [ -n "$sel_key" ] || { warn 'No API key entered; skipping LLM setup.'; return 0; }
      ;;
    5)
      sel_provider='gemini'
      sel_key=$(prompt_secret 'Gemini API key')
      [ -n "$sel_key" ] || { warn 'No API key entered; skipping LLM setup.'; return 0; }
      ;;
    6|''|skip|Skip)
      info 'Skipping LLM setup — configure a provider anytime in Settings -> Models.'
      return 0
      ;;
    *)
      warn "Unrecognized choice '${choice}'; skipping LLM setup."
      return 0
      ;;
  esac

  configure_llm_apply "$start_bin" "$sel_provider" "$sel_base" "$sel_proto" "$sel_model" "$sel_key" "$sel_test"
}

maybe_configure_llm() {
  installed_mode=$1
  [ "$SKIP_LLM" -eq 0 ] || return 0

  has_llm_flags=0
  if [ -n "$LLM_PROVIDER" ] || [ -n "$LLM_BASE_URL" ] || [ -n "$LLM_MODEL" ] || [ -n "$LLM_API_KEY" ]; then
    has_llm_flags=1
  fi

  start_bin=$(resolve_installed_start "$installed_mode" || true)

  if [ "$has_llm_flags" -eq 1 ]; then
    [ -n "$start_bin" ] || die 'Kageha is not installed yet; install Kageha before configuring an LLM.'
    configure_llm_apply "$start_bin" "$LLM_PROVIDER" "$LLM_BASE_URL" "$LLM_PROTOCOL" "$LLM_MODEL" "$LLM_API_KEY" "$LLM_TEST"
    return $?
  fi

  if [ "$CONFIGURE_LLM" -eq 1 ]; then
    [ -n "$start_bin" ] || die 'Kageha is not installed yet; install Kageha before configuring an LLM.'
    configure_llm_interactive "$start_bin"
    return $?
  fi

  # Offer optional interactive setup only when running interactively in a terminal.
  if [ "$YES" -eq 0 ] && [ -t 0 ] && [ -t 1 ] && [ -r /dev/tty ] && [ -n "$start_bin" ]; then
    printf '\n' >/dev/tty
    ans=$(prompt_read 'Would you like to configure an LLM provider now? (y/N)' 'N')
    case "$ans" in
      y|Y|yes|YES)
        configure_llm_interactive "$start_bin"
        ;;
    esac
  fi
}

# --- Main flow ----------------------------------------------------------------

main() {
  detect_platform
  info "Detected platform: ${TARGET} (${RAW_OS} / ${RAW_ARCH})"

  if [ "$UNINSTALL" -eq 1 ]; then
    do_uninstall
    exit 0
  fi

  if [ "$CHECK_ONLY" -eq 1 ]; then
    if [ "$PREBUILT_SUPPORTED" -eq 1 ]; then
      ok "Prebuilt releases are available for ${TARGET}"
    else
      warn "No prebuilt release for ${TARGET}; use --from-source to build locally."
    fi
    check_readiness
    exit 0
  fi

  installed_mode='bundle'

  if [ "$LLM_ONLY" -eq 1 ]; then
    if [ "$CONFIGURE_LLM" -eq 0 ] && [ -z "$LLM_PROVIDER" ] && [ -z "$LLM_BASE_URL" ] && [ -z "$LLM_MODEL" ] && [ -z "$LLM_API_KEY" ]; then
      CONFIGURE_LLM=1
    fi
    maybe_configure_llm "$installed_mode"
    exit 0
  fi

  if [ -n "$ARCHIVE_PATH" ]; then
    [ -f "$ARCHIVE_PATH" ] || die "Archive not found: $ARCHIVE_PATH"
    make_tmp_dir
    if [ -n "$SHA256_PATH" ]; then
      [ -f "$SHA256_PATH" ] || die "Checksum file not found: $SHA256_PATH"
      verify_sha256 "$ARCHIVE_PATH" "$SHA256_PATH"
    elif [ -f "${ARCHIVE_PATH}.sha256" ]; then
      verify_sha256 "$ARCHIVE_PATH" "${ARCHIVE_PATH}.sha256"
    else
      warn 'No .sha256 file provided alongside --archive; skipping checksum verification.'
    fi
    install_tarball "$ARCHIVE_PATH" "${VERSION:-local}"
  elif [ "$FROM_SOURCE" -eq 1 ]; then
    build_and_install_from_source
  else
    if [ "$PREBUILT_SUPPORTED" -eq 0 ]; then
      err "No prebuilt Kageha release is available for ${TARGET} yet."
      printf '\n' >&2
      printf 'You can build and install Kageha from source instead:\n' >&2
      printf '  curl -fsSL https://raw.githubusercontent.com/%s/main/install.sh | sh -s -- --from-source\n' "$REPO" >&2
      exit 1
    fi

    if [ "$GLIBC_WARN" -eq 1 ]; then
      warn "Detected glibc ${GLIBC_VER}; prebuilt Linux builds target Ubuntu 24.04 (glibc 2.39)."
      warn 'If Kageha fails to start, re-run with --from-source.'
    fi

    resolve_release
    info "Downloading ${RESOLVED_ASSET_NAME} (${RESOLVED_TAG})..."
    dl_asset="$TMP_DIR/$RESOLVED_ASSET_NAME"
    dl_sha="$TMP_DIR/${RESOLVED_ASSET_NAME}.sha256"
    http_get "$RESOLVED_ASSET_URL" "$dl_asset"
    http_get "$RESOLVED_SHA_URL" "$dl_sha"
    verify_sha256 "$dl_asset" "$dl_sha"

    case "$RESOLVED_ASSET_NAME" in
      *.dmg)
        install_macos_dmg "$dl_asset"
        installed_mode='macos-app'
        ;;
      *.tar.gz)
        install_tarball "$dl_asset" "$RESOLVED_TAG"
        ;;
      *)
        die "Unexpected asset type: $RESOLVED_ASSET_NAME"
        ;;
    esac
  fi

  check_readiness
  maybe_configure_llm "$installed_mode"
  check_path_hint
  print_next_steps "$installed_mode"

  if [ "$AUTO_OPEN" -eq 1 ]; then
    printf '\n'
    info 'Launching Kageha...'
    exec "$BIN_DIR/kageha" open
  fi
}

main "$@"
