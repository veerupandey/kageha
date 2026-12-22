//! Compatibility boundary only: encrypted storage is owned by kageha-credentials.
//! SQL transactions publish references, never credential values. Unpublished vault changes fail closed.
use crate::ui_store::{db_error, ApiResult};
use kageha_core::contracts::{execution::Control, ErrorCode};
use kageha_credentials::{keys::FileKeys, repository::SqliteRepository, *};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

pub(crate) struct Engine {
    vault: Arc<dyn CredentialStore>,
    owner: String,
    artifacts: PathBuf,
}
static ENGINES: OnceLock<Mutex<BTreeMap<String, Arc<Engine>>>> = OnceLock::new();
// Scope failures to the same vault/key configuration as the positive cache.
static LOCKED_CACHE: OnceLock<Mutex<Option<(Instant, String, (u16, String))>>> = OnceLock::new();
const LOCKED_CACHE_TTL: Duration = Duration::from_secs(5);

fn clear_locked_cache() {
    if let Some(cache) = LOCKED_CACHE.get() {
        if let Ok(mut cached) = cache.lock() {
            *cached = None;
        }
    }
}

fn credential_override(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

fn vault_path(file: &str) -> Option<PathBuf> {
    credential_override("KAGEHA_CREDENTIAL_VAULT_PATH").map(PathBuf::from)
        .or_else(|| Path::new(file).parent().map(|root| root.join("credentials/vault.sqlite")))
}

fn credential_key_id(owner: &str) -> String {
    credential_override("KAGEHA_CREDENTIAL_KEY_ID")
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("master-{:x}", Sha256::digest(owner.as_bytes())))
}

fn keychain_service() -> String {
    credential_override("KAGEHA_CREDENTIAL_KEYCHAIN_SERVICE")
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "com.kageha.credentials".into())
}

fn engine_cache_key(owner: &str, file: &str) -> String {
    format!("{owner}:{file}:{:?}:{}:{}:{:?}:{:?}", vault_path(file), credential_key_id(owner),
        keychain_service(), std::env::var_os("KAGEHA_CREDENTIAL_KEY_FILE"),
        credential_override("KAGEHA_CREDENTIAL_BACKENDS"))
}

fn cached_locked_error(cache_key: &str) -> Option<(u16, String)> {
    let cached = LOCKED_CACHE.get_or_init(Default::default).lock().ok()?;
    cached.as_ref().filter(|(loaded, key, _)| key == cache_key && loaded.elapsed() < LOCKED_CACHE_TTL)
        .map(|(_, _, failure)| failure.clone())
}

fn keychain_result<T>(cache_key: &str, result: ApiResult<T>) -> ApiResult<T> {
    if let Err((503, message)) = &result {
        if let Ok(mut cached) = LOCKED_CACHE.get_or_init(Default::default).lock() {
            *cached = Some((Instant::now(), cache_key.into(), (503, message.clone())));
        }
    }
    result
}

