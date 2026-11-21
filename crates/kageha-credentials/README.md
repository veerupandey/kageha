# Embedded credential vault

`kageha-credentials` is the encrypted local Rust vault used by Kageha and its browser. It provides no hosted service, remote client, registry, replacement coordinator, or credential CLI. The temporary empty `client` feature only preserves manifest compatibility while hosts remove that feature selection.

```sh
cargo run -p kageha-credentials --example embedded
cargo test -p kageha-credentials
```

Compose `Vault::open` with a `CredentialRepository`, `KeyProtector`, and explicit grants from `kageha_core::contracts::credentials`. `Vault` implements the local `CredentialStore` ports: resolution, administration, refresh, and control. Trusted adapters construct access identities and keep namespace, reference, purpose, and destination checks intact. There is no state-transfer port on the local store.

A `SecretLease` is non-serializable, redacted in Debug, zeroizing, and valid for at most 60 seconds. Resolve immediately before dispatch and validate the lease before sending input. Vault errors, revocation, and tombstones must fail closed; they must never select an environment fallback. The UI publishes references and status, never stored values. `/api/credentials/revoke` creates a durable tombstone.

## Keys, storage, and recovery

SQLite state uses private directories and files. Headless/Linux hosts supply a private 32-byte binary key through `FileKeys`; the file must be owned by the account with mode `0600`. No plaintext key is generated beside the vault. macOS hosts can use `MacKeychain`; background reads do not prompt, and explicit authorization remains an authenticated settings action. Keychain denial, wrong keys, and unsafe permissions leave storage locked.

Kageha uses `KAGEHA_CREDENTIAL_KEY_FILE` for an explicit mounted key. The browser supports `KAGEHA_BROWSER_CREDENTIAL_KEY_FILE` (falling back to that shared variable) and stores its encrypted SQLite vault under `KAGEHA_BROWSER_CREDENTIAL_DIR`. Browser password use remains bound to workspace, exact HTTPS origin, and account. Rotation stages a durable candidate and promotes it only against the observed active revision. Legacy encrypted browser files are no longer imported.

`Vault::rotate_key` atomically rewraps the bounded vault snapshot. After interruption, either the old or new complete generation is visible; retain the previous key until verification and retention policy allow retirement. The `recovery` module retains bounded Argon2id backup/restore and authenticated encryption. Restore requires an empty destination and advances authentication authority. Recovery passphrases are secret bytes, never command arguments.

Payloads and per-record data keys use XChaCha20-Poly1305 with random nonces. Associated data binds vault, reference, namespace, kind, revision, expiry, and state. Receipt fingerprints are keyed HMACs; audits contain no secret values or unkeyed secret hashes. Deleting a SQLite row does not erase backups, WAL remnants, or storage snapshots.

## OAuth

Refresh admission, dispatch, completion, and recovery remain durable and fenced. An uncertain token exchange is never automatically replayed. Reconnect creates a new opaque authorization ID; refresh and key rotation preserve it. Trusted OAuth adapters may inspect expired grants using explicit namespace-scoped export permission; model and frontend callers do not receive it. Google scope/account checks and MCP issuer/resource binding, PKCE, assertions, callback listeners, and OAuth mTLS remain in their integration adapters.

See [validation](VALIDATION.md) for commands and coverage.
