use fs2::FileExt;
use kageha_core::contracts::*;
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
#[derive(Clone)]
pub struct SqliteMemory {
    db: std::sync::Arc<Mutex<Connection>>,
    _lock: std::sync::Arc<std::fs::File>,
    instance: String,
    fence: Option<MemoryFence>,
}
fn fail(e: impl std::fmt::Display) -> ServiceError {
    ServiceError::new(ErrorCode::Unavailable, format!("Memory storage: {e}"))
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn bounded(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}
fn validate_record(r: &MemoryRecord) -> Result<()> {
    if !bounded(&r.id, 128)
        || !bounded(&r.namespace, 512)
        || !bounded(&r.owner, 128)
        || !bounded(&r.kind, 64)
        || r.body.len() > 65536
        || r.acl.len() > 256
        || r.acl.iter().any(|s| !bounded(s, 128))
        || serde_json::to_vec(&r.metadata).map_err(fail)?.len() > 65536
        || r.revision == 0
        || r.provenance.as_ref().is_some_and(|p| {
            !bounded(&p.actor, 128) || !bounded(&p.origin, 128) || !bounded(&p.source_id, 512)
        })
    {
        return Err(ServiceError::new(
            ErrorCode::Invalid,
            "Invalid memory record or size limit",
        ));
    }
    Ok(())
}
/// One-time cleanup of indexes written by the former recall adapter. Never
/// follow links or remove unrelated entries next to the durable database.
fn remove_legacy_recall_indexes(database: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let hex = |key: &str, len: usize| key.len() == len &&
        key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    for suffix in [".zvec", ".zvec-scratch"] {
        let mut name = database.as_os_str().to_os_string();
        name.push(suffix);
        let directory = std::path::PathBuf::from(name);
        let metadata = match std::fs::symlink_metadata(&directory) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            result => result?,
        };
        if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(std::io::Error::other("Legacy recall index requires a private directory"));
        }
        for entry in std::fs::read_dir(&directory)? {
            let entry = entry?;
            let name = entry.file_name();
            let known = name.to_str().is_some_and(|name| if suffix == ".zvec" {
                name.split_once('-').is_some_and(|(generation, profile)| hex(generation, 32) && hex(profile, 64))
            } else { name.starts_with("recall-") });
            if known && entry.file_type()?.is_dir() {
                std::fs::remove_dir_all(entry.path())?;
            }
        }
        // Unrecognized entries are left intact.
        if std::fs::read_dir(&directory)?.next().is_none() {
            std::fs::remove_dir(&directory)?;
        }
    }
    Ok(())
}

