use kageha_core::contracts::execution::Control;
use kageha_workspace::knowledge::{
    scope::{Config, Scope},
    store::Store,
    Lexical, Retriever,
};
use serde_json::json;
use std::sync::{atomic::AtomicBool, Arc, Barrier};
fn attach(store: &Store, workspace: &str) -> Scope {
    Scope::resolve(
        workspace,
        "reader",
        &Config::parse(&json!({})).unwrap(),
        &["notes".into()],
        |id| store.binding(workspace, id),
    )
    .unwrap()
}
#[test]
fn revisions_tombstones_restart_and_generation_fencing() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("component/store.sqlite");
    let mut s = Store::open(&path).unwrap();
    assert!(s.create("w", "agent-private", "fixed").is_err());
    s.create("w", "notes", "fixed").unwrap();
    assert!(s.create("w", "notes", "fixed").is_err());
    let first = s
        .put(
            "w",
            "notes",
            "notes.md",
            b"violet checkpoint",
            "text/plain",
            None,
        )
        .unwrap();
    assert_eq!(first.revision, 1);
    assert_eq!(
        s.put(
            "w",
            "notes",
            "notes.md",
            b"violet checkpoint",
            "text/plain",
            None
        )
        .unwrap()
        .revision,
        1
    );
    let scope = attach(&s, "w");
    let cancel = AtomicBool::new(false);
    let control = Control {
        cancelled: &cancel,
        deadline: None,
    };
    let docs = s.documents(&scope, &control).unwrap();
    assert_eq!(
        Lexical
            .search("reader", &docs, "violet", 5, &control)
            .unwrap()
            .len(),
        1
    );
    assert!(s
        .put("w", "notes", "notes.md", b"wrong", "text/plain", Some(0))
        .is_err());
    s.put(
        "w",
        "notes",
        "notes.md",
        b"amber checkpoint",
        "text/plain",
        Some(1),
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(s.scoped_source(&scope, "notes", "notes.md").unwrap().bytes).unwrap(),
        "amber checkpoint"
    );
    s.remove("w", "notes", "notes.md").unwrap();
    assert!(s.documents(&scope, &control).unwrap().is_empty());
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert!(s.names("w", "notes").unwrap().is_empty());
    s.put(
        "w",
        "notes",
        "notes.md",
        b"restored explicitly",
        "text/plain",
        Some(3),
    )
    .unwrap();
    s.delete("w", "notes").unwrap();
    assert!(s.documents(&scope, &control).is_err());
    assert_eq!(s.create("w", "notes", "fixed").unwrap().generation, 2);
    s.put(
        "w",
        "notes",
        "notes.md",
        b"new generation secret",
        "text/plain",
        None,
    )
    .unwrap();
    assert!(s.documents(&scope, &control).is_err());
    assert!(s.scoped_source(&scope, "notes", "notes.md").is_err());
    let db = rusqlite::Connection::open(&path).unwrap();
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM source_history WHERE workspace='w' AND generation=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 4);
}
#[test]
fn workspace_isolation_and_compare_exchange_writers() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("component/store.sqlite");
    let mut s = Store::open(&path).unwrap();
    s.create("one", "notes", "fixed").unwrap();
    s.create("two", "notes", "fixed").unwrap();
    s.put(
        "one",
        "notes",
        "notes.txt",
        b"one original",
        "text/plain",
        None,
    )
    .unwrap();
    s.put(
        "two",
        "notes",
        "notes.txt",
        b"two private",
        "text/plain",
        None,
    )
    .unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let results = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for text in [b"first winner".as_slice(), b"second winner".as_slice()] {
            let p = &path;
            let barrier = barrier.clone();
            handles.push(scope.spawn(move || {
                let mut s = Store::open(p).unwrap();
                barrier.wait();
                s.put("one", "notes", "notes.txt", text, "text/plain", Some(1))
                    .is_ok()
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|v| **v).count(), 1);
    assert_eq!(
        s.source("two", "notes", "notes.txt").unwrap().bytes,
        b"two private"
    );
    assert_eq!(s.source("one", "notes", "notes.txt").unwrap().revision, 2);
    let control = Control {
        cancelled: &AtomicBool::new(false),
        deadline: None,
    };
    let docs = s.documents(&attach(&s, "one"), &control).unwrap();
    assert!(docs
        .iter()
        .all(|d| !d.chunks.iter().any(|c| c.text.contains("two private"))));
}
#[test]
fn unsupported_schema_invalid_paths_and_tampered_bytes_are_rejected() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("component/store.sqlite");
    let mut s = Store::open(&path).unwrap();
    s.create("w", "notes", "hierarchical").unwrap();
    assert!(s
        .put("w", "notes", "../escape", b"x", "text/plain", None)
        .is_err());
    assert!(s
        .put("w", "notes", "bad.txt", &[255], "text/plain", None)
        .is_err());
    s.put("w", "notes", "notes.txt", b"safe", "text/plain", None)
        .unwrap();
    drop(s);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("UPDATE sources SET body=X'626164'", []).unwrap();
    db.execute("UPDATE source_stats SET chunks=999999", [])
        .unwrap();
    drop(db);
    let s = Store::open(&path).unwrap();
    assert!(s.source("w", "notes", "notes.txt").is_err());
    assert!(s.metadata("w", "notes").is_err());
    drop(s);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("UPDATE knowledge_schema SET version=99", [])
        .unwrap();
    drop(db);
    assert!(Store::open(&path).is_err());
}

