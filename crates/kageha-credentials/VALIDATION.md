# Embedded vault validation

Phase 3 removes hosted-service, routing, transfer, and replacement fixtures. Historical service validation is not evidence for the embedded-only architecture.

```sh
cargo check --workspace --all-targets
cargo test -p kageha-core -p kageha-auth -p kageha-credentials -p kageha-browser --lib
cargo test -p kageha-credentials --test conformance
cargo test -p kageha-loop --lib ui_credentials
cargo test -p kageha-loop --lib native_auth
cargo test -p kageha-loop --lib ui_mcp_oauth
cargo build -p kageha-credentials --example embedded
node crates/kageha-credentials/tests/examples.mjs
```

`conformance.rs` covers encrypted storage and tamper detection, private key files, scoped access, CAS and idempotency, revocation/lease fencing, refresh contention and uncertainty, deadlines/cancellation, backup integrity and KDF bounds, restore authority, audit isolation, and key rotation. Browser library tests cover encrypted durable passwords, scope isolation, staged rotation and concurrent promotion, secure storage, and authorization cache validation. OAuth helper tests cover RFC 7636 PKCE and pending-state consumption rules; loop tests retain provider scope/account policy, MCP resource/issuer binding, assertions, mTLS, and callback behavior.

TCP/Unix listener tests can fail with `Operation not permitted` in a sandbox; report these separately from assertion or compilation failures. Packaged macOS Keychain UI authorization and live-provider consent still require explicit device/account validation. Tests use disposable keys and state; they must not alter user credential stores or Keychain entries.