struct Binding {
    reference: CredentialRef,
    revision: u64,
    revoked: bool,
}
fn error(error: kageha_core::contracts::ServiceError) -> (u16, String) {
    (
        match error.code {
            ErrorCode::NotFound => 404,
            ErrorCode::Unauthorized => 403,
            ErrorCode::Conflict | ErrorCode::StaleGeneration => 409,
            _ => 503,
        },
        error.message,
    )
}
fn runtime() -> ApiResult<&'static tokio::runtime::Runtime> {
    static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|_| "Credential runtime unavailable".into())
        })
        .as_ref()
        .map_err(|e| (503, e.clone()))
}
fn run<T: Send, F: Future<Output = kageha_core::contracts::Result<T>> + Send>(future: F) -> ApiResult<T> {
    let runtime = runtime()?;
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| s.spawn(|| runtime.block_on(future)).join())
            .map_err(|_| (503, "Credential worker unavailable".into()))?
            .map_err(error)
    } else {
        runtime.block_on(future).map_err(error)
    }
}
fn control(flag: &AtomicBool) -> Control<'_> {
    Control {
        cancelled: flag,
        deadline: Some(std::time::Instant::now() + std::time::Duration::from_secs(20)),
    }
}
fn component(name: &str) -> &str {
    if name.starts_with("oauth:") {
        "oauth"
    } else if name.starts_with("mcp:") {
        "mcp"
    } else if name.starts_with("media:") {
        "media"
    } else if name.starts_with("channel:") {
        "channels"
    } else {
        "models"
    }
}
fn access(name: &str) -> CredentialAccess {
    CredentialAccess {
        principal: component(name).into(),
        purpose: "compat".into(),
        destination: "local".into(),
    }
}
fn grants(owner: &str) -> Vec<Grant> {
    let mut grants: Vec<Grant> = ["models", "oauth", "mcp", "media", "channels"]
        .into_iter()
        .map(|part| Grant {
            principal: part.into(),
            namespace: format!("{owner}/{part}"),
            ids: BTreeSet::from(["*".into()]),
            purposes: BTreeSet::from(["compat".into()]),
            destinations: BTreeSet::from(["local".into()]),
            permissions: [
                Permission::Metadata,
                Permission::Resolve,
                Permission::Write,
                Permission::Revoke,
            ]
            .into_iter()
            .collect(),
        })
        .collect();
    for grant in &mut grants {
        if grant.principal == "oauth" {
            grant.permissions.insert(Permission::Export);
        }
    }
    grants
}
pub(crate) fn initialize(db: &Connection) -> ApiResult<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS ui_credential_owner(singleton INTEGER PRIMARY KEY CHECK(singleton=1),owner TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS ui_credential_refs(name TEXT PRIMARY KEY,namespace TEXT NOT NULL,credential_id TEXT NOT NULL,revision INTEGER NOT NULL,revoked INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS ui_voice_artifacts(name TEXT PRIMARY KEY,path TEXT NOT NULL,sha256 TEXT NOT NULL); CREATE TABLE IF NOT EXISTS ui_credential_migrations(id TEXT PRIMARY KEY);").map_err(db_error)?;
    db.execute(
        "INSERT OR IGNORE INTO ui_credential_owner VALUES(1,?)",
        [format!("app:{}", uuid::Uuid::new_v4())],
    )
    .map_err(db_error)?;
    Ok(())
}
fn engine(db: &Connection) -> ApiResult<Arc<Engine>> {
    engine_with_key(db, None)
}
#[cfg(test)]
pub(crate) fn use_disposable_key(db: &Connection) -> ApiResult<()> {
    clear_locked_cache();
    let key = kageha_credentials::crypto::random::<32>().map_err(error)?;
    engine_with_key(db, Some(SecretBytes::new(key.to_vec())))?;
    Ok(())
}
fn engine_with_key(db: &Connection, authorized_key: Option<SecretBytes>) -> ApiResult<Arc<Engine>> {
    let owner: String = match db.query_row(
        "SELECT owner FROM ui_credential_owner WHERE singleton=1",
        [],
        |r| r.get(0),
    ) {
        Ok(owner) => owner,
        Err(_) => {
            initialize(db)?;
            db.query_row(
                "SELECT owner FROM ui_credential_owner WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .map_err(db_error)?
        }
    };
    let file = db.path().unwrap_or("").to_owned();
    let cache_key = engine_cache_key(&owner, &file);
    let mut cache = ENGINES
        .get_or_init(Default::default)
        .lock()
        .map_err(db_error)?;
    if let Some(engine) = cache.get(&cache_key) {
        return Ok(engine.clone());
    }
    if let Some(path) = credential_override("KAGEHA_CREDENTIAL_BACKENDS") {
        if let Some(failure) = cached_locked_error(&cache_key) {
            return Err(failure);
        }
        let flag = AtomicBool::new(false);
        let c = control(&flag);
        let remote = keychain_result(&cache_key,
            crate::ui_credentials_remote::RemoteCredentialBackend::from_env_path(Path::new(&path), &owner).map_err(error))?;
        keychain_result(&cache_key, run(remote.verify_ready(&c)))?;
        let artifacts = Path::new(&file).parent().filter(|p| !p.as_os_str().is_empty())
            .map(|root| root.join("credentials/voice-artifacts"))
            .unwrap_or_else(|| std::env::temp_dir().join(format!("kageha-voice-{}", uuid::Uuid::new_v4())));
        let engine = Arc::new(Engine { vault: Arc::new(remote), owner, artifacts });
        clear_locked_cache();
        cache.insert(cache_key, engine.clone());
        return Ok(engine);
    }
    let keychain_probe = cfg!(target_os = "macos") && !file.is_empty()
        && authorized_key.is_none() && std::env::var_os("KAGEHA_CREDENTIAL_KEY_FILE").is_none();
    // ENGINES serializes initialization, so concurrent readers see the failure
    // cached by the first probe before they can issue another Keychain request.
    if keychain_probe {
        if let Some(failure) = cached_locked_error(&cache_key) {
            return Err(failure);
        }
    }
    let flag = AtomicBool::new(false);
    let c = control(&flag);
    let (repository, keys, artifacts, key_id): (
        Arc<dyn CredentialRepository>,
        Arc<dyn KeyProtector>,
        PathBuf,
        String,
    ) = if file.is_empty() {
        #[cfg(test)]
        {
            let repo = Arc::new(SqliteRepository::in_memory().map_err(error)?);
            let key = SecretBytes::new(
                kageha_credentials::crypto::random::<32>()
                    .map_err(error)?
                    .to_vec(),
            );
            (
                repo,
                Arc::new(keys::SuppliedKey::new("test", key)),
                std::env::temp_dir().join(format!("kageha-voice-{}", uuid::Uuid::new_v4())),
                "test".into(),
            )
        }
        #[cfg(not(test))]
        {
            return Err((
                503,
                "Persistent credential storage requires a persistent host database".into(),
            ));
        }
    } else {
        use std::os::unix::fs::DirBuilderExt;
        let parent = std::path::Path::new(&file)
            .parent()
            .ok_or((503, "Credential state directory unavailable".into()))?;
        let root = parent.join("credentials");
        let mut directory = std::fs::DirBuilder::new();
        directory.recursive(true).mode(0o700);
        directory.create(&root).map_err(db_error)?;
        let path = vault_path(&file).ok_or((503, "Credential vault path unavailable".into()))?;
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            directory.create(parent).map_err(db_error)?;
        }
        let repo = Arc::new(SqliteRepository::open(&path).map_err(error)?);
        let key_id = credential_key_id(&owner);
        let keys: Arc<dyn KeyProtector> =
            if let Some(key) = authorized_key {
                Arc::new(keys::SuppliedKey::new(&key_id, key))
            } else if let Some(path) = std::env::var_os("KAGEHA_CREDENTIAL_KEY_FILE") {
                Arc::new(FileKeys(BTreeMap::from([(
                    key_id.clone(),
                    PathBuf::from(path),
                )])))
            } else {
                #[cfg(target_os = "macos")]
                {
                    let protector = keys::MacKeychain {
                        service: keychain_service(),
                    };
                    if run(repo.header())?.is_none() {
                        keychain_result(&cache_key, run(protector.provision(&key_id)))?;
                    }
                    Arc::new(protector)
                }
                #[cfg(not(target_os = "macos"))]
                {
                    return Err((
                        503,
                        "Mount a private credential key and set KAGEHA_CREDENTIAL_KEY_FILE".into(),
                    ));
                }
            };
        (repo, keys, root.join("voice-artifacts"), key_id)
    };
    let opened = run(Vault::open(repository, keys, &key_id, grants(&owner), &c));
    let vault = Arc::new(if keychain_probe { keychain_result(&cache_key, opened) } else { opened }?);
    let engine = Arc::new(Engine {
        vault,
        owner,
        artifacts,
    });
    clear_locked_cache();
    cache.insert(cache_key, engine.clone());
    Ok(engine)
}
fn binding(db: &Connection, name: &str) -> ApiResult<Option<Binding>> {
    initialize(db)?;
    db.query_row(
        "SELECT namespace,credential_id,revision,revoked FROM ui_credential_refs WHERE name=?",
        [name],
        |r| {
            Ok(Binding {
                reference: CredentialRef {
                    namespace: r.get(0)?,
                    id: r.get(1)?,
                },
                revision: r.get(2)?,
                revoked: r.get(3)?,
            })
        },
    )
    .optional()
    .map_err(db_error)
}

fn binding_digest(name: &str, credential: Option<&Binding>, state: &impl serde::Serialize) -> ApiResult<String> {
    let reference = credential.map(|saved| {
        (&saved.reference.namespace, &saved.reference.id, saved.revision, saved.revoked)
    });
    let fields = serde_json::to_vec(&(name, reference, state)).map_err(db_error)?;
    Ok(data_encoding::HEXLOWER.encode(&Sha256::digest(fields)))
}

pub(crate) fn model_check_revision(
    db: &Connection,
    name: &str,
    oauth: Option<&str>,
    configuration: &impl serde::Serialize,
) -> ApiResult<String> {
    let grant = oauth.map(grant_name);
    let name = grant.as_deref().unwrap_or(name);
    let saved = binding(db, name)?;
    // There is no published revision for environment credentials. Their check
    // is valid for the process that read the environment.
    static PROCESS: OnceLock<String> = OnceLock::new();
    let process = saved.is_none().then(|| PROCESS.get_or_init(|| uuid::Uuid::new_v4().simple().to_string()));
    binding_digest(name, saved.as_ref(), &(configuration, process))
}

fn engine_exists(db: &Connection) -> bool {
    if credential_override("KAGEHA_CREDENTIAL_BACKENDS").is_some_and(|path| Path::new(&path).is_file()) {
        return true;
    }
    let owner = db
        .query_row(
            "SELECT owner FROM ui_credential_owner WHERE singleton=1",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok();
    if let (Some(owner), Some(cache)) = (owner, ENGINES.get()) {
        if cache
            .lock()
            .is_ok_and(|c| c.contains_key(&engine_cache_key(&owner, db.path().unwrap_or(""))))
        {
            return true;
        }
    }
    db.path()
        .filter(|p| !p.is_empty())
        .and_then(vault_path)
        .is_some_and(|path| path.is_file())
}
pub(crate) fn managed(db: &Connection, name: &str) -> ApiResult<bool> {
    if binding(db, name)?.is_some() {
        return Ok(true);
    }
    if engine_exists(db) {
        let engine = engine(db)?;
        let flag = AtomicBool::new(false);
        return Ok(current(&engine, name, &control(&flag))?.is_some());
    }
    Ok(false)
}
fn reference(engine: &Engine, name: &str) -> CredentialRef {
    CredentialRef {
        namespace: format!("{}/{}", engine.owner, component(name)),
        id: name.into(),
    }
}
fn publish(db: &Connection, name: &str, meta: &CredentialMetadata, revoked: bool) -> ApiResult<()> {
    let changed=db.execute("INSERT INTO ui_credential_refs VALUES(?,?,?,?,?) ON CONFLICT(name) DO UPDATE SET namespace=excluded.namespace,credential_id=excluded.credential_id,revision=excluded.revision,revoked=excluded.revoked WHERE excluded.revision>=ui_credential_refs.revision",params![name,meta.reference.namespace,meta.reference.id,meta.revision,revoked]).map_err(db_error)?;
    if changed == 0 {
        return Err((
            409,
            "An older credential receipt cannot replace a newer settings projection".into(),
        ));
    }
    Ok(())
}
fn current(engine: &Engine, name: &str, c: &Control<'_>) -> ApiResult<Option<CredentialMetadata>> {
    match run(engine
        .vault
        .metadata(&access(name), &reference(engine, name), c))
    {
        Ok(v) => Ok(Some(v)),
        Err((404, _)) => Ok(None),
        Err(e) => Err(e),
    }
}
pub(crate) fn secret(db: &Connection, name: &str) -> ApiResult<String> {
    if name.starts_with("voice:") {
        return voice_read(db, name);
    }
    let Some(binding) = binding(db, name)? else {
        if engine_exists(db) {
            let engine = engine(db)?;
            let flag = AtomicBool::new(false);
            if let Some(meta) = current(&engine, name, &control(&flag))? {
                if !matches!(
                    meta.state,
                    CredentialState::Revoked | CredentialState::Deleted
                ) {
                    return Err((409, "Credential settings publication is incomplete".into()));
                }
            }
        }
        return Ok(String::new());
    };
    if binding.revoked {
        return Ok(String::new());
    }
    let engine = engine(db)?;
    let flag = AtomicBool::new(false);
    let c = control(&flag);
    let access = access(name);
    let lease = match run(engine.vault.resolve(&access, &binding.reference, &c)) {
        Ok(lease) => lease,
        Err(error @ (403, _)) => {
            let meta = run(engine.vault.metadata(&access, &binding.reference, &c))?;
            if matches!(
                meta.state,
                CredentialState::Revoked | CredentialState::Deleted | CredentialState::RefreshUncertain
            ) {
                return Ok(String::new());
            }
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    if lease.metadata.reference != binding.reference
        || lease.metadata.revision != binding.revision
        || lease.metadata.state != CredentialState::Active
    {
        return Err((
            409,
            "Credential update is durable but its settings publication needs reconciliation".into(),
        ));
    }
    let value = std::str::from_utf8(lease.secret.expose())
        .map_err(|_| (503, "Credential encoding is invalid".into()))?
        .to_owned();
    Ok(value)
}
/// Pure read-only credential generation hash suitable for `query_only=ON` WAL readers.
/// Returns `Ok(None)` if `ui_credential_refs` has not been created yet.
pub(crate) fn vault_generation_readonly(db: &Connection) -> ApiResult<Option<u64>> {
    use std::hash::{Hash, Hasher};
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ui_credential_refs')",
            [],
            |r| r.get(0),
        )
        .map_err(db_error)?;
    if !exists {
        return Ok(None);
    }
    let mut query = db
        .prepare("SELECT name,revision,revoked FROM ui_credential_refs ORDER BY name")
        .map_err(db_error)?;
    let rows = query
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, bool>(2)?)))
        .map_err(db_error)?;
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    for row in rows {
        row.map_err(db_error)?.hash(&mut hash);
    }
    Ok(Some(hash.finish()))
}

/// Returns the already-initialized vault engine from the in-memory cache without
/// performing any vault I/O or SQLite writes.
pub(crate) fn cached_engine(db: &Connection) -> Option<Arc<Engine>> {
    let owner: String = db
        .query_row("SELECT owner FROM ui_credential_owner WHERE singleton=1", [], |r| r.get(0))
        .ok()?;
    let file = db.path().unwrap_or("").to_owned();
    let cache_key = engine_cache_key(&owner, &file);
    ENGINES.get()?.lock().ok()?.get(&cache_key).cloned()
}

/// Returns the cached vault engine if available, or opens it if the vault has been
/// configured for this database. Never touches the vault when unconfigured.
pub(crate) fn probe_engine(db: &Connection) -> Option<Arc<Engine>> {
    if let Some(eng) = cached_engine(db) {
        return Some(eng);
    }
    if engine_exists(db) {
        engine(db).ok()
    } else {
        None
    }
}

/// Resolves an integration's OAuth readiness and optional Gmail account email without holding
/// any SQLite connection lock during vault socket IPC.
pub(crate) fn oauth_catalog_probe_unlocked(
    engine: &Engine,
    id: &str,
    account_ref: Option<&str>,
) -> ApiResult<(Option<String>, bool, Option<String>)> {
    let name = grant_name(id);
    let flag = AtomicBool::new(false);
    let ctrl = control(&flag);
    let reference = reference(engine, &name);
    let acc = access(&name);
    let lease = match run(engine.vault.resolve(&acc, &reference, &ctrl)) {
        Ok(lease) => lease,
        Err((403 | 404, _)) => return Ok((None, false, None)),
        Err(error) => return Err(error),
    };
    if lease.metadata.reference != reference || lease.metadata.state != CredentialState::Active {
        return Ok((None, false, None));
    }
    let grant = SecretJson::parse(lease.secret.expose())?;
    let ready = grant["access_token"].as_str().is_some_and(|token| !token.is_empty());
    let authority = Some(oauth_identity(engine, id, &grant));
    let mut email = None;
    if ready {
        if let Some(acct_name) = account_ref.filter(|r| r.starts_with(&format!("oauth:{id}:account:"))) {
            let acct_ref = super_reference(engine, acct_name);
            if let Ok(acct_lease) = run(engine.vault.resolve(&access(acct_name), &acct_ref, &ctrl)) {
                if acct_lease.metadata.state == CredentialState::Active {
                    if let Ok(profile) = SecretJson::parse(acct_lease.secret.expose()) {
                        email = profile["email"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
                    }
                }
            }
        }
    }
    Ok((authority, ready, email))
}

fn super_reference(engine: &Engine, name: &str) -> CredentialRef {
    reference(engine, name)
}

/// A number that changes whenever a published credential is added, changed, revoked or
/// removed, for caching [`vault_values`]. Reads only the references, never a value.
pub(crate) fn vault_generation(db: &Connection) -> ApiResult<u64> {
    use std::hash::{Hash, Hasher};
    initialize(db)?;
    let mut query = db
        .prepare("SELECT name,revision,revoked FROM ui_credential_refs ORDER BY name")
        .map_err(db_error)?;
    let rows = query
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, bool>(2)?)))
        .map_err(db_error)?;
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    for row in rows {
        row.map_err(db_error)?.hash(&mut hash);
    }
    Ok(hash.finish())
}
/// Every value held in the credential vault, for the learning pipeline's secret scan
/// (`ui_learning_secrets`; design section 15 "Safety"): the value of each published,
/// active and unexpired credential, or the string fields of a compound one (OAuth
/// grants, private settings, account details). Values of fewer than
/// `kageha_workspace::learning::secrets::MIN_VAULT_VALUE_CHARS` characters are left out. The values
/// stay in memory and are zeroized when dropped; errors never hold a value.
pub(crate) struct VaultSnapshot {
    pub(crate) generation: u64,
    engine: Option<Arc<Engine>>,
    references: Vec<(String, CredentialRef)>,
}

