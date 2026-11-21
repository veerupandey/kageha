//! Durable, scoped source extraction and text windows for public background reads.
use kageha_core::contracts::execution::Control;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io, sync::atomic::AtomicBool};

const SOURCE_CHARS: usize = 128_000;
const WINDOW_CHARS: usize = 8000;
const SOURCE_COUNT: usize = 32;

struct Source {
    id: String,
    scope: String,
    requested_url: String,
    text: String,
    page: Value,
    truncated: bool,
}

pub(crate) fn source_scope(chat: &str, turn: &str, agent: &Value, access: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(json!([chat, turn, agent, access]).to_string().as_bytes())
    )
}

fn source_error(code: &str, summary: &str) -> io::Error {
    io::Error::other(json!({"error_code":code,"retryable":false,"summary":summary}).to_string())
}

const SOURCE_KIND: &str = "research-source";

fn stored_source(
    db: &rusqlite::Connection,
    chat: &str,
    scope: &str,
    args: &Value,
) -> io::Result<Option<Source>> {
    use rusqlite::OptionalExtension;
    let id = args["source_id"].as_str();
    let body: Option<String> = db.query_row(
        "SELECT body FROM ui_documents WHERE kind=?1 AND json_extract(body,'$.chat')=?2 AND json_extract(body,'$.scope')=?3 AND length(CAST(body AS BLOB))<=1048576 AND ((?4 IS NOT NULL AND id=?4) OR (?4 IS NULL AND json_extract(body,'$.requested_url')=?5)) ORDER BY updated DESC LIMIT 1",
        rusqlite::params![SOURCE_KIND,chat,scope,id,args["url"].as_str()], |row| row.get(0),
    ).optional().map_err(io::Error::other)?;
    let Some(body) = body else {
        return Ok(None);
    };
    let body: Value = serde_json::from_str(&body)?;
    let text = body["text"]
        .as_str()
        .filter(|text| text.chars().count() <= SOURCE_CHARS);
    let saved_id = body["id"]
        .as_str()
        .filter(|saved| id.is_none_or(|id| *saved == id));
    match (text, saved_id, body["requested_url"].as_str()) {
        (Some(text),Some(id),Some(requested_url)) if body["page"].is_object() => Ok(Some(Source {
            id:id.into(),scope:scope.into(),requested_url:requested_url.into(),text:text.into(),
            page:body["page"].clone(),truncated:body["truncated"] == true,
        })),
        _ => Err(source_error("research_source_expired", "The retained source record is invalid. Fetch its public URL again to obtain a new source_id.")),
    }
}

fn save_source(db: &rusqlite::Connection, chat: &str, source: &Source) -> io::Result<()> {
    let tx = db.unchecked_transaction().map_err(io::Error::other)?;
    crate::ui_store::put(&tx,SOURCE_KIND,&source.id,json!({"id":source.id,"chat":chat,"scope":source.scope,
        "requested_url":source.requested_url,"text":source.text,"page":source.page,"truncated":source.truncated})).map_err(io::Error::other)?;
    let expired = {
        let mut query = tx.prepare("SELECT id FROM ui_documents WHERE kind=? ORDER BY updated DESC,id DESC LIMIT -1 OFFSET ?").map_err(io::Error::other)?;
        let rows = query
            .query_map(rusqlite::params![SOURCE_KIND, SOURCE_COUNT], |row| {
                row.get::<_, String>(0)
            })
            .map_err(io::Error::other)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(io::Error::other)?
    };
    for id in expired {
        for table in ["ui_documents", "ui_document_history"] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE kind=? AND id=?"),
                rusqlite::params![SOURCE_KIND, id],
            )
            .map_err(io::Error::other)?;
        }
    }
    tx.commit().map_err(io::Error::other)
}

pub(crate) fn erase_chat(db: &rusqlite::Connection, chat: &str) -> rusqlite::Result<()> {
    for table in ["ui_documents", "ui_document_history"] {
        db.execute(
            &format!("DELETE FROM {table} WHERE kind=? AND json_extract(body,'$.chat')=?"),
            rusqlite::params![SOURCE_KIND, chat],
        )?;
    }
    Ok(())
}