#[test]
fn v1_schema_migrates_to_v2_and_async_write_fences_reject_stale_mutations() {
    use kageha_workspace::knowledge::store::{PreparedSource, WriteFence, SCHEMA_VERSION};
    use sha2::{Digest, Sha256};

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("component/legacy.sqlite");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path.parent().unwrap(), std::fs::Permissions::from_mode(0o700))
            .unwrap();
    }
    // Create a genuine v1 SQLite store before reopening with Store::open().
    let db = rusqlite::Connection::open(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    db.execute_batch(
        "CREATE TABLE knowledge_schema(version INTEGER NOT NULL);
         INSERT INTO knowledge_schema VALUES (1);
         CREATE TABLE bases(workspace TEXT NOT NULL,id TEXT NOT NULL,generation INTEGER NOT NULL,revision INTEGER NOT NULL,chunking TEXT NOT NULL,deleted INTEGER NOT NULL,PRIMARY KEY(workspace,id));
         CREATE TABLE sources(workspace TEXT NOT NULL,kb TEXT NOT NULL,generation INTEGER NOT NULL,name TEXT NOT NULL,revision INTEGER NOT NULL,hash TEXT NOT NULL,mime TEXT NOT NULL,body BLOB NOT NULL,deleted INTEGER NOT NULL,PRIMARY KEY(workspace,kb,generation,name));
         CREATE TABLE source_history(workspace TEXT NOT NULL,kb TEXT NOT NULL,generation INTEGER NOT NULL,name TEXT NOT NULL,revision INTEGER NOT NULL,hash TEXT NOT NULL,mime TEXT NOT NULL,body BLOB NOT NULL,deleted INTEGER NOT NULL,PRIMARY KEY(workspace,kb,generation,name,revision));
         CREATE TABLE source_stats(workspace TEXT NOT NULL,kb TEXT NOT NULL,generation INTEGER NOT NULL,name TEXT NOT NULL,revision INTEGER NOT NULL,chunks INTEGER NOT NULL,PRIMARY KEY(workspace,kb,generation,name,revision));
         CREATE TABLE extracted_chunks(workspace TEXT NOT NULL,kb TEXT NOT NULL,generation INTEGER NOT NULL,name TEXT NOT NULL,revision INTEGER NOT NULL,hash TEXT NOT NULL,chunks TEXT NOT NULL,PRIMARY KEY(workspace,kb,generation,name,revision));",
    )
    .unwrap();
    let legacy_bytes = b"legacy v1 content";
    let legacy_hash = format!("{:x}", Sha256::digest(legacy_bytes));
    db.execute(
        "INSERT INTO bases VALUES ('w','notes',1,1,'fixed',0)",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO sources VALUES ('w','notes',1,'a.md',1,?,'text/markdown',?,0)",
        rusqlite::params![legacy_hash, legacy_bytes.as_slice()],
    )
    .unwrap();
    drop(db);

    let mut store = Store::open(&path).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let version: u64 = db
        .query_row("SELECT version FROM knowledge_schema LIMIT 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    drop(db);

    // Existing v1 source survived migration.
    assert_eq!(store.source("w", "notes", "a.md").unwrap().bytes, legacy_bytes);

    let prep = |bytes: &[u8], ext_ver: &str| {
        let sha = format!("{:x}", Sha256::digest(bytes));
        let chunks =
            kageha_workspace::knowledge::chunk_document(&sha, std::str::from_utf8(bytes).unwrap(), "fixed")
                .unwrap();
        PreparedSource {
            sha256: sha,
            mime: "text/markdown".into(),
            extractor_version: ext_ver.into(),
            index_status: "indexed".into(),
            extraction_error: None,
            chunks,
        }
    };

    // Stale revision (0 vs 1) rejected within same generation.
    assert!(store
        .put_prepared(
            "w",
            "notes",
            "a.md",
            b"stale",
            &prep(b"stale", "text-v1"),
            Some(WriteFence {
                generation: 1,
                expected_revision: Some(0),
            }),
        )
        .is_err());

    // Exact generation + revision succeeds.
    let updated = store
        .put_prepared(
            "w",
            "notes",
            "a.md",
            b"v2 content",
            &prep(b"v2 content", "text-v1"),
            Some(WriteFence {
                generation: 1,
                expected_revision: Some(1),
            }),
        )
        .unwrap();
    assert_eq!(updated.revision, 2);

    // Same bytes with upgraded extractor_version refreshes in place without bumping revision.
    let reextracted = store
        .put_prepared(
            "w",
            "notes",
            "a.md",
            b"v2 content",
            &prep(b"v2 content", "text-v2"),
            Some(WriteFence {
                generation: 1,
                expected_revision: Some(2),
            }),
        )
        .unwrap();
    assert_eq!(reextracted.revision, 2);
    assert_eq!(
        store.metadata("w", "notes").unwrap()[0].extractor_version.as_deref(),
        Some("text-v2")
    );

    // Delete + recreate bumps generation to 2; write fenced to generation 1 MUST fail.
    store.delete("w", "notes").unwrap();
    assert_eq!(store.create("w", "notes", "fixed").unwrap().generation, 2);
    assert!(store
        .put_prepared(
            "w",
            "notes",
            "new.md",
            b"stale gen",
            &prep(b"stale gen", "text-v2"),
            Some(WriteFence {
                generation: 1,
                expected_revision: Some(0),
            }),
        )
        .is_err());
}

#[test]
fn hybrid_rrf_semantic_recall_cross_kb_isolation_and_job_recovery() {
    use kageha_workspace::embedder::EmbeddingConfig;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    // Spin up a tiny loopback mock OpenAI-compatible /v1/embeddings server.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let _server_handle = std::thread::spawn(move || {
        for stream in listener.incoming().take(5) {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
            let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or(json!({}));
            let inputs = parsed["input"].as_array().cloned().unwrap_or_default();
            let data: Vec<serde_json::Value> = inputs
                .iter()
                .enumerate()
                .map(|(i, val)| {
                    let text = val.as_str().unwrap_or("").to_ascii_lowercase();
                    // Map "canine"/"puppy" -> [1, 0, 0]; "astronomy"/"galaxy" -> [0, 1, 0]; else [0, 0, 1].
                    let vec = if text.contains("canine") || text.contains("puppy") {
                        vec![1.0, 0.0, 0.0]
                    } else if text.contains("astronomy") || text.contains("galaxy") {
                        vec![0.0, 1.0, 0.0]
                    } else {
                        vec![0.0, 0.0, 1.0]
                    };
                    json!({"index": i, "embedding": vec})
                })
                .collect();
            let resp_body = json!({"data": data}).to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("component/hybrid.sqlite");
    let mut store = Store::open(&path).unwrap();
    store.create("w", "public", "fixed").unwrap();
    store.create("w", "secret", "fixed").unwrap();

    // Put identical content in both KBs (so chunk_id hash matches!) plus a canine doc in public.
    store
        .put("w", "public", "pets.md", b"Veterinary guide for puppy care", "text/markdown", None)
        .unwrap();
    store
        .put("w", "public", "shared.md", b"Shared baseline astronomy text", "text/markdown", None)
        .unwrap();
    store
        .put("w", "secret", "shared.md", b"Shared baseline astronomy text", "text/markdown", None)
        .unwrap();

    // Simulate a crashed running job and verify recovery before processing.
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute(
        "UPDATE index_jobs SET status='running', lease_expires_at=1 WHERE status='pending'",
        [],
    )
    .unwrap();
    drop(db);
    assert!(store.recover_stale_index_jobs(100).unwrap() >= 3);

    let cfg = EmbeddingConfig::new(&format!("http://{addr}/v1"), "mock-embed".into(), Some(3))
        .unwrap();
    while store.process_one_embed_job(&cfg, "test-lease").unwrap() {}

    // Scope grants ONLY `public`, never `secret`.
    let scope = Scope::resolve(
        "w",
        "reader",
        &Config::parse(&json!({})).unwrap(),
        &["public".into()],
        |id| store.binding("w", id),
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let control = Control {
        cancelled: &cancel,
        deadline: None,
    };

    // Semantic-only query ("canine") has zero lexical overlap with "puppy", must still match top-1!
    let res = store
        .search_hybrid(&scope, "canine", 5, "auto", Some(&cfg), &control)
        .unwrap();
    assert_eq!(res.retrieval_mode, "hybrid");
    assert_eq!(res.hits.len(), 1);
    assert!(res.hits[0].source.contains("public/sources/pets.md"));

    // Query matching shared content must NEVER return `secret` KB even though chunk_id is identical.
    let res_gal = store
        .search_hybrid(&scope, "galaxy", 5, "auto", Some(&cfg), &control)
        .unwrap();
    assert!(!res_gal.hits.is_empty());
    assert!(res_gal.hits.iter().all(|h| h.source.contains("public/")));

    // Unreachable embedding server gracefully degrades to lexical BM25 without error.
    let dead_cfg =
        EmbeddingConfig::new("http://127.0.0.1:9/v1", "mock-embed".into(), Some(3)).unwrap();
    let fallback = store
        .search_hybrid(&scope, "puppy", 5, "auto", Some(&dead_cfg), &control)
        .unwrap();
    assert_eq!(fallback.retrieval_mode, "lexical");
    assert_eq!(fallback.hits.len(), 1);

    // Deleting `secret` KB purges its derived chunk_embeddings rows.
    store.delete("w", "secret").unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let secret_vecs: i64 = db
        .query_row(
            "SELECT count(*) FROM chunk_embeddings WHERE workspace='w' AND kb='secret'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(secret_vecs, 0);
}
