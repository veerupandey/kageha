//! Application composition only. Profile data and writes belong to kageha-agents.
use crate::webui::Database;
use kageha_core::agents::repository::{sqlite::SqliteRepository, Kind, MemoryRepository, Repository};
use rusqlite::Connection;
use std::{
    io,
    sync::{Arc, LockResult, Mutex, MutexGuard},
};
pub(crate) struct DatabaseState {
    connection: Mutex<Connection>,
    reader: Option<Mutex<Connection>>,
    /// The file path that keys batched stream chunks; `None` for in-memory databases.
    pub(crate) events_key: Option<String>,
    pub(crate) profiles: Arc<dyn Repository>,
    pub(crate) route_health: Arc<kageha_models::RouteHealth>,
    pub(crate) vault_cache: Mutex<Option<crate::ui_secret_scan::CachedVault>>,
}
impl DatabaseState {
    pub(crate) fn open(connection: Connection) -> io::Result<Database> {
        crate::ui_store::initialize(&connection).map_err(io::Error::other)?;
        connection.execute_batch("CREATE TABLE IF NOT EXISTS ui_agent_repository_identity(scope TEXT PRIMARY KEY);CREATE TABLE IF NOT EXISTS ui_agent_repository_cutover(scope TEXT PRIMARY KEY);").map_err(io::Error::other)?;
        let scope = {
            let tx = connection
                .unchecked_transaction()
                .map_err(io::Error::other)?;
            let rows: Vec<String> = {
                let mut q = tx
                    .prepare("SELECT scope FROM ui_agent_repository_identity")
                    .map_err(io::Error::other)?;
                let v = q
                    .query_map([], |r| r.get(0))
                    .map_err(io::Error::other)?
                    .collect::<Result<_, _>>()
                    .map_err(io::Error::other)?;
                v
            };
            let id = match rows.as_slice() {
                [] => {
                    let id = format!("webui-agents:{}", uuid::Uuid::new_v4());
                    tx.execute("INSERT INTO ui_agent_repository_identity VALUES (?)", [&id])
                        .map_err(io::Error::other)?;
                    id
                }
                [id] => id.clone(),
                _ => return Err(io::Error::other("Ambiguous agent repository identity")),
            };
            tx.commit().map_err(io::Error::other)?;
            id
        };
        let cutover: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM ui_agent_repository_cutover WHERE scope=?)",
                [&scope],
                |r| r.get(0),
            )
            .map_err(io::Error::other)?;
        if !cutover {
            // Old application-owned profiles need an explicit upgrade with a
            // pre-cutover release; never silently discard them or reseed them.
            let legacy: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM ui_documents WHERE kind IN ('agent','team')
                    AND (kind!='agent' OR id!='main' OR revision!=1))
                 OR EXISTS(SELECT 1 FROM ui_document_history WHERE kind IN ('agent','team')
                    AND (kind!='agent' OR id!='main' OR revision!=1))",
                [], |row| row.get(0),
            ).map_err(io::Error::other)?;
            if legacy {
                return Err(io::Error::other("Legacy profiles require upgrading with a pre-cutover release before starting this version"));
            }
        }
        let profiles: Arc<dyn Repository> = if let Some(path) = connection
            .path()
            .filter(|p| !p.is_empty() && *p != ":memory:")
        {
            let file = std::path::Path::new(path);
            let parent = file.parent().unwrap_or(std::path::Path::new("."));
            let owned_path = parent.join("components/agents/profiles.sqlite");
            if cutover && !owned_path.exists() {
                return Err(io::Error::other("Owned agent store is missing; restore the component backup instead of rebuilding from stale legacy profiles"));
            }
            Arc::new(SqliteRepository::open(&owned_path, &scope)?)
        } else {
            Arc::new(MemoryRepository::new("ephemeral-webui")?)
        };
        if !cutover && profiles.entry(Kind::Agent, "main")?.is_none() {
            profiles.write(Kind::Agent, "main", 0, Some(serde_json::json!({
                "schema_version":1,"id":"main","name":"Kageha","builtin":true,
                "system_prompt":"","pinned_skills":[],"tool_policy":{"allow":[],"deny":[]},
                "knowledge":{"inherit_workspace":true,"extra_kb_ids":[]}
            })), 0.0)?;
        }
        if profiles.get("main")?.is_none() {
            return Err(io::Error::other("Owned default agent is missing; restore its existing revision before starting the WebUI"));
        }
        connection
            .execute(
                "INSERT OR IGNORE INTO ui_agent_repository_cutover VALUES (?)",
                [&scope],
            )
            .map_err(io::Error::other)?;
        let events_key = crate::ui_event_buffer::key(&connection);
        let reader = open_wal_reader(&connection).map(Mutex::new);
        Ok(Arc::new(Self {
            events_key,
            connection: Mutex::new(connection),
            reader,
            profiles,
            route_health: Arc::new(kageha_models::RouteHealth::new()),
            vault_cache: Mutex::new(None),
        }))
    }
    pub(crate) fn lock(&self) -> LockResult<MutexGuard<'_, Connection>> {
        // A worker panic must not permanently turn every HTTP request into a
        // 500. SQLite remains transactionally safe here; callers can continue
        // using the recovered connection while the failed turn is reported.
        Ok(self.connection.lock().unwrap_or_else(|poison| poison.into_inner()))
    }
    pub(crate) fn read_lock(&self) -> LockResult<MutexGuard<'_, Connection>> {
        match &self.reader {
            Some(reader) => Ok(reader.lock().unwrap_or_else(|poison| poison.into_inner())),
            None => self.lock(),
        }
    }
}