/// Retained extraction is durable, but it is never placed in model context or
/// reopened across a different chat, turn, agent, or access fingerprint.
pub(crate) fn progressive_stored(
    db: &crate::webui::Database,
    chat: &str,
    scope: &str,
    args: &Value,
    cancelled: &AtomicBool,
    read: impl FnOnce() -> io::Result<Value>,
) -> io::Result<Value> {
    validate_window(args)?;
    let control = Control {
        cancelled,
        deadline: None,
    };
    control.check()?;
    if args.get("records").is_some() {
        let page = read()?;
        control.check()?;
        return Ok(page);
    }
    let saved = stored_source(
        &*db.lock().map_err(|_| io::Error::other("Source storage unavailable"))?,
        chat, scope, args,
    )?;
    if let Some(page) = lookup_source(saved.as_ref(), scope, args)? {
        control.check()?;
        return Ok(page);
    }
    let page = read()?;
    control.check()?;
    let (result, source) = retain_source(scope, args, page)?;
    if let Some(source) = source.as_ref() {
        save_source(
            &*db.lock()
                .map_err(|_| io::Error::other("Source storage unavailable"))?,
            chat,
            source,
        )?;
    }
    Ok(result)
}

fn lookup_source(source: Option<&Source>, scope: &str, args: &Value) -> io::Result<Option<Value>> {
    let id = args["source_id"].as_str().filter(|id| !id.is_empty());
    let url = args["url"].as_str();
    let source = source.filter(|source| {
        source.scope == scope
            && match id {
                Some(id) => source.id == id,
                None => url == Some(source.requested_url.as_str()),
            }
    });
    if id.is_some() && source.is_none() {
        return Err(source_error("research_source_expired", "This retained source is unavailable in the current chat, turn, or access scope. Fetch its public URL again to obtain a new source_id."));
    }
    if let Some(source) = source {
        if url.is_some_and(|url| {
            url != source.requested_url && Some(url) != source.page["url"].as_str()
        }) {
            return Err(source_error(
                "research_source_mismatch",
                "The source_id does not belong to this URL. Use its original URL or omit url.",
            ));
        }
        let mut page = source.window(args)?;
        page["source_cached"] = json!(true);
        return Ok(Some(page));
    }
    Ok(None)
}

fn retain_source(scope: &str, args: &Value, mut page: Value) -> io::Result<(Value, Option<Source>)> {
    // Structured feeds retain their existing record offsets and must never
    // reinterpret them as character offsets into serialized JSON.
    if matches!(page["format"].as_str(), Some("job_feed" | "json_records" | "rss")) {
        return Ok((page, None));
    }
    if page["ok"] == false
        || page["status"].as_u64().is_some_and(|status| !(200..400).contains(&status))
        || !["source_text", "text"].iter().any(|key| {
            page[*key].as_str().is_some_and(|text| !text.trim().is_empty())
        })
    {
        if let Some(fields) = page.as_object_mut() {
            fields.remove("source_text");
            fields.remove("source_truncated");
        }
        return Ok((page, None));
    }
    let full = page
        .as_object_mut()
        .and_then(|page| page.remove("source_text"));
    let inherited_truncation = page
        .as_object_mut()
        .and_then(|page| page.remove("source_truncated"))
        .and_then(|value| value.as_bool())
        .unwrap_or_else(|| page["truncated"] == true);
    let full = full
        .as_ref()
        .and_then(Value::as_str)
        .or_else(|| page["text"].as_str())
        .unwrap_or("");
    let mut chars = full.chars();
    let text: String = chars.by_ref().take(SOURCE_CHARS).collect();
    let truncated = inherited_truncation || chars.next().is_some();
    let source = Source {
        id: format!("source-{}", uuid::Uuid::new_v4()),
        scope: scope.into(),
        requested_url: args["url"].as_str().unwrap_or("").into(),
        text,
        page,
        truncated,
    };
    let mut result = source.window(args)?;
    result["source_cached"] = json!(false);
    Ok((result, Some(source)))
}

