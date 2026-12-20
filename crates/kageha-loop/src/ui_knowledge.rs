//! WebUI compatibility and scoped-run wiring for the independent knowledge store.
use crate::{
    ui_store::{db_error, ApiResult},
    webui::{self, Database},
};
use kageha_workspace::knowledge::{
    scope::{Config, Scope},
    store::{Base, Source, Store},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io, path::Path, sync::atomic::AtomicBool};
use crate::http::{Method, Request};
pub(crate) fn workspace_id(workspace: &Path) -> io::Result<String> {
    use std::os::unix::ffi::OsStrExt;
    Ok(format!(
        "workspace:{:x}",
        Sha256::digest(workspace.canonicalize()?.as_os_str().as_bytes())
    ))
}
fn store_path(db: &rusqlite::Connection) -> io::Result<std::path::PathBuf> {
    Ok(Path::new(db.path().ok_or_else(|| io::Error::other("Persistent state required"))?)
        .parent().ok_or_else(|| io::Error::other("State directory required"))?
        .join("components/knowledge/knowledge.sqlite"))
}

pub(crate) fn store(db: &Database) -> io::Result<Store> {
    let path = {
        let db = db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
        store_path(&db)?
    };
    Store::open(&path)
}

fn index_signal() -> &'static (std::sync::Mutex<u64>, std::sync::Condvar) {
    static SIG: std::sync::OnceLock<(std::sync::Mutex<u64>, std::sync::Condvar)> = std::sync::OnceLock::new();
    SIG.get_or_init(|| (std::sync::Mutex::new(0), std::sync::Condvar::new()))
}
fn wake_index_worker() {
    let (m, cv) = index_signal();
    if let Ok(mut g) = m.lock() { *g = g.wrapping_add(1); cv.notify_all(); }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub(crate) fn ensure_index_worker(db: &Database, workspace: &Path) {
    static WORKERS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<std::path::PathBuf>>> = std::sync::OnceLock::new();
    let (Ok(Some(path)), Ok(owner)) = (db.lock().map(|c| store_path(&c).ok()), workspace_id(workspace)) else { return };
    if !WORKERS.get_or_init(Default::default).lock().is_ok_and(|mut s| s.insert(path.clone())) { return; }
    let (db_bg, ws_bg) = (db.clone(), workspace.to_path_buf());
    let _ = std::thread::Builder::new().name("kageha-kb-indexer".into()).spawn(move || {
        let lease = format!("kb-worker-{}", uuid::Uuid::new_v4().simple());
        if let Ok(mut st) = Store::open(&path) { let _ = st.recover_stale_index_jobs(now_secs()); }
        let mut last_profile = String::new();
        let mut seen_seq = 0u64;
        loop {
            let mut worked = false;
            if let Ok(mut st) = Store::open(&path) {
                if let Ok(Some(b)) = st.claim_due_binding(now_secs(), 120, &lease, None) {
                    if let Ok(updated) = kageha_workspace::knowledge::sync::sync_binding(&mut st, &b, &lease) {
                        if updated > 0 {
                            let fp = format!("sync:{}:{}:{}", b.kb, b.source_id, now_secs());
                            crate::ui_triggers::notify_kb_change(&db_bg, &ws_bg, &b.kb, &fp);
                        }
                    }
                    worked = true;
                }
                if let Some(emb) = kageha_workspace::embedder::EmbeddingConfig::from_env_or_models_yaml().ok().flatten() {
                    let prof = emb.profile_fingerprint();
                    if prof != last_profile { let _ = st.enqueue_profile_backfill(&owner, &prof, now_secs()); last_profile = prof; }
                    worked |= st.process_one_embed_job(&emb, &lease).unwrap_or(false);
                }
            }
            if !worked {
                let (m, cv) = index_signal();
                if let Ok(g) = m.lock() {
                    if *g == seen_seq {
                        if let Ok((g2, _)) = cv.wait_timeout(g, std::time::Duration::from_secs(10)) { seen_seq = *g2; }
                    } else { seen_seq = *g; }
                }
            }
        }
    });
}
pub(crate) fn resolve(
    db: &Database,
    workspace: &Path,
    persona: &Value,
    selected: &Value,
) -> io::Result<Scope> {
    let connection = db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
    resolve_connection(&connection, workspace, persona, selected)
}
pub(crate) fn pinned(workspace: &Path, persona: &Value, value: &Value) -> io::Result<Scope> {
    let expected = workspace_id(workspace)?;
    if value.is_null() {
        return Ok(Scope {
            workspace: expected,
            agent: persona["id"].as_str().unwrap_or("main").into(),
            shared: vec![],
        });
    }
    let scope: Scope = serde_json::from_value(value.clone())?;
    scope.validate()?;
    if scope.workspace != expected || scope.agent != persona["id"] {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Knowledge scope belongs to another workspace or agent",
        ));
    }
    Ok(scope)
}
fn mapped(error: io::Error) -> (u16, String) {
    use io::ErrorKind::*;
    crate::ui_agents::io_api_error(error, &[(NotFound, 404), (AlreadyExists, 409), (InvalidInput, 400), (PermissionDenied, 403), (FileTooLarge, 413)])
}
fn decode(s: &str) -> ApiResult<String> {
    webui::form_decode(&s.replace('+', "%2B")).ok_or((400, "Invalid URL encoding".into()))
}
fn summary(store: &Store, workspace: &str, base: Base) -> ApiResult<Value> {
    let metadata = store.metadata(workspace, &base.id).map_err(mapped)?;
    let names: Vec<_> = metadata.iter().map(|s| s.filename.clone()).collect();
    let chunks: usize = metadata.iter().map(|s| s.chunks).sum();
    Ok(
        json!({"id":base.id,"generation":base.generation,"revision":base.revision,"engine":"rust-lexical","chunking":base.chunking,"sources":names,"stats":{"sources":names.len(),"chunks":chunks},"files":metadata,"capabilities":kageha_workspace::knowledge::capabilities()}),
    )
}
fn hits(store: &Store, workspace: &str, id: &str, query: &str, mode: &str) -> ApiResult<Value> {
    if !matches!(mode, "auto" | "lexical" | "hybrid") { return Err((400, "Unsupported search mode; expected auto, lexical, or hybrid".into())); }
    let scope = Scope { workspace: workspace.into(), agent: "operator".into(), shared: vec![store.binding(workspace, id).map_err(mapped)?] };
    let cancel = AtomicBool::new(false);
    let control = kageha_core::contracts::execution::Control { cancelled: &cancel, deadline: None };
    let embedder = kageha_workspace::embedder::EmbeddingConfig::from_env_or_models_yaml().ok().flatten();
    let res = store.search_hybrid(&scope, query, 10, mode, embedder.as_ref(), &control).map_err(|e| (400, e.to_string()))?;
    Ok(json!(res.hits.into_iter().map(|h| {
        let citation = match h.location.as_deref().filter(|l| !l.is_empty()) {
            Some(loc) => format!("[{id}:{} ({loc})]", h.source),
            None => format!("[{id}:{}]", h.source),
        };
        json!({"id":h.chunk_id,"document_id":h.document_id,"kb":id,"text":h.text,"score":h.score,"source":h.source,"sha256":h.sha256,"heading":h.heading,"location":h.location,"citation":citation,"retrieval_mode":res.retrieval_mode})
    }).collect::<Vec<_>>()))
}
pub(crate) fn handle(mut request: Request, db: &Database, workspace: &Path) -> io::Result<()> {
    ensure_index_worker(db, workspace);
    let url = request.url().to_owned();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let method = request.method().clone();
    let result = (|| -> ApiResult<(u16, Value)> {
        let owner = workspace_id(workspace).map_err(mapped)?;
        let mut store = store(db).map_err(mapped)?;
        let params: std::collections::BTreeMap<_, _> =
            url::form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect();
        if path == "/api/knowledge-bases" {
            if method == Method::Get {
                let items = store
                    .list(&owner)
                    .map_err(mapped)?
                    .into_iter()
                    .map(|b| summary(&store, &owner, b))
                    .collect::<ApiResult<Vec<_>>>()?;
                return Ok((
                    200,
                    json!({
                        "engines": ["rust-lexical"],
                        "capabilities": kageha_workspace::knowledge::capabilities(),
                        "items": items
                    }),
                ));
            }
            if method != Method::Post {
                return Err((405, "GET or POST required".into()));
            }
            let payload = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
            if payload["engine"]
                .as_str()
                .is_some_and(|e| e != "rust-lexical")
            {
                return Err((
                    400,
                    "Only rust-lexical is available; vendor indexes are not active".into(),
                ));
            }
            let id = payload["id"]
                .as_str()
                .or_else(|| payload["name"].as_str())
                .unwrap_or("");
            let base = store
                .create(
                    &owner,
                    id,
                    payload["chunking"].as_str().unwrap_or("hierarchical"),
                )
                .map_err(mapped)?;
            return Ok((201, summary(&store, &owner, base)?));
        }
        let parts: Vec<_> = path.split('/').collect();
        let id = decode(parts.get(3).unwrap_or(&""))?;
        if !kageha_workspace::knowledge::scope::valid_id(&id) {
            return Err((400, "Invalid or private knowledge base id".into()));
        }
        store.base(&owner, &id).map_err(mapped)?;
        if parts.len() == 4 {
            return match method {
                Method::Get => Ok((
                    200,
                    summary(&store, &owner, store.base(&owner, &id).map_err(mapped)?)?,
                )),
                Method::Delete => {
                    store.delete(&owner, &id).map_err(mapped)?;
                    Ok((200, json!({"ok":true,"id":id,"deleted":true})))
                }
                _ => Err((405, "GET or DELETE required".into())),
            };
        }
        if parts.len() == 5 && parts[4] == "bindings" {
            if method == Method::Get { return Ok((200, json!({"ok":true,"bindings":store.list_bindings(&owner, &id).map_err(mapped)?}))); }
            if method != Method::Post { return Err((405, "GET or POST required".into())); }
            let base = store.base(&owner, &id).map_err(mapped)?;
            let p = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
            let (kind, locator) = (p["kind"].as_str().unwrap_or(""), p["locator"].as_str().map(str::trim).unwrap_or(""));
            if locator.is_empty() || locator.len() > 2048 { return Err((400, "locator is required".into())); }
            let short = &uuid::Uuid::new_v4().simple().to_string()[..8];
            let (source_id, name) = match kind {
                "url" => {
                    kageha_workspace::knowledge::sync::validate_and_resolve_public_url(locator).map_err(mapped)?;
                    let f = p["name"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("url-{short}.html"));
                    (format!("url:{id}:{}:{f}", base.generation), f)
                }
                "folder" => {
                    let path = Path::new(locator);
                    if !path.is_absolute() || !path.is_dir() { return Err((400, "Folder locator must be an existing absolute directory".into())); }
                    (format!("folder:{id}:{}:{short}", base.generation), format!("folder-{short}"))
                }
                _ => return Err((400, "kind must be 'url' or 'folder'".into())),
            };
            store.upsert_binding(&source_id, &owner, &id, base.generation, &name, kind, locator, Some(p["sync_interval_secs"].as_i64().unwrap_or(3600).clamp(60, 86400 * 7))).map_err(mapped)?;
            let mut synced = 0usize;
            if p["sync_now"].as_bool().unwrap_or(true) {
                let lease = format!("sync-now-{}", uuid::Uuid::new_v4().simple());
                if let Ok(Some(c)) = store.claim_due_binding(now_secs(), 120, &lease, Some(&source_id)) {
                    synced = kageha_workspace::knowledge::sync::sync_binding(&mut store, &c, &lease).map_err(mapped)?;
                }
            }
            if synced > 0 {
                crate::ui_triggers::notify_kb_change(db, workspace, &id, &format!("bind:{id}:{source_id}:{synced}"));
            }
            return Ok((201, json!({"ok":true,"source_id":source_id,"kind":kind,"locator":locator,"synced":synced})));
        }
        if parts.len() == 6 && parts[4] == "bindings" && method == Method::Delete {
            let sid = decode(parts[5])?;
            store.delete_binding(&owner, &id, &sid).map_err(mapped)?;
            return Ok((200, json!({"ok":true,"deleted":sid})));
        }
        if parts.len() == 5 && parts[4] == "sync" && method == Method::Post {
            let lease = format!("manual-sync-{}", uuid::Uuid::new_v4().simple());
            let now = now_secs();
            let mut updated = 0usize;
            for b in store.list_bindings(&owner, &id).map_err(mapped)? {
                if matches!(b.kind.as_str(), "url" | "folder") {
                    if let Ok(Some(c)) = store.claim_due_binding(now, 120, &lease, Some(&b.source_id)) {
                        updated += kageha_workspace::knowledge::sync::sync_binding(&mut store, &c, &lease).unwrap_or(0);
                    }
                }
            }
            if updated > 0 {
                crate::ui_triggers::notify_kb_change(db, workspace, &id, &format!("manual-sync:{id}:{}:{}", now, updated));
            }
            return Ok((200, json!({"ok":true,"updated":updated})));
        }
        if parts.len() == 5 && parts[4] == "upload" && method == Method::Post {
            let (name, bytes) = crate::ui_uploads::read_upload(&mut request).map_err(mapped)?;
            if !kageha_workspace::documents::is_supported_source(&name) {
                return Err((415, format!("Unsupported knowledge format. Supported: {}", kageha_workspace::documents::supported_extensions().join(", "))));
            }
            let base = store.base(&owner, &id).map_err(mapped)?;
            let prep = kageha_workspace::knowledge::prepare_source(&name, &bytes, crate::ui_uploads::mime(&name), &base.chunking).map_err(mapped)?;
            let saved = store.put_prepared(&owner, &id, &name, &bytes, &prep, Some(kageha_workspace::knowledge::store::WriteFence { generation: base.generation, expected_revision: None })).map_err(mapped)?;
            crate::ui_triggers::notify_kb_change(db, workspace, &id, &format!("upload:{id}:{name}:{}", saved.sha256));
            return Ok((200, json!({"ok":true,"filename":name,"revision":saved.revision,"sha256":saved.sha256,"indexed":prep.index_status=="indexed","index_status":prep.index_status,"extraction_error":prep.extraction_error,"extractor_version":prep.extractor_version,"chunks":prep.chunks.len(),"stats":{"files":1,"chunks":prep.chunks.len()},"capabilities":kageha_workspace::knowledge::capabilities()})));
        }
        if parts.len() == 5 && parts[4] == "chunks" && method == Method::Get {
            let offset = match params.get("cursor") {
                None => 0,
                Some(v) => v
                    .parse::<usize>()
                    .ok()
                    .filter(|v| *v <= 262144)
                    .ok_or((400, "Invalid chunk cursor".into()))?,
            };
            let limit = match params.get("limit") {
                None => 64,
                Some(v) => v
                    .parse::<usize>()
                    .ok()
                    .filter(|v| *v > 0 && *v <= 128)
                    .ok_or((400, "Chunk limit must be 1–128".into()))?,
            };
            let base = store.base(&owner, &id).map_err(mapped)?;
            let snapshot = format!("{}:{}", base.generation, base.revision);
            if params.get("snapshot").is_some_and(|v| v != &snapshot) {
                return Err((409, "Knowledge sources changed during chunk loading".into()));
            }
            let mut items = Vec::new();
            let mut total = 0usize;
            for name in store.names(&owner, &id).map_err(mapped)? {
                if params.get("source").is_some_and(|v| v != &name) {
                    continue;
                }
                let source = store.source(&owner, &id, &name).map_err(mapped)?;
                for c in store.source_chunks(&owner,&id,&source).map_err(mapped)? {
                    if total>=offset&&items.len()<limit {items.push(json!({"id":c.id,"source":name,"text":c.text,"heading":c.heading,"location":c.location,"parent_id":c.parent_id}));}
                    total+=1;
                }
            }
            let current = store.base(&owner, &id).map_err(mapped)?;
            if snapshot != format!("{}:{}", current.generation, current.revision) {
                return Err((409, "Knowledge sources changed during chunk loading".into()));
            }
            let next = offset + items.len();
            return Ok((
                200,
                json!({"total":total,"items":items,"snapshot":snapshot,"next_cursor":if next<total{Some(next)}else{None},"capabilities":kageha_workspace::knowledge::capabilities()}),
            ));
        }
        if parts.len() == 5 && parts[4] == "search" && method == Method::Get {
            return Ok((
                200,
                json!({"items":hits(&store,&owner,&id,params.get("q").map(String::as_str).unwrap_or(""),params.get("mode").map(String::as_str).unwrap_or("auto"))?,"capabilities":kageha_workspace::knowledge::capabilities()}),
            ));
        }
        if parts.len() == 5 && parts[4] == "query" && method == Method::Post {
            let p = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
            let passages = hits(
                &store,
                &owner,
                &id,
                p["query"]
                    .as_str()
                    .or_else(|| p["q"].as_str())
                    .unwrap_or(""),
                "auto",
            )?;
            let answer = passages
                .as_array()
                .unwrap()
                .iter()
                .take(3)
                .map(|h| {
                    format!(
                        "{} {}",
                        h["text"].as_str().unwrap_or(""),
                        h["citation"].as_str().unwrap_or("")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            return Ok((
                200,
                json!({"answer":if answer.is_empty(){"No matching passages were found.".into()}else{answer},"passages":passages,"engine":"rust-lexical","answer_kind":"extractive"}),
            ));
        }
        if parts.len() == 6 && parts[4] == "sources" {
            let name = decode(parts[5])?;
            if method == Method::Delete {
                store.remove(&owner, &id, &name).map_err(mapped)?;
                return Ok((200, json!({"ok":true,"id":id,"source":name})));
            }
            let source = if matches!(method, Method::Post | Method::Put) {
                let p = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
                let text = p["content"]
                    .as_str()
                    .ok_or((400, "content must be text".into()))?;
                if p.get("expected_revision").is_some_and(|v| !v.is_u64()) {
                    return Err((400, "expected_revision must be an unsigned integer".into()));
                }
                if !kageha_workspace::knowledge::store::text_source(&name) {
                    return Err((415, "Binary sources cannot be edited as text".into()));
                }
                let base = store.base(&owner, &id).map_err(mapped)?;
                let mime = crate::ui_uploads::mime(&name);
                let prepared = kageha_workspace::knowledge::prepare_source(
                    &name,
                    text.as_bytes(),
                    mime,
                    &base.chunking,
                )
                .map_err(mapped)?;
                store
                    .put_prepared(
                        &owner,
                        &id,
                        &name,
                        text.as_bytes(),
                        &prepared,
                        Some(kageha_workspace::knowledge::store::WriteFence {
                            generation: base.generation,
                            expected_revision: p["expected_revision"].as_u64(),
                        }),
                    )
                    .map_err(mapped)?
            } else if method == Method::Get {
                store.source(&owner, &id, &name).map_err(mapped)?
            } else {
                return Err((405, "Unsupported source method".into()));
            };
            if !kageha_workspace::knowledge::store::text_source(&name) {
                let chunks = store.source_chunks(&owner, &id, &source).map_err(mapped)?;
                let content = chunks
                    .into_iter()
                    .map(|c| {
                        if c.heading.is_empty() {
                            c.text
                        } else {
                            format!("# {}\n{}", c.heading, c.text)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                return Ok((
                    200,
                    json!({
                        "filename": source.name,
                        "content": content,
                        "sha256": source.sha256,
                        "revision": source.revision,
                        "editable": false,
                        "extracted": true
                    }),
                ));
            }
            return Ok((200, source_value(source)?));
        }
        Err((404, "Knowledge operation not found".into()))
    })();
    if result.is_ok() && matches!(method, Method::Post | Method::Put) { wake_index_worker(); }
    crate::ui_agents::respond_api(request, result)
}
fn source_value(s: Source) -> ApiResult<Value> {
    Ok(json!({
        "filename": s.name,
        "content": String::from_utf8(s.bytes).map_err(db_error)?,
        "sha256": s.sha256,
        "revision": s.revision,
        "editable": true,
        "extracted": false
    }))
}

pub(crate) fn resolve_scheduled(
    db: &rusqlite::Connection,
    workspace: &Path,
    persona: &Value,
    selected: &[String],
) -> io::Result<Scope> {
    let owner = workspace_id(workspace)?;
    let agent = persona["id"].as_str().unwrap_or("main");
    if selected.is_empty() {
        return Ok(Scope {
            workspace: owner,
            agent: agent.into(),
            shared: Vec::new(),
        });
    }
    let mut config = Config::parse(&persona["knowledge"])?;
    if !config.inherit {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The scheduled coordinator does not inherit workspace knowledge",
        ));
    }
    // A scheduled job uses only the workspace sources selected on that job.
    config.extras.clear();
    let store = Store::open(&store_path(db)?)?;
    Scope::resolve(&owner, agent, &config, selected, |id| store.binding(&owner, id))
}

pub(crate) fn resolve_connection(
    db: &rusqlite::Connection,
    workspace: &Path,
    persona: &Value,
    selected: &Value,
) -> io::Result<Scope> {
    let owner = workspace_id(workspace)?;
    let config = Config::parse(&persona["knowledge"])?;
    let selected = kageha_workspace::knowledge::scope::ids(selected)?;
    let store = Store::open(&store_path(db)?)?;
    let selected = if persona["id"] == "main" {
        store.list(&owner)?.into_iter().map(|base| base.id).collect()
    } else {
        selected
    };
    let config = if persona["id"] == "main" {
        Config::parse(&json!({"inherit_workspace":true,"extra_kb_ids":[]}))?
    } else {
        config
    };
    Scope::resolve(
        &owner,
        persona["id"].as_str().unwrap_or("main"),
        &config,
        &selected,
        |id| store.binding(&owner, id),
    )
}
pub(crate) fn list_scoped(db: &Database, scope: &Scope) -> io::Result<Value> {
    scope.validate()?;
    if scope.shared.is_empty() {
        return Ok(json!([]));
    }
    let store = store(db)?;
    let caps = kageha_workspace::knowledge::capabilities();
    let rows: Vec<Value> = store
        .scoped_list(scope)?
        .into_iter()
        .map(|entry| {
            json!({
                "id": entry.id,
                "generation": entry.generation,
                "sources": entry.sources,
                "capabilities": caps,
            })
        })
        .collect();
    Ok(json!(rows))
}
pub(crate) fn read_scoped(
    db: &Database,
    scope: &Scope,
    path: &str,
    cancel: &AtomicBool,
) -> io::Result<String> {
    let parts: Vec<_> = path.splitn(4, '/').collect();
    if parts.len() != 4 || parts[0] != "knowledge-bases" || parts[2] != "sources" {
        return Err(io::Error::other("Invalid shared knowledge source"));
    }
    let control = kageha_core::contracts::execution::Control {
        cancelled: cancel,
        deadline: None,
    };
    control.check()?;
    let (source, chunks) = store(db)?.scoped_content(scope, parts[1], parts[3])?;
    control.check()?;
    if !kageha_workspace::knowledge::store::text_source(&source.name) {
        if chunks.is_empty() { return Err(io::Error::other("This source has no retained text extraction")); }
        return Ok(chunks.into_iter().map(|c| c.text).collect::<Vec<_>>().join("\n\n"));
    }
    String::from_utf8(source.bytes).map_err(io::Error::other)
}

#[cfg(test)]
mod reliability_tests {
    use super::*;
    #[test]
    fn main_inherits_current_workspace_bases_and_revocations_remain_effective() {
        let root = std::env::temp_dir().join(format!("kageha-main-knowledge-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let db = rusqlite::Connection::open(root.join("application.sqlite")).unwrap();
        let owner = workspace_id(&root).unwrap();
        let mut store = Store::open(&root.join("components/knowledge/knowledge.sqlite")).unwrap();
        store.create(&owner, "first", "fixed").unwrap();
        store.create("other-workspace", "foreign", "fixed").unwrap();
        let main = json!({"id":"main","knowledge":{"inherit_workspace":false}});
        let first = resolve_connection(&db, &root, &main, &json!([])).unwrap();
        assert_eq!(first.shared.len(), 1);
        store.create(&owner, "newly-connected", "fixed").unwrap();
        let second = resolve_connection(&db, &root, &main, &json!([])).unwrap();
        assert_eq!(second.shared.len(), 2);
        store.delete(&owner, "first").unwrap();
        assert!(store.documents(&first, &kageha_core::contracts::execution::Control { cancelled: &AtomicBool::new(false), deadline: None }).is_err());
        assert_eq!(resolve_connection(&db, &root, &main, &json!([])).unwrap().shared.len(), 1);
        let specialist = json!({"id":"research","knowledge":{"inherit_workspace":false}});
        assert!(resolve_connection(&db, &root, &specialist, &json!([])).unwrap().shared.is_empty());
        drop(store); drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }
}
