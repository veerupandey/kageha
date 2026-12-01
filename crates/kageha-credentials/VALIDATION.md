# Credential vault validation

Validated in the shared Rust migration worktree on 2026-11-07. All credential mutations used disposable keys, databases, accounts and browser fixtures. Existing user credential databases, browser profiles and running services were not migrated or restarted.

## Implemented scope

- Independent embedded library, optional Unix/mTLS service and Rust client implementing shared credential ports.
- Encrypted SQLite records, authenticated record identity/revision, private key protectors, conditional writes, durable receipts, revocation and metadata-only audit records.
- Atomic OAuth grants with durable refresh ownership, dispatch uncertainty and late-response fencing.
- Encrypted recovery export/restore and atomic restartable wrapping-key rotation.
- Durable logical binding replacement, checkpoint catch-up, workload-policy validation, old-generation fencing, precommit cancellation and rollback including newer writes and tombstones.
- Per-dispatch model credential resolution; explicit read-only environment/file sources; write-only WebUI settings; encrypted OAuth identity/history and MCP env/header settings; media/channel resolution; device-local browser passwords with preserved references and HTTPS-origin checks.
- Rust, TypeScript and optional Python clients. The Python client is separately tested; backend fixtures run without Python on their PATH.

## Library and transport checks

```sh
cargo test -p kageha-credentials --all-features
cargo check -p kageha-credentials --no-default-features
cargo check -p kageha-credentials --no-default-features --features service
cargo check -p kageha-credentials --no-default-features --features client
cargo run -p xtask -- boundaries
```

The credential suite passes 30 tests: 16 storage/access/recovery tests, six replacement tests, six transport tests, one real IPC replacement test, and one test that interrupts and resumes every durable replacement stage. Transport tests exercise the same baseline flow embedded, over a real Unix socket, and over mutual TLS. Additional cases cover malformed secret-bearing requests without error echo, admission limits before mutation, unavailable key protection, and cancellation after commit before receipt publication.

Coverage includes ciphertext substitution/tampering, wrong keys, nonce uniqueness, unsafe key files, cancellation/deadlines, scoped destinations, workload revocation, concurrent CAS, idempotency conflicts, refresh contention/uncertainty, corrupt recovery bundles, bounded KDF parameters, restore authority, failed replacement preparation, pending-refresh blockers, capability rejection and explicitly approved browser-password transfer. Restarts at each replacement stage use retained journals rather than replaying uncertain writes.

## Kageha compatibility checks

```sh
cargo test -p kageha-loop --lib
cargo test -p kageha-models
cargo test -p kageha-browser credentials
cargo build -p kageha-loop -p kageha-runtime-service -p kageha-browser \
  -p kageha-credentials --all-features --bins --example embedded

node crates/kageha-credentials/tests/examples.mjs
node crates/kageha-runtime-service/tests/credentials_e2e.mjs
node crates/kageha-runtime-service/tests/credentials_replacement_e2e.mjs
node crates/kageha-loop/tests/credential_replacement_e2e.mjs
```

The host library passes 64 tests at this checkpoint; the models suite passes ten unit tests plus its rate-recovery integration test; browser credentials pass three unit tests. The shared checkout can gain unrelated tests after this checkpoint.

The independent Rust example runs unchanged against embedded and service resolution. Runtime tests update credentials between outbound calls, revoke without environment resurrection, and switch embedded to service during an active turn. The WebUI replacement fixture retains the same chat and turn through cutover and rollback. Canary values are checked against public responses, database state, logs and run history where applicable.

Run both storage compositions for existing WebUI and integration behavior:

```sh
export KAGEHA_LOOP_BIN="$PWD/target/debug/kageha-loop"
node crates/kageha-loop/tests/webui_runtime_e2e.mjs
node crates/kageha-loop/tests/native_adapters_e2e.mjs
KAGEHA_TEST_CREDENTIAL_MODE=service node crates/kageha-loop/tests/webui_runtime_e2e.mjs
KAGEHA_TEST_CREDENTIAL_MODE=service node crates/kageha-loop/tests/native_adapters_e2e.mjs

export KAGEHA_BROWSER_BIN="$PWD/target/debug/kageha-browser"
node crates/kageha-loop/tests/webui_credentials_e2e.mjs
KAGEHA_TEST_BROWSER_CREDENTIAL_SERVICE=1 node crates/kageha-loop/tests/webui_credentials_e2e.mjs
```

Both compositions pass. These fixtures cover retained chats, settings, model protocols, planning, specialists, steering/cancellation, crash recovery, MCP execution, OAuth refresh/disconnect races, media, voice artifacts, channel dispatch and browser credential filling. Browser fixtures perform 28 model calls and verify that password material is not returned to the model. They do not submit real job applications or operate user accounts.

```sh
node --test sdk/typescript/credentials.test.mjs
PYTHONPATH=sdk/python python3 -m unittest discover -s sdk/python/tests -p test_credentials.py
```

Three TypeScript and two optional Python client tests pass. Python is used only for the optional SDK test above.

## Linux deployment checks

```sh
docker build -f crates/kageha-credentials/deploy/Dockerfile -t kageha-credentials-validation:local .
docker build --target build -f crates/kageha-credentials/deploy/Dockerfile -t kageha-credentials-builder-validation:local .
docker run --rm kageha-credentials-builder-validation:local cargo test --locked -p kageha-credentials --all-features
node crates/kageha-credentials/tests/linux_container.mjs
```

The container fixture uses a nonroot Linux service, explicit mounted keys, mutual TLS, durable storage, wrapping-key rotation, restart and revocation. Backend runtime operation does not require Python. Containers and volumes belong to the disposable fixture and are removed afterward.

The current release-image build and Linux runtime fixture passed. The final full Linux conformance rerun was interrupted during linking by Docker/containerd filesystem I/O errors after the macOS host ran out of free disk space. The current 30-test suite passed natively; the final Linux suite must be repeated once Docker storage is healthy. This infrastructure failure is not recorded as a passing conformance gate. Only this task's rebuildable credential artifacts were cleaned; Docker and other running services were not restarted.

## Remaining deployment acceptance

This evidence is an implementation checkpoint, not approval to migrate a user's live credential store. Before distribution, exercise macOS Keychain access/denial and application-signing behavior under the actual packaged application identity; automated tests deliberately avoid modifying the user's Keychain. Validate operator certificates, mounted-key ownership, recovery custody and migration against a protected copy of the intended deployment's legacy data. Real provider/account smoke tests require configured test accounts and were not substituted with claims based on fixtures.

Deletion of verified legacy rows does not erase historical backups, WAL remnants or storage snapshots. Recovery bundles and retained previous vaults remain sensitive. No protection is claimed against a compromised adapter already authorized to receive plaintext.