impl Source {
    fn window(&self, args: &Value) -> io::Result<Value> {
        let total = self.text.chars().count();
        let mut offset = args["offset"].as_u64().unwrap_or(0).min(total as u64) as usize;
        let phrase = args["search_phrase"]
            .as_str()
            .filter(|phrase| !phrase.is_empty());
        if phrase.is_some_and(|phrase| phrase.chars().count() > 200) {
            return Err(source_error(
                "invalid_params",
                "search_phrase must contain at most 200 characters.",
            ));
        }
        let mut found = None;
        if let Some(phrase) = phrase {
            let byte_offset = self
                .text
                .char_indices()
                .nth(offset)
                .map(|(index, _)| index)
                .unwrap_or(self.text.len());
            if let Some(index) = self.text[byte_offset..].find(phrase) {
                offset += self.text[byte_offset..byte_offset + index].chars().count();
                found = Some(offset);
            }
        }
        let mut page = self.page.clone();
        let text: String = if phrase.is_some() && found.is_none() {
            String::new()
        } else {
            let window = args["window_chars"].as_u64().unwrap_or(WINDOW_CHARS as u64) as usize;
            self.text.chars().skip(offset).take(window).collect()
        };
        let end = offset + text.chars().count();
        page["text"] = json!(text);
        page["source_id"] = json!(self.id);
        page["offset"] = json!(offset);
        page["next_offset"] =
            json!((end < total && !(phrase.is_some() && found.is_none())).then_some(end));
        page["source_total_chars"] = json!(total);
        page["source_truncated"] = json!(self.truncated);
        page["truncated"] = json!(end < total || self.truncated);
        if phrase.is_some() {
            page["match_offset"] = json!(found);
            page["search_complete"] = json!(!self.truncated);
        }
        Ok(page)
    }
}

