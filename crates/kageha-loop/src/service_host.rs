//! Local memory composition and owner profile routes.
use crate::{server, webui::Database};
use kageha_core::contracts::*;
use kageha_workspace::memory::sqlite::SqliteMemory;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};
use crate::http::{Method, Request};
pub struct Host {
    memory: Arc<SqliteMemory>,
    legacy_configuration: bool,
}
static HOSTS: OnceLock<Mutex<HashMap<PathBuf, Arc<Host>>>> = OnceLock::new();
fn err(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}
impl Host {
    fn open(root: PathBuf) -> io::Result<Self> {
        let memory = Arc::new(SqliteMemory::open_local(&root.join("local.sqlite")).map_err(err)?);
        // Old destinations are never contacted or resolved through credential references.
        let legacy_configuration = match std::fs::read(root.join("providers.json")) {
            Ok(bytes) => !serde_json::from_slice::<Value>(&bytes)?.as_object()
                .ok_or_else(|| err("Invalid provider configuration"))?.is_empty(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        Ok(Self { memory, legacy_configuration })
    }
}
pub fn get(db: &Database) -> io::Result<Arc<Host>> {
    host_at(db, "memory")
}

fn host_at(db: &Database, component: &str) -> io::Result<Arc<Host>> {
    let path = {
        let db = db.lock().map_err(err)?;
        Path::new(
            db.path()
                .ok_or_else(|| err("Persistent state is required for services"))?,
        )
        .parent()
        .ok_or_else(|| err("State directory unavailable"))?
        .join("components").join(component)
    };
    let mut hosts = HOSTS.get_or_init(Default::default).lock().map_err(err)?;
    if let Some(host) = hosts.get(&path) {
        return Ok(host.clone());
    }
    let host = Arc::new(Host::open(path.clone())?);
    hosts.insert(path, host.clone());
    Ok(host)
}
pub fn tool(
    db: &Database,
    workspace: &Path,
    chat: &str,
    actor: &str,
    turn: &str,
    call: &Value,
    cancel: &std::sync::atomic::AtomicBool,
) -> io::Result<String> {
    use kageha_core::contracts::execution::{Control, ToolCall, ToolContext, ToolPort};
    // Durable notes are reusable across turns. Apply the same secret boundary as
    // learned lessons before dispatch, including both the searchable ID and body.
    // An empty/unconfigured vault returns an empty set; a configured vault that
    // cannot be inspected fails closed. Never include the rejected content in an error.
    if call["name"] == "memory_put" {
        check_memory_note(call, &crate::ui_secret_scan::VaultSecrets::new(db))?;
    }
    let mailbox = crate::ui_email::memory_scope(db, chat, turn)?;
    let is_email_scoped = mailbox.is_some();
    let host = if is_email_scoped { host_at(db, "email-memory")? } else { get(db)? };
    let adapter = kageha_execution::tools::memory::MemoryTools::fixed(
        host.memory.clone(),
        MemoryAccess {
            actor: if is_email_scoped { "kageha-email".into() } else { actor.into() },
            namespace: mailbox.unwrap_or_else(|| kageha_execution::tools::memory::workspace_namespace(workspace)),
        },
    )?;
    let is_search = call["name"] == "memory_search";
    let query = call["arguments"]["query"].as_str().unwrap_or("").to_string();
    let call: ToolCall = serde_json::from_value(call.clone())?;
    let mut content = adapter
        .execute_in(&ToolContext { session: actor.into(), turn: turn.into() }, &call, &Control { cancelled: cancel, deadline: None })
        .map(|r| r.content)?;
    if is_search && !is_email_scoped {
        if let Some(entry) = owner_profile_search_entry(db, &query) {
            if let Ok(mut parsed) = serde_json::from_str::<Value>(&content) {
                if let Some(arr) = parsed.get_mut("value").and_then(Value::as_array_mut) {
                    arr.insert(0, entry);
                    if let Ok(updated) = serde_json::to_string(&parsed) { content = updated; }
                }
            }
        }
    }
    Ok(content)
}

pub(crate) fn format_owner_profile(profile: &Value) -> Vec<String> {
    let Some(obj) = profile.as_object() else { return Vec::new() };
    [("name", "Name"), ("timezone", "Timezone"), ("communication", "Communication style"), ("preferences", "Preferences"), ("contacts", "Contacts"), ("notes", "Notes & preferences")]
        .into_iter()
        .filter_map(|(k, label)| match obj.get(k)? {
            Value::String(s) if !s.trim().is_empty() => Some(format!("- {label}: {}", s.trim())),
            v @ (Value::Object(_) | Value::Array(_)) => Some(format!("- {label}: {v}")),
            _ => None,
        })
        .collect()
}

fn owner_profile_search_entry(db: &Database, query: &str) -> Option<Value> {
    let lines = format_owner_profile(&owner_profile_get(db).ok().flatten()?);
    if lines.is_empty() { return None; }
    let body = lines.join("\n");
    let body_lower = body.to_ascii_lowercase();
    let q_lower = query.to_ascii_lowercase();
    let mut tokens = q_lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| t.len() >= 2).peekable();
    let matched = tokens.peek().is_none() || tokens.any(|t| {
        matches!(t, "owner" | "profile" | "preference" | "preferences" | "setting" | "settings" | "about" | "remember") || body_lower.contains(t)
    });
    matched.then(|| json!({"id": "owner-profile", "namespace": "owner-profile", "body": body, "read_only": true}))
}

fn check_memory_note(call: &Value, source: &dyn kageha_workspace::secrets::SecretSource) -> io::Result<()> {
    for field in ["id", "body"] {
        if let Some(text) = call["arguments"][field].as_str() {
            if let Some(finding) = kageha_workspace::secrets::contains_secret(text, source) {
                let (code, summary) = if finding.kind == kageha_workspace::secrets::VAULT_UNAVAILABLE {
                    ("memory_vault_unavailable", "The credential vault could not be checked. Continue the task without saving this note.")
                } else {
                    ("memory_secret_rejected", "The note contains credential-like material. Save only the reusable fact in plain language, with no passwords, tokens or opaque identifiers.")
                };
                return Err(crate::ui_tools::tool_error(io::ErrorKind::PermissionDenied, code, false, summary));
            }
        }
    }
    Ok(())
}

const OWNER_PROFILE_KEYS: &[&str] = &["name", "timezone", "communication", "preferences", "contacts", "notes", "private_facts"];
const OWNER_PROFILE_MAX_BYTES: usize = 4096;

fn check_profile_secrets(value: &Value, source: &dyn kageha_workspace::secrets::SecretSource) -> io::Result<()> {
    match value {
        Value::String(text) => {
            if let Some(finding) = kageha_workspace::secrets::contains_secret(text, source) {
                let message = if finding.kind == kageha_workspace::secrets::VAULT_UNAVAILABLE {
                    "The credential vault could not be checked; cannot save owner profile."
                } else {
                    "Owner profile contains credential-like material. Save only plain preferences without passwords, tokens, or secrets."
                };
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, message));
            }
        }
        Value::Array(items) => {
            for item in items {
                check_profile_secrets(item, source)?;
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                check_profile_secrets(&Value::String(k.clone()), source)?;
                check_profile_secrets(v, source)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn owner_profile_get(db: &Database) -> io::Result<Option<Value>> {
    let conn = db.lock().map_err(err)?;
    crate::ui_store::get(&conn, "setting", "owner-profile").map_err(err)
}

enum ProfilePutError { Conflict { current_revision: i64, current_profile: Value }, Io(io::Error) }
impl From<io::Error> for ProfilePutError { fn from(e: io::Error) -> Self { Self::Io(e) } }

#[allow(dead_code)]
pub fn owner_profile_put(db: &Database, payload: &Value) -> io::Result<Value> {
    owner_profile_put_checked(db, payload, &crate::ui_secret_scan::VaultSecrets::new(db)).map_err(|e| match e {
        ProfilePutError::Conflict { current_revision, .. } => io::Error::new(io::ErrorKind::AlreadyExists, format!("Owner profile revision conflict (current revision {current_revision})")),
        ProfilePutError::Io(e) => e,
    })
}

fn owner_profile_put_checked(
    db: &Database, payload: &Value, source: &dyn kageha_workspace::secrets::SecretSource,
) -> std::result::Result<Value, ProfilePutError> {
    let obj = payload.as_object().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Owner profile must be a JSON object"))?;
    let expected_revision = obj.get("expected_revision").and_then(|v| v.as_i64());
    let mut sanitized = serde_json::Map::new();
    for (key, value) in obj {
        if key == "expected_revision" { continue; }
        if key == "revision" {
            if let Some(rev) = value.as_i64().filter(|r| *r >= 0) { sanitized.insert("revision".into(), json!(rev)); }
            continue;
        }
        if !OWNER_PROFILE_KEYS.contains(&key.as_str()) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("Unsupported owner profile field: {key}")).into());
        }
        if !value.is_null() { sanitized.insert(key.clone(), value.clone()); }
    }
    let provisional = Value::Object(sanitized.clone());
    if provisional.to_string().len() > OWNER_PROFILE_MAX_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("Owner profile exceeds {OWNER_PROFILE_MAX_BYTES} bytes")).into());
    }
    check_profile_secrets(&provisional, source)?;
    let conn = db.lock().map_err(err)?;
    let current = crate::ui_store::get(&conn, "setting", "owner-profile").map_err(err)?;
    let current_rev = current.as_ref().and_then(|v| v.get("revision").and_then(|r| r.as_i64())).unwrap_or(0);
    if let Some(exp) = expected_revision {
        if exp != current_rev {
            return Err(ProfilePutError::Conflict { current_revision: current_rev, current_profile: current.unwrap_or(Value::Null) });
        }
        sanitized.insert("revision".into(), json!(current_rev + 1));
    } else if !sanitized.contains_key("revision") {
        sanitized.insert("revision".into(), json!(current_rev + 1));
    }
    Ok(crate::ui_store::put(&conn, "setting", "owner-profile", Value::Object(sanitized)).map_err(err)?)
}