fn open_wal_reader(connection: &Connection) -> Option<Connection> {
    let path = connection.path().filter(|p| !p.is_empty() && *p != ":memory:")?;
    let mode: String = connection.query_row("PRAGMA journal_mode", [], |r| r.get(0)).ok()?;
    if !mode.eq_ignore_ascii_case("wal") {
        return None;
    }
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let reader = Connection::open_with_flags(path, flags).ok()?;
    let _ = reader.busy_timeout(std::time::Duration::from_secs(5));
    let _ = reader.execute_batch(
        "PRAGMA query_only=ON; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-16000; PRAGMA mmap_size=268435456;",
    );
    Some(reader)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    #[test]
    fn a_panicked_holder_does_not_permanently_poison_the_web_database() {
        let connection = Connection::open_in_memory().unwrap();
        crate::ui_store::initialize(&connection).unwrap();
        crate::ui_agents::initialize(&connection).unwrap();
        let db = DatabaseState::open(connection).unwrap();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let _guard = db.connection.lock().unwrap();
            panic!("disposable worker panic");
        }));
        assert!(result.is_err());
        assert!(db.lock().is_ok());
    }

    #[test]
    fn owned_writes_and_deletion_survive_restart_without_reading_legacy_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sqlite");
        let db = DatabaseState::open(Connection::open(&path).unwrap()).unwrap();
        assert!(DatabaseState::open(Connection::open(&path).unwrap()).is_err());
        let body = json!({"id":"reviewer","name":"Owned","system_prompt":"Original"});
        db.profiles.write(Kind::Agent, "reviewer", 0, Some(body.clone()), 1.0).unwrap();
        drop(db);
        let db = DatabaseState::open(Connection::open(&path).unwrap()).unwrap();
        let mut edited = body;
        edited["system_prompt"] = json!("Owned edit");
        db.profiles.write(Kind::Agent, "reviewer", 1, Some(edited), 2.0).unwrap();
        // Stale application records no longer participate in owned-store reads.
        crate::ui_store::put(&db.lock().unwrap(), "agent", "reviewer",
            json!({"id":"reviewer","name":"Stale legacy profile"})).unwrap();
        drop(db);
        let db = DatabaseState::open(Connection::open(&path).unwrap()).unwrap();
        assert_eq!(db.profiles.get("reviewer").unwrap().unwrap().instructions(), "Owned edit");
        db.profiles.write(Kind::Agent, "reviewer", 2, None, 3.0).unwrap();
        drop(db);
        let db = DatabaseState::open(Connection::open(&path).unwrap()).unwrap();
        assert!(db.profiles.get("reviewer").unwrap().is_none());
    }

    #[test]
    fn unconverted_legacy_profiles_require_an_explicit_upgrade() {
        let connection = Connection::open_in_memory().unwrap();
        crate::ui_store::initialize(&connection).unwrap();
        crate::ui_store::put(&connection, "agent", "legacy",
            json!({"id":"legacy","name":"Unconverted"})).unwrap();
        assert!(DatabaseState::open(connection).err().unwrap().to_string().contains("pre-cutover"));
    }

    #[test]
    fn moved_state_keeps_identity_and_missing_owned_data_cannot_reseed() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("one");
        std::fs::create_dir_all(&state).unwrap();
        let db = DatabaseState::open(Connection::open(state.join("app.sqlite")).unwrap()).unwrap();
        db.profiles
            .write(
                Kind::Agent,
                "custom",
                0,
                Some(json!({"id":"custom","name":"Owned custom"})),
                1.0,
            )
            .unwrap();
        let before = db.profiles.export().unwrap().digest().unwrap();
        drop(db);
        let moved = dir.path().join("two");
        std::fs::rename(&state, &moved).unwrap();
        let db = DatabaseState::open(Connection::open(moved.join("app.sqlite")).unwrap()).unwrap();
        assert_eq!(db.profiles.export().unwrap().digest().unwrap(), before);
        drop(db);
        let owned = moved.join("components/agents");
        let saved = moved.join("agents-backup");
        std::fs::rename(&owned, &saved).unwrap();
        assert!(DatabaseState::open(Connection::open(moved.join("app.sqlite")).unwrap()).is_err());
        assert!(!owned.join("profiles.sqlite").exists());
        std::fs::rename(&saved, &owned).unwrap();
        let db = DatabaseState::open(Connection::open(moved.join("app.sqlite")).unwrap()).unwrap();
        assert!(db.profiles.get("custom").unwrap().is_some());
        drop(db);
        // A recreated empty component file must not be accepted as the old store.
        std::fs::rename(&owned, &saved).unwrap();
        std::fs::create_dir_all(&owned).unwrap();
        let c = Connection::open(moved.join("app.sqlite")).unwrap();
        let scope: String = c
            .query_row("SELECT scope FROM ui_agent_repository_identity", [], |r| {
                r.get(0)
            })
            .unwrap();
        drop(SqliteRepository::open(&owned.join("profiles.sqlite"), &scope).unwrap());
        assert!(DatabaseState::open(Connection::open(moved.join("app.sqlite")).unwrap()).is_err());
    }
}