fn validate_window(args: &Value) -> io::Result<()> {
    if args.get("records").is_some() && (!args["records"].is_object()
        || ["source_id", "search_phrase", "window_chars", "expected_title"].iter().any(|key| args.get(key).is_some())) {
        return Err(source_error("invalid_params", "Record queries require a URL and use a record offset. Omit text window arguments."));
    }
    if args.get("window_chars").is_some_and(|value|
        !value.as_u64().is_some_and(|size| (1..=WINDOW_CHARS as u64).contains(&size)))
    {
        return Err(source_error("invalid_params", "window_chars must be between 1 and 8000."));
    }
    if args.get("offset").is_some_and(|value| !value.is_u64())
        || args.get("source_id").is_some_and(|value| {
            !value
                .as_str()
                .is_some_and(|id| !id.is_empty() && id.len() <= 128)
        })
        || args.get("search_phrase").is_some_and(|value| {
            !value
                .as_str()
                .is_some_and(|phrase| !phrase.is_empty() && phrase.chars().count() <= 200)
        })
    {
        return Err(source_error("invalid_params", "Use a nonnegative character offset, a valid source_id, and a search_phrase of 1–200 characters."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn source_db() -> crate::webui::Database {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        crate::ui_store::initialize(&db).unwrap();
        crate::agent_host::DatabaseState::open(db).unwrap()
    }

    fn code(error: &io::Error) -> Option<String> {
        serde_json::from_str::<Value>(&error.to_string()).ok()?["error_code"]
            .as_str().map(str::to_owned)
    }
    fn page() -> Value {
        json!({"ok":true,"status":200,"text":"Readable source","content_type":"text/html"})
    }

    #[test]
    fn retained_extraction_survives_reopen_without_network_and_deletes_with_chat() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("sources.sqlite");
        let open = || {
            let db = rusqlite::Connection::open(&path).unwrap();
            crate::ui_store::initialize(&db).unwrap();
            crate::agent_host::DatabaseState::open(db).unwrap()
        };
        let cancelled = AtomicBool::new(false);
        let scope = source_scope("chat-one", "turn-one", &json!("main"), &json!({}));
        let db = open();
        let args = json!({"url":"https://example.com/durable"});
        let mut full = page();
        full["source_text"] = json!(format!("{}🌲needle", "é".repeat(9000)));
        full["source_truncated"] = json!(false);
        let first =
            progressive_stored(&db, "chat-one", &scope, &args, &cancelled, || Ok(full)).unwrap();
        assert!(first.get("source_text").is_none());
        assert_eq!(
            first["text"].as_str().unwrap().chars().count(),
            WINDOW_CHARS
        );
        let id = first["source_id"].clone();
        let compact = progressive_stored(
            &db, "chat-one", &scope, &json!({"source_id":id,"window_chars":2400}),
            &cancelled, || panic!("smaller windows must use retained text"),
        ).unwrap();
        assert_eq!(compact["text"].as_str().unwrap().chars().count(), 2400);
        assert_eq!(compact["next_offset"], 2400);
        drop(db);
        let db = open();
        let result = progressive_stored(
            &db,
            "chat-one",
            &scope,
            &json!({"source_id":id,"offset":9000}),
            &cancelled,
            || panic!("restart redownloaded source"),
        )
        .unwrap();
        assert_eq!(result["text"], "🌲needle");
        assert_eq!(result["source_id"], id);
        assert_eq!(result["source_cached"], true);
        assert!(progressive_stored(
            &db,
            "chat-two",
            &scope,
            &json!({"source_id":id}),
            &cancelled,
            || panic!("cross-chat lookup performed network")
        )
        .is_err());
        assert!(progressive_stored(
            &db,
            "chat-one",
            "changed-access",
            &json!({"source_id":id}),
            &cancelled,
            || panic!("access change performed network")
        )
        .is_err());
        erase_chat(&db.lock().unwrap(), "chat-one").unwrap();
        assert!(progressive_stored(
            &db,
            "chat-one",
            &scope,
            &json!({"source_id":id}),
            &cancelled,
            || panic!("deleted source performed network")
        )
        .is_err());
        for table in ["ui_documents", "ui_document_history"] {
            assert_eq!(
                db.lock()
                    .unwrap()
                    .query_row(
                        &format!("SELECT COUNT(*) FROM {table} WHERE kind=?"),
                        [SOURCE_KIND],
                        |row| row.get::<_, usize>(0)
                    )
                    .unwrap(),
                0
            );
        }
    }

    #[test]
    fn durable_source_retention_purges_old_records_and_history_together() {
        let db =
            crate::agent_host::DatabaseState::open(rusqlite::Connection::open_in_memory().unwrap())
                .unwrap();
        crate::ui_store::initialize(&db.lock().unwrap()).unwrap();
        let cancelled = AtomicBool::new(false);
        for index in 0..SOURCE_COUNT + 3 {
            progressive_stored(
                &db,
                "chat",
                "scope",
                &json!({"url":format!("https://example.com/{index}")}),
                &cancelled,
                || Ok(page()),
            )
            .unwrap();
        }
        for table in ["ui_documents", "ui_document_history"] {
            assert_eq!(
                db.lock()
                    .unwrap()
                    .query_row(
                        &format!("SELECT COUNT(*) FROM {table} WHERE kind=?"),
                        [SOURCE_KIND],
                        |row| row.get::<_, usize>(0)
                    )
                    .unwrap(),
                SOURCE_COUNT
            );
        }
    }

    #[test]
    fn retained_windows_and_phrase_search_use_unicode_offsets_without_redownload() {
        let scope = source_scope(
            "unicode-chat",
            &uuid::Uuid::new_v4().to_string(),
            &json!("main"),
            &json!({}),
        );
        let cancelled = AtomicBool::new(false);
        let args = json!({"url":"https://example.com/unicode"});
        let text = format!("{}🌲needle café終", "é".repeat(9000));
        let mut full = page();
        full["source_text"] = json!(text);
        full["source_truncated"] = json!(false);
        let db = source_db();
        let first = progressive_stored(&db, "chat", &scope, &args, &cancelled, || Ok(full)).unwrap();
        assert_eq!(
            first["text"].as_str().unwrap().chars().count(),
            WINDOW_CHARS
        );
        assert_eq!(first["next_offset"], WINDOW_CHARS);
        assert!(first.get("source_text").is_none());
        let id = first["source_id"].clone();
        let second = progressive_stored(
            &db, "chat", &scope,
            &json!({"source_id":id,"offset":9000}),
            &cancelled,
            || panic!("source window downloaded again"),
        )
        .unwrap();
        assert_eq!(second["text"], "🌲needle café終");
        assert!(second["next_offset"].is_null());
        let found = progressive_stored(
            &db, "chat", &scope,
            &json!({"source_id":id,"search_phrase":"needle"}),
            &cancelled,
            || panic!("search downloaded again"),
        )
        .unwrap();
        assert_eq!(found["match_offset"], 9001);
        assert_eq!(found["text"], "needle café終");
        let repeated =
            progressive_stored(&db, "chat", &scope, &args, &cancelled, || panic!("URL downloaded twice")).unwrap();
        assert_eq!(repeated["source_id"], id);
    }

    #[test]
    fn retained_sources_are_bounded_expire_and_reject_other_scopes() {
        let db = source_db();
        let cancelled = AtomicBool::new(false);
        let args = json!({"url":"https://example.com"});
        let mut full = page();
        full["source_text"] = json!("🌲".repeat(SOURCE_CHARS + 1));
        full["source_truncated"] = json!(false);
        let first = progressive_stored(&db, "chat", "scope-one", &args, &cancelled, || Ok(full)).unwrap();
        assert_eq!(first["source_total_chars"], SOURCE_CHARS);
        assert_eq!(first["source_truncated"], true);
        let by_id = json!({"source_id":first["source_id"]});
        assert_eq!(
            code(&progressive_stored(&db, "chat", "scope-two", &by_id, &cancelled, || panic!("cross-scope fetch")).unwrap_err()).as_deref(),
            Some("research_source_expired")
        );
        let missing = progressive_stored(
                &db, "chat", "scope-one",
                &json!({"source_id":first["source_id"],"search_phrase":"absent"}),
                &cancelled, || panic!("phrase search redownloaded"),
            ).unwrap();
        assert_eq!(missing["text"], "");
        assert_eq!(missing["search_complete"], false);
        assert!(missing["match_offset"].is_null());
        assert!(progressive_stored(
                &db, "chat", "scope-one",
                &json!({"source_id":first["source_id"],"url":"https://other.test"}),
                &cancelled, || panic!("URL mismatch fetched"),
            )
            .is_err());
        for index in 0..SOURCE_COUNT + 3 {
            progressive_stored(
                    &db, "chat", "scope-one",
                    &json!({"url":format!("https://example.com/{index}")}),
                    &cancelled, || Ok(page()),
                )
                .unwrap();
        }
        assert_eq!(db.lock().unwrap().query_row("SELECT COUNT(*) FROM ui_documents WHERE kind=?", [SOURCE_KIND], |row| row.get::<_, usize>(0)).unwrap(), SOURCE_COUNT);
        assert!(progressive_stored(&db, "chat", "scope-one", &by_id, &cancelled, || panic!("evicted source fetched")).is_err());
    }

    #[test]
    fn retained_source_identity_is_scoped_to_chat_turn_agent_and_access() {
        let db = source_db();
        let cancelled = AtomicBool::new(false);
        let scope = source_scope(
            "chat-one",
            "turn-one",
            &json!("main"),
            &json!({"profile":"public"}),
        );
        let result = progressive_stored(&db, "chat", &scope, &json!({"url":"https://example.com"}), &cancelled, || Ok(page()))
            .unwrap();
        let args = json!({"source_id":result["source_id"]});
        for other in [
            source_scope(
                "chat-two",
                "turn-one",
                &json!("main"),
                &json!({"profile":"public"}),
            ),
            source_scope(
                "chat-one",
                "turn-two",
                &json!("main"),
                &json!({"profile":"public"}),
            ),
            source_scope(
                "chat-one",
                "turn-one",
                &json!("worker"),
                &json!({"profile":"public"}),
            ),
            source_scope(
                "chat-one",
                "turn-one",
                &json!("main"),
                &json!({"profile":"changed"}),
            ),
        ] {
            assert_eq!(
                code(&progressive_stored(&db, "chat", &other, &args, &cancelled, || panic!("changed scope fetched")).unwrap_err()).as_deref(),
                Some("research_source_expired")
            );
        }
        assert!(progressive_stored(&db, "chat", &scope, &args, &cancelled, || panic!("retained source fetched")).is_ok());
    }

    #[test]
    fn structured_offsets_are_not_reinterpreted_as_text_offsets() {
        let db = source_db();
        let cancelled = AtomicBool::new(false);
        let feed = json!({"format":"rss","text":"RSS article index","items":[{"title":"Release news"}]});
        assert_eq!(
            progressive_stored(
                    &db, "chat", "scope",
                    &json!({"url":"https://example.com/jobs","offset":20}),
                    &cancelled, || Ok(feed.clone())
                )
                .unwrap(),
            feed
        );
        assert_eq!(db.lock().unwrap().query_row("SELECT COUNT(*) FROM ui_documents WHERE kind=?", [SOURCE_KIND], |row| row.get::<_, usize>(0)).unwrap(), 0);
        let query = json!({"array_pointer":"/catalog","fields":{"label":"/title"}});
        let args = json!({"url":"https://example.com/catalog","records":query,"offset":20});
        let page = json!({"format":"json_records","text":"Structured JSON records","records":{"offset":20,"next_offset":40}});
        assert!(validate_window(&args).is_ok());
        assert_eq!(progressive_stored(&db, "chat", "scope", &args, &cancelled, || Ok(page.clone())).unwrap(), page);
        assert_eq!(db.lock().unwrap().query_row("SELECT COUNT(*) FROM ui_documents WHERE kind=?", [SOURCE_KIND], |row| row.get::<_, usize>(0)).unwrap(), 0);
        let mut incompatible = args;
        incompatible["source_id"] = json!("stored-source");
        assert!(validate_window(&incompatible).is_err());
    }

    #[test]
    fn unsuccessful_reads_remain_raw_and_allow_repeated_fetches() {
        let db = source_db();
        let cancelled = AtomicBool::new(false);
        let args = json!({"url":"https://example.com/unavailable"});
        for expected in [
            json!({"ok":false,"status":404,"text":"Missing"}),
            json!({"ok":true,"status":200,"text":" ","content_type":"text/html"}),
        ] {
            let mut calls = 0;
            for _ in 0..2 {
                let actual = progressive_stored(&db, "chat", "scope", &args, &cancelled, || {
                    calls += 1;
                    let mut page = expected.clone();
                    page["source_text"] = page["text"].clone();
                    page["source_truncated"] = json!(false);
                    Ok(page)
                }).unwrap();
                assert_eq!(actual, expected);
            }
            assert_eq!(calls, 2);
        }
        for kind in [io::ErrorKind::Other, io::ErrorKind::TimedOut, io::ErrorKind::Interrupted] {
            for _ in 0..2 {
                let error = progressive_stored(&db, "chat", "scope", &args, &cancelled, || {
                    Err(io::Error::new(kind, "raw backend failure"))
                }).unwrap_err();
                assert_eq!(error.kind(), kind);
                assert_eq!(error.to_string(), "raw backend failure");
            }
        }
        assert_eq!(db.lock().unwrap().query_row("SELECT COUNT(*) FROM ui_documents WHERE kind=?", [SOURCE_KIND], |row| row.get::<_, usize>(0)).unwrap(), 0);
    }

    #[test]
    fn cancelled_reads_do_not_dispatch_or_retain_results() {
        let db = source_db();
        let cancelled = AtomicBool::new(true);
        let args = json!({"url":"https://example.com/cancelled"});
        assert_eq!(progressive_stored(&db, "chat", "scope", &args, &cancelled, || {
            panic!("cancelled read dispatched")
        }).unwrap_err().kind(), io::ErrorKind::Interrupted);
        cancelled.store(false, Ordering::Release);
        assert_eq!(progressive_stored(&db, "chat", "scope", &args, &cancelled, || {
            cancelled.store(true, Ordering::Release);
            Ok(page())
        }).unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(db.lock().unwrap().query_row("SELECT COUNT(*) FROM ui_documents WHERE kind=?", [SOURCE_KIND], |row| row.get::<_, usize>(0)).unwrap(), 0);
    }

}