/// Reads the credential reference table under the DB lock without performing vault IPC.
pub(crate) fn vault_snapshot(db: &Connection) -> ApiResult<VaultSnapshot> {
    use std::hash::{Hash, Hasher};
    initialize(db)?;
    let mut query = db
        .prepare("SELECT name,revision,revoked,namespace,credential_id FROM ui_credential_refs ORDER BY name")
        .map_err(db_error)?;
    let rows = query
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, bool>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .map_err(db_error)?;
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    let mut references = Vec::new();
    for row in rows {
        let (name, revision, revoked, namespace, id) = row.map_err(db_error)?;
        (&name, revision, revoked).hash(&mut hash);
        if !revoked {
            references.push((name, CredentialRef { namespace, id }));
        }
    }
    let engine = if references.is_empty() { None } else { Some(engine(db)?) };
    Ok(VaultSnapshot { generation: hash.finish(), engine, references })
}

/// Resolves active, unexpired credential values using a previously captured [`VaultSnapshot`]
/// without holding any SQLite connection lock during vault socket IPC.
pub(crate) fn resolve_vault_values(snapshot: &VaultSnapshot) -> ApiResult<Vec<zeroize::Zeroizing<String>>> {
    use zeroize::Zeroizing;
    fn collect(value: &serde_json::Value, out: &mut Vec<Zeroizing<String>>) {
        match value {
            serde_json::Value::String(text) => out.push(Zeroizing::new(text.clone())),
            serde_json::Value::Array(items) => items.iter().for_each(|item| collect(item, out)),
            serde_json::Value::Object(map) => map.values().for_each(|item| collect(item, out)),
            _ => {}
        }
    }
    let Some(engine) = &snapshot.engine else {
        return Ok(Vec::new());
    };
    let mut values = Vec::new();
    let now_ms = kageha_credentials::crypto::now_ms();
    for (name, reference) in &snapshot.references {
        let flag = AtomicBool::new(false);
        let c = control(&flag);
        let acc = access(name);
        let lease = match run(engine.vault.resolve(&acc, reference, &c)) {
            Ok(lease) => lease,
            Err(resolve_err @ (403 | 404, _)) => {
                match run(engine.vault.metadata(&acc, reference, &c)) {
                    Ok(meta) if meta.state != CredentialState::Active
                        || meta.expires_at_ms.is_some_and(|v| v <= now_ms) => continue,
                    Err((404, _)) => continue,
                    Ok(_) => return Err(resolve_err),
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        };
        if lease.metadata.state != CredentialState::Active
            || lease.metadata.expires_at_ms.is_some_and(|v| v <= now_ms)
        {
            continue;
        }
        let bytes = lease.secret.expose();
        if matches!(bytes.iter().find(|b| !b.is_ascii_whitespace()), Some(b'{' | b'[')) {
            if let Ok(json) = SecretJson::parse(bytes) {
                collect(&json, &mut values);
                continue;
            }
        }
        if let Ok(text) = std::str::from_utf8(bytes) {
            values.push(Zeroizing::new(text.to_owned()));
        }
    }
    values.retain(|value| value.chars().count() >= kageha_workspace::secrets::MIN_VAULT_VALUE_CHARS);
    Ok(values)
}

#[cfg(test)]
pub(crate) fn vault_values(db: &Connection) -> ApiResult<Vec<zeroize::Zeroizing<String>>> {
    let snapshot = vault_snapshot(db)?;
    resolve_vault_values(&snapshot)
}
pub(crate) fn save(db: &Connection, name: &str, value: &str) -> ApiResult<()> {
    clear_locked_cache();
    if name.starts_with("voice:") {
        return voice_save(db, name, value);
    }
    if value.len() > 65536 || value.chars().any(char::is_control) {
        return Err((400, "Credential input exceeds supported limits".into()));
    }
    if value.is_empty() {
        return delete(db, name);
    }
    let engine = engine(db)?;
    let flag = AtomicBool::new(false);
    let c = control(&flag);
    let previous = current(&engine, name, &c)?;
    if let Some(meta) = previous
        .as_ref()
        .filter(|m| m.state == CredentialState::Active)
    {
        let lease = run(engine.vault.resolve(&access(name), &meta.reference, &c))?;
        if lease.secret.expose() == value.as_bytes() {
            return publish(db, name, meta, false);
        }
    }
    let expected = previous.map(|v| v.revision).unwrap_or(0);
    let receipt = run(engine.vault.put(
        &access(name),
        CredentialWrite {
            operation_id: format!("ui:{}", uuid::Uuid::new_v4()),
            reference: reference(&engine, name),
            expected_revision: expected,
            kind: component(name).into(),
            expires_at_ms: None,
            secret: SecretBytes::new(value.as_bytes().to_vec()),
        },
        &c,
    ))?;
    publish(db, name, &receipt.metadata, false)
}
pub(crate) fn delete(db: &Connection, name: &str) -> ApiResult<()> {
    clear_locked_cache();
    if name.starts_with("voice:") {
        db.execute("DELETE FROM ui_voice_artifacts WHERE name=?", [name])
            .map_err(db_error)?;
        return Ok(());
    }
    let engine = engine(db)?;
    let flag = AtomicBool::new(false);
    let c = control(&flag);
    let old = current(&engine, name, &c)?;
    if let Some(meta) = old {
        let metadata = if matches!(
            meta.state,
            CredentialState::Revoked | CredentialState::Deleted
        ) {
            meta
        } else {
            run(engine.vault.revoke(
                &access(name),
                &meta.reference,
                meta.revision,
                &format!("ui-revoke:{}", uuid::Uuid::new_v4()),
                true,
                &c,
            ))?
            .metadata
        };
        publish(db, name, &metadata, true)?;
    } else {
        let created = run(engine.vault.put(
            &access(name),
            CredentialWrite {
                operation_id: format!("ui-empty:{}", uuid::Uuid::new_v4()),
                reference: reference(&engine, name),
                expected_revision: 0,
                kind: component(name).into(),
                expires_at_ms: None,
                secret: SecretBytes::new(Vec::new()),
            },
            &c,
        ))?;
        let deleted = run(engine.vault.revoke(
            &access(name),
            &created.metadata.reference,
            created.metadata.revision,
            &format!("ui-revoke:{}", uuid::Uuid::new_v4()),
            true,
            &c,
        ))?;
        publish(db, name, &deleted.metadata, true)?;
    }
    Ok(())
}
fn voice_save(db: &Connection, name: &str, encoded: &str) -> ApiResult<()> {
    use std::{
        io::Write,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    };
    let bytes = data_encoding::BASE64
        .decode(encoded.as_bytes())
        .map_err(|_| (400, "Voice reference is not valid base64".into()))?;
    if bytes.len() > 12 * 1024 * 1024 {
        return Err((400, "Voice reference exceeds artifact limit".into()));
    }
    let engine = engine(db)?;
    let mut directory = std::fs::DirBuilder::new();
    directory.recursive(true).mode(0o700);
    directory.create(&engine.artifacts).map_err(db_error)?;
    let path = engine.artifacts.join(uuid::Uuid::new_v4().to_string());
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(db_error)?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(db_error)?;
    let hash = format!("{:x}", Sha256::digest(&bytes));
    db.execute("INSERT INTO ui_voice_artifacts VALUES(?,?,?) ON CONFLICT(name) DO UPDATE SET path=excluded.path,sha256=excluded.sha256",params![name,path.to_string_lossy(),hash]).map_err(db_error)?;
    voice_read(db, name)?;
    Ok(())
}
fn voice_read(db: &Connection, name: &str) -> ApiResult<String> {
    initialize(db)?;
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT path,sha256 FROM ui_voice_artifacts WHERE name=?",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((path, hash)) = row else {
        return Ok(String::new());
    };
    let flag = AtomicBool::new(false);
    let snapshot =
        kageha_workspace::file_snapshot(std::path::Path::new(&path), Some(&hash), &control(&flag))
            .map_err(db_error)?;
    Ok(data_encoding::BASE64.encode(&snapshot.bytes))
}
fn has_legacy_secret_table(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='ui_secrets')",
        [],
        |row| row.get(0),
    )
}

fn atomic_oauth_ready(db: &Connection) -> ApiResult<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_credential_migrations WHERE id='oauth_atomic_v1')",
        [],
        |row| row.get(0),
    ).map_err(db_error)
}

fn has_split_oauth_grants(db: &Connection) -> ApiResult<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_credential_refs
            WHERE revoked=0 AND (name GLOB 'oauth:*:token' OR name GLOB 'oauth:*:refresh'))",
        [],
        |row| row.get(0),
    ).map_err(db_error)
}