impl SqliteMemory {
    pub fn open(path: &Path) -> Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(fail)?;
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(true).create(true).mode(0o600);
        if std::fs::symlink_metadata(path.with_extension("lock"))
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(ServiceError::new(
                ErrorCode::Invalid,
                "Memory lock cannot be a symlink",
            ));
        }
        let lock = opts.open(path.with_extension("lock")).map_err(fail)?;
        lock.try_lock_exclusive().map_err(|_| {
            ServiceError::new(ErrorCode::Conflict, "Memory database already has an owner")
        })?;
        if path.exists()
            && std::fs::symlink_metadata(path)
                .map_err(fail)?
                .file_type()
                .is_symlink()
        {
            return Err(ServiceError::new(
                ErrorCode::Invalid,
                "Memory database cannot be a symlink",
            ));
        }
        drop(opts.open(path).map_err(fail)?);
        let db = Connection::open(path).map_err(fail)?;
        db.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(fail)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY; PRAGMA secure_delete=ON; CREATE TABLE IF NOT EXISTS memory_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL); CREATE TABLE IF NOT EXISTS memory_records(namespace TEXT,id TEXT,body TEXT NOT NULL,PRIMARY KEY(namespace,id)); CREATE TABLE IF NOT EXISTS memory_operations(namespace TEXT,actor TEXT,request_id TEXT,digest TEXT NOT NULL,result TEXT NOT NULL,PRIMARY KEY(namespace,actor,request_id)); CREATE INDEX IF NOT EXISTS memory_operations_result_id ON memory_operations(namespace, json_extract(result,'$.id')); INSERT OR IGNORE INTO memory_meta VALUES ('sequence','0');").map_err(fail)?;
        let _ = Self::init_fts(&db);
        #[cfg(feature = "zvec")]
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS memory_embeddings(
                namespace TEXT NOT NULL,id TEXT NOT NULL,revision TEXT NOT NULL,
                profile TEXT NOT NULL,vector BLOB NOT NULL,PRIMARY KEY(namespace,id)
            ) WITHOUT ROWID;
            CREATE TRIGGER IF NOT EXISTS forget_embedding_on_update
            AFTER UPDATE OF body ON memory_records BEGIN
                DELETE FROM memory_embeddings WHERE namespace=OLD.namespace AND id=OLD.id;
            END;
            CREATE TRIGGER IF NOT EXISTS forget_embedding_on_delete
            AFTER DELETE ON memory_records BEGIN
                DELETE FROM memory_embeddings WHERE namespace=OLD.namespace AND id=OLD.id;
            END;
            DROP TRIGGER IF EXISTS renew_recall_generation_on_update;
            DROP TRIGGER IF EXISTS renew_recall_generation_on_delete;",
        ).map_err(fail)?;
        db.execute(
            "INSERT OR IGNORE INTO memory_meta VALUES ('instance',?)",
            [uuid::Uuid::new_v4().to_string()],
        )
        .map_err(fail)?;
        let instance = db
            .query_row(
                "SELECT value FROM memory_meta WHERE key='instance'",
                [],
                |r| r.get(0),
            )
            .map_err(fail)?;
        // Remove legacy derivative vectors while holding exclusive database ownership.
        // This also runs without the zvec feature, so later forgets leave no old index.
        remove_legacy_recall_indexes(path).map_err(fail)?;
        Ok(Self {
            db: std::sync::Arc::new(Mutex::new(db)),
            _lock: std::sync::Arc::new(lock),
            instance,
            fence: None,
        })
    }
    /// Open the single-host adapter under the exclusive database lock. Existing
    /// active writer authority is retained; retired stores require explicit migration.
    pub fn open_local(path: &Path) -> Result<Self> {
        let mut memory = Self::open(path)?;
        let fence = Self::read_fence(&*memory.db.lock().map_err(fail)?)?;
        if fence.as_ref().is_some_and(|fence| fence.retired) {
            return Err(ServiceError::new(ErrorCode::StaleGeneration,
                "Local memory was retired; export the active provider before migrating back to local memory"));
        }
        memory.fence = fence;
        Ok(memory)
    }

    /// Synchronous local reads share the same ACL boundary as MemoryPort calls.
    pub fn get_local(&self, access: &MemoryAccess, id: &str) -> Result<Option<MemoryRecord>> {
        access.validate()?;
        Ok(Self::record(&*self.db.lock().map_err(fail)?, &access.namespace, id)?
            .filter(|record| record.visible(access)))
    }

    fn read_fence(db: &Connection) -> Result<Option<MemoryFence>> {
        let value: Option<String> = db
            .query_row(
                "SELECT value FROM memory_meta WHERE key='writer_fence'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(fail)?;
        value
            .map(|v| serde_json::from_str(&v).map_err(fail))
            .transpose()
    }
    fn authorize_write(&self, db: &Connection) -> Result<()> {
        let current = Self::read_fence(db)?;
        match (current.as_ref(), self.fence.as_ref()) {
            (None, None) => Ok(()),
            (Some(current), Some(supplied)) if current == supplied && !current.retired => Ok(()),
            _ => Err(ServiceError::new(
                ErrorCode::StaleGeneration,
                "Writer authority changed or was retired; no mutation was dispatched",
            )),
        }
    }
    fn record(db: &Connection, namespace: &str, id: &str) -> Result<Option<MemoryRecord>> {
        let value: Option<String> = db
            .query_row(
                "SELECT body FROM memory_records WHERE namespace=? AND id=?",
                params![namespace, id],
                |r| r.get(0),
            )
            .optional()
            .map_err(fail)?;
        value
            .map(|s| serde_json::from_str(&s).map_err(fail))
            .transpose()
    }
    fn repeat(
        db: &Connection,
        access: &MemoryAccess,
        id: &str,
        digest: &str,
    ) -> Result<Option<MemoryRecord>> {
        if !bounded(id, 128) {
            return Err(ServiceError::new(
                ErrorCode::Invalid,
                "A request_id of at most 128 bytes is required",
            ));
        }
        let previous:Option<(String,String)>=db.query_row("SELECT digest,result FROM memory_operations WHERE namespace=? AND actor=? AND request_id=?",params![access.namespace,access.actor,id],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(fail)?;
        match previous {
            None => Ok(None),
            Some((hash, result)) if hash == digest => {
                Ok(Some(serde_json::from_str(&result).map_err(fail)?))
            }
            Some(_) => Err(ServiceError::new(
                ErrorCode::Conflict,
                "Memory request_id reused with different arguments",
            )),
        }
    }
    fn commit(
        db: &Connection,
        access: &MemoryAccess,
        request_id: &str,
        digest: &str,
        record: &MemoryRecord,
    ) -> Result<()> {
        let body = serde_json::to_string(record).map_err(fail)?;
        db.execute("INSERT INTO memory_records VALUES (?,?,?) ON CONFLICT(namespace,id) DO UPDATE SET body=excluded.body",params![record.namespace,record.id,body]).map_err(fail)?;
        db.execute(
            "INSERT INTO memory_operations VALUES (?,?,?,?,?)",
            params![access.namespace, access.actor, request_id, digest, body],
        )
        .map_err(fail)?;
        db.execute(
            "UPDATE memory_meta SET value=? WHERE key='sequence'",
            [record.revision.to_string()],
        )
        .map_err(fail)?;
        Ok(())
    }
    fn sequence(db: &Connection) -> Result<u64> {
        let value: String = db
            .query_row(
                "SELECT value FROM memory_meta WHERE key='sequence'",
                [],
                |r| r.get(0),
            )
            .map_err(fail)?;
        value.parse().map_err(fail)
    }
    fn init_fts(db: &Connection) -> rusqlite::Result<()> {
        db.execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(namespace UNINDEXED, id, text, tokenize='unicode61');
             CREATE TRIGGER IF NOT EXISTS memory_fts_ai AFTER INSERT ON memory_records BEGIN
                 DELETE FROM memory_fts WHERE namespace=NEW.namespace AND id=NEW.id;
                 INSERT INTO memory_fts(namespace, id, text)
                 SELECT NEW.namespace, NEW.id, COALESCE(json_extract(NEW.body, '$.body'), '')
                 WHERE COALESCE(json_extract(NEW.body, '$.tombstone'), 0) = 0;
             END;
             CREATE TRIGGER IF NOT EXISTS memory_fts_au AFTER UPDATE OF body ON memory_records BEGIN
                 DELETE FROM memory_fts WHERE namespace=OLD.namespace AND id=OLD.id;
                 INSERT INTO memory_fts(namespace, id, text)
                 SELECT NEW.namespace, NEW.id, COALESCE(json_extract(NEW.body, '$.body'), '')
                 WHERE COALESCE(json_extract(NEW.body, '$.tombstone'), 0) = 0;
             END;
             CREATE TRIGGER IF NOT EXISTS memory_fts_ad AFTER DELETE ON memory_records BEGIN
                 DELETE FROM memory_fts WHERE namespace=OLD.namespace AND id=OLD.id;
             END;",
        )?;
        let indexed: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_meta WHERE key='fts_version' AND value='1')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if !indexed {
            db.execute_batch(
                "DELETE FROM memory_fts;
                 INSERT INTO memory_fts(namespace, id, text)
                 SELECT namespace, id, COALESCE(json_extract(body, '$.body'), '')
                 FROM memory_records
                 WHERE COALESCE(json_extract(body, '$.tombstone'), 0) = 0;
                 INSERT OR REPLACE INTO memory_meta VALUES ('fts_version', '1');",
            )?;
        }
        Ok(())
    }

    fn fts_rows(db: &Connection, access: &MemoryAccess, fts_query: &str) -> Result<Option<Vec<MemoryRecord>>> {
        let Ok(mut q) = db.prepare(
            "SELECT r.body FROM memory_fts f
             JOIN memory_records r ON r.namespace = f.namespace AND r.id = f.id
             WHERE f.namespace = ?1 AND memory_fts MATCH ?2
             ORDER BY r.id",
        ) else {
            return Ok(None);
        };
        let Ok(mapped) = q.query_map(params![&access.namespace, fts_query], |r| r.get::<_, String>(0)) else {
            return Ok(None);
        };
        let mut out = Vec::new();
        for row in mapped {
            let Ok(raw) = row else { return Ok(None); };
            let record = serde_json::from_str::<MemoryRecord>(&raw).map_err(fail)?;
            if record.visible(access) {
                out.push(record);
            }
        }
        Ok(Some(out))
    }

    fn rows(db: &Connection, access: &MemoryAccess) -> Result<Vec<MemoryRecord>> {
        let mut q = db
            .prepare("SELECT body FROM memory_records WHERE namespace=? ORDER BY id")
            .map_err(fail)?;
        let rows = q
            .query_map([&access.namespace], |r| r.get::<_, String>(0))
            .map_err(fail)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(fail)?;
        rows.into_iter()
            .map(|r| serde_json::from_str::<MemoryRecord>(&r).map_err(fail))
            .filter(|r| r.as_ref().is_err() || r.as_ref().is_ok_and(|v| v.visible(access)))
            .collect()
    }

    #[cfg(feature = "zvec")]
    fn current_recall_record(
        db: &Connection, access: &MemoryAccess, prior: &MemoryRecord,
    ) -> Result<Option<MemoryRecord>> {
        Ok(Self::record(db, &access.namespace, &prior.id)?.filter(|current| {
            current.visible(access) && current.revision == prior.revision && current.body == prior.body
        }))
    }

    #[cfg(feature = "zvec")]
    async fn recall_batch<'a>(
        &self, access: &MemoryAccess, records: &[&'a MemoryRecord],
        recall: &crate::memory::semantic::MemoryRecall,
    ) -> Result<Vec<(&'a MemoryRecord, Vec<f32>)>> {
        let candidates = {
            let db = self.db.lock().map_err(fail)?;
            let mut cached = db.prepare(
                "SELECT vector FROM memory_embeddings WHERE namespace=? AND id=? AND revision=? AND profile=?",
            ).map_err(fail)?;
            let mut candidates = Vec::with_capacity(records.len());
            for &record in records {
                if Self::current_recall_record(&db, access, record)?.is_some() {
                    let vector: Option<Vec<u8>> = cached.query_row(
                        params![record.namespace, record.id, record.revision.to_string(), recall.profile],
                        |row| row.get(0),
                    ).optional().map_err(fail)?;
                    candidates.push((record, vector.and_then(|vector| recall.decode(&vector))));
                }
            }
            candidates
        };
        let missing: Vec<_> = candidates.iter().filter_map(|(record, vector)| {
            vector.is_none().then_some(record.body.as_str())
        }).collect();
        let mut embeddings = recall.documents(&missing).await.map_err(fail)?.into_iter();
        let authorized = {
            let mut db = self.db.lock().map_err(fail)?;
            let tx = db.transaction().map_err(fail)?;
            let mut authorized = Vec::new();
            {
                let mut save = tx.prepare(
                    "INSERT INTO memory_embeddings VALUES(?,?,?,?,?)
                     ON CONFLICT(namespace,id) DO UPDATE SET revision=excluded.revision,
                         profile=excluded.profile,vector=excluded.vector",
                ).map_err(fail)?;
                for (record, cached) in candidates {
                    let (vector, generated) = match cached {
                        Some(vector) => (vector, false),
                        None => (embeddings.next().ok_or_else(|| fail("Missing document embedding"))?, true),
                    };
                    if Self::current_recall_record(&tx, access, record)?.is_none() { continue; }
                    if generated {
                        let bytes: Vec<_> = vector.iter().flat_map(|value| value.to_le_bytes()).collect();
                        save.execute(params![record.namespace, record.id, record.revision.to_string(),
                            recall.profile, bytes]).map_err(fail)?;
                    }
                    authorized.push((record, vector));
                }
            }
            tx.commit().map_err(fail)?;
            authorized
        };
        Ok(authorized)
    }

    #[cfg(feature = "zvec")]
    async fn semantic_search(
        &self, access: &MemoryAccess, records: &[MemoryRecord], limit: usize,
        recall: crate::memory::semantic::MemoryRecall,
    ) -> Result<Vec<MemoryRecord>> {
        let mut ordered: Vec<_> = records.iter().collect();
        ordered.sort_by_key(|record| std::cmp::Reverse((record.updated_ms, record.revision)));
        let mut ranked = Vec::new();
        for batch in ordered.chunks(crate::memory::semantic::MAX_CANDIDATES) {
            let (current, vectors): (Vec<_>, Vec<_>) =
                self.recall_batch(access, batch, &recall).await?.into_iter().unzip();
            let scores = recall.rank_batch(&vectors);
            ranked.extend(scores.into_iter().filter_map(|(index, score)| {
                current.get(index).map(|&record| (record, score))
            }));
            // Cached batches need no I/O; keep cancellation responsive between them.
            tokio::task::yield_now().await;
        }
        ranked.sort_unstable_by(|(a, a_score), (b, b_score)| {
            b_score.total_cmp(a_score)
                .then_with(|| b.updated_ms.cmp(&a.updated_ms))
                .then_with(|| a.id.cmp(&b.id))
        });
        let db = self.db.lock().map_err(fail)?;
        let mut result = Vec::with_capacity(limit.min(ranked.len()));
        for (record, _) in ranked {
            if let Some(visible) = Self::current_recall_record(&db, access, record)? {
                result.push(visible);
                if result.len() == limit {
                    break;
                }
            }
        }
        Ok(result)
    }
}
/// Fixed local binding for the existing scoped memory tools. SQLite transactions
/// provide revision checks and mutation receipts without a second registry database.
#[async_trait::async_trait]
impl LogicalMemoryPort for SqliteMemory {
    fn binding(&self) -> Result<Binding> {
        Ok(Binding {
            name: "memory.default".into(), provider_id: "local".into(),
            generation: self.fence.as_ref().map_or(1, |fence| fence.epoch),
            required: memory_capabilities(),
        })
    }

