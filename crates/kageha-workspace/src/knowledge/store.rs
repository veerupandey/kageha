//! Component-owned shared knowledge storage. SQLite owns truth; derived indexes accelerate discovery.
use crate::knowledge::{scope::{valid_id, Binding, Scope}, sync::SourceBinding, Chunk, Document, Hit};
use kageha_core::contracts::execution::Control;
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior::Immediate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub const SCHEMA_VERSION: u64 = 2;
pub const MAX_HISTORY_REVISIONS: usize = 20;
pub const MAX_KB_SOURCES: u64 = 2048;
pub const MAX_KB_BYTES: u64 = 256 * 1024 * 1024;
const MAX_INDEX_ATTEMPTS: i64 = 5;
const RRF_K: f64 = 60.0;
const MIN_SEMANTIC_SIMILARITY: f64 = 0.25;

fn sql(e: impl std::fmt::Display) -> io::Error { io::Error::other(e.to_string()) }
fn invalid(s: &str) -> io::Error { io::Error::new(io::ErrorKind::InvalidInput, s) }
fn missing() -> io::Error { io::Error::new(io::ErrorKind::NotFound, "Knowledge base or source is unavailable") }
fn conflict() -> io::Error { io::Error::new(io::ErrorKind::AlreadyExists, "Knowledge identity or revision changed") }
fn now_secs() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0) }
fn hash(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
fn filename(name: &str) -> bool { !name.is_empty() && name.len() <= 240 && !matches!(name, "." | "..") && !name.chars().any(|c| c == '/' || c == '\\' || c.is_control()) }
pub fn text_source(name: &str) -> bool { crate::documents::is_editable_text(name) }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Base { pub id: String, pub generation: u64, pub revision: u64, pub chunking: String }
#[derive(Clone, Debug)]
pub struct Source { pub name: String, pub sha256: String, pub bytes: Vec<u8>, pub revision: u64, pub mime: String }
#[derive(Clone, Debug, Serialize)]
pub struct SourceMetadata {
    pub filename: String, pub sha256: String, pub bytes: u64, pub revision: u64, pub chunks: usize,
    #[serde(skip_serializing_if = "Option::is_none")] pub mime: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub extractor_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub index_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub extraction_error: Option<String>,
}
#[derive(Clone, Copy, Debug)]
pub struct WriteFence { pub generation: u64, pub expected_revision: Option<u64> }
#[derive(Clone, Debug)]
pub struct PreparedSource {
    pub sha256: String, pub mime: String, pub extractor_version: String,
    pub index_status: String, pub extraction_error: Option<String>, pub chunks: Vec<Chunk>,
}
#[derive(Clone, Debug, Serialize)]
pub struct ScopedBaseListing { pub id: String, pub generation: u64, pub sources: Vec<String> }
#[derive(Clone, Debug)]
pub struct IndexJob {
    pub id: i64, pub workspace: String, pub kb: String, pub generation: u64,
    pub name: String, pub revision: u64, pub source_hash: String, pub kind: String, pub profile: String,
}
#[derive(Clone, Debug)]
pub struct SearchResult { pub hits: Vec<Hit>, pub retrieval_mode: String }

fn validate_chunks(chunks: &[Chunk]) -> io::Result<Vec<u8>> {
    if chunks.len() > 512 { return Err(invalid("Too many extracted chunks")); }
    let mut ids = BTreeSet::new();
    for c in chunks {
        if c.id.is_empty() || c.id.len() > 256 || c.id.chars().any(char::is_control) || !ids.insert(&c.id)
            || c.text.len() > 256 * 1024 || c.heading.len() > 4096 || c.parent_id.as_ref().is_some_and(|s| s.len() > 4096)
        { return Err(invalid("Invalid extracted knowledge chunk")); }
    }
    let bytes = serde_json::to_vec(chunks)?;
    if bytes.len() > 16 * 1024 * 1024 { return Err(invalid("Extracted index exceeds limits")); }
    Ok(bytes)
}

fn binding_from_row(r: &Row<'_>) -> rusqlite::Result<SourceBinding> {
    Ok(SourceBinding {
        source_id: r.get(0)?, binding_version: r.get(1)?, workspace: r.get(2)?, kb: r.get(3)?,
        generation: r.get(4)?, name: r.get(5)?, kind: r.get(6)?, locator: r.get(7)?,
        sync_interval_secs: r.get(8)?, etag: r.get(9)?, last_modified: r.get(10)?,
        last_checked: r.get(11)?, last_success: r.get(12)?, next_attempt: r.get(13)?,
        failure_count: r.get(14)?, last_error: r.get(15)?,
    })
}

pub struct Store { db: Connection }

impl Store {
    pub fn open(path: &Path) -> io::Result<Self> {
        let parent = path.parent().ok_or_else(|| invalid("Knowledge store requires a parent directory"))?;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
        let meta = fs::symlink_metadata(parent)?;
        if !meta.is_dir() || meta.file_type().is_symlink() || meta.permissions().mode() & 0o077 != 0 {
            return Err(invalid("Knowledge store directory must be private"));
        }
        let m = OpenOptions::new().create(true).read(true).write(true).mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?.metadata()?;
        if !m.is_file() { return Err(invalid("Knowledge database must be a regular file")); }
        let db = Connection::open(path).map_err(sql)?;
        db.busy_timeout(std::time::Duration::from_secs(5)).map_err(sql)?;
        if matches!(db.query_row("SELECT version FROM knowledge_schema LIMIT 1", [], |r| r.get::<_, u64>(0)), Ok(v) if v == SCHEMA_VERSION) {
            let _ = db.execute_batch("PRAGMA synchronous=NORMAL;PRAGMA temp_store=MEMORY;");
            return Ok(Self { db });
        }
        let mut last_err = None;
        for _ in 0..8 {
            match db.execute_batch("PRAGMA journal_mode=WAL;PRAGMA synchronous=NORMAL;PRAGMA temp_store=MEMORY;BEGIN IMMEDIATE;") {
                Ok(()) => { last_err = None; break; }
                Err(e) => { last_err = Some(e); std::thread::sleep(std::time::Duration::from_millis(25)); }
            }
        }
        if let Some(e) = last_err { return Err(sql(e)); }
        let res = (|| -> io::Result<()> {
            db.execute_batch("CREATE TABLE IF NOT EXISTS knowledge_schema(version INTEGER NOT NULL);").map_err(sql)?;
            let version: Option<u64> = db.query_row("SELECT version FROM knowledge_schema LIMIT 1", [], |r| r.get(0)).optional().map_err(sql)?;
            if version.is_some_and(|v| v == 0 || v > SCHEMA_VERSION) { return Err(invalid("Unsupported knowledge store version")); }
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS bases(workspace TEXT NOT NULL,id TEXT NOT NULL,generation INTEGER NOT NULL,revision INTEGER NOT NULL,chunking TEXT NOT NULL,deleted INTEGER NOT NULL,PRIMARY KEY(workspace,id));
                CREATE TABLE IF NOT EXISTS sources(workspace TEXT NOT NULL,kb TEXT NOT NULL,generation INTEGER NOT NULL,name TEXT NOT NULL,revision INTEGER NOT NULL,hash TEXT NOT NULL,mime TEXT NOT NULL,body BLOB NOT NULL,deleted INTEGER NOT NULL,PRIMARY KEY(workspace,kb,generation,name));
                CREATE TABLE IF NOT EXISTS source_history(workspace TEXT NOT NULL,kb TEXT NOT NULL,generation INTEGER NOT NULL,name TEXT NOT NULL,revision INTEGER NOT NULL,hash TEXT NOT NULL,mime TEXT NOT NULL,body BLOB NOT NULL,deleted INTEGER NOT NULL,PRIMARY KEY(workspace,kb,generation,name,revision));
                CREATE TABLE IF NOT EXISTS source_stats(workspace TEXT NOT NULL,kb TEXT NOT NULL,generation INTEGER NOT NULL,name TEXT NOT NULL,revision INTEGER NOT NULL,chunks INTEGER NOT NULL,PRIMARY KEY(workspace,kb,generation,name,revision));
                CREATE TABLE IF NOT EXISTS extracted_chunks(workspace TEXT NOT NULL,kb TEXT NOT NULL,generation INTEGER NOT NULL,name TEXT NOT NULL,revision INTEGER NOT NULL,hash TEXT NOT NULL,chunks TEXT NOT NULL,PRIMARY KEY(workspace,kb,generation,name,revision));
                CREATE TABLE IF NOT EXISTS source_extraction_meta(workspace TEXT NOT NULL,kb TEXT NOT NULL,generation INTEGER NOT NULL,name TEXT NOT NULL,revision INTEGER NOT NULL,extractor_version TEXT NOT NULL,status TEXT NOT NULL,error TEXT,PRIMARY KEY(workspace,kb,generation,name,revision));
                CREATE TABLE IF NOT EXISTS source_bindings(source_id TEXT PRIMARY KEY,binding_version INTEGER NOT NULL DEFAULT 1,workspace TEXT NOT NULL,kb TEXT NOT NULL,generation INTEGER NOT NULL,name TEXT NOT NULL,kind TEXT NOT NULL,locator TEXT NOT NULL,sync_interval_secs INTEGER,lease_token TEXT,lease_expires_at INTEGER,etag TEXT,last_modified TEXT,last_checked INTEGER,last_success INTEGER,next_attempt INTEGER,failure_count INTEGER NOT NULL DEFAULT 0,last_error TEXT);
                CREATE INDEX IF NOT EXISTS idx_source_bindings_scope ON source_bindings(workspace,kb,generation,name);
                CREATE INDEX IF NOT EXISTS idx_source_bindings_due ON source_bindings(next_attempt) WHERE next_attempt IS NOT NULL;
                CREATE TABLE IF NOT EXISTS chunk_embeddings(workspace TEXT NOT NULL,kb TEXT NOT NULL,generation INTEGER NOT NULL,name TEXT NOT NULL,revision INTEGER NOT NULL,source_hash TEXT NOT NULL,chunk_id TEXT NOT NULL,window_index INTEGER NOT NULL,profile TEXT NOT NULL,vector BLOB NOT NULL,PRIMARY KEY(workspace,kb,generation,name,revision,chunk_id,window_index,profile));
                CREATE INDEX IF NOT EXISTS idx_chunk_embeddings_profile ON chunk_embeddings(workspace,kb,generation,profile);
                CREATE TABLE IF NOT EXISTS index_jobs(id INTEGER PRIMARY KEY AUTOINCREMENT,workspace TEXT NOT NULL,kb TEXT NOT NULL,generation INTEGER NOT NULL,name TEXT NOT NULL,revision INTEGER NOT NULL,source_hash TEXT NOT NULL,kind TEXT NOT NULL,profile TEXT NOT NULL DEFAULT '',status TEXT NOT NULL,lease_token TEXT,lease_expires_at INTEGER,attempts INTEGER NOT NULL DEFAULT 0,last_error TEXT,updated_at INTEGER NOT NULL,UNIQUE(workspace,kb,generation,name,revision,kind,profile));
                CREATE INDEX IF NOT EXISTS idx_index_jobs_pending ON index_jobs(status,updated_at);
                CREATE VIRTUAL TABLE IF NOT EXISTS chunk_fts USING fts5(workspace UNINDEXED,kb UNINDEXED,generation UNINDEXED,name UNINDEXED,revision UNINDEXED,chunk_id UNINDEXED,heading,text,tokenize='unicode61');",
            ).map_err(sql)?;
            match version {
                None => { db.execute("INSERT INTO knowledge_schema(version) VALUES (?)", [SCHEMA_VERSION]).map_err(sql)?; }
                Some(v) if v < SCHEMA_VERSION => { db.execute("UPDATE knowledge_schema SET version=?", [SCHEMA_VERSION]).map_err(sql)?; }
                _ => {}
            }
            Ok(())
        })();
        if let Err(e) = res { let _ = db.execute_batch("ROLLBACK;"); return Err(e); }
        db.execute_batch("COMMIT;").map_err(sql)?;
        Ok(Self { db })
    }

    pub fn create(&mut self, workspace: &str, id: &str, chunking: &str) -> io::Result<Base> {
        if workspace.is_empty() || workspace.len() > 4096 || !valid_id(id) || !matches!(chunking, "fixed" | "hierarchical") {
            return Err(invalid("Invalid shared knowledge base"));
        }
        let tx = self.db.transaction_with_behavior(Immediate).map_err(sql)?;
        let old: Option<(u64, bool)> = tx.query_row("SELECT generation,deleted FROM bases WHERE workspace=? AND id=?", params![workspace, id], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(sql)?;
        if old.is_some_and(|(_, d)| !d) { return Err(conflict()); }
        let generation = old.map(|(g, _)| g + 1).unwrap_or(1);
        tx.execute("INSERT INTO bases(workspace,id,generation,revision,chunking,deleted) VALUES (?,?,?,1,?,0) ON CONFLICT(workspace,id) DO UPDATE SET generation=excluded.generation,revision=1,chunking=excluded.chunking,deleted=0", params![workspace, id, generation, chunking]).map_err(sql)?;
        tx.commit().map_err(sql)?;
        Ok(Base { id: id.into(), generation, revision: 1, chunking: chunking.into() })
    }

    pub fn base(&self, workspace: &str, id: &str) -> io::Result<Base> {
        self.db.query_row("SELECT generation,revision,chunking FROM bases WHERE workspace=? AND id=? AND deleted=0", params![workspace, id], |r| Ok(Base { id: id.into(), generation: r.get(0)?, revision: r.get(1)?, chunking: r.get(2)? })).optional().map_err(sql)?.ok_or_else(missing)
    }

    pub fn binding(&self, workspace: &str, id: &str) -> io::Result<Binding> {
        let b = self.base(workspace, id)?;
        Ok(Binding { id: b.id, generation: b.generation })
    }

    pub fn list(&self, workspace: &str) -> io::Result<Vec<Base>> {
        let mut s = self.db.prepare("SELECT id,generation,revision,chunking FROM bases WHERE workspace=? AND deleted=0 ORDER BY id LIMIT 1025").map_err(sql)?;
        let rows = s.query_map([workspace], |r| Ok(Base { id: r.get(0)?, generation: r.get(1)?, revision: r.get(2)?, chunking: r.get(3)? })).map_err(sql)?.collect::<Result<Vec<_>, _>>().map_err(sql)?;
        if rows.len() > 1024 { return Err(invalid("Too many workspace knowledge bases")); }
        Ok(rows)
    }

    pub fn delete(&mut self, workspace: &str, id: &str) -> io::Result<()> {
        let tx = self.db.transaction_with_behavior(Immediate).map_err(sql)?;
        let gen_id: u64 = tx.query_row("SELECT generation FROM bases WHERE workspace=? AND id=? AND deleted=0", params![workspace, id], |r| r.get(0)).optional().map_err(sql)?.ok_or_else(missing)?;
        if tx.execute("UPDATE bases SET deleted=1,revision=revision+1 WHERE workspace=? AND id=? AND generation=? AND deleted=0", params![workspace, id, gen_id]).map_err(sql)? != 1 { return Err(conflict()); }
        for table in ["chunk_fts", "chunk_embeddings", "index_jobs", "source_bindings"] {
            tx.execute(&format!("DELETE FROM {table} WHERE workspace=? AND kb=? AND generation=?"), params![workspace, id, gen_id]).map_err(sql)?;
        }
        tx.commit().map_err(sql)
    }

    pub fn put(&mut self, workspace: &str, id: &str, name: &str, bytes: &[u8], mime: &str, expected: Option<u64>) -> io::Result<Source> {
        let base = self.base(workspace, id)?;
        let sha256 = hash(bytes);
        let prepared = if text_source(name) {
            let text = std::str::from_utf8(bytes).map_err(|_| invalid("Text knowledge must be UTF-8"))?;
            PreparedSource { sha256, mime: mime.into(), extractor_version: "text-v1".into(), index_status: "indexed".into(), extraction_error: None, chunks: crate::knowledge::chunk_document(&hash(bytes), text, &base.chunking)? }
        } else {
            PreparedSource { sha256, mime: mime.into(), extractor_version: "none".into(), index_status: "unsupported".into(), extraction_error: Some("Unsupported format".into()), chunks: Vec::new() }
        };
        self.put_prepared(workspace, id, name, bytes, &prepared, Some(WriteFence { generation: base.generation, expected_revision: expected }))
    }

    pub fn put_prepared(&mut self, workspace: &str, id: &str, name: &str, bytes: &[u8], prepared: &PreparedSource, fence: Option<WriteFence>) -> io::Result<Source> {
        if !filename(name) || bytes.len() > 16 * 1024 * 1024 || prepared.mime.len() > 256 { return Err(invalid("Invalid or oversized knowledge source")); }
        let actual_hash = hash(bytes);
        if actual_hash != prepared.sha256 { return Err(invalid("Prepared source hash mismatch")); }
        let encoded = (!prepared.chunks.is_empty()).then(|| validate_chunks(&prepared.chunks).and_then(|b| String::from_utf8(b).map_err(sql))).transpose()?;
        let tx = self.db.transaction_with_behavior(Immediate).map_err(sql)?;
        let gen_id: u64 = tx.query_row("SELECT generation FROM bases WHERE workspace=? AND id=? AND deleted=0", params![workspace, id], |r| r.get(0)).optional().map_err(sql)?.ok_or_else(missing)?;
        if fence.is_some_and(|f| f.generation != gen_id) { return Err(conflict()); }
        let old: Option<(u64, String, bool, String)> = tx.query_row("SELECT revision,hash,deleted,mime FROM sources WHERE workspace=? AND kb=? AND generation=? AND name=?", params![workspace, id, gen_id, name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional().map_err(sql)?;
        if fence.and_then(|f| f.expected_revision).is_some_and(|e| e != old.as_ref().map(|v| v.0).unwrap_or(0)) { return Err(conflict()); }
        if let Some((rev, ref oh, false, ref om)) = old {
            if oh == &actual_hash && om == &prepared.mime {
                let ext: Option<(String, String)> = tx.query_row("SELECT extractor_version,status FROM source_extraction_meta WHERE workspace=? AND kb=? AND generation=? AND name=? AND revision=?", params![workspace, id, gen_id, name, rev], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(sql)?;
                let has_chunks: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM extracted_chunks WHERE workspace=? AND kb=? AND generation=? AND name=? AND revision=?)", params![workspace, id, gen_id, name, rev], |r| r.get(0)).map_err(sql)?;
                if ext.as_ref().is_none_or(|(v, s)| v != &prepared.extractor_version || s != &prepared.index_status) || (!prepared.chunks.is_empty() && !has_chunks) {
                    Self::write_derived_tx(&tx, workspace, id, gen_id, name, rev, &actual_hash, prepared, encoded.as_deref())?;
                    tx.execute("UPDATE bases SET revision=revision+1 WHERE workspace=? AND id=?", params![workspace, id]).map_err(sql)?;
                }
                tx.commit().map_err(sql)?;
                return Ok(Source { name: name.into(), sha256: actual_hash, bytes: bytes.to_vec(), revision: rev, mime: prepared.mime.clone() });
            }
        }
        let totals: (u64, u64) = tx.query_row("SELECT count(*),COALESCE(sum(length(body)),0) FROM sources WHERE workspace=? AND kb=? AND generation=? AND deleted=0 AND name!=?", params![workspace, id, gen_id, name], |r| Ok((r.get(0)?, r.get(1)?))).map_err(sql)?;
        if totals.0 >= MAX_KB_SOURCES || totals.1 + bytes.len() as u64 > MAX_KB_BYTES { return Err(invalid("Knowledge base exceeds source or byte limits")); }
        let revision = old.map(|v| v.0 + 1).unwrap_or(1);
        tx.execute("INSERT INTO sources(workspace,kb,generation,name,revision,hash,mime,body,deleted) VALUES (?,?,?,?,?,?,?,?,0) ON CONFLICT(workspace,kb,generation,name) DO UPDATE SET revision=excluded.revision,hash=excluded.hash,mime=excluded.mime,body=excluded.body,deleted=0", params![workspace, id, gen_id, name, revision, actual_hash, prepared.mime, bytes]).map_err(sql)?;
        tx.execute("INSERT INTO source_history(workspace,kb,generation,name,revision,hash,mime,body,deleted) SELECT workspace,kb,generation,name,revision,hash,mime,body,deleted FROM sources WHERE workspace=? AND kb=? AND generation=? AND name=?", params![workspace, id, gen_id, name]).map_err(sql)?;
        Self::write_derived_tx(&tx, workspace, id, gen_id, name, revision, &actual_hash, prepared, encoded.as_deref())?;
        tx.execute("DELETE FROM source_history WHERE workspace=? AND kb=? AND generation=? AND name=? AND revision NOT IN (SELECT revision FROM source_history WHERE workspace=? AND kb=? AND generation=? AND name=? ORDER BY revision DESC LIMIT ?)", params![workspace, id, gen_id, name, workspace, id, gen_id, name, MAX_HISTORY_REVISIONS as i64]).map_err(sql)?;
        for table in ["extracted_chunks", "chunk_embeddings", "index_jobs"] {
            tx.execute(&format!("DELETE FROM {table} WHERE workspace=? AND kb=? AND generation=? AND name=? AND revision<?"), params![workspace, id, gen_id, name, revision]).map_err(sql)?;
        }
        tx.execute("UPDATE bases SET revision=revision+1 WHERE workspace=? AND id=?", params![workspace, id]).map_err(sql)?;
        tx.commit().map_err(sql)?;
        Ok(Source { name: name.into(), sha256: actual_hash, bytes: bytes.to_vec(), revision, mime: prepared.mime.clone() })
    }

    #[allow(clippy::too_many_arguments)]
    fn write_derived_tx(tx: &rusqlite::Transaction<'_>, ws: &str, kb: &str, gen_id: u64, name: &str, rev: u64, sha: &str, p: &PreparedSource, encoded: Option<&str>) -> io::Result<()> {
        tx.execute("INSERT INTO source_stats(workspace,kb,generation,name,revision,chunks) VALUES (?,?,?,?,?,?) ON CONFLICT(workspace,kb,generation,name,revision) DO UPDATE SET chunks=excluded.chunks", params![ws, kb, gen_id, name, rev, p.chunks.len()]).map_err(sql)?;
        tx.execute("INSERT INTO source_extraction_meta(workspace,kb,generation,name,revision,extractor_version,status,error) VALUES (?,?,?,?,?,?,?,?) ON CONFLICT(workspace,kb,generation,name,revision) DO UPDATE SET extractor_version=excluded.extractor_version,status=excluded.status,error=excluded.error", params![ws, kb, gen_id, name, rev, p.extractor_version, p.index_status, p.extraction_error]).map_err(sql)?;
        if let Some(enc) = encoded {
            tx.execute("INSERT INTO extracted_chunks(workspace,kb,generation,name,revision,hash,chunks) VALUES (?,?,?,?,?,?,?) ON CONFLICT(workspace,kb,generation,name,revision) DO UPDATE SET hash=excluded.hash,chunks=excluded.chunks", params![ws, kb, gen_id, name, rev, sha, enc]).map_err(sql)?;
        }
        tx.execute("DELETE FROM chunk_fts WHERE workspace=? AND kb=? AND generation=? AND name=?", params![ws, kb, gen_id, name]).map_err(sql)?;
        for c in &p.chunks {
            tx.execute("INSERT INTO chunk_fts(workspace,kb,generation,name,revision,chunk_id,heading,text) VALUES (?,?,?,?,?,?,?,?)", params![ws, kb, gen_id, name, rev, c.id, c.heading, c.text]).map_err(sql)?;
        }
        if p.index_status == "indexed" && !p.chunks.is_empty() {
            tx.execute("INSERT OR IGNORE INTO index_jobs(workspace,kb,generation,name,revision,source_hash,kind,profile,status,attempts,updated_at) VALUES (?,?,?,?,?,?,'embed','','pending',0,?)", params![ws, kb, gen_id, name, rev, sha, now_secs()]).map_err(sql)?;
        }
        Ok(())
    }

    pub fn source(&self, workspace: &str, id: &str, name: &str) -> io::Result<Source> {
        let base = self.base(workspace, id)?;
        let src = self.db.query_row("SELECT revision,hash,mime,body FROM sources WHERE workspace=? AND kb=? AND generation=? AND name=? AND deleted=0", params![workspace, id, base.generation, name], |r| Ok(Source { name: name.into(), revision: r.get(0)?, sha256: r.get(1)?, mime: r.get(2)?, bytes: r.get(3)? })).optional().map_err(sql)?.ok_or_else(missing)?;
        if src.bytes.len() > 16 * 1024 * 1024 || hash(&src.bytes) != src.sha256 { return Err(invalid("Stored knowledge bytes changed")); }
        Ok(src)
    }

    pub fn metadata(&self, workspace: &str, id: &str) -> io::Result<Vec<SourceMetadata>> {
        let base = self.base(workspace, id)?;
        let mut q = self.db.prepare(
            "SELECT s.name,s.hash,length(s.body),s.revision,t.chunks,s.mime,m.extractor_version,m.status,m.error FROM sources s
             LEFT JOIN source_stats t ON t.workspace=s.workspace AND t.kb=s.kb AND t.generation=s.generation AND t.name=s.name AND t.revision=s.revision
             LEFT JOIN source_extraction_meta m ON m.workspace=s.workspace AND m.kb=s.kb AND m.generation=s.generation AND m.name=s.name AND m.revision=s.revision
             WHERE s.workspace=? AND s.kb=? AND s.generation=? AND s.deleted=0 ORDER BY s.name LIMIT 2049",
        ).map_err(sql)?;
        let rows = q.query_map(params![workspace, id, base.generation], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, u64>(2)?, r.get::<_, u64>(3)?, r.get::<_, Option<usize>>(4)?, r.get::<_, String>(5)?, r.get::<_, Option<String>>(6)?, r.get::<_, Option<String>>(7)?, r.get::<_, Option<String>>(8)?))
        }).map_err(sql)?.collect::<Result<Vec<_>, _>>().map_err(sql)?;
        if rows.len() > MAX_KB_SOURCES as usize { return Err(invalid("Too many knowledge sources")); }
        rows.into_iter().map(|(name, sha256, bytes, revision, count, mime, extractor_version, index_status, extraction_error)| {
            if bytes > 16 * 1024 * 1024 || revision == 0 { return Err(invalid("Stored source metadata exceeds limits")); }
            let chunks = match count {
                Some(n) if n <= 512 => n,
                Some(_) => return Err(invalid("Stored chunk metadata exceeds limits")),
                None if text_source(&name) => {
                    let s = self.source(workspace, id, &name)?;
                    crate::knowledge::chunk_document(&s.sha256, std::str::from_utf8(&s.bytes).map_err(sql)?, &base.chunking)?.len()
                }
                None => 0,
            };
            Ok(SourceMetadata { filename: name, sha256, bytes, revision, chunks, mime: Some(mime), extractor_version, index_status, extraction_error })
        }).collect()
    }

    pub fn names(&self, workspace: &str, id: &str) -> io::Result<Vec<String>> {
        let base = self.base(workspace, id)?;
        let mut q = self.db.prepare("SELECT name FROM sources WHERE workspace=? AND kb=? AND generation=? AND deleted=0 ORDER BY name LIMIT 2049").map_err(sql)?;
        let rows = q.query_map(params![workspace, id, base.generation], |r| r.get(0)).map_err(sql)?.collect::<Result<Vec<_>, _>>().map_err(sql)?;
        if rows.len() > MAX_KB_SOURCES as usize { return Err(invalid("Too many knowledge sources")); }
        Ok(rows)
    }

    pub fn remove(&mut self, workspace: &str, id: &str, name: &str) -> io::Result<()> {
        let tx = self.db.transaction_with_behavior(Immediate).map_err(sql)?;
        let gen_id: u64 = tx.query_row("SELECT generation FROM bases WHERE workspace=? AND id=? AND deleted=0", params![workspace, id], |r| r.get(0)).optional().map_err(sql)?.ok_or_else(missing)?;
        if tx.execute("UPDATE sources SET deleted=1,revision=revision+1 WHERE workspace=? AND kb=? AND generation=? AND name=? AND deleted=0", params![workspace, id, gen_id, name]).map_err(sql)? != 1 { return Err(missing()); }
        tx.execute("INSERT INTO source_history(workspace,kb,generation,name,revision,hash,mime,body,deleted) SELECT workspace,kb,generation,name,revision,hash,mime,body,deleted FROM sources WHERE workspace=? AND kb=? AND generation=? AND name=?", params![workspace, id, gen_id, name]).map_err(sql)?;
        for table in ["chunk_fts", "chunk_embeddings", "index_jobs"] {
            tx.execute(&format!("DELETE FROM {table} WHERE workspace=? AND kb=? AND generation=? AND name=?"), params![workspace, id, gen_id, name]).map_err(sql)?;
        }
        tx.execute("UPDATE bases SET revision=revision+1 WHERE workspace=? AND id=?", params![workspace, id]).map_err(sql)?;
        tx.commit().map_err(sql)
    }

    pub fn scoped_list(&self, scope: &Scope) -> io::Result<Vec<ScopedBaseListing>> {
        scope.validate()?;
        let tx = self.db.unchecked_transaction().map_err(sql)?;
        let mut rows = Vec::with_capacity(scope.shared.len());
        for b in &scope.shared {
            let base = self.base(&scope.workspace, &b.id)?;
            if base.generation != b.generation { return Err(conflict()); }
            rows.push(ScopedBaseListing { id: base.id.clone(), generation: base.generation, sources: self.names(&scope.workspace, &base.id)? });
        }
        tx.commit().map_err(sql)?;
        Ok(rows)
    }

    pub fn scoped_source(&self, scope: &Scope, id: &str, name: &str) -> io::Result<Source> {
        Ok(self.scoped_content(scope, id, name)?.0)
    }

    pub fn scoped_content(&self, scope: &Scope, id: &str, name: &str) -> io::Result<(Source, Vec<Chunk>)> {
        scope.validate()?;
        let b = scope.shared.iter().find(|b| b.id == id).ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "Knowledge base is outside this run's scope"))?;
        let tx = self.db.unchecked_transaction().map_err(sql)?;
        if self.base(&scope.workspace, id)?.generation != b.generation { return Err(conflict()); }
        let src = self.source(&scope.workspace, id, name)?;
        let chunks = self.source_chunks(&scope.workspace, id, &src)?;
        tx.commit().map_err(sql)?;
        Ok((src, chunks))
    }

    pub fn documents(&self, scope: &Scope, control: &Control<'_>) -> io::Result<Vec<Document>> {
        scope.validate()?;
        let tx = self.db.unchecked_transaction().map_err(sql)?;
        let (mut result, mut bytes) = (Vec::new(), 0usize);
        for b in &scope.shared {
            control.check()?;
            if self.base(&scope.workspace, &b.id)?.generation != b.generation { return Err(conflict()); }
            for name in self.names(&scope.workspace, &b.id)? {
                control.check()?;
                let src = self.source(&scope.workspace, &b.id, &name)?;
                bytes = bytes.saturating_add(src.bytes.len());
                if bytes > 64 * 1024 * 1024 || result.len() >= 2048 { return Err(invalid("Attached knowledge exceeds retrieval limits")); }
                let chunks = self.source_chunks(&scope.workspace, &b.id, &src)?;
                result.push(Document { id: format!("shared/{}/{}/{}", b.id, b.generation, name), owner: scope.agent.clone(), source: format!("knowledge-bases/{}/sources/{}", b.id, name), sha256: src.sha256, chunks, tombstone: false });
            }
        }
        control.check()?;
        tx.commit().map_err(sql)?;
        Ok(result)
    }

    pub fn source_chunks(&self, workspace: &str, id: &str, source: &Source) -> io::Result<Vec<Chunk>> {
        let base = self.base(workspace, id)?;
        if let Some((h, idx)) = self.db.query_row("SELECT hash,chunks FROM extracted_chunks WHERE workspace=? AND kb=? AND generation=? AND name=? AND revision=?", params![workspace, id, base.generation, source.name, source.revision], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional().map_err(sql)? {
            if h != source.sha256 || idx.len() > 16 * 1024 * 1024 { return Err(invalid("Extracted source identity changed")); }
            let chunks: Vec<Chunk> = serde_json::from_str(&idx)?;
            validate_chunks(&chunks)?;
            return Ok(chunks);
        }
        if text_source(&source.name) {
            crate::knowledge::chunk_document(&source.sha256, std::str::from_utf8(&source.bytes).map_err(sql)?, &base.chunking)
        } else { Ok(vec![]) }
    }

    pub fn recover_stale_index_jobs(&mut self, now: i64) -> io::Result<usize> {
        self.db.execute("UPDATE index_jobs SET status='pending',lease_token=NULL,lease_expires_at=NULL,updated_at=? WHERE status='running' AND (lease_expires_at IS NULL OR lease_expires_at<=?) AND attempts<?", params![now, now, MAX_INDEX_ATTEMPTS]).map_err(sql)
    }

    pub fn enqueue_profile_backfill(&mut self, workspace: &str, profile: &str, now: i64) -> io::Result<usize> {
        let tx = self.db.transaction_with_behavior(Immediate).map_err(sql)?;
        let n = tx.execute(
            "INSERT OR IGNORE INTO index_jobs(workspace,kb,generation,name,revision,source_hash,kind,profile,status,attempts,updated_at)
             SELECT s.workspace,s.kb,s.generation,s.name,s.revision,s.hash,'embed',?,'pending',0,? FROM sources s
             JOIN bases b ON b.workspace=s.workspace AND b.id=s.kb AND b.generation=s.generation AND b.deleted=0
             JOIN extracted_chunks ec ON ec.workspace=s.workspace AND ec.kb=s.kb AND ec.generation=s.generation AND ec.name=s.name AND ec.revision=s.revision
             WHERE s.workspace=? AND s.deleted=0 AND NOT EXISTS(SELECT 1 FROM chunk_embeddings ce WHERE ce.workspace=s.workspace AND ce.kb=s.kb AND ce.generation=s.generation AND ce.name=s.name AND ce.revision=s.revision AND ce.profile=?) LIMIT 64",
            params![profile, now, workspace, profile],
        ).map_err(sql)?;
        tx.commit().map_err(sql)?;
        Ok(n)
    }

    pub fn claim_next_index_job(&mut self, now: i64, lease_secs: i64, lease: &str) -> io::Result<Option<IndexJob>> {
        let tx = self.db.transaction_with_behavior(Immediate).map_err(sql)?;
        let job = tx.query_row("SELECT id,workspace,kb,generation,name,revision,source_hash,kind,profile FROM index_jobs WHERE status='pending' AND attempts<? ORDER BY id ASC LIMIT 1", [MAX_INDEX_ATTEMPTS], |r| Ok(IndexJob { id: r.get(0)?, workspace: r.get(1)?, kb: r.get(2)?, generation: r.get(3)?, name: r.get(4)?, revision: r.get(5)?, source_hash: r.get(6)?, kind: r.get(7)?, profile: r.get(8)? })).optional().map_err(sql)?;
        if let Some(ref j) = job {
            tx.execute("UPDATE index_jobs SET status='running',lease_token=?,lease_expires_at=?,attempts=attempts+1,updated_at=? WHERE id=? AND status='pending'", params![lease, now.saturating_add(lease_secs), now, j.id]).map_err(sql)?;
        }
        tx.commit().map_err(sql)?;
        Ok(job)
    }

    pub fn commit_chunk_embeddings(&mut self, job: &IndexJob, lease: &str, profile: &str, vectors: &[(String, usize, Vec<f32>)], now: i64) -> io::Result<bool> {
        let tx = self.db.transaction_with_behavior(Immediate).map_err(sql)?;
        let ok: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM index_jobs WHERE id=? AND status='running' AND lease_token=?)", params![job.id, lease], |r| r.get(0)).map_err(sql)?;
        if !ok { tx.commit().map_err(sql)?; return Ok(false); }
        let live: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sources s JOIN bases b ON b.workspace=s.workspace AND b.id=s.kb AND b.generation=s.generation AND b.deleted=0 WHERE s.workspace=? AND s.kb=? AND s.generation=? AND s.name=? AND s.revision=? AND s.hash=? AND s.deleted=0)", params![job.workspace, job.kb, job.generation, job.name, job.revision, job.source_hash], |r| r.get(0)).map_err(sql)?;
        if !live { tx.execute("DELETE FROM index_jobs WHERE id=?", [job.id]).map_err(sql)?; tx.commit().map_err(sql)?; return Ok(false); }
        tx.execute("DELETE FROM chunk_embeddings WHERE workspace=? AND kb=? AND generation=? AND name=? AND revision=? AND profile=?", params![job.workspace, job.kb, job.generation, job.name, job.revision, profile]).map_err(sql)?;
        for (cid, widx, vec) in vectors {
            tx.execute("INSERT OR REPLACE INTO chunk_embeddings(workspace,kb,generation,name,revision,source_hash,chunk_id,window_index,profile,vector) VALUES (?,?,?,?,?,?,?,?,?,?)", params![job.workspace, job.kb, job.generation, job.name, job.revision, job.source_hash, cid, *widx as i64, profile, crate::embedder::encode_vector(vec)]).map_err(sql)?;
        }
        tx.execute("UPDATE index_jobs SET status='done',lease_token=NULL,lease_expires_at=NULL,profile=?,last_error=NULL,updated_at=? WHERE id=?", params![profile, now, job.id]).map_err(sql)?;
        tx.commit().map_err(sql)?;
        Ok(true)
    }

    pub fn fail_index_job(&mut self, id: i64, lease: &str, err: &str, now: i64) -> io::Result<()> {
        let tx = self.db.transaction_with_behavior(Immediate).map_err(sql)?;
        if let Some(a) = tx.query_row("SELECT attempts FROM index_jobs WHERE id=? AND lease_token=?", params![id, lease], |r| r.get::<_, i64>(0)).optional().map_err(sql)? {
            let st = if a >= MAX_INDEX_ATTEMPTS { "failed" } else { "pending" };
            tx.execute("UPDATE index_jobs SET status=?,lease_token=NULL,lease_expires_at=NULL,last_error=?,updated_at=? WHERE id=?", params![st, err.chars().take(500).collect::<String>(), now, id]).map_err(sql)?;
        }
        tx.commit().map_err(sql)
    }

    pub fn process_one_embed_job(&mut self, embedder: &crate::embedder::EmbeddingConfig, lease: &str) -> io::Result<bool> {
        let now = now_secs();
        let Some(job) = self.claim_next_index_job(now, 120, lease)? else { return Ok(false); };
        if job.kind != "embed" { self.fail_index_job(job.id, lease, "Unsupported job kind", now)?; return Ok(true); }
        let profile = embedder.profile_fingerprint();
        let Ok(chunks) = self.source(&job.workspace, &job.kb, &job.name).and_then(|s| {
            if s.revision != job.revision || s.sha256 != job.source_hash { return Err(conflict()); }
            self.source_chunks(&job.workspace, &job.kb, &s)
        }) else {
            let _ = self.commit_chunk_embeddings(&job, lease, &profile, &[], now);
            return Ok(true);
        };
        let (mut meta, mut texts) = (Vec::new(), Vec::new());
        for c in &chunks {
            for (wi, t) in embedder.slice_windows(&c.text).into_iter().enumerate() { meta.push((c.id.clone(), wi)); texts.push(t); }
        }
        match embedder.embed_sync(&texts, false) {
            Ok(vecs) if vecs.len() == meta.len() => {
                let paired: Vec<_> = meta.into_iter().zip(vecs).map(|((c, w), v)| (c, w, v)).collect();
                self.commit_chunk_embeddings(&job, lease, &profile, &paired, now_secs())?;
            }
            Ok(_) => self.fail_index_job(job.id, lease, "Embedding count mismatch", now)?,
            Err(e) => self.fail_index_job(job.id, lease, &e.to_string(), now)?,
        }
        Ok(true)
    }

    pub fn search_hybrid(&self, scope: &Scope, query: &str, limit: usize, mode: &str, embedder: Option<&crate::embedder::EmbeddingConfig>, control: &Control<'_>) -> io::Result<SearchResult> {
        scope.validate()?;
        control.check()?;
        if !matches!(mode, "auto" | "lexical" | "hybrid") { return Err(invalid("Unsupported search_mode")); }
        if limit == 0 || limit > 20 || query.trim().is_empty() || query.len() > 4096 { return Err(invalid("Invalid search query or limit")); }
        if scope.shared.is_empty() { return Ok(SearchResult { hits: vec![], retrieval_mode: "lexical".into() }); }

        type Key = (String, u64, String, u64, String);
        let mut live: HashMap<(String, u64, String), (u64, String)> = HashMap::new();
        {
            let tx = self.db.unchecked_transaction().map_err(sql)?;
            for b in &scope.shared {
                control.check()?;
                if self.base(&scope.workspace, &b.id)?.generation != b.generation { return Err(conflict()); }
                let mut st = tx.prepare("SELECT name,revision,hash FROM sources WHERE workspace=? AND kb=? AND generation=? AND deleted=0").map_err(sql)?;
                for row in st.query_map(params![scope.workspace, b.id, b.generation], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?, r.get::<_, String>(2)?))).map_err(sql)? {
                    let (n, rev, h) = row.map_err(sql)?;
                    live.insert((b.id.clone(), b.generation, n), (rev, h));
                }
            }
            tx.commit().map_err(sql)?;
        }

        // Lexical via FTS5 (fallback to in-memory BM25 for legacy v1 rows lacking chunk_fts).
        let mut lex: Vec<(Key, f64)> = Vec::new();
        let terms: Vec<String> = query.split(|c: char| !c.is_alphanumeric()).filter(|s| s.len() > 1).map(str::to_lowercase).collect();
        if !terms.is_empty() {
            let fq = terms.iter().take(32).map(|t| format!("\"{}\"", t.replace('"', ""))).collect::<Vec<_>>().join(" OR ");
            for b in &scope.shared {
                control.check()?;
                let mut st = self.db.prepare("SELECT name,revision,chunk_id,bm25(chunk_fts) FROM chunk_fts WHERE workspace=? AND kb=? AND generation=? AND chunk_fts MATCH ? ORDER BY bm25(chunk_fts) ASC LIMIT ?").map_err(sql)?;
                if let Ok(rows) = st.query_map(params![scope.workspace, b.id, b.generation, fq, (limit * 4) as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?, r.get::<_, String>(2)?, r.get::<_, f64>(3)?))) {
                    for (n, rev, cid, rk) in rows.flatten() {
                        if live.get(&(b.id.clone(), b.generation, n.clone())).is_some_and(|(lr, _)| *lr == rev) {
                            lex.push(((b.id.clone(), b.generation, n, rev, cid), -rk));
                        }
                    }
                };
            }
            lex.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        }
        if lex.is_empty() {
            if let Ok(docs) = self.documents(scope, control) {
                if let Ok(hits) = crate::knowledge::Retriever::search(&crate::knowledge::Lexical, &scope.agent, &docs, query, (limit * 4).min(20), control) {
                    for h in hits {
                        let p: Vec<_> = h.document_id.splitn(4, '/').collect();
                        if let (4, Ok(g)) = (p.len(), p.get(2).unwrap_or(&"").parse::<u64>()) {
                            if let Some((rev, _)) = live.get(&(p[1].into(), g, p[3].into())) {
                                lex.push(((p[1].into(), g, p[3].into(), *rev, h.chunk_id), h.score));
                            }
                        }
                    }
                }
            }
        }

        // Semantic over SQLite vector blobs (scoped & profile-matched).
        let (mut sem, mut used_sem) = (Vec::<(Key, f64)>::new(), false);
        if mode != "lexical" {
            if let Some(cfg) = embedder {
                let prof = cfg.profile_fingerprint();
                let any = scope.shared.iter().any(|b| self.db.query_row("SELECT EXISTS(SELECT 1 FROM chunk_embeddings WHERE workspace=? AND kb=? AND generation=? AND profile=?)", params![scope.workspace, b.id, b.generation, prof], |r| r.get::<_, bool>(0)).unwrap_or(false));
                if any {
                    if let Ok(mut qv) = cfg.embed_sync(&[query.to_owned()], true) {
                        if let Some(qvec) = qv.pop() {
                            used_sem = true;
                            let mut best: HashMap<Key, f64> = HashMap::new();
                            for b in &scope.shared {
                                control.check()?;
                                let mut st = self.db.prepare("SELECT name,revision,source_hash,chunk_id,vector FROM chunk_embeddings WHERE workspace=? AND kb=? AND generation=? AND profile=?").map_err(sql)?;
                                for (n, rev, sh, cid, blob) in st.query_map(params![scope.workspace, b.id, b.generation, prof], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Vec<u8>>(4)?))).map_err(sql)?.flatten() {
                                    if !live.get(&(b.id.clone(), b.generation, n.clone())).is_some_and(|(lr, lh)| *lr == rev && *lh == sh) { continue; }
                                    if let Some(v) = crate::embedder::decode_vector(&blob, qvec.len()) {
                                        let sim = crate::embedder::cosine_similarity(&qvec, &v);
                                        if sim >= MIN_SEMANTIC_SIMILARITY {
                                            best.entry((b.id.clone(), b.generation, n, rev, cid)).and_modify(|s| *s = s.max(sim)).or_insert(sim);
                                        }
                                    }
                                }
                            }
                            sem = best.into_iter().collect();
                            sem.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                            sem.truncate(limit * 4);
                        }
                    }
                }
            }
        }

        // Reciprocal Rank Fusion + live SQLite revalidation.
        let mut fused: BTreeMap<Key, f64> = BTreeMap::new();
        for (i, (k, _)) in lex.iter().enumerate() { *fused.entry(k.clone()).or_default() += 1.0 / (RRF_K + (i + 1) as f64); }
        for (i, (k, _)) in sem.iter().enumerate() { *fused.entry(k.clone()).or_default() += 1.0 / (RRF_K + (i + 1) as f64); }
        let mut ranked: Vec<_> = fused.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let (mut hits, mut cache) = (Vec::new(), HashMap::<(String, u64, String, u64), (String, Vec<Chunk>)>::new());
        for ((kb, g, name, rev, cid), score) in ranked {
            if hits.len() >= limit { break; }
            control.check()?;
            let ck = (kb.clone(), g, name.clone(), rev);
            if !cache.contains_key(&ck) {
                let Ok(base) = self.base(&scope.workspace, &kb) else { continue; };
                if base.generation != g { continue; }
                let Ok(src) = self.source(&scope.workspace, &kb, &name) else { continue; };
                if src.revision != rev { continue; }
                let Ok(chunks) = self.source_chunks(&scope.workspace, &kb, &src) else { continue; };
                cache.insert(ck.clone(), (src.sha256, chunks));
            }
            if let Some((sha, chunks)) = cache.get(&ck) {
                if let Some(c) = chunks.iter().find(|c| c.id == cid) {
                    hits.push(Hit { document_id: format!("shared/{kb}/{g}/{name}"), chunk_id: c.id.clone(), source: format!("knowledge-bases/{kb}/sources/{name}"), sha256: sha.clone(), text: c.text.chars().take(4000).collect(), heading: c.heading.clone(), location: c.location.clone(), score });
                }
            }
        }
        Ok(SearchResult { hits, retrieval_mode: if used_sem { "hybrid" } else { "lexical" }.into() })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_binding(&mut self, source_id: &str, ws: &str, kb: &str, gen_id: u64, name: &str, kind: &str, locator: &str, interval: Option<i64>) -> io::Result<()> {
        let now = now_secs();
        let next = interval.map(|s| now.saturating_add(s.max(60)));
        self.db.execute(
            "INSERT INTO source_bindings(source_id,binding_version,workspace,kb,generation,name,kind,locator,sync_interval_secs,last_checked,last_success,next_attempt,failure_count,last_error) VALUES (?,1,?,?,?,?,?,?,?,?,?,?,0,NULL)
             ON CONFLICT(source_id) DO UPDATE SET binding_version=binding_version+1,generation=excluded.generation,name=excluded.name,kind=excluded.kind,locator=excluded.locator,sync_interval_secs=excluded.sync_interval_secs,last_checked=excluded.last_checked,last_success=excluded.last_success,next_attempt=excluded.next_attempt,failure_count=0,last_error=NULL",
            params![source_id, ws, kb, gen_id, name, kind, locator, interval, now, now, next],
        ).map_err(sql)?;
        Ok(())
    }

    pub fn list_bindings(&self, workspace: &str, kb: &str) -> io::Result<Vec<SourceBinding>> {
        let base = self.base(workspace, kb)?;
        let mut s = self.db.prepare("SELECT source_id,binding_version,workspace,kb,generation,name,kind,locator,sync_interval_secs,etag,last_modified,last_checked,last_success,next_attempt,failure_count,last_error FROM source_bindings WHERE workspace=? AND kb=? AND generation=? ORDER BY source_id LIMIT 512").map_err(sql)?;
        let rows = s.query_map(params![workspace, kb, base.generation], binding_from_row).map_err(sql)?.collect::<Result<Vec<_>, _>>().map_err(sql);
        rows
    }

    pub fn delete_binding(&mut self, workspace: &str, kb: &str, source_id: &str) -> io::Result<()> {
        if self.db.execute("DELETE FROM source_bindings WHERE workspace=? AND kb=? AND source_id=?", params![workspace, kb, source_id]).map_err(sql)? == 0 { return Err(missing()); }
        Ok(())
    }

    pub fn claim_due_binding(&mut self, now: i64, lease_secs: i64, lease: &str, target_source_id: Option<&str>) -> io::Result<Option<SourceBinding>> {
        let tx = self.db.transaction_with_behavior(Immediate).map_err(sql)?;
        let row = tx.query_row(
            "SELECT sb.source_id,sb.binding_version,sb.workspace,sb.kb,sb.generation,sb.name,sb.kind,sb.locator,sb.sync_interval_secs,sb.etag,sb.last_modified,sb.last_checked,sb.last_success,sb.next_attempt,sb.failure_count,sb.last_error
             FROM source_bindings sb JOIN bases b ON b.workspace=sb.workspace AND b.id=sb.kb AND b.generation=sb.generation AND b.deleted=0
             WHERE sb.kind IN ('url','folder') AND (sb.lease_expires_at IS NULL OR sb.lease_expires_at<=?)
               AND ((? IS NOT NULL AND sb.source_id=?) OR (? IS NULL AND sb.next_attempt IS NOT NULL AND sb.next_attempt<=?))
             ORDER BY sb.next_attempt ASC LIMIT 1",
            params![now, target_source_id, target_source_id, target_source_id, now], binding_from_row,
        ).optional().map_err(sql)?;
        if let Some(ref b) = row {
            tx.execute("UPDATE source_bindings SET lease_token=?,lease_expires_at=? WHERE source_id=? AND binding_version=?", params![lease, now.saturating_add(lease_secs), b.source_id, b.binding_version]).map_err(sql)?;
        }
        tx.commit().map_err(sql)?;
        Ok(row)
    }

    pub fn binding_lease_valid(&self, source_id: &str, ver: u64, lease: &str) -> io::Result<bool> {
        self.db.query_row("SELECT EXISTS(SELECT 1 FROM source_bindings WHERE source_id=? AND binding_version=? AND lease_token=?)", params![source_id, ver, lease], |r| r.get(0)).map_err(sql)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn complete_binding_sync(&mut self, id: &str, ver: u64, lease: &str, etag: Option<&str>, lm: Option<&str>, now: i64, next: i64) -> io::Result<()> {
        if self.db.execute("UPDATE source_bindings SET lease_token=NULL,lease_expires_at=NULL,etag=?,last_modified=?,last_checked=?,last_success=?,next_attempt=?,failure_count=0,last_error=NULL WHERE source_id=? AND binding_version=? AND lease_token=?", params![etag, lm, now, now, next, id, ver, lease]).map_err(sql)? == 0 { return Err(conflict()); }
        Ok(())
    }

    pub fn fail_binding_sync(&mut self, id: &str, ver: u64, lease: &str, err: &str, now: i64, next: i64) -> io::Result<()> {
        self.db.execute("UPDATE source_bindings SET lease_token=NULL,lease_expires_at=NULL,last_checked=?,next_attempt=?,failure_count=failure_count+1,last_error=? WHERE source_id=? AND binding_version=? AND lease_token=?", params![now, next, err.chars().take(500).collect::<String>(), id, ver, lease]).map_err(sql)?;
        Ok(())
    }
}
