# Standalone HTTP API (`kageha-browser`)

`kageha-browser` can expose its RPC surface over a local authenticated HTTP endpoint for standalone integrations and automated testing.

## Startup

Create a `0600` bearer token file (at least 32 bytes), then start the daemon with `--standalone on`, `--http-listen`, and `--http-token-file`:

```sh
TOKEN_FILE="$DEV_BROWSER_ROOT/http.token"
umask 077 && openssl rand -hex 32 > "$TOKEN_FILE"

kageha-browser \
  --state-dir "$DEV_BROWSER_ROOT/state" \
  --instance-id browser-standalone \
  --application-id standalone-client \
  --chromium "/absolute/path/to/Chromium" \
  --standalone on \
  --persist-private on \
  --http-listen 127.0.0.1:18443 \
  --http-token-file "$TOKEN_FILE"
```

## Endpoints

All requests require `Authorization: Bearer <token>` and bind strictly to loopback unless explicitly configured.

| Endpoint | Method | Purpose |
| --- | --- | --- |
| `/v1/health` | `GET` | Readiness, `service_epoch`, and advertised `methods` |
| `/v1/rpc` | `POST` | Invoke any supported daemon RPC (`launch_browser`, `open_tab`, `list_tabs`, `select_tab`, `close_tab`, `close_browser`, `browser_selection`, `switch_profile`, `direct_exec`, `headless_exec`, `panel_action`, `claim_control`, `release_control`) |
| `/v1/preview` | `POST` | Fetch a JPEG/PNG frame (`preview_tab`, `capture_tab`, `headless_capture`) |

## Request Envelope (`/v1/rpc`)

```json
{
  "workspace_id": "my-workflow",
  "client_id": "http-client",
  "service_epoch": "<epoch-from-/v1/health>",
  "method": "direct_exec",
  "params": {
    "action": "observe",
    "url": "https://example.com"
  }
}
```

## Verification

Run the standalone HTTP integration test with a real Chromium binary:

```sh
node crates/kageha-browser/tests/http_api.mjs
```