    async fn call(&self, expected_generation: Option<u64>, call: MemoryCall) -> Result<Routed<serde_json::Value>> {
        let binding = self.binding()?;
        if expected_generation.is_some_and(|generation| generation != binding.generation) {
            return Err(ServiceError::new(ErrorCode::StaleGeneration, "Local memory generation changed"));
        }
        let value = match call {
            MemoryCall::Put { request } => serde_json::to_value(self.put(request).await?),
            MemoryCall::Get { access, id } => serde_json::to_value(self.get(&access, &id).await?),
            MemoryCall::Delete { request } => serde_json::to_value(self.delete(request).await?),
            MemoryCall::Search { access, query, limit } => serde_json::to_value(self.search(&access, &query, limit).await?),
            MemoryCall::List { access, after, limit } => serde_json::to_value(self.list(&access, after, limit).await?),
            MemoryCall::Snapshot | MemoryCall::Import { .. } => return Err(ServiceError::new(
                ErrorCode::Unauthorized, "Bulk memory migration is unavailable through scoped tools")),
        }.map_err(fail)?;
        Ok(Routed { binding: binding.name, provider_id: binding.provider_id, generation: binding.generation, value })
    }
}

#[async_trait::async_trait]
impl MemoryPort for SqliteMemory {
    async fn fence_status(&self) -> Result<Option<MemoryFence>> {
        Self::read_fence(&*self.db.lock().map_err(fail)?)
    }
    async fn claim_fence(
        &self,
        owner: &str,
        expected_epoch: u64,
        request_id: &str,
    ) -> Result<MemoryFence> {
        if !bounded(owner, 128) || !bounded(request_id, 128) {
            return Err(ServiceError::new(
                ErrorCode::Invalid,
                "Invalid writer identity",
            ));
        }
        let mut db = self.db.lock().map_err(fail)?;
        let tx = db.transaction().map_err(fail)?;
        let old = Self::read_fence(&tx)?;
        if let Some(fence) = &old {
            if fence.owner == owner
                && fence.claim_id == request_id
                && expected_epoch.checked_add(1) == Some(fence.epoch)
            {
                return Ok(fence.clone());
            }
        }
        if old.as_ref().map_or(0, |v| v.epoch) != expected_epoch {
            return Err(ServiceError::new(
                ErrorCode::StaleGeneration,
                "Writer epoch changed",
            ));
        }
        let fence = MemoryFence {
            owner: owner.into(),
            epoch: expected_epoch
                .checked_add(1)
                .ok_or_else(|| ServiceError::new(ErrorCode::Conflict, "Writer epoch exhausted"))?,
            retired: false,
            claim_id: request_id.into(),
        };
        tx.execute("INSERT INTO memory_meta VALUES ('writer_fence',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[serde_json::to_string(&fence).map_err(fail)?]).map_err(fail)?;
        tx.commit().map_err(fail)?;
        Ok(fence)
    }
    async fn retire_fence(&self, fence: &MemoryFence) -> Result<()> {
        let mut db = self.db.lock().map_err(fail)?;
        let tx = db.transaction().map_err(fail)?;
        let current = Self::read_fence(&tx)?;
        if current.as_ref().is_none_or(|v| {
            v.owner != fence.owner || v.epoch != fence.epoch || v.claim_id != fence.claim_id
        }) {
            return Err(ServiceError::new(
                ErrorCode::StaleGeneration,
                "Writer epoch changed",
            ));
        }
        let mut retired = fence.clone();
        retired.retired = true;
        tx.execute(
            "UPDATE memory_meta SET value=? WHERE key='writer_fence'",
            [serde_json::to_string(&retired).map_err(fail)?],
        )
        .map_err(fail)?;
        tx.commit().map_err(fail)?;
        Ok(())
    }
    fn with_fence(&self, fence: MemoryFence) -> Result<std::sync::Arc<dyn MemoryPort>> {
        let mut scoped = self.clone();
        scoped.fence = Some(fence);
        Ok(std::sync::Arc::new(scoped))
    }
    async fn descriptor(&self) -> Result<Descriptor> {
        Ok(Descriptor {
            protocol_version: VERSION,
            instance_id: self.instance.clone(),
            component: "memory".into(),
            adapter: "sqlite-records".into(),
            capabilities: memory_capabilities(),
        })
    }
    async fn put(&self, r: PutMemory) -> Result<MemoryRecord> {
        r.access.validate()?;
        let digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&r).map_err(fail)?)
        );
        let mut db = self.db.lock().map_err(fail)?;
        let tx = db.transaction().map_err(fail)?;
        self.authorize_write(&tx)?;
        if let Some(record) = Self::repeat(&tx, &r.access, &r.request_id, &digest)? {
            return Ok(record);
        }
        let old = Self::record(&tx, &r.access.namespace, &r.id)?;
        if old.as_ref().is_some_and(|v| v.owner != r.access.actor) {
            return Err(ServiceError::new(
                ErrorCode::Unauthorized,
                "Only the record owner can change memory",
            ));
        }
        if r.expected_revision
            .is_some_and(|v| v != old.as_ref().map(|v| v.revision).unwrap_or(0))
        {
            return Err(ServiceError::new(
                ErrorCode::Conflict,
                "Memory revision changed",
            ));
        }
        let record = MemoryRecord {
            id: r.id,
            namespace: r.access.namespace.clone(),
            owner: r.access.actor.clone(),
            kind: r.kind,
            body: r.body,
            metadata: r.metadata,
            acl: r.acl,
            revision: Self::sequence(&tx)? + 1,
            created_ms: old.as_ref().map(|v| v.created_ms).unwrap_or_else(now),
            updated_ms: now(),
            provenance: old.as_ref().and_then(|v| v.provenance.clone()).or_else(|| {
                Some(MemoryProvenance {
                    actor: r.access.actor.clone(),
                    origin: "memory-operation".into(),
                    source_id: r.request_id.clone(),
                })
            }),
            tombstone: false,
        };
        validate_record(&record)?;
        Self::commit(&tx, &r.access, &r.request_id, &digest, &record)?;
        tx.commit().map_err(fail)?;
        Ok(record)
    }
    async fn get(&self, access: &MemoryAccess, id: &str) -> Result<Option<MemoryRecord>> {
        self.get_local(access, id)
    }
    async fn delete(&self, r: DeleteMemory) -> Result<MemoryRecord> {
        r.access.validate()?;
        let digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&r).map_err(fail)?)
        );
        let mut db = self.db.lock().map_err(fail)?;
        let tx = db.transaction().map_err(fail)?;
        self.authorize_write(&tx)?;
        if let Some(record) = Self::repeat(&tx, &r.access, &r.request_id, &digest)? {
            return Ok(record);
        }
        let mut record = Self::record(&tx, &r.access.namespace, &r.id)?
            .filter(|v| v.owner == r.access.actor)
            .ok_or_else(|| {
                ServiceError::new(
                    ErrorCode::Unauthorized,
                    "Memory is unavailable to this writer",
                )
            })?;
        if r.expected_revision.is_some_and(|v| v != record.revision) {
            return Err(ServiceError::new(
                ErrorCode::Conflict,
                "Memory revision changed",
            ));
        }
        record.revision = Self::sequence(&tx)? + 1;
        record.updated_ms = now();
        record.tombstone = true;
        record.body.clear();
        record.metadata.clear();
        Self::commit(&tx, &r.access, &r.request_id, &digest, &record)?;
        // Preserve operation identity/digests for reconciliation without carrying
        // deleted content into a new destination through historical receipts.
        tx.execute("UPDATE memory_operations SET result=json_set(result,'$.body','', '$.metadata',json('{}'), '$.tombstone',json('true')) WHERE namespace=? AND json_extract(result,'$.id')=?", params![r.access.namespace, r.id]).map_err(fail)?;
        tx.commit().map_err(fail)?;
        // Secure deletion overwrites freed cells. Retire older WAL frames when
        // no reader pins them, without turning a committed forget into an error.
        let _ = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get::<_, i64>(0));
        Ok(record)
    }
    async fn search(
        &self,
        access: &MemoryAccess,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryRecord>> {
        access.validate()?;
        if query.len() > 4096 || limit == 0 || limit > 100 {
            return Err(ServiceError::new(
                ErrorCode::Invalid,
                "Search exceeds limits",
            ));
        }
        let query_lower = query.trim().to_lowercase();
        let mut terms: Vec<&str> = query_lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|term| !term.is_empty())
            .filter(|term| {
                !matches!(
                    *term,
                    "a" | "an"
                        | "and"
                        | "as"
                        | "at"
                        | "by"
                        | "for"
                        | "from"
                        | "i"
                        | "in"
                        | "is"
                        | "me"
                        | "my"
                        | "of"
                        | "on"
                        | "or"
                        | "the"
                        | "to"
                        | "what"
                        | "where"
                        | "with"
                        | "you"
                        | "your"
                )
            })
            .collect();
        terms.sort_unstable();
        terms.dedup();
        let has_alnum_terms = !terms.is_empty();
        // A query containing only punctuation or common words still retains
        // its previous literal-search behavior, rather than matching all notes.
        if terms.is_empty() && !query_lower.is_empty() {
            terms.push(&query_lower);
        }
        let postal_query = terms.contains(&"postal") && terms.contains(&"code");
        let semantic_active = {
            #[cfg(feature = "zvec")]
            {
                let mailbox = access.namespace.starts_with("mailbox:");
                !query_lower.is_empty()
                    && ((mailbox && crate::memory::semantic::mailbox_enabled())
                        || (!mailbox && crate::memory::semantic::enabled()))
            }
            #[cfg(not(feature = "zvec"))]
            {
                false
            }
        };

        let score_records = |records: Vec<MemoryRecord>| -> Vec<MemoryRecord> {
            let min_matches = terms.len().div_ceil(2);
            let mut scored: Vec<_> = records
                .into_iter()
                .filter_map(|record| {
                    let id = record.id.to_lowercase();
                    let body = record.body.to_lowercase();
                    let actual = terms
                        .iter()
                        .filter(|term| id.contains(**term) || body.contains(**term))
                        .count();
                    // Profile notes may include a postal code in a residential
                    // address without labelling it. Return such notes as candidates,
                    // never as proof that a postal code is actually present.
                    let words: Vec<_> = body
                        .split(|c: char| !c.is_alphanumeric())
                        .filter(|word| !word.is_empty())
                        .collect();
                    let residential = postal_query && words.windows(2).any(|pair| {
                        pair[1] == "address"
                            && (matches!(pair[0], "home" | "street" | "mailing")
                                || pair[0].starts_with("residen"))
                    });
                    let matched = terms
                        .iter()
                        .filter(|term| {
                            id.contains(**term)
                                || body.contains(**term)
                                || residential && matches!(**term, "postal" | "code")
                        })
                        .count();
                    (matched >= min_matches).then(|| {
                        // Exact IDs and literal matches precede all-term and partial
                        // matches, including the residential fallback.
                        let literal = id.contains(&query_lower) || body.contains(&query_lower);
                        ((id == query_lower, literal, actual == terms.len(), actual, matched), record)
                    })
                })
                .collect();
            scored.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.updated_ms.cmp(&a.1.updated_ms))
                    .then_with(|| a.1.id.cmp(&b.1.id))
            });
            scored
                .into_iter()
                .take(limit)
                .map(|(_, record)| record)
                .collect()
        };

        // Fast FTS5 path for lexical queries (falls back to full scan only if 0 hits,
        // e.g. mid-word substrings, preserving 100% recall parity).
        if !semantic_active && !query_lower.is_empty() && has_alnum_terms && !postal_query {
            let fts_query = terms
                .iter()
                .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" OR ");
            let candidates = Self::fts_rows(&*self.db.lock().map_err(fail)?, access, &fts_query)?;
            if let Some(candidates) = candidates {
                let hits = score_records(candidates);
                if !hits.is_empty() {
                    return Ok(hits);
                }
            }
        }

        let records = Self::rows(&*self.db.lock().map_err(fail)?, access)?;
        #[cfg(feature = "zvec")]
        let mailbox = access.namespace.starts_with("mailbox:");
        #[cfg(feature = "zvec")]
        let records = if mailbox && crate::memory::semantic::mailbox_enabled() && !query.trim().is_empty() {
            let mut recent: Vec<_> = records.iter().collect();
            recent.sort_by_key(|record| std::cmp::Reverse(record.updated_ms));
            recent.truncate(crate::memory::semantic::MAX_CANDIDATES);
            let bodies: Vec<_> = recent.iter().map(|record| record.body.clone()).collect();
            let ranks = tokio::time::timeout(std::time::Duration::from_secs(7),
                crate::memory::semantic::rank_mail_notes(query, &bodies, limit))
                .await.ok().and_then(std::result::Result::ok);
            if let Some(ranks) = ranks.filter(|ranks| !ranks.is_empty()) {
                let current = Self::rows(&*self.db.lock().map_err(fail)?, access)?;
                return Ok(ranks.into_iter().filter_map(|index| {
                    let original = recent.get(index)?;
                    current.iter().find(|record| record.id == original.id &&
                        record.revision == original.revision && record.body == original.body).cloned()
                }).collect());
            }
            Self::rows(&*self.db.lock().map_err(fail)?, access)?
        } else if !mailbox && crate::memory::semantic::enabled() &&
            !query.trim().is_empty() && !records.is_empty() {
            let literal = query.trim().to_lowercase();
            let phrase = literal.split_whitespace().nth(1).is_some();
            if records.iter().any(|record| record.id.to_lowercase() == literal ||
                phrase && record.body.to_lowercase().contains(&literal)) {
                records
            } else {
                if let Ok(recall) = crate::memory::semantic::MemoryRecall::open(query.trim()).await {
                    if let Ok(matches) = self.semantic_search(access, &records, limit, recall).await {
                        if !matches.is_empty() { return Ok(matches); }
                    }
                }
                // The model call can overlap a forget or ACL change.
                Self::rows(&*self.db.lock().map_err(fail)?, access)?
            }
        } else { records };
        if query_lower.is_empty() {
            return Ok(records.into_iter().take(limit).collect());
        }
        Ok(score_records(records))
    }
    async fn list(
        &self,
        access: &MemoryAccess,
        after: Option<String>,
        limit: usize,
    ) -> Result<MemoryPage> {
        access.validate()?;
        if limit == 0 || limit > 100 {
            return Err(ServiceError::new(
                ErrorCode::Invalid,
                "Page size must be 1 to 100",
            ));
        }
        let mut rows: Vec<_> = Self::rows(&*self.db.lock().map_err(fail)?, access)?
            .into_iter()
            .filter(|r| after.as_ref().is_none_or(|id| r.id > *id))
            .take(limit + 1)
            .collect();
        let next = if rows.len() > limit {
            rows.pop();
            rows.last().map(|v| v.id.clone())
        } else {
            None
        };
        Ok(MemoryPage {
            records: rows,
            next,
        })
    }
    async fn snapshot(&self) -> Result<MemorySnapshot> {
        let db = self.db.lock().map_err(fail)?;
        let mut q = db
            .prepare("SELECT body FROM memory_records ORDER BY namespace,id")
            .map_err(fail)?;
        let rows = q
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(fail)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(fail)?;
        let records = rows
            .into_iter()
            .map(|r| serde_json::from_str(&r).map_err(fail))
            .collect::<Result<Vec<_>>>()?;
        let mut q=db.prepare("SELECT namespace,actor,request_id,digest,result FROM memory_operations ORDER BY namespace,actor,request_id").map_err(fail)?;
        let rows = q
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(fail)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(fail)?;
        let receipts = rows
            .into_iter()
            .map(|(namespace, actor, request_id, digest, result)| {
                Ok(MemoryReceipt {
                    namespace,
                    actor,
                    request_id,
                    digest,
                    record: serde_json::from_str(&result).map_err(fail)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let snapshot = MemorySnapshot {
            schema_version: 1,
            watermark: Self::sequence(&db)?,
            records,
            receipts,
        };
        if serde_json::to_vec(&snapshot).map_err(fail)?.len() > 32 * 1024 * 1024 {
            return Err(ServiceError::new(
                ErrorCode::Invalid,
                "Snapshot exceeds 32 MiB; paged migration is required",
            ));
        }
        Ok(snapshot)
    }
    async fn import(&self, snapshot: MemorySnapshot) -> Result<()> {
        validate_snapshot(&snapshot)?;
        let mut db = self.db.lock().map_err(fail)?;
        let tx = db.transaction().map_err(fail)?;
        self.authorize_write(&tx)?;
        tx.execute("DELETE FROM memory_records", []).map_err(fail)?;
        tx.execute("DELETE FROM memory_operations", [])
            .map_err(fail)?;
        for record in &snapshot.records {
            tx.execute(
                "INSERT INTO memory_records VALUES (?,?,?)",
                params![
                    record.namespace,
                    record.id,
                    serde_json::to_string(record).map_err(fail)?
                ],
            )
            .map_err(fail)?;
        }
        for receipt in &snapshot.receipts {
            tx.execute(
                "INSERT INTO memory_operations VALUES (?,?,?,?,?)",
                params![
                    receipt.namespace,
                    receipt.actor,
                    receipt.request_id,
                    receipt.digest,
                    serde_json::to_string(&receipt.record).map_err(fail)?
                ],
            )
            .map_err(fail)?;
        }
        tx.execute(
            "UPDATE memory_meta SET value=? WHERE key='sequence'",
            [snapshot.watermark.to_string()],
        )
        .map_err(fail)?;
        tx.commit().map_err(fail)?;
        Ok(())
    }
}
pub fn validate_snapshot(snapshot: &MemorySnapshot) -> Result<()> {
    if snapshot.schema_version != 1
        || snapshot.records.len() > 100000
        || serde_json::to_vec(snapshot).map_err(fail)?.len() > 32 * 1024 * 1024
    {
        return Err(ServiceError::new(
            ErrorCode::Invalid,
            "Invalid snapshot version or size",
        ));
    }
    let mut ids = std::collections::BTreeSet::new();
    for record in &snapshot.records {
        validate_record(record)?;
        if record.revision > snapshot.watermark || !ids.insert((&record.namespace, &record.id)) {
            return Err(ServiceError::new(
                ErrorCode::Invalid,
                "Snapshot revisions or IDs are invalid",
            ));
        }
    }
    let mut ops = std::collections::BTreeSet::new();
    for r in &snapshot.receipts {
        validate_record(&r.record)?;
        if r.record.revision > snapshot.watermark
            || r.namespace != r.record.namespace
            || r.actor != r.record.owner
            || !bounded(&r.request_id, 128)
            || r.digest.len() != 64
            || !r.digest.bytes().all(|b| b.is_ascii_hexdigit())
            || !ops.insert((&r.namespace, &r.actor, &r.request_id))
        {
            return Err(ServiceError::new(
                ErrorCode::Invalid,
                "Snapshot receipt is invalid",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod local_tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;

    fn access(actor: &str, namespace: &str) -> MemoryAccess {
        MemoryAccess { actor: actor.into(), namespace: namespace.into() }
    }

    #[tokio::test]
    async fn local_adapter_preserves_scopes_receipts_revisions_and_forget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.sqlite");
        let memory = SqliteMemory::open_local(&path).unwrap();
        let owner = access("owner", "workspace:one");
        let request = PutMemory { access: owner.clone(), request_id: "save".into(), id: "note".into(),
            kind: "note".into(), body: "Private cedar preference".into(), metadata: Default::default(),
            acl: ["reader".into()].into(), expected_revision: Some(0) };
        let saved = memory.call(Some(1), MemoryCall::Put { request: request.clone() }).await.unwrap();
        let repeated = memory.call(Some(1), MemoryCall::Put { request: request.clone() }).await.unwrap();
        assert_eq!(saved.value, repeated.value);
        let mut changed = request.clone();
        changed.body = "Conflicting receipt".into();
        assert!(memory.put(changed).await.is_err());
        assert!(memory.call(Some(2), MemoryCall::Get { access: owner.clone(), id: "note".into() }).await.is_err());
        assert!(memory.call(None, MemoryCall::Snapshot).await.is_err());
        assert!(memory.get(&access("reader", "workspace:one"), "note").await.unwrap().is_some());
        assert!(memory.get(&access("stranger", "workspace:one"), "note").await.unwrap().is_none());
        for scope in ["workspace:two", "mailbox:one"] {
            assert!(memory.search(&access("owner", scope), "cedar", 10).await.unwrap().is_empty());
        }
        let delete = |actor: &str, revision| DeleteMemory { access: access(actor, "workspace:one"),
            request_id: "forget".into(), id: "note".into(), expected_revision: Some(revision) };
        let revision = saved.value["revision"].as_u64().unwrap();
        assert!(memory.delete(delete("reader", revision)).await.is_err());
        assert!(memory.delete(delete("owner", revision + 1)).await.is_err());
        memory.call(Some(1), MemoryCall::Delete { request: delete("owner", revision) }).await.unwrap();
        assert!(memory.get(&owner, "note").await.unwrap().is_none());
        assert!(!memory.put(request).await.unwrap().body.contains("cedar"));
        drop(memory);
        let memory = SqliteMemory::open_local(&path).unwrap();
        assert!(memory.search(&owner, "cedar", 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn local_restart_adopts_active_authority_and_never_revives_retired_storage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local.sqlite");
        let old = SqliteMemory::open(&path).unwrap();
        let fence = old.claim_fence("old-registry", 0, "claim").await.unwrap();
        drop(old);
        let memory = SqliteMemory::open_local(&path).unwrap();
        assert_eq!(memory.fence.as_ref(), Some(&fence));
        memory.put(PutMemory { access: access("owner", "workspace:one"), request_id: "save".into(),
            id: "note".into(), kind: "note".into(), body: "Retained local authority".into(),
            metadata: Default::default(), acl: Default::default(), expected_revision: Some(0),
        }).await.unwrap();
        memory.retire_fence(&fence).await.unwrap();
        assert!(memory.call(Some(1), MemoryCall::Delete { request: DeleteMemory {
            access: access("owner", "workspace:one"), request_id: "forget".into(),
            id: "note".into(), expected_revision: None,
        } }).await.is_err());
        drop(memory);
        assert!(SqliteMemory::open_local(&path).is_err());
    }

    #[test]
    fn legacy_cleanup_removes_only_known_indexes_without_following_links() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("local.sqlite");
        let vectors = dir.path().join("local.sqlite.zvec");
        let scratch = dir.path().join("local.sqlite.zvec-scratch");
        for path in [&vectors, &scratch] {
            std::fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        }
        let old = vectors.join(format!("{}-{}", "a".repeat(32), "b".repeat(64)));
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("vectors"), "private derivative").unwrap();
        std::fs::create_dir(scratch.join("recall-interrupted")).unwrap();
        let unrelated = vectors.join("unrelated");
        std::fs::create_dir(&unrelated).unwrap();
        let external = tempfile::tempdir().unwrap();
        let link = vectors.join(format!("{}-{}", "c".repeat(32), "d".repeat(64)));
        std::os::unix::fs::symlink(external.path(), &link).unwrap();
        drop(SqliteMemory::open(&database).unwrap());
        assert!(!old.exists());
        assert!(!scratch.exists());
        assert!(unrelated.exists() && link.exists() && external.path().exists());
        std::fs::remove_file(link).unwrap();
        std::fs::remove_dir_all(&vectors).unwrap();
        std::os::unix::fs::symlink(external.path(), &vectors).unwrap();
        assert!(SqliteMemory::open(&database).is_err());
        assert!(external.path().exists());
    }
}

#[cfg(all(test, feature = "zvec"))]
mod recall_tests {
    use super::*;
    use axum::{routing::post, Json, Router};
    use serde_json::{json, Value};
    use std::sync::Arc;
    use tokio::sync::Notify;

    async fn put(memory: &SqliteMemory, access: &MemoryAccess, id: &str, body: &str) {
        memory.put(PutMemory {
            request_id: format!("put-{id}"), access: access.clone(), id: id.into(), kind: "note".into(),
            body: body.into(), metadata: Default::default(), acl: Default::default(), expected_revision: None,
        }).await.unwrap();
    }

    async fn recall(memory: &SqliteMemory, access: &MemoryAccess, endpoint: reqwest::Url) -> Vec<MemoryRecord> {
        let records = SqliteMemory::rows(&memory.db.lock().unwrap(), access).unwrap();
        let model = crate::memory::semantic::MemoryRecall::fixture(endpoint, "clothing for gala").await.unwrap();
        memory.semantic_search(access, &records, 5, model).await.unwrap()
    }

    #[tokio::test]
    async fn durable_vectors_reopen_and_forget_racing_embeddings_without_cross_scope_reads() {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let blocked = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let endpoint = reqwest::Url::parse(&format!("http://{}/embeddings", listener.local_addr().unwrap())).unwrap();
        let app = Router::new().route("/embeddings", post({
            let (seen, blocked, release) = (seen.clone(), blocked.clone(), release.clone());
            move |Json(payload): Json<Value>| {
                let (seen, blocked, release) = (seen.clone(), blocked.clone(), release.clone());
                async move {
                    let inputs: Vec<String> = serde_json::from_value(payload["input"].clone()).unwrap();
                    seen.lock().unwrap().extend(inputs.iter().cloned());
                    if inputs.iter().any(|text| text.ends_with("Racing red jacket")) {
                        blocked.notify_one();
                        release.notified().await;
                    }
                    let data: Vec<_> = inputs.iter().enumerate().map(|(index, text)| {
                        let embedding = if text.contains("Amber overcoat") || text.ends_with("Racing red jacket") ||
                            text.starts_with("search_query:") {
                            [1.0, 0.0]
                        } else {
                            [0.0, 1.0]
                        };
                        json!({"index":index,"embedding":embedding})
                    }).collect();
                    Json(json!({"data":data}))
                }
            }
        }));
        let model = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let store = tempfile::tempdir().unwrap();
        let path = store.path().join("memory.sqlite");
        let owner = MemoryAccess {namespace:"owner-work".into(), actor:"owner".into()};
        let other = MemoryAccess {namespace:"owner-work".into(), actor:"other".into()};
        let unrelated = MemoryAccess {namespace:"other-work".into(), actor:"owner".into()};
        let memory = SqliteMemory::open(&path).unwrap();
        put(&memory, &owner, "jacket", "Amber overcoat").await;
        put(&memory, &other, "private", "Other actor secret text").await;
        put(&memory, &unrelated, "jacket", "Other namespace secret text").await;
        assert_eq!(recall(&memory, &owner, endpoint.clone()).await[0].id, "jacket");
        assert_eq!(*seen.lock().unwrap(), ["search_query: clothing for gala", "search_document: Amber overcoat"]);
        drop(memory);

        let memory = SqliteMemory::open(&path).unwrap();
        seen.lock().unwrap().clear();
        assert_eq!(recall(&memory, &owner, endpoint.clone()).await[0].id, "jacket");
        assert_eq!(*seen.lock().unwrap(), ["search_query: clothing for gala"]);
        let count = || memory.db.lock().unwrap().query_row("SELECT count(*) FROM memory_embeddings",
            [], |row| row.get::<_, u32>(0)).unwrap();
        assert_eq!(count(), 1);
        let current = memory.get(&owner, "jacket").await.unwrap().unwrap();
        memory.put(PutMemory {
            request_id:"revise-jacket".into(), access:owner.clone(), id:current.id, kind:current.kind,
            body:"Amber overcoat, revised".into(), metadata:current.metadata, acl:current.acl,
            expected_revision:Some(current.revision),
        }).await.unwrap();
        assert_eq!(count(), 0);
        seen.lock().unwrap().clear();
        assert_eq!(recall(&memory, &owner, endpoint.clone()).await[0].body, "Amber overcoat, revised");
        assert_eq!(*seen.lock().unwrap(), ["search_query: clothing for gala", "search_document: Amber overcoat, revised"]);
        assert_eq!(count(), 1);
        let forget = |id: &str| DeleteMemory {request_id:format!("forget-{id}"), access:owner.clone(),
            id:id.into(), expected_revision:None};
        memory.delete(forget("jacket")).await.unwrap();
        assert_eq!(count(), 0);

        put(&memory, &owner, "late", "Racing red jacket").await;
        let in_flight = {
            let (memory, owner) = (memory.clone(), owner.clone());
            tokio::spawn(async move { recall(&memory, &owner, endpoint).await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(3), blocked.notified()).await.unwrap();
        memory.delete(forget("late")).await.unwrap();
        release.notify_one();
        assert!(in_flight.await.unwrap().is_empty());
        assert_eq!(count(), 0);
        model.abort();
    }

    #[tokio::test]
    async fn an_exact_memory_id_beats_a_literal_body_decoy() {
        let dir = tempfile::tempdir().unwrap();
        let memory = SqliteMemory::open(&dir.path().join("memory.sqlite")).unwrap();
        let owner = MemoryAccess {namespace:"owner-work".into(), actor:"owner".into()};
        put(&memory, &owner, "z-pin", "The saved item").await;
        put(&memory, &owner, "a-decoy", "Related to z-pin").await;
        let found = memory.search(&owner, "z-pin", 1).await.unwrap();
        assert_eq!(found[0].id, "z-pin");
    }

    #[tokio::test]
    async fn old_semantic_match_beats_newer_matches_beyond_the_first_batch() {
        let batches = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let endpoint = reqwest::Url::parse(&format!("http://{}/embeddings", listener.local_addr().unwrap())).unwrap();
        let app = Router::new().route("/embeddings", post({
            let batches = batches.clone();
            move |Json(payload): Json<Value>| {
                let batches = batches.clone();
                async move {
                    let texts: Vec<String> = serde_json::from_value(payload["input"].clone()).unwrap();
                    let results: Vec<_> = texts.iter().enumerate().map(|(index, text)| {
                        let embedding = if text.starts_with("search_query:") || text.ends_with("Cedar trenchcoat") ||
                            text.ends_with("Other actor text") {
                            [1.0, 0.0]
                        } else if text.ends_with("Silk cloak") {
                            [0.8, 0.6]
                        } else {
                            [0.0, 1.0]
                        };
                        json!({"index":index,"embedding":embedding})
                    }).collect();
                    batches.lock().unwrap().push(texts);
                    Json(json!({"data":results}))
                }
            }
        }));
        let model = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let store = tempfile::tempdir().unwrap();
        let path = store.path().join("memory.sqlite");
        let owner = MemoryAccess {namespace:"owner-work".into(), actor:"owner".into()};
        let other = MemoryAccess {namespace:"owner-work".into(), actor:"different-owner".into()};
        let memory = SqliteMemory::open(&path).unwrap();
        put(&memory, &owner, "old-match", "Cedar trenchcoat").await;
        let distractors = crate::memory::semantic::MAX_CANDIDATES + 4;
        for index in 0..distractors {
            put(&memory, &owner, &format!("recent-{index}"), "Garden stippling").await;
        }
        put(&memory, &other, "other-secret", "Other actor text").await;
        put(&memory, &owner, "new-match", "Silk cloak").await;

        let found = recall(&memory, &owner, endpoint.clone()).await;
        assert_eq!(found.iter().map(|record| record.id.as_str()).collect::<Vec<_>>(), ["old-match", "new-match"]);
        {
            let first = batches.lock().unwrap();
            assert!(first.iter().all(|batch| batch.len() <= 16));
            assert_eq!(first.iter().flatten().count(), distractors + 3);
            assert!(first.iter().flatten().all(|text| !text.contains("Other actor text")));
            assert_eq!(first.last().unwrap().last().unwrap(), "search_document: Cedar trenchcoat");
        }
        assert_eq!(recall(&memory, &other, endpoint.clone()).await[0].id, "other-secret");
        drop(memory);

        let memory = SqliteMemory::open(&path).unwrap();
        batches.lock().unwrap().clear();
        assert_eq!(recall(&memory, &owner, endpoint).await, found);
        assert_eq!(*batches.lock().unwrap(), [vec!["search_query: clothing for gala".to_owned()]]);
        model.abort();
    }
}