pub fn owner_profile_delete(db: &Database) -> io::Result<()> {
    let conn = db.lock().map_err(err)?;
    conn.execute(
        "DELETE FROM ui_documents WHERE kind=? AND id=?",
        rusqlite::params!["setting", "owner-profile"],
    )
    .map_err(err)?;
    Ok(())
}

pub fn handle_owner_profile(mut request: Request, db: &Database) -> io::Result<()> {
    use io::ErrorKind::*;
    match request.method() {
        Method::Get => {
            let res = owner_profile_get(db)
                .map(|profile| (200, json!({"profile":profile})))
                .map_err(|error| (500, error.to_string()));
            crate::ui_agents::respond_api(request, res)
        }
        Method::Put | Method::Post => {
            let body = match crate::webui::body(&mut request) {
                Ok(b) => b,
                Err(_) => return crate::ui_agents::respond_api(request, Err((400, "Invalid JSON request".into()))),
            };
            match owner_profile_put_checked(db, &body, &crate::ui_secret_scan::VaultSecrets::new(db)) {
                Ok(profile) => crate::ui_agents::respond_api(request, Ok((200, json!({"profile": profile})))),
                Err(ProfilePutError::Conflict { current_revision, current_profile }) => {
                    crate::ui_agents::respond_api(
                        request,
                        Ok((
                            409,
                            json!({
                                "error": "Your remembered facts were updated on another device. Reloading the latest version before saving.",
                                "conflict": true,
                                "current_revision": current_revision,
                                "current_profile": current_profile,
                            }),
                        )),
                    )
                }
                Err(ProfilePutError::Io(error)) => crate::ui_agents::respond_api(
                    request,
                    Err(crate::ui_agents::io_api_error(error, &[(PermissionDenied, 403), (InvalidInput, 400)])),
                ),
            }
        }
        Method::Delete => {
            let res = owner_profile_delete(db)
                .map(|()| (200, json!({"deleted":true})))
                .map_err(|error| (500, error.to_string()));
            crate::ui_agents::respond_api(request, res)
        }
        _ => crate::ui_agents::respond_api(request, Err((405, "Method not allowed".into()))),
    }
}