pub(crate) fn prepare_host(db: &Connection) -> ApiResult<()> {
    crate::ui_store::initialize(db).map_err(db_error)?;
    initialize(db)?;
    let tx = db.unchecked_transaction().map_err(db_error)?;
    let atomic_oauth = atomic_oauth_ready(&tx)?;
    let old_current: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_documents WHERE kind='oauth-pending'
            AND json_type(body,'$.credential_ref') IS NOT 'text')
         OR EXISTS(SELECT 1 FROM ui_documents WHERE kind='integration'
            AND (json_type(body,'$.account_id') <> 'null' OR json_type(body,'$.login') <> 'null'
              OR json_type(body,'$.email') <> 'null' OR json_type(body,'$.name') <> 'null'))
         OR EXISTS(SELECT 1 FROM ui_documents WHERE kind='config:mcp:servers'
            AND (json_type(body,'$.env') <> 'null' OR json_type(body,'$.headers') <> 'null'))",
        [],
        |row| row.get(0),
    ).map_err(db_error)?;
    let old_history: bool = !atomic_oauth && tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_document_history WHERE kind='oauth-pending'
            OR (kind='integration' AND (json_type(body,'$.account_id') <> 'null' OR json_type(body,'$.login') <> 'null'
                  OR json_type(body,'$.email') <> 'null' OR json_type(body,'$.name') <> 'null'))
            OR (kind='config:mcp:servers' AND (json_type(body,'$.env') <> 'null' OR json_type(body,'$.headers') <> 'null')))",
        [],
        |row| row.get(0),
    ).map_err(db_error)?;
    if old_current || old_history || has_split_oauth_grants(&tx)? || has_legacy_secret_table(&tx).map_err(db_error)? {
        return Err((409, "Run kageha-loop migrate-credentials STATE_DIR while this workspace is stopped.".into()));
    }
    let expired = {
        let mut query = tx.prepare("SELECT id FROM ui_documents WHERE kind='oauth-pending'
            AND (json_extract(body,'$.kind')='mcp'
                OR COALESCE(json_type(body,'$.expires'),'null') NOT IN ('integer','real')
                OR json_extract(body,'$.expires')<=?)")
            .map_err(db_error)?;
        let rows = query.query_map([crate::ui_store::now()], |row| row.get::<_, String>(0)).map_err(db_error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(db_error)?
    };
    for id in expired {
        pending_delete(&tx, &id)?;
    }
    if !atomic_oauth {
        tx.execute("INSERT INTO ui_credential_migrations VALUES ('oauth_atomic_v1')", []).map_err(db_error)?;
    }
    tx.commit().map_err(db_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn database() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        crate::ui_store::initialize(&db).unwrap();
        initialize(&db).unwrap();
        db
    }
    #[test]
    fn credential_overrides_and_locked_probe_cache() {
        // Separate processes keep environment overrides and negative-cache
        // mutation isolated from the library's parallel credential tests.
        let Some(mode) = std::env::var_os("KAGEHA_TEST_CREDENTIAL_OVERRIDES") else {
            for mode in ["default", "empty", "custom"] {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path().canonicalize().unwrap();
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child.args(["--exact", "ui_credentials::tests::credential_overrides_and_locked_probe_cache"])
                    .env("KAGEHA_TEST_CREDENTIAL_OVERRIDES", mode)
                    .env("KAGEHA_TEST_CREDENTIAL_ROOT", &root)
                    .env_remove("KAGEHA_CREDENTIAL_KEY_FILE")
                    .env_remove("KAGEHA_CREDENTIAL_BACKENDS");
                for (name, value) in [
                    ("KAGEHA_CREDENTIAL_VAULT_PATH", root.join("custom/vault.sqlite").into_os_string()),
                    ("KAGEHA_CREDENTIAL_KEY_ID", "override-master".into()),
                    ("KAGEHA_CREDENTIAL_KEYCHAIN_SERVICE", "com.kageha.test.override".into()),
                ] {
                    match mode {
                        "default" => { child.env_remove(name); }
                        "empty" => { child.env(name, ""); }
                        _ => { child.env(name, value); }
                    }
                }
                let output = child.output().unwrap();
                assert!(output.status.success(), "{mode}: {}\n{}",
                    String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            }
            return;
        };
        let root = PathBuf::from(std::env::var_os("KAGEHA_TEST_CREDENTIAL_ROOT").unwrap());
        let db = Connection::open(root.join("host.sqlite")).unwrap();
        initialize(&db).unwrap();
        let owner: String = db.query_row("SELECT owner FROM ui_credential_owner", [], |row| row.get(0)).unwrap();
        let custom = mode == "custom";
        let expected_path = root.join(if custom { "custom/vault.sqlite" } else { "credentials/vault.sqlite" });
        let expected_id = if custom { "override-master".into() } else { format!("master-{:x}", Sha256::digest(owner.as_bytes())) };
        assert_eq!(vault_path(db.path().unwrap()).unwrap(), expected_path);
        assert_eq!(credential_key_id(&owner), expected_id);
        assert_eq!(keychain_service(), if custom { "com.kageha.test.override" } else { "com.kageha.credentials" });
        assert!(!engine_exists(&db));
        let repository = SqliteRepository::open(&expected_path).unwrap();
        assert!(engine_exists(&db));
        let cache_key = engine_cache_key(&owner, db.path().unwrap());
        let failure = (503, "test locked Keychain".into());
        keychain_result::<()>(&cache_key, Err(failure.clone())).unwrap_err();
        assert_eq!(cached_locked_error(&cache_key), Some(failure.clone()));
        assert!(cached_locked_error("other vault").is_none());
        LOCKED_CACHE.get().unwrap().lock().unwrap().as_mut().unwrap().0 = Instant::now() - LOCKED_CACHE_TTL;
        assert!(cached_locked_error(&cache_key).is_none());
        if cfg!(target_os = "macos") {
            keychain_result::<()>(&cache_key, Err(failure.clone())).unwrap_err();
            for _ in 0..3 {
                assert_eq!(engine(&db).err().unwrap(), failure);
                assert_eq!(keychain_status(&db)["locked"], true);
            }
        }
        let key = || Some(SecretBytes::new(vec![17; 32]));
        engine_with_key(&db, key()).unwrap();
        assert!(LOCKED_CACHE.get_or_init(Default::default).lock().unwrap().is_none());
        assert_eq!(run(repository.header()).unwrap().unwrap().key_id, expected_id);
        ENGINES.get().unwrap().lock().unwrap().remove(&cache_key);
        assert!(engine_exists(&db));
        engine_with_key(&db, key()).unwrap();
        for operation in ["save", "revoke", "disposable"] {
            keychain_result::<()>(&cache_key, Err((503, "locked".into()))).unwrap_err();
            match operation {
                "save" => save(&db, "provider", "test-secret").unwrap(),
                "revoke" => delete(&db, "provider").unwrap(),
                _ => use_disposable_key(&db).unwrap(),
            }
            assert!(LOCKED_CACHE.get().unwrap().lock().unwrap().is_none());
        }
    }

    #[test]
    fn remote_backend_exists_and_status() {
        const MARKER: &str = "KAGEHA_TEST_REMOTE_CREDENTIALS";
        if std::env::var_os(MARKER).is_none() {
            let dir = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "ui_credentials::tests::remote_backend_exists_and_status"])
                .env(MARKER, dir.path())
                .env("KAGEHA_CREDENTIAL_BACKENDS", dir.path().join("backends.json"))
                .env_remove("KAGEHA_CREDENTIAL_KEY_FILE")
                .output().unwrap();
            assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        use std::io::{Read, Write};
        let root = PathBuf::from(std::env::var_os(MARKER).unwrap());
        let db = Connection::open(root.join("host.sqlite")).unwrap();
        initialize(&db).unwrap();
        let config = root.join("backends.json");
        let original_key = engine_cache_key("owner", db.path().unwrap());
        assert!(!engine_exists(&db));
        std::fs::write(&config, "[]").unwrap();
        assert!(engine_exists(&db));
        assert_eq!(keychain_status(&db), serde_json::json!({"locked":true,"can_authorize":false}));
        clear_locked_cache();
        let socket = root.join("vault.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut bytes = Vec::new();
            loop {
                let mut chunk = [0;1024];
                let n = stream.read(&mut chunk).unwrap(); assert!(n > 0);
                bytes.extend_from_slice(&chunk[..n]);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = std::str::from_utf8(&bytes[..end]).unwrap().to_ascii_lowercase();
                    let length: usize = headers.lines().find_map(|l| l.strip_prefix("content-length: ")).unwrap().parse().unwrap();
                    if bytes.len() >= end + 4 + length { break; }
                }
            }
            assert!(bytes.starts_with(b"POST /v1/info "));
            let body = r#"{"generation":1,"authentication_generation":1}"#;
            stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).unwrap();
        });
        let token = root.join("models.token"); std::fs::write(&token,"test-token").unwrap();
        std::fs::write(&config, serde_json::json!([{"device_id":"other","workloads":{"models":{
            "transport":"unix","socket":socket,"token_file":token}}}]).to_string()).unwrap();
        assert_eq!(keychain_status(&db), serde_json::json!({"locked":false,"can_authorize":false}));
        server.join().unwrap();
        assert!(!root.join("credentials").exists());
        std::env::remove_var("KAGEHA_CREDENTIAL_BACKENDS");
        assert_ne!(original_key, engine_cache_key("owner", db.path().unwrap()));
        assert!(!engine_exists(&db));
    }

    #[test]
    fn publication_rollback_never_uses_a_different_key() {
        let mut db = database();
        save(&db, "provider", "first-key").unwrap();
        {
            let tx = db.transaction().unwrap();
            save(&tx, "provider", "second-key").unwrap();
            tx.rollback().unwrap();
        }
        assert_eq!(secret(&db, "provider").unwrap_err().0, 409);
        save(&db, "provider", "second-key").unwrap();
        assert_eq!(secret(&db, "provider").unwrap(), "second-key");
    }
    #[test]
    fn vault_values_lists_active_values_and_compound_fields() {
        let db = database();
        assert!(vault_values(&db).unwrap().is_empty());
        let empty = vault_generation(&db).unwrap();
        save(&db, "provider-a", "first-provider-value").unwrap();
        save(&db, "provider-b", "short").unwrap();
        save(&db, "mcp:server", r#"{"headers":{"X-Api":"compound-field-value"},"port":8080}"#).unwrap();
        let saved = vault_generation(&db).unwrap();
        assert_ne!(empty, saved);
        let values = |db: &Connection| -> Vec<String> {
            let mut values: Vec<String> = vault_values(db).unwrap().iter().map(|v| v.to_string()).collect();
            values.sort();
            values
        };
        assert_eq!(values(&db), ["compound-field-value", "first-provider-value"]);
        delete(&db, "provider-a").unwrap();
        assert_ne!(vault_generation(&db).unwrap(), saved);
        assert_eq!(values(&db), ["compound-field-value"]);
    }
}

