#!/usr/bin/env bash
# Run the built WebUI and native backend on one listener.
set -euo pipefail

repo="${KAGEHA_REPO_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
state="${KAGEHA_STATE_DIR:-$repo/.kageha/rust-webui}"
workspace="${KAGEHA_WORKSPACE:-$repo}"
host="${KAGEHA_WEBUI_HOST:-127.0.0.1}"
port="${KAGEHA_WEBUI_PORT:-8788}"
bin="${KAGEHA_LOOP_BIN:-$repo/target/release/kageha-loop}"
dist="${KAGEHA_WEBUI_DIST:-$repo/frontend/dist}"
resources="${KAGEHA_RESOURCE_DIR:-$repo/resources}"
pidfile="$state/webui.pid"
log="$state/webui.log"

running() {
  [[ -f "$pidfile" ]] || return 1
  local pid command
  read -r pid < "$pidfile"
  [[ "$pid" =~ ^[0-9]+$ ]] || return 1
  command="$(ps -p "$pid" -o command= 2>/dev/null)" || return 1
  [[ "$command" == *kageha-loop\ serve* && "$command" == *"$state"* ]]
}

# Inspect the listener before creating a token or spawning another instance.
check_port() {
  local pid command owner_state
  pid="$(lsof -nP -iTCP:"$port" -sTCP:LISTEN -t 2>/dev/null | head -n 1)" || true
  [[ -n "$pid" ]] || return 0
  command="$(ps -p "$pid" -o command= 2>/dev/null)" || command=unknown
  owner_state="$(lsof -a -p "$pid" -Fn 2>/dev/null | sed -n 's|^n\(.*\)/native-server.lock$|\1|p' | head -n 1)" || true
  printf 'Port %s is already in use by PID %s (%s).\n' "$port" "$pid" "$command" >&2
  if [[ -n "$owner_state" ]]; then
    printf 'That Kageha instance uses state dir: %s\nStop it with: KAGEHA_STATE_DIR=%q %q stop (or kill -TERM %s).\n' "$owner_state" "$owner_state" "$repo/scripts/start_webui.sh" "$pid" >&2
  else
    printf 'Stop that process with kill -TERM %s.\n' "$pid" >&2
  fi
  printf 'Or choose another port: KAGEHA_WEBUI_PORT=<free-port> %q start\n' "$repo/scripts/start_webui.sh" >&2
  return 1
}

show_token() {
  local address="$host:$port" pid
  if running; then
    read -r pid < "$pidfile"
    address="$(lsof -a -p "$pid" -nP -iTCP -sTCP:LISTEN -Fn 2>/dev/null | sed -n 's/^n//p' | head -n 1)" || true
    address="${address:-$host:$port}"
  else
    check_port || return 1
  fi
  printf 'Token for Kageha state dir %s, listener %s (%s).\n' "$state" "$address" "$(if running; then printf running; else printf stopped; fi)" >&2
  if [[ -n "${KAGEHA_SERVER_TOKEN:-}" ]]; then printf '%s\n' "$KAGEHA_SERVER_TOKEN"
  elif [[ -s "$state/server.token" ]]; then cat "$state/server.token"
  else printf 'No token exists for this instance. Start it first.\n' >&2; return 1; fi
}

serve() {
  check_port || return 1
  [[ -x "$bin" ]] || { printf 'Build kageha-loop with cargo build --locked --release -p kageha-loop\n' >&2; return 1; }
  [[ -f "$dist/index.html" ]] || { printf 'Build the frontend with npm run build in frontend\n' >&2; return 1; }
  umask 077
  mkdir -p "$state"
  if [[ -z "${KAGEHA_SERVER_TOKEN:-}" ]]; then
    if [[ ! -e "$state/server.token" ]]; then
      (set -o noclobber; openssl rand -hex 32 > "$state/server.token") || [[ -s "$state/server.token" ]]
    fi
    read -r KAGEHA_SERVER_TOKEN < "$state/server.token"
  fi
  if [[ "$(uname -s)" == Linux ]]; then
    if [[ -z "${KAGEHA_CREDENTIAL_KEY_FILE:-}" ]]; then
      export KAGEHA_CREDENTIAL_KEY_FILE="$state/vault.key"
      if [[ ! -e "$KAGEHA_CREDENTIAL_KEY_FILE" ]]; then
        tmp_key="$(mktemp "$state/.vault.XXXXXXXX")"
        dd if=/dev/urandom of="$tmp_key" bs=32 count=1 2>/dev/null
        ln "$tmp_key" "$KAGEHA_CREDENTIAL_KEY_FILE" 2>/dev/null || [[ -f "$KAGEHA_CREDENTIAL_KEY_FILE" ]]
        rm -f "$tmp_key"
      fi
    fi
    if [[ -z "${KAGEHA_LINUX_OVERLAY_BIN:-}" && -x "$HOME/.local/bin/kageha-linux-overlay" ]]; then
      export KAGEHA_LINUX_OVERLAY_BIN="$HOME/.local/bin/kageha-linux-overlay"
    fi
    if [[ -n "${DISPLAY:-}" && -z "${WAYLAND_DISPLAY:-}" && -z "${KAGEHA_LINUX_BROWSER:-}" && -z "${KAGEHA_COMPUTER_NATIVE_X11+x}" && -x "${KAGEHA_COMPUTER_BIN:-$repo/target/release/kageha-computer}" ]]; then
      export KAGEHA_COMPUTER_NATIVE_X11=1
    fi
  fi
  export KAGEHA_SERVER_TOKEN KAGEHA_WEBUI_DIST="$dist" KAGEHA_RESOURCE_DIR="$resources"
  export KAGEHA_MODELS_FILE="${KAGEHA_MODELS_FILE:-$resources/models.yaml}"
  exec "$bin" serve "$workspace" "$state" "$host:$port"
}

start() {
  if running; then printf 'WebUI already running on %s:%s\n' "$host" "$port"; return; fi
  check_port || return 1
  umask 077
  mkdir -p "$state"
  local offset=0
  [[ ! -f "$log" ]] || offset="$(wc -c < "$log" | tr -d ' ')"
  nohup "$BASH" "${BASH_SOURCE[0]}" serve >> "$log" 2>&1 < /dev/null &
  local pid=$!
  printf '%s\n' "$pid" > "$pidfile"
  for _ in {1..100}; do
    if ! kill -0 "$pid" 2>/dev/null; then
      printf 'WebUI startup failed. See %s\n' "$log" >&2
      return 1
    fi
    if tail -c "+$((offset + 1))" "$log" | grep -q '^Rust chat service listening on '; then
      printf 'WebUI listening on http://%s:%s (log %s)\n' "$host" "$port" "$log"
      return
    fi
    sleep 0.1
  done
  printf 'WebUI did not report readiness. See %s\n' "$log" >&2
  return 1
}

stop() {
  if running; then
    local pid
    read -r pid < "$pidfile"
    kill -TERM "$pid"
    for _ in {1..100}; do
      if ! running; then return; fi
      sleep 0.1
    done
    printf 'WebUI is still shutting down. See %s\n' "$log" >&2
    return 1
  fi
}

case "${1:-start}" in
  serve) serve ;;
  start) start ;;
  stop) stop ;;
  restart) stop; start ;;
  token) show_token ;;
  status)
    if running; then printf 'WebUI running on %s:%s (log %s)\n' "$host" "$port" "$log"
    else printf 'WebUI stopped\n'; fi ;;
  *) printf 'Usage: %s {start|stop|restart|status|serve|token}\n' "$0" >&2; exit 2 ;;
esac