#[cfg(test)]
mod autonomous_memory_tests {
    use super::*;
    use crate::native_chat::ToolHost;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn memory_note_secret_checks_cover_ids_and_unavailable_vault() {
        use kageha_workspace::secrets::SecretSource;
        use zeroize::Zeroizing;
        struct Vault(bool);
        impl SecretSource for Vault {
            fn values(&self) -> io::Result<Vec<Zeroizing<String>>> {
                if self.0 { Ok(vec![Zeroizing::new("private-vault-canary-7421".into())]) }
                else { Err(io::Error::other("locked")) }
            }
        }
        for args in [json!({"id":"private-vault-canary-7421","body":"ordinary"}),
            json!({"id":"normal","body":"private-vault-canary-7421"})] {
            let err = check_memory_note(&json!({"arguments":args}), &Vault(true)).unwrap_err();
            assert!(!err.to_string().contains("private-vault-canary-7421"));
        }
        assert!(check_memory_note(&json!({"arguments":{"id":"safe","body":"Use cargo test"}}), &Vault(false)).is_err());
        assert!(check_memory_note(&json!({"arguments":{"id":"safe","body":"Use cargo test"}}), &Vault(true)).is_ok());
    }

    #[test]
    fn notes_survive_turns_without_crossing_scopes_or_storing_secrets() {
        let fixture = crate::audited_session_tests::Fixture::new();
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("project");
        let other = root.path().join("other");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&other).unwrap();
        let cancel = AtomicBool::new(false);
        let call = |turn: &str, actor: &str, folder: &Path, name: &str, args: Value| {
            let request = json!({"id":format!("{turn}-{name}"),"name":name,"arguments":args});
            tool(&fixture.db, folder, "ordinary-chat", actor, turn, &request, &cancel)
        };
        let saved = call("first", "main", &workspace, "memory_put",
            json!({"id":"build-preference","body":"The project uses cargo nextest for integration checks."})).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&saved).unwrap()["value"]["body"], "The project uses cargo nextest for integration checks.");
        let found: Value = serde_json::from_str(&call("second", "main", &workspace, "memory_search",
            json!({"query":"nextest"})).unwrap()).unwrap();
        assert_eq!(found["value"].as_array().unwrap().len(), 1);
        assert_eq!(found["value"][0]["id"], "build-preference");
        for (actor, folder) in [("other-agent", workspace.as_path()), ("main", other.as_path())] {
            let result: Value = serde_json::from_str(&call("second", actor, folder, "memory_search",
                json!({"query":"nextest"})).unwrap()).unwrap();
            assert!(result["value"].as_array().unwrap().is_empty());
        }
        let secret = "password = PRIVATE-MEMORY-CANARY-8675309";
        let error = call("secret", "main", &workspace, "memory_put", json!({"id":"bad","body":secret})).unwrap_err();
        assert!(!error.to_string().contains(secret));
        let denied = fixture.tools(json!({"id":"main","tool_policy":{"deny":["memory_put"]}}));
        assert!(denied.invoke(&json!({"id":"denied","name":"memory_put","arguments":{"id":"denied","body":"Do not persist this"}})).is_err());
        for id in ["bad", "denied"] {
            let result: Value = serde_json::from_str(&call("after", "main", &workspace, "memory_get", json!({"id":id})).unwrap()).unwrap();
            assert!(result["value"].is_null(), "{id} was stored");
        }
    }

    #[test]
    fn corrections_and_forget_are_visible_to_another_turn() {
        let fixture = crate::audited_session_tests::Fixture::new();
        let workspace = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let call = |turn: &str, name: &str, arguments: Value| {
            let request = json!({"id":format!("{turn}-{name}"),"name":name,"arguments":arguments});
            tool(&fixture.db, workspace.path(), "ordinary-chat", "main", turn, &request, &cancel)
                .map(|result| serde_json::from_str::<Value>(&result).unwrap())
        };
        let id = "clinic-visit";
        let old = call("save", "memory_put", json!({"id":id,"body":"The clinic appointment is at 2:30 p.m.","expected_revision":0})).unwrap();
        let old_revision = old["value"]["revision"].as_u64().unwrap();
        let corrected = call("correct", "memory_put", json!({"id":id,"body":"The clinic appointment is at 4:15 p.m.","expected_revision":old_revision})).unwrap();
        let corrected_revision = corrected["value"]["revision"].as_u64().unwrap();
        let found = call("new-chat", "memory_search", json!({"query":"clinic appointment"})).unwrap();
        assert_eq!(found["value"].as_array().unwrap().len(), 1);
        assert_eq!(found["value"][0]["body"], "The clinic appointment is at 4:15 p.m.");
        assert!(call("stale-forget", "memory_delete", json!({"id":id,"expected_revision":old_revision})).is_err());
        assert_eq!(call("current-chat", "memory_get", json!({"id":id})).unwrap()["value"]["revision"], corrected_revision);
        call("forget", "memory_delete", json!({"id":id,"expected_revision":corrected_revision})).unwrap();
        assert!(call("after", "memory_get", json!({"id":id})).unwrap()["value"].is_null());
        assert!(call("after", "memory_search", json!({"query":"clinic appointment"})).unwrap()["value"].as_array().unwrap().is_empty());
    }

    #[test]
    fn owner_profile_validates_secrets_size_and_persists() {
        let fixture = crate::audited_session_tests::Fixture::new();
        assert!(owner_profile_get(&fixture.db).unwrap().is_none());

        // Rejects unknown fields
        let err = owner_profile_put(&fixture.db, &json!({"name": "Rakesh", "unknown_key": 1})).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Rejects oversize payloads
        let big = "a".repeat(OWNER_PROFILE_MAX_BYTES + 10);
        let err = owner_profile_put(&fixture.db, &json!({"notes": big})).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Rejects secret material without echoing it
        let secret = "password = SUPER-SECRET-OWNER-CANARY-9911";
        let err = owner_profile_put(&fixture.db, &json!({"notes": secret})).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(!err.to_string().contains(secret));

        // Saves a valid profile
        let saved = owner_profile_put(&fixture.db, &json!({
            "name": "Rakesh",
            "timezone": "America/Toronto",
            "communication": "Keep replies concise and direct",
            "preferences": {"seating": "window"}
        })).unwrap();
        assert_eq!(saved["name"], "Rakesh");
        assert_eq!(owner_profile_get(&fixture.db).unwrap().unwrap()["timezone"], "America/Toronto");

        // memory_search surfaces matching owner-profile facts; atomic expected_revision + private_facts disclosure guard
        let ws = tempfile::tempdir().unwrap();
        let search_out: Value = serde_json::from_str(&tool(&fixture.db, ws.path(), "ordinary-chat", "main", "t-profile",
            &json!({"id":"s1","name":"memory_search","arguments":{"query":"owner profile seating"}}), &AtomicBool::new(false)).unwrap()).unwrap();
        assert!(search_out["value"].as_array().is_some_and(|a| a.iter().any(|x| x["id"] == "owner-profile" && x["body"].as_str().unwrap_or("").contains("window"))));

        assert_eq!(owner_profile_put(&fixture.db, &json!({"name": "Rakesh", "expected_revision": 1, "private_facts": ["Dr. Patel oncology follow-up Tuesday 2pm"]})).unwrap()["revision"], 2);
        assert_eq!(owner_profile_put(&fixture.db, &json!({"name": "Stale", "expected_revision": 1})).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let facts = crate::ui_approvals::owner_profile_private_facts(&fixture.db.lock().unwrap());
        assert!(facts.iter().any(|f| f.contains("Dr. Patel oncology")));
        assert!(crate::ui_approvals::compose_scoped_disclosure(&["Tuesday 4pm".into()], &["Tuesday 4pm".into()], &facts, "Dr. Patel oncology follow-up is at 2pm.", &[]).is_err());
        assert!(crate::ui_approvals::compose_scoped_disclosure(&["Tuesday 4pm".into()], &["Tuesday 4pm".into()], &facts, "Tuesday at 4pm works for our supplier call.", &[]).is_ok());

        // Delete removes profile cleanly
        owner_profile_delete(&fixture.db).unwrap();
        assert!(owner_profile_get(&fixture.db).unwrap().is_none());
    }
}
pub fn handle(request: Request, db: &Database) -> io::Result<()> {
    let path = request.url().split('?').next().unwrap_or("");
    if path != "/api/services" || request.method() != &Method::Get {
        server::response(request, 410, json!({"error":"Memory is local-only; provider replacement and remote memory routes have been retired."}));
    } else {
        match get(db).and_then(|host| Ok(json!({
            "bindings":[host.memory.binding().map_err(err)?],
            "supported_replacement_components":[],
            "connection_errors": if host.legacy_configuration {
                json!({"legacy_configuration":"providers.json is no longer supported; only local.sqlite is used. Export any retired provider data before removing its configuration."})
            } else { json!({}) }
        }))) {
            Ok(value) => server::response(request, 200, value),
            Err(e) => server::response(request, 500, json!({"error":e.to_string()})),
        }
    }
    Ok(())
}