pub(crate) fn pending_get(db: &Connection, id: &str) -> ApiResult<Option<serde_json::Value>> {
    if crate::ui_store::get(db, "oauth-pending", id)
        .map_err(db_error)?
        .is_none()
    {
        return Ok(None);
    }
    let value = secret(db, &format!("oauth:{id}:pending"))?;
    if value.is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&value)
        .map(Some)
        .map_err(|_| (503, "Encrypted OAuth pending state is invalid".into()))
}
pub(crate) fn pending_put(db: &Connection, id: &str, value: serde_json::Value) -> ApiResult<()> {
    let name = format!("oauth:{id}:pending");
    save(db, &name, &value.to_string())?;
    let mut metadata = serde_json::json!({"credential_ref":name,"kind":value["kind"],"generation":value["generation"],"expires":value["expires"],"claimed":value["claimed"],"authorization_error":value["authorization_error"]});
    if value["kind"] == "mcp" {
        metadata["flow_id"] = value["flow_id"].clone();
        metadata["config_revision"] = value["config_revision"].clone();
    }
    db.execute(
        "INSERT INTO ui_documents(kind,id,body,revision,updated) VALUES ('oauth-pending',?,?,1,?)
         ON CONFLICT(kind,id) DO UPDATE SET body=excluded.body,revision=ui_documents.revision+1,updated=excluded.updated",
        params![id, metadata.to_string(), crate::ui_store::now()],
    ).map_err(db_error)?;
    Ok(())
}
pub(crate) fn pending_delete(db: &Connection, id: &str) -> ApiResult<()> {
    delete(db, &format!("oauth:{id}:pending"))?;
    db.execute(
        "DELETE FROM ui_documents WHERE kind='oauth-pending' AND id=?",
        [id],
    )
    .map_err(db_error)?;
    db.execute("DELETE FROM ui_document_history WHERE kind='oauth-pending' AND id=?", [id])
        .map_err(db_error)?;
    Ok(())
}

#[derive(Clone)]
pub(crate) struct ModelSource {
    pub db: crate::webui::Database,
    pub id: String,
    pub provider: String,
    pub model: String,
    pub protocol: String,
    pub url: String,
    pub destination: String,
}
struct ModelSources(Vec<ModelSource>);
pub(crate) fn model_origin(url: &str) -> ApiResult<String> {
    let parsed = std::str::from_utf8(url.as_bytes()).map_err(db_error)?;
    let url = kageha_models::catalog::completion_url(parsed, "openai_compat").map_err(db_error)?;
    let scheme = url.split("://").next().unwrap_or("");
    let authority = url
        .split("://")
        .nth(1)
        .unwrap_or("")
        .split('/')
        .next()
        .unwrap_or("");
    Ok(format!("{scheme}://{authority}"))
}
impl ModelSource {
    pub(crate) fn binding(&self) -> kageha_models::CredentialBinding {
        kageha_models::CredentialBinding {
            allow_empty: true,
            reference: CredentialRef {
                namespace: "kageha.models".into(),
                id: self.id.clone(),
            },
            access: CredentialAccess {
                principal: "models".into(),
                purpose: "model".into(),
                destination: self.destination.clone(),
            },
        }
    }
    fn is_personal_vault_row(&self, conn: &rusqlite::Connection, row: &serde_json::Value) -> ApiResult<bool> {
        Ok(row["oauth_id"].as_str().is_some()
            || row["connection_id"].as_str().is_some_and(|c| managed(conn, &format!("connection:{c}")).unwrap_or(false))
            || binding(conn, &self.provider)?.is_some_and(|b| !b.revoked && managed(conn, &b.reference.id).unwrap_or(false)))
    }
    pub(crate) fn is_personal_vault_backed(&self) -> ApiResult<bool> {
        let conn = self.db.lock().map_err(db_error)?;
        let Some(row) = crate::ui_settings::model_record(&conn, &self.id)? else { return Ok(false); };
        self.is_personal_vault_row(&conn, &row)
    }
    fn resolve(&self) -> ApiResult<SecretLease> {
        use hmac::{Hmac, Mac};
        let (model, key, revision) = {
            let connection = self.db.lock().map_err(db_error)?;
            let row = crate::ui_settings::model_record(&connection, &self.id)?
                .ok_or((409, "Model configuration no longer exists".into()))?;
            if row["provider"].as_str().unwrap_or("environment") != self.provider
                || row["model"].as_str().unwrap_or(&self.id) != self.model
                || row["protocol"].as_str().unwrap_or("openai_compat") != self.protocol
                || kageha_models::catalog::completion_url(
                    row["base_url"].as_str().unwrap_or(""),
                    &self.protocol,
                )
                .map_err(db_error)?
                    != self.url
                || model_origin(row["base_url"].as_str().unwrap_or(""))? != self.destination
            {
                return Err((
                    409,
                    "Model configuration changed before credential dispatch".into(),
                ));
            }
            if !self.is_personal_vault_row(&connection, &row)? && crate::ui_usage_allowance::is_managed_mode() {
                let ok: bool = connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM ui_managed_allowance WHERE owner='owner' AND (settled_cents < limit_cents OR reserved_cents > 0))",
                    [], |r| r.get(0),
                ).map_err(db_error)?;
                if !ok { return Err((402, "Managed allowance is exhausted; refusing to dispatch managed-pool credentials".into())); }
            }
            let key = if row["oauth_id"].as_str().is_some() {
                None
            } else {
                Some(crate::ui_settings::model_key(&connection, &row)?)
            };
            let revision = row["revision"].as_u64().unwrap_or(0);
            (row, key, revision)
        };
        let key = if let Some(key) = key {
            key
        } else {
            crate::native_auth::bearer(&self.db, model["oauth_id"].as_str().unwrap())?
        };
        if key.is_empty() {
            let connection = self.db.lock().map_err(db_error)?;
            if model["connection_id"].is_string()
                || binding(&connection, &self.provider)?.is_some()
                || model["oauth_id"].is_string()
                || model["api_key_env"].as_str().is_some_and(|v| !v.is_empty())
            {
                return Err((403, "Model credential is unavailable or revoked".into()));
            }
        }
        let secret = SecretBytes::new(key.into_bytes());
        // Only a keyed change detector leaves secret memory; public versions are counters, never key hashes.
        struct Versions {
            key: SecretBytes,
            epoch: u64,
            values: BTreeMap<String, (Vec<u8>, u64)>,
        }
        static VERSIONS: OnceLock<kageha_core::contracts::Result<Mutex<Versions>>> = OnceLock::new();
        let versions = VERSIONS
            .get_or_init(|| {
                Ok(Mutex::new(Versions {
                    key: SecretBytes::new(kageha_credentials::crypto::random::<32>()?.to_vec()),
                    epoch: u64::from_le_bytes(kageha_credentials::crypto::random::<8>()?),
                    values: BTreeMap::new(),
                }))
            })
            .as_ref()
            .map_err(|_| (503, "Credential change detector unavailable".into()))?;
        let mut versions = versions.lock().map_err(db_error)?;
        let mut mac = Hmac::<Sha256>::new_from_slice(versions.key.expose()).map_err(db_error)?;
        mac.update(secret.expose());
        mac.update(&revision.to_le_bytes());
        let generation = {
            let connection = self.db.lock().map_err(db_error)?;
            if engine_exists(&connection) {
                let engine = engine(&connection)?;
                let flag = AtomicBool::new(false);
                run(engine.vault.binding_generation(&control(&flag)))?
            } else {
                0
            }
        };
        mac.update(&generation.to_le_bytes());
        mac.update(self.destination.as_bytes());
        let digest = mac.finalize().into_bytes().to_vec();
        let namespace = {
            let connection = self.db.lock().map_err(db_error)?;
            connection
                .query_row(
                    "SELECT owner FROM ui_credential_owner WHERE singleton=1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .map_err(db_error)?
        };
        let key = format!("{namespace}/{}", self.id);
        let entry = versions.values.entry(key).or_insert((digest.clone(), 1));
        if entry.0 != digest {
            *entry = (digest, entry.1 + 1);
        }
        let version = entry.1;
        Ok(SecretLease {
            secret,
            metadata: CredentialMetadata {
                reference: self.binding().reference,
                kind: "model_binding".into(),
                revision: version,
                authority_generation: versions.epoch,
                expires_at_ms: None,
                state: CredentialState::Active,
                refreshable: false,
            },
            valid_until_ms: kageha_credentials::crypto::now_ms() + 60000,
        })
    }
}
#[async_trait::async_trait]
impl CredentialResolver for ModelSources {
    async fn resolve(
        &self,
        access: &CredentialAccess,
        reference: &CredentialRef,
        control: &Control<'_>,
    ) -> kageha_core::contracts::Result<SecretLease> {
        control.check().map_err(|_| {
            kageha_core::contracts::ServiceError::new(
                ErrorCode::Cancelled,
                "Model credential resolution interrupted",
            )
        })?;
        let source = self
            .0
            .iter()
            .find(|source| {
                source.binding().reference == *reference
                    && source.destination == access.destination
                    && access.principal == "models"
                    && access.purpose == "model"
            })
            .cloned()
            .ok_or_else(|| {
                kageha_core::contracts::ServiceError::new(
                    ErrorCode::Unauthorized,
                    "Model credential scope mismatch",
                )
            })?;
        tokio::task::spawn_blocking(move || source.resolve())
            .await
            .map_err(|_| {
                kageha_core::contracts::ServiceError::new(
                    ErrorCode::Unavailable,
                    "Model credential worker unavailable",
                )
            })?
            .map_err(|(status, message)| {
                kageha_core::contracts::ServiceError::new(
                    if status == 409 {
                        ErrorCode::StaleGeneration
                    } else {
                        ErrorCode::Unauthorized
                    },
                    message,
                )
            })
    }
    async fn validate_lease(
        &self,
        access: &CredentialAccess,
        lease: &SecretLease,
        control: &Control<'_>,
    ) -> kageha_core::contracts::Result<()> {
        let current = self
            .resolve(access, &lease.metadata.reference, control)
            .await?;
        if lease.valid_until_ms <= kageha_credentials::crypto::now_ms()
            || current.metadata.revision != lease.metadata.revision
            || current.metadata.authority_generation != lease.metadata.authority_generation
        {
            return Err(kageha_core::contracts::ServiceError::new(
                ErrorCode::StaleGeneration,
                "Model credential changed before dispatch",
            ));
        }
        Ok(())
    }
}
pub(crate) fn model(
    providers: Vec<crate::ui_settings::Provider>,
) -> std::io::Result<kageha_models::HttpModel> {
    let sources = providers.iter().filter_map(|p| p.source.clone()).collect();
    // Any model of the chain can serve a request, so the smallest window applies.
    let context_window = providers.iter().filter_map(|p| p.context_window).min();
    let configured = providers
        .into_iter()
        .map(|p| {
            let binding = p.source.as_ref().map(ModelSource::binding);
            (
                kageha_models::Provider {
                    url: p.url,
                    key: p.key,
                    model: p.model,
                    protocol: p.protocol,
                    reasoning_effort: p.reasoning_effort,
                    session_header: p.session_header,
                },
                binding,
            )
        })
        .collect();
    Ok(kageha_models::HttpModel::with_optional_credentials(configured, Arc::new(ModelSources(sources)))?
        .with_context_window(context_window))
}

