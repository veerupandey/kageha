# Model/provider migration checkpoint — 2026-11-08

The operator explicitly requested migration of existing dotenv provider keys. The source was the original checkout's `.env`; the Rust worktree's `.env` contained no provider keys. No secret values are included in this report.

## Changes applied to existing state

- Repaired 90 imported model connections/aliases in the existing application database, including two typed Cloudflare routes. IDs, history, pricing/context metadata, explicit endpoint edits and role choices were preserved. The final inventory has zero unresolved endpoint templates and zero pending configuration repairs.
- Imported nine provider credential bindings into the existing encrypted vault: Antigravity, Azure, CommandCode, CommandCode Messages, Gemini, Kiro, OpenCode Go, SiliconFlow and Z.ai. The two existing Cloudflare/OpenAI bindings were preserved rather than overwritten from an older source file.
- The source `.env` remains unchanged. Import is explicit; another checkout's `.env` is not an automatic runtime fallback.
- Source execution now finds the selected workspace's resource catalog when installed resources are absent. Layered catalogs retain inherited provider settings and explicit per-model overrides.
- Legacy Gemini catalog connections normalize to Google's OpenAI-compatible endpoint. This does not implement native-only Gemini API features.
- Credentialed local proxies use literal loopback IP addresses; remote HTTP and lookalike hostnames remain rejected.
- Empty optional OpenAI `tools` arrays are omitted. This fixed a real Cloudflare HTTP 400 response.
- Restart no longer replaces imported account-scoped URLs with unresolved dotenv placeholders; the end-to-end fixture restarts without the source dotenv file loaded and verifies stable configuration and a no-op rerun.

The idle live chat backend was updated and restarted using its existing state, token, browser and runtime-service configuration. macOS requested fresh Keychain authorization for the rebuilt executable; authorization must complete before the new process can resolve existing credentials. The vault was not replaced or recreated.

## Evidence

```sh
cargo test -p kageha-models
cargo test -p kageha-loop --lib
node crates/kageha-loop/tests/model_migration_e2e.mjs
cargo run -p kageha-models --example audit_catalog -- WORKSPACE SOURCE_ENV
cargo run -p kageha-models --example probe_model -- WORKSPACE SOURCE_ENV MODEL_ID
```

At this checkpoint: 12 model unit tests, four model integration tests, and 76 host library tests passed. The real-vault migration fixture and the existing two-protocol model-catalog fixture passed without Python or Keychain, covering source import, metadata preservation, conditional model updates, restart/repeat execution, revocation preservation and absence of fixture secrets from public responses/settings/history/logs.

Authenticated live discovery succeeded for CommandCode, CommandCode Messages, Gemini, OpenAI and Z.ai. Five representative completions also passed through the running Kageha API using migrated/preserved vault bindings: `cmd-deepseek-v4-flash`, `commandcode/claude-haiku-5-5`, `gemini-flash`, `gpt-5.4-mini`, and `zai-glm-5.3-flash`. The updated independent adapter successfully completed `cf-glm-5.3` after the empty-tools fix. Discovery and representative completions do not prove every advertised model's tool/multimodal behavior.

## Retained external blockers

- Anthropic: no `ANTHROPIC_API_KEY` was present in the selected source.
- Antigravity: the source key received HTTP 401 from its local proxy.
- Kiro: no listener was present at the configured proxy port (or the catalog's alternate port).
- Codex app-server: ten retained entries still require an unimplemented execution/authentication adapter; API-key migration does not provide subscription authentication.
- `commandcode/poolside-laguna-s-2-1-free`: not advertised for this account and returned HTTP 403 in a bounded probe. No paid replacement was silently substituted.
- Azure, SiliconFlow and OpenCode Go: keys were imported, but no chat model entries for these disabled/unconfigured providers existed in the retained catalog. Importing a key alone is not a successful connection test.
- Cloudflare's compatible `/models` route returned HTTP 405; this did not prevent the corrected chat completion from succeeding.

Google's advertised IDs include a `models/` prefix and Z.ai's IDs differ in case from some retained aliases. The audit compares these representations without falsely declaring the underlying models absent.

## Plaintext verification limits

Logical application tables contained none of the scanned source key values after migration, and the newly imported keys were not exposed in public migration reports. Raw-byte scanning found remnants of the two previously managed Cloudflare/OpenAI values in older application SQLite/WAL pages, outside logical rows. Deleting rows does not erase historical pages, backups or snapshots; secure deletion is not claimed. The original dotenv source is intentionally retained.