fn grant_name(id: &str) -> String {
    format!("oauth:{id}:grant")
}
pub(crate) fn oauth_disconnect(db: &Connection, id: &str) -> ApiResult<()> {
    delete(db, &grant_name(id))
}
pub(crate) fn oauth_metadata(db: &Connection, id: &str) -> ApiResult<Option<CredentialMetadata>> {
    if binding(db, &grant_name(id))?.is_none() && !engine_exists(db) {
        return Ok(None);
    }
    let engine = engine(db)?;
    let name = grant_name(id);
    let flag = AtomicBool::new(false);
    let meta = current(&engine, &name, &control(&flag))?;
    if let Some(meta) = &meta {
        publish(
            db,
            &name,
            meta,
            matches!(
                meta.state,
                CredentialState::Revoked | CredentialState::Deleted
            ),
        )?;
    }
    Ok(meta)
}

pub(crate) struct OAuthStatus {
    pub metadata: Option<CredentialMetadata>,
    pub authority: Option<String>,
    pub ready: bool,
}

pub(crate) fn oauth_status(db: &Connection, id: &str) -> ApiResult<OAuthStatus> {
    let name = grant_name(id);
    if binding(db, &name)?.is_none() && !engine_exists(db) {
        return Ok(OAuthStatus { metadata: None, authority: None, ready: false });
    }
    let engine = engine(db)?;
    let flag = AtomicBool::new(false);
    let control = control(&flag);
    let reference = reference(&engine, &name);
    let access = access(&name);
    let denied = match run(engine.vault.resolve(&access, &reference, &control)) {
        Ok(lease) => {
            if lease.metadata.reference != reference || lease.metadata.state != CredentialState::Active {
                return Err((409, "OAuth grant changed while reading its status".into()));
            }
            publish(db, &name, &lease.metadata, false)?;
            let grant = SecretJson::parse(lease.secret.expose())?;
            let ready = grant["access_token"].as_str().is_some_and(|token| !token.is_empty());
            return Ok(OAuthStatus {
                metadata: Some(lease.metadata),
                authority: Some(oauth_identity(&engine, id, &grant)),
                ready,
            });
        }
        Err((404, _)) => return Ok(OAuthStatus { metadata: None, authority: None, ready: false }),
        Err(error @ (403, _)) => error,
        Err(error) => return Err(error),
    };
    // A non-leasable grant still has a status. An expired active grant may have
    // refresh access and keeps its authorization identity.
    let metadata = oauth_metadata(db, id)?;
    let Some(meta) = metadata.as_ref().filter(|meta| meta.state == CredentialState::Active) else {
        return Ok(OAuthStatus { metadata, authority: None, ready: false });
    };
    if !oauth_expired(meta) {
        return Err(denied);
    }
    let (observed, secret) = run(engine.vault.export_record(&access, &reference, &control))?;
    if observed.reference != meta.reference || observed.revision != meta.revision
        || observed.authority_generation != meta.authority_generation
        || observed.state != CredentialState::Active
    {
        return Err((409, "OAuth grant changed while reading its status".into()));
    }
    let grant = SecretJson::parse(secret.expose())?;
    let authority = Some(oauth_identity(&engine, id, &grant));
    let ready = meta.refreshable;
    Ok(OAuthStatus { metadata, authority, ready })
}

fn oauth_expired(meta: &CredentialMetadata) -> bool {
    meta.expires_at_ms.is_some_and(|v| v <= kageha_credentials::crypto::now_ms())
}

pub(crate) fn oauth_ready(db: &Connection, id: &str) -> ApiResult<bool> {
    let Some(meta) = oauth_metadata(db, id)? else {
        return Ok(false);
    };
    if meta.state != CredentialState::Active {
        return Ok(false);
    }
    if oauth_expired(&meta) { return Ok(meta.refreshable); }
    let engine = engine(db)?;
    let name = grant_name(id);
    let flag = AtomicBool::new(false);
    let lease = run(engine.vault.resolve(&access(&name), &meta.reference, &control(&flag)))?;
    let grant = SecretJson::parse(lease.secret.expose())?;
    Ok(grant["access_token"].as_str().is_some_and(|value| !value.is_empty()))
}
pub(crate) fn oauth_generation(db: &Connection, id: &str) -> ApiResult<u64> {
    Ok(oauth_metadata(db, id)?.map(|m| m.revision).unwrap_or(0))
}
pub(crate) fn oauth_bump(db: &Connection, id: &str) -> ApiResult<u64> {
    let engine = engine(db)?;
    let name = grant_name(id);
    let flag = AtomicBool::new(false);
    let c = control(&flag);
    let meta = current(&engine, &name, &c)?;
    let result = if let Some(meta) = meta {
        run(engine.vault.fence(
            &access(&name),
            &meta.reference,
            meta.revision,
            &format!("oauth-fence:{}", uuid::Uuid::new_v4()),
            &c,
        ))?
    } else {
        let created = run(engine.vault.put(
            &access(&name),
            CredentialWrite {
                operation_id: format!("oauth-empty:{}", uuid::Uuid::new_v4()),
                reference: reference(&engine, &name),
                expected_revision: 0,
                kind: "oauth_grant".into(),
                expires_at_ms: None,
                secret: SecretBytes::new(Vec::new()),
            },
            &c,
        ))?;
        run(engine.vault.revoke(
            &access(&name),
            &created.metadata.reference,
            created.metadata.revision,
            &format!("oauth-inactive:{}", uuid::Uuid::new_v4()),
            false,
            &c,
        ))?
    };
    publish(
        db,
        &name,
        &result.metadata,
        result.metadata.state != CredentialState::Active,
    )?;
    Ok(result.metadata.revision)
}
fn token_bundle(
    token: &serde_json::Value,
    old: Option<&serde_json::Value>,
    fresh: bool,
) -> ApiResult<(SecretBytes, Option<u64>)> {
    let access_token = token["access_token"]
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= 16384 && !v.chars().any(char::is_control))
        .ok_or((
            400,
            "OAuth response did not contain a valid access token".into(),
        ))?;
    let refresh = token["refresh_token"]
        .as_str()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            if fresh {
                None
            } else {
                old.and_then(|v| v["refresh_token"].as_str())
            }
        })
        .unwrap_or("");
    if refresh.len() > 16384 || refresh.chars().any(char::is_control) {
        return Err((
            400,
            "OAuth response contained an invalid refresh token".into(),
        ));
    }
    let authorization = if fresh {
        serde_json::json!(uuid::Uuid::new_v4().to_string())
    } else {
        old.map(|v| v["authorization_id"].clone())
            .unwrap_or(serde_json::Value::Null)
    };
    let bundle = SecretJson::new(
        serde_json::json!({"access_token":access_token,"refresh_token":refresh,"authorization_id":authorization}),
    );
    let expires = token["expires_in"]
        .as_f64()
        .filter(|v| v.is_finite())
        .map(|v| {
            kageha_credentials::crypto::now_ms()
                .saturating_add((v.clamp(0.0, 31536000.0) * 1000.0) as u64)
        });
    Ok((SecretBytes::new(bundle.to_string().into_bytes()), expires))
}
pub(crate) fn oauth_store(
    db: &Connection,
    id: &str,
    token: &serde_json::Value,
    fresh: bool,
    expected: u64,
) -> ApiResult<CredentialMetadata> {
    let engine = engine(db)?;
    let name = grant_name(id);
    let flag = AtomicBool::new(false);
    let c = control(&flag);
    let previous = current(&engine, &name, &c)?;
    if previous.as_ref().map(|m| m.revision).unwrap_or(0) != expected {
        return Err((
            409,
            "Credentials changed during authorization; retry with the current connection".into(),
        ));
    }
    let old = if !fresh {
        if let Some(meta) = &previous {
            if meta.state == CredentialState::Active {
                let lease = run(engine.vault.resolve(&access(&name), &meta.reference, &c))?;
                Some(SecretJson::parse(lease.secret.expose())?)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    let (secret, expiry) = token_bundle(token, old.as_ref().map(|v| &v.0), fresh)?;
    let operation = run(engine.vault.put(
        &access(&name),
        CredentialWrite {
            operation_id: format!("oauth-token:{}", uuid::Uuid::new_v4()),
            reference: reference(&engine, &name),
            expected_revision: expected,
            kind: "oauth_grant".into(),
            expires_at_ms: expiry,
            secret,
        },
        &c,
    ))?;
    publish(db, &name, &operation.metadata, false)?;
    Ok(operation.metadata)
}
pub(crate) struct OAuthRefresh {
    engine: Arc<Engine>,
    name: String,
    ticket: RefreshTicket,
    grant: SecretJson,
    original_expiry: Option<u64>,
}
pub(crate) fn oauth_refresh_recover_prepared(
    db: &Connection,
    id: &str,
) -> ApiResult<Option<CredentialMetadata>> {
    let engine = engine(db)?;
    let name = grant_name(id);
    let flag = AtomicBool::new(false);
    let c = control(&flag);
    let Some(meta) = current(&engine, &name, &c)? else {
        return Ok(None);
    };
    if meta.state != CredentialState::RefreshPrepared {
        return Ok(Some(meta));
    }
    let result = match run(engine.vault.recover_refresh(
        &access(&name),
        &meta.reference,
        meta.revision,
        &format!("oauth-recover-prepared:{}:{}", id, meta.revision),
        &c,
    )) {
        Ok(result) => result,
        Err((409, _)) => return Ok(Some(meta)),
        Err(error) => return Err(error),
    };
    publish(db, &name, &result.metadata, false)?;
    Ok(Some(result.metadata))
}
pub(crate) fn oauth_refresh_begin(db: &Connection, id: &str) -> ApiResult<OAuthRefresh> {
    let engine = engine(db)?;
    let name = grant_name(id);
    let flag = AtomicBool::new(false);
    let c = control(&flag);
    let meta =
        current(&engine, &name, &c)?.ok_or((409, "Connect this integration first".into()))?;
    let original_expiry = meta.expires_at_ms;
    let prefix = format!("oauth-refresh:{}:{}", id, meta.revision);
    let prepared = run(engine.vault.begin_refresh(
        &access(&name),
        &meta.reference,
        meta.revision,
        &format!("{prefix}:prepare"),
        &c,
    ))?;
    let (ticket, grant) = run(engine.vault.dispatch_refresh(
        &access(&name),
        &prepared,
        &format!("{prefix}:dispatch"),
        &c,
    ))?;
    let grant = SecretJson::parse(grant.expose())?;
    publish(
        db,
        &name,
        &CredentialMetadata {
            reference: ticket.reference.clone(),
            kind: "oauth_grant".into(),
            revision: ticket.revision,
            authority_generation: ticket.authority_generation,
            expires_at_ms: None,
            state: CredentialState::RefreshDispatching,
            refreshable: false,
        },
        false,
    )?;
    Ok(OAuthRefresh {
        engine,
        name,
        ticket,
        grant,
        original_expiry,
    })
}
impl OAuthRefresh {
    pub(crate) fn refresh_token(&self) -> &str {
        self.grant["refresh_token"].as_str().unwrap_or("")
    }
}
pub(crate) fn oauth_refresh_finish(
    db: &Connection,
    handle: &OAuthRefresh,
    token: &serde_json::Value,
) -> ApiResult<CredentialMetadata> {
    let (secret, expiry) = token_bundle(token, Some(&handle.grant), false)?;
    let flag = AtomicBool::new(false);
    let result = run(handle.engine.vault.complete_refresh(
        &access(&handle.name),
        &handle.ticket,
        &format!("oauth-complete:{}", handle.ticket.lease_id),
        secret,
        expiry,
        &control(&flag),
    ))?;
    publish(db, &handle.name, &result.metadata, false)?;
    Ok(result.metadata)
}
pub(crate) fn oauth_refresh_abort_transient(
    db: &Connection,
    handle: &OAuthRefresh,
) -> ApiResult<CredentialMetadata> {
    let secret = SecretBytes::new(handle.grant.to_string().into_bytes());
    let flag = AtomicBool::new(false);
    let result = run(handle.engine.vault.complete_refresh(
        &access(&handle.name),
        &handle.ticket,
        &format!("oauth-transient-restore:{}", handle.ticket.lease_id),
        secret,
        handle.original_expiry,
        &control(&flag),
    ))?;
    publish(db, &handle.name, &result.metadata, false)?;
    Ok(result.metadata)
}
pub(crate) fn oauth_refresh_failed(db: &Connection, handle: &OAuthRefresh) -> ApiResult<()> {
    let flag = AtomicBool::new(false);
    let result = run(handle.engine.vault.fail_refresh(
        &access(&handle.name),
        &handle.ticket,
        &format!("oauth-uncertain:{}", handle.ticket.lease_id),
        &control(&flag),
    ))?;
    publish(db, &handle.name, &result.metadata, true)
}

#[cfg(test)]
mod oauth_migration_tests {
    use super::*;
    #[test]
    fn startup_retires_expired_attempts_and_orphaned_mcp_listeners() {
        let db = Connection::open_in_memory().unwrap();
        prepare_host(&db).unwrap();
        oauth_store(&db, "gmail", &serde_json::json!({"access_token":"current-grant"}), true, 0).unwrap();
        let now = crate::ui_store::now();
        let expired = serde_json::json!({"expires":now-1.0,"verifier":"old-attempt","claimed":true});
        let orphaned = serde_json::json!({"kind":"mcp","expires":now+300.0,"verifier":"old-listener"});
        let active = serde_json::json!({"expires":now+300.0,"verifier":"active-attempt"});
        pending_put(&db, "gmail", expired).unwrap();
        pending_put(&db, "mcp-fixture", orphaned).unwrap();
        pending_put(&db, "google-drive", active.clone()).unwrap();
        prepare_host(&db).unwrap();
        prepare_host(&db).unwrap();

        for id in ["gmail", "mcp-fixture"] {
            assert!(pending_get(&db, id).unwrap().is_none());
            assert!(secret(&db, &format!("oauth:{id}:pending")).unwrap().is_empty());
        }
        assert_eq!(pending_get(&db, "google-drive").unwrap(), Some(active));
        assert_eq!(oauth_access_with_revision(&db, "gmail").unwrap().1, "current-grant");
        let count: u64 = db.query_row("SELECT COUNT(*) FROM ui_document_history WHERE kind='oauth-pending'", [], |row| row.get(0)).unwrap();
        assert_eq!(count, 0);
    }
}

pub(crate) fn revoke_setting(
    db: &crate::webui::Database,
    value: &serde_json::Value,
) -> ApiResult<serde_json::Value> {
    clear_locked_cache();
    let name = value["name"]
        .as_str()
        .filter(|n| {
            !n.is_empty()
                && n.len() <= 256
                && !n.chars().any(char::is_control)
                && !n.starts_with("voice:")
        })
        .ok_or((400, "A valid credential setting name is required".into()))?;
    let db = db.lock().map_err(db_error)?;
    delete(&db, name)?;
    Ok(serde_json::json!({"name":name,"status":"revoked"}))
}
#[cfg(test)]
mod dispatch_tests {
    use super::*;
    #[test]
    fn anonymous_catalog_models_resolve_without_opening_a_secret_vault() {
        let connection=Connection::open_in_memory().unwrap();crate::ui_store::initialize(&connection).unwrap();initialize(&connection).unwrap();
        crate::ui_store::put(&connection,"model","anonymous",serde_json::json!({"id":"anonymous","provider":"local","model":"local-model","base_url":"http://127.0.0.1:19999/v1","protocol":"openai_compat"})).unwrap();
        let db=crate::agent_host::DatabaseState::open(connection).unwrap();
        let source=ModelSource{db:db.clone(),id:"anonymous".into(),provider:"local".into(),model:"local-model".into(),protocol:"openai_compat".into(),url:"http://127.0.0.1:19999/v1/chat/completions".into(),destination:"http://127.0.0.1:19999".into()};
        let lease=source.resolve().unwrap();assert!(lease.secret.expose().is_empty());assert!(!engine_exists(&db.lock().unwrap()));
    }
    #[test]
    fn a_revoked_model_key_cannot_become_an_anonymous_request() {
        let db = Connection::open_in_memory().unwrap();
        crate::ui_store::initialize(&db).unwrap();
        initialize(&db).unwrap();
        crate::ui_store::put(&db,"model","fixture",serde_json::json!({"id":"fixture","model":"fixture","provider":"fixture-provider","base_url":"https://provider.example/v1","protocol":"openai_compat"})).unwrap();
        save(&db, "fixture-provider", "DISPOSABLE-MODEL-CANARY").unwrap();
        let db = crate::agent_host::DatabaseState::open(db).unwrap();
        let source = ModelSource {
            db: db.clone(),
            id: "fixture".into(),
            provider: "fixture-provider".into(),
            model: "fixture".into(),
            protocol: "openai_compat".into(),
            url: "https://provider.example/v1/chat/completions".into(),
            destination: "https://provider.example".into(),
        };
        let lease = source.resolve().unwrap();
        assert_eq!(lease.secret.expose(), b"DISPOSABLE-MODEL-CANARY");
        delete(&db.lock().unwrap(), "fixture-provider").unwrap();
        assert!(source.resolve().is_err());
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    #[test]
    fn old_receipts_cannot_undo_a_newer_revocation() {
        let db = Connection::open_in_memory().unwrap();
        crate::ui_store::initialize(&db).unwrap();
        initialize(&db).unwrap();
        save(&db, "fixture", "CANARY").unwrap();
        let engine = engine(&db).unwrap();
        let flag = AtomicBool::new(false);
        let old = current(&engine, "fixture", &control(&flag))
            .unwrap()
            .unwrap();
        delete(&db, "fixture").unwrap();
        assert!(publish(&db, "fixture", &old, false).is_err());
        assert!(binding(&db, "fixture").unwrap().unwrap().revoked);
        assert!(secret(&db, "fixture").unwrap().is_empty());
    }
}

pub(crate) fn account_metadata(db: &Connection, id: &str) -> ApiResult<serde_json::Value> {
    let raw = crate::ui_store::get(db, "integration", id)
        .map_err(db_error)?
        .unwrap_or_default();
    let Some(reference) = raw["account_ref"].as_str() else {
        return Ok(serde_json::json!({}));
    };
    if !reference.starts_with(&format!("oauth:{id}:account:")) {
        return Err((
            409,
            "Integration account reference does not match its connection".into(),
        ));
    }
    let value = secret(db, reference)?;
    if value.is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_str(&value).map_err(|_| (503, "Encrypted account metadata is invalid".into()))
}
pub(crate) fn save_account_metadata(
    db: &Connection,
    id: &str,
    fields: &serde_json::Value,
    revision: u64,
) -> ApiResult<String> {
    let name = format!("oauth:{id}:account:{revision}");
    save(db, &name, &fields.to_string())?;
    let verified = secret(db, &name)?;
    if serde_json::from_str::<serde_json::Value>(&verified).map_err(db_error)? != *fields {
        return Err((409, "Encrypted account metadata verification failed".into()));
    }
    Ok(name)
}

pub(crate) fn oauth_access_with_revision(db: &Connection, id: &str) -> ApiResult<(u64, String)> {
    let engine = engine(db)?;
    let name = grant_name(id);
    let flag = AtomicBool::new(false);
    let lease =
        run(engine
            .vault
            .resolve(&access(&name), &reference(&engine, &name), &control(&flag)))?;
    let value = SecretJson::parse(lease.secret.expose())?;
    let token = value["access_token"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or((409, "OAuth access token is unavailable".into()))?
        .to_owned();
    Ok((lease.metadata.revision, token))
}

/// Opaque authorization identity changes on reconnect, and survives refresh/key/storage rotation.
pub(crate) fn oauth_authority(db: &Connection, id: &str) -> ApiResult<Option<String>> {
    if binding(db, &grant_name(id))?.is_none() && !engine_exists(db) {
        return Ok(None);
    }
    let engine = engine(db)?;
    let name = grant_name(id);
    let flag = AtomicBool::new(false);
    let c = control(&flag);
    let Some(meta) = current(&engine, &name, &c)? else {
        return Ok(None);
    };
    if meta.state != CredentialState::Active {
        return Ok(None);
    }
    let (_, secret) = run(engine
        .vault
        .export_record(&access(&name), &meta.reference, &c))?;
    let value = SecretJson::parse(secret.expose())?;
    Ok(Some(oauth_identity(&engine, id, &value)))
}

fn oauth_identity(engine: &Engine, id: &str, grant: &serde_json::Value) -> String {
    grant["authorization_id"].as_str().map(str::to_owned)
        .unwrap_or_else(|| format!("legacy:{}:{id}", engine.owner))
}

/// Private compound credential data: redacted/non-serializable and scrubbed on drop.
pub(crate) struct SecretJson(serde_json::Value);
impl SecretJson {
    pub(crate) fn new(value: serde_json::Value) -> Self {
        Self(value)
    }
    pub(crate) fn parse(bytes: &[u8]) -> ApiResult<Self> {
        serde_json::from_slice(bytes)
            .map(Self)
            .map_err(|_| (503, "Credential payload is invalid".into()))
    }
}
impl std::ops::Deref for SecretJson {
    type Target = serde_json::Value;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl Drop for SecretJson {
    fn drop(&mut self) {
        fn clear(v: &mut serde_json::Value) {
            match v {
                serde_json::Value::String(s) => {
                    use zeroize::Zeroize;
                    s.zeroize();
                }
                serde_json::Value::Object(v) => v.values_mut().for_each(clear),
                serde_json::Value::Array(v) => v.iter_mut().for_each(clear),
                _ => {}
            }
        }
        clear(&mut self.0);
    }
}

pub(crate) fn usable_or_anonymous(db: &Connection, name: &str) -> bool {
    let result = (|| -> ApiResult<bool> {
        let published = binding(db, name)?;
        if let Some(published) = &published {
            if published.revoked {
                return Ok(false);
            }
        }
        if published.is_none() && !engine_exists(db) {
            return Ok(true);
        }
        let engine = engine(db)?;
        let flag = AtomicBool::new(false);
        let meta = current(&engine, name, &control(&flag))?;
        Ok(match (published, meta) {
            (None, None) => true,
            (Some(reference), Some(meta)) => {
                reference.revision == meta.revision
                    && meta.state == CredentialState::Active
                    && meta
                        .expires_at_ms
                        .is_none_or(|v| v > kageha_credentials::crypto::now_ms())
            }
            _ => false,
        })
    })();
    result.unwrap_or(false)
}

/// Read-only readiness can fail closed without showing an OS prompt.
pub(crate) fn keychain_status(db: &Connection) -> serde_json::Value {
    if credential_override("KAGEHA_CREDENTIAL_BACKENDS").is_some() {
        return serde_json::json!({"locked": engine(db).is_err(), "can_authorize": false});
    }
    let supported = cfg!(target_os="macos") && std::env::var_os("KAGEHA_CREDENTIAL_KEY_FILE").is_none();
    serde_json::json!({"can_authorize":supported,"locked":supported && engine_exists(db) && engine(db).is_err()})
}
pub(crate) fn authorize_keychain(db: &crate::webui::Database) -> ApiResult<()> {
    clear_locked_cache();
    #[cfg(not(target_os="macos"))]
    { let _=db; Err((400,"Keychain authorization is only available on macOS".into())) }
    #[cfg(target_os="macos")]
    {
        if std::env::var_os("KAGEHA_CREDENTIAL_KEY_FILE").is_some() {return Err((400,"This deployment uses an operator-provided credential key".into()));}
        let owner: String = {
            let connection=db.lock().map_err(db_error)?;
            connection.query_row("SELECT owner FROM ui_credential_owner WHERE singleton=1",[],|row|row.get(0)).map_err(db_error)?
        };
        let key_id=credential_key_id(&owner);
        // No database/cache mutex is held while the user answers macOS.
        let key=run(keys::MacKeychain{service:keychain_service()}.authorize(&key_id))?;
        clear_locked_cache();
        let connection=db.lock().map_err(db_error)?;
        let current:String=connection.query_row("SELECT owner FROM ui_credential_owner WHERE singleton=1",[],|row|row.get(0)).map_err(db_error)?;
        if current!=owner {return Err((409,"Credential owner changed during authorization".into()));}
        engine_with_key(&connection,Some(key))?;
        Ok(())
    }
}

fn valid_secret_handoff_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 96 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
fn valid_secret_slot(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && !s.starts_with("voice:")
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.'))
}

pub(crate) fn handle_secret_handoffs(mut request: crate::http::Request, db: &crate::webui::Database, path: &str) -> std::io::Result<()> {
    use crate::http::Method;
    use serde_json::{json, Value};
    let result: ApiResult<Value> = match (request.method(), path) {
        (Method::Post, "/api/secret-handoffs") => (|| {
            let body = crate::webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
            let id = match body["challenge_id"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                Some(v) if valid_secret_handoff_id(v) => v.to_string(),
                Some(_) => return Err((400, "Invalid challenge_id".into())),
                None => format!("sec_{}", uuid::Uuid::new_v4().simple()),
            };
            let slot = match body["slot"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                Some(v) if valid_secret_slot(v) => v.to_string(),
                Some(_) => return Err((400, "Invalid credential slot".into())),
                None => format!("handoff:{id}"),
            };
            let label = body["label"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Secure handoff").to_string();
            let purpose = body["purpose"].as_str().map(str::trim).unwrap_or("").to_string();
            let session_id = body["session_id"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            let ttl_secs = body["ttl_secs"].as_i64().unwrap_or(900).clamp(60, 3600);
            let now = kageha_credentials::crypto::now_ms() as i64;
            let expires_at = now + ttl_secs * 1000;
            let mut rec = json!({
                "challenge_id": id, "label": label, "purpose": purpose, "slot": slot,
                "status": "pending", "consumed": false, "expires_at": expires_at,
            });
            if let Some(sid) = &session_id { rec["session_id"] = json!(sid); }
            let conn = db.lock().map_err(db_error)?;
            conn.execute(
                "INSERT INTO ui_documents(kind,id,body,revision,updated) VALUES ('secret-handoff',?,?,1,?)
                 ON CONFLICT(kind,id) DO UPDATE SET body=excluded.body,revision=ui_documents.revision+1,updated=excluded.updated",
                params![id, rec.to_string(), now],
            ).map_err(db_error)?;
            let mut resp = json!({
                "ok": true, "challenge_id": id, "label": label, "purpose": purpose,
                "status": "pending", "consumed": false, "expires_at": expires_at,
            });
            if let Some(sid) = &session_id { resp["session_id"] = json!(sid); }
            Ok(resp)
        })(),
        (Method::Get, p) if p.starts_with("/api/secret-handoffs/") => (|| {
            let id = &p["/api/secret-handoffs/".len()..];
            if !valid_secret_handoff_id(id) { return Err((400, "Invalid challenge_id".into())); }
            let conn = db.lock().map_err(db_error)?;
            let raw: Option<String> = conn.query_row(
                "SELECT body FROM ui_documents WHERE kind='secret-handoff' AND id=?", [id], |r| r.get(0),
            ).optional().map_err(db_error)?;
            let Some(raw) = raw else { return Err((404, "Secret handoff not found".into())); };
            let rec: Value = serde_json::from_str(&raw).map_err(|_| (500, "Corrupt handoff record".into()))?;
            let now = kageha_credentials::crypto::now_ms() as i64;
            let consumed = rec["consumed"].as_bool().unwrap_or(false) || rec["status"].as_str() == Some("consumed");
            let expired = rec["expires_at"].as_i64().is_some_and(|e| e <= now);
            let status = if consumed { "consumed" } else if expired { "expired" } else { "pending" };
            let mut resp = json!({
                "ok": true, "challenge_id": id,
                "label": rec["label"].as_str().unwrap_or("Secure handoff"),
                "purpose": rec["purpose"].as_str().unwrap_or(""),
                "status": status, "consumed": consumed, "expires_at": rec["expires_at"],
            });
            if let Some(sid) = rec["session_id"].as_str() { resp["session_id"] = json!(sid); }
            Ok(resp)
        })(),
        (Method::Post, p) if p.starts_with("/api/secret-handoffs/") && p.ends_with("/redeem") => (|| {
            let id = &p["/api/secret-handoffs/".len()..p.len() - "/redeem".len()];
            if !valid_secret_handoff_id(id) { return Err((400, "Invalid challenge_id".into())); }
            let body = crate::webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
            let secret = body["secret"].as_str().unwrap_or("");
            if secret.is_empty() { return Err((400, "secret is required".into())); }
            let conn = db.lock().map_err(db_error)?;
            let raw: Option<String> = conn.query_row(
                "SELECT body FROM ui_documents WHERE kind='secret-handoff' AND id=?", [id], |r| r.get(0),
            ).optional().map_err(db_error)?;
            let Some(raw) = raw else { return Err((404, "Secret handoff not found".into())); };
            let mut rec: Value = serde_json::from_str(&raw).map_err(|_| (500, "Corrupt handoff record".into()))?;
            let now = kageha_credentials::crypto::now_ms() as i64;
            if rec["consumed"].as_bool().unwrap_or(false) || rec["status"].as_str() == Some("consumed") {
                return Err((410, "Secret handoff already consumed".into()));
            }
            if rec["expires_at"].as_i64().is_some_and(|e| e <= now) {
                return Err((410, "Secret handoff expired".into()));
            }
            let slot = rec["slot"].as_str().filter(|s| valid_secret_slot(s))
                .map(str::to_string).unwrap_or_else(|| format!("handoff:{id}"));
            save(&conn, &slot, secret)?;
            let receipt_id = format!("rcpt_{}", uuid::Uuid::new_v4().simple());
            rec["status"] = json!("consumed");
            rec["consumed"] = json!(true);
            rec["receipt_id"] = json!(receipt_id);
            rec["consumed_at"] = json!(now);
            conn.execute(
                "UPDATE ui_documents SET body=?, revision=revision+1, updated=? WHERE kind='secret-handoff' AND id=?",
                params![rec.to_string(), now, id],
            ).map_err(db_error)?;
            let mut resp = json!({"ok": true, "consumed": true, "challenge_id": id, "receipt_id": receipt_id});
            if let Some(sid) = rec["session_id"].as_str() { resp["session_id"] = json!(sid); }
            Ok(resp)
        })(),
        _ => Err((404, "Not found".into())),
    };
    crate::ui_channel_handoff::respond(request, result)
}
