//! Thin compatibility adapter over the independently owned declarative registry.
use crate::{
    server,
    ui_store::{self as store, db_error, ApiResult},
    webui::{self, Database},
};
use kageha_workspace::skills::{
    registry::{Record, Registry},
    Package,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use crate::http::{Method, Request};
pub(crate) fn handles(path: &str) -> bool {
    matches!(
        path,
        "/api/extensions/skills"
            | "/api/skills/install"
            | "/api/knowledge/skill"
            | "/api/knowledge"
    )
}
/// The Host's skill registry, with legacy skills adopted.
pub(crate) fn owned(db: &Database) -> ApiResult<Registry> {
    let (path, legacy) = {
        let db = db.read_lock().map_err(db_error)?;
        let path = Path::new(
            db.path()
                .ok_or((500, "Persistent skill state required".into()))?,
        )
        .to_owned();
        let has_legacy: bool = db
            .query_row("SELECT EXISTS(SELECT 1 FROM ui_documents WHERE kind='skill')", [], |r| r.get(0))
            .unwrap_or(false);
        let legacy = if has_legacy {
            store::list(&db, "skill").map_err(db_error)?
        } else {
            Vec::new()
        };
        (path, legacy)
    };
    let mut registry = Registry::open(
        &path
            .parent()
            .unwrap()
            .join("components/skills/registry.sqlite"),
    )
    .map_err(db_error)?;
    let source = format!("native-ui:{}", path.display());
    for value in legacy {
        let name = store::text(&value, "name", 64)?;
        let content = value["content"]
            .as_str()
            .ok_or((409, "Legacy skill instructions are missing".into()))?;
        let package = Package::plain(name, content).map_err(|e| (409, e.to_string()))?;
        if package.skill.name != name {
            return Err((
                409,
                "Legacy skill identity conflicts with its manifest".into(),
            ));
        }
        let digest = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&value).map_err(db_error)?)
        );
        registry
            .adopt_with_snapshot(
                &source,
                &digest,
                &package,
                value["pinned"] == true,
                value["archived"] == true,
                &value,
            )
            .map_err(|e| (409, e.to_string()))?;
    }
    Ok(registry)
}

/// Loads a shipped skill locally, keeping user edits and lifecycle choices intact.
pub(crate) fn sync_bundled_skill(db: &Database, root: &Path, name: &str) -> std::io::Result<()> {
    let origin = format!("bundled:{name}@");
    let resources = kageha_core::resources::Resources::open(root)?;
    let directory = match resources.directory(Path::new("skills").join(name).as_path()) {
        Ok(directory) => directory,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let package = Package::read(
        &directory,
        &kageha_core::contracts::execution::Control {
            cancelled: &AtomicBool::new(false),
            deadline: None,
        },
    )?;
    if package.skill.name != name {
        return Err(std::io::Error::other("Bundled skill name does not match its directory"));
    }
    let mut registry = owned(db).map_err(|(_, error)| std::io::Error::other(error))?;
    let revision = match registry.get(name)? {
        None => 0,
        Some(record)
            if !record.deleted
                && !record.degraded
                && record.package_sha256 != package.sha256
                // Edits retain the source but change the package digest.
                && record.source.strip_prefix(&origin) == Some(record.package_sha256.as_str()) =>
        {
            record.revision
        }
        Some(_) => return Ok(()),
    };
    registry.install(&package, &format!("{origin}{}", package.sha256), Some(revision))?;
    Ok(())
}

fn row(registry: &Registry, record: Record) -> ApiResult<Value> {
    let text = registry_instruction(registry, &record)?;
    Ok(
        json!({"name":record.skill.name,"description":record.skill.description,"content":text,"revision":record.revision,"content_sha256":record.skill.content_sha256,"package_sha256":record.package_sha256,"origin":record.source,"source":record.source,"plugin":"","plugin_enabled":true,"editable":true,"can_pin":true,"pinned":record.pinned,"archived":record.archived,"peer_shareable":record.required_runtimes.is_empty()&&record.skill.peer_shareable(),"required_runtimes":record.required_runtimes,"allowed_tools":record.skill.allowed_tools,"triggers":record.skill.triggers,"paths":record.skill.paths,"disable_model_invocation":record.skill.disable_model_invocation,"degraded":record.degraded,"restored_from":record.restored_from}),
    )
}
fn registry_instruction(registry: &Registry, record: &Record) -> ApiResult<String> {
    // Archived skills are still editable/listable; their package snapshot is in
    // the version journal. Ordinary tool resource reads remain active-only.
    registry.instructions(&record.skill.name).map_err(db_error)
}
fn in_scope(persona: &Value, name: &str) -> bool {
    persona["id"] == "main" || persona["skills_restricted_to_pinned"] != true
        || persona["pinned_skills"].as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == name))
}

/// Helper runtimes the `shell` tool provides through the Toolchain_Cache. A skill that
/// needs another runtime stays unavailable.
const SHELL_RUNTIMES: &[&str] = &["python", "node", "bash"];

/// Whether the turn can run the helper scripts of `record`: it needs none, or `shell`
/// is in the turn's tool list (`shell`) and provides every runtime it needs.
pub(crate) fn runtimes_available(record: &Record, shell: bool) -> bool {
    record.required_runtimes.iter()
        .all(|runtime| shell && SHELL_RUNTIMES.contains(&runtime.as_str()))
}

/// Whether `record` is offered to the model in the catalog and discovery: active, model
/// invocation allowed, runnable in this turn, in the agent's scope, and not degraded
/// (Requirement 16.5). Degraded skills stay listed for the user.
fn suggested(record: &Record, persona: &Value, shell: bool) -> bool {
    !record.archived && !record.skill.disable_model_invocation && !record.degraded
        && runtimes_available(record, shell) && in_scope(persona, &record.skill.name)
}

/// The skills offered to the model (discovery, learned context): name and description.
/// `shell` is whether the turn lists the `shell` tool.
pub(crate) fn model_catalog_for(db: &Database, persona: &Value, shell: bool) -> ApiResult<Vec<(String, String)>> {
    Ok(owned(db)?.list().map_err(db_error)?.into_iter()
        .filter(|record| suggested(record, persona, shell))
        .map(|record| (record.skill.name, record.skill.description.chars().take(300).collect()))
        .take(64)
        .collect())
}

/// A skill read by the model through `skill_read`.
pub(crate) struct LoadedSkill {
    pub text: String,
    pub dependencies: Vec<String>,
}

/// Resolve an authorized, active, non-degraded skill pinned to an optional exact revision.
/// Used by Phase 1+2 Skill-on-Reflex bindings so archived/deleted/edited skills fail closed.
pub(crate) fn resolve_pinned_skill(
    db: &Database,
    persona: &Value,
    name: &str,
    expected_revision: Option<u64>,
    shell: bool,
) -> ApiResult<(u64, String)> {
    if !kageha_workspace::skills::valid_name(name) {
        return Err((400, "Invalid skill name".into()));
    }
    let registry = owned(db)?;
    let record = registry
        .get(name)
        .map_err(db_error)?
        .filter(|r| !r.deleted && r.skill.name == name && suggested(r, persona, shell))
        .ok_or_else(|| (403, format!("Skill '{name}' is unavailable, archived, or outside authorized scope")))?;
    if let Some(exp) = expected_revision {
        if record.revision != exp {
            return Err((409, format!("Pinned skill '{name}' changed from rev {exp} to rev {}; re-verify reflex", record.revision)));
        }
    }
    let loaded = format_loaded_skill(&registry, &record).map_err(db_error)?;
    Ok((record.revision, loaded.text))
}

/// The instructions and file list of `name` for `skill_read`. A degraded skill can still
/// be read by name; its active revision is the restored passing one.
pub(crate) fn load_for_model(db: &Database, persona: &Value, name: &str, shell: bool) -> std::io::Result<LoadedSkill> {
    let registry = owned(db).map_err(|(_, error)| std::io::Error::other(error))?;
    load_record_for_model(&registry, persona, name, shell)
}

fn load_record_for_model(
    registry: &Registry,
    persona: &Value,
    name: &str,
    shell: bool,
) -> std::io::Result<LoadedSkill> {
    let record = registry.get(name)?
        .filter(|record| !record.deleted && !record.archived
            && !record.skill.disable_model_invocation && runtimes_available(record, shell)
            && in_scope(persona, name))
        .ok_or_else(|| {
            let available: Vec<String> = registry.list().unwrap_or_default().into_iter()
                .filter(|r| !r.archived && !r.skill.disable_model_invocation
                    && runtimes_available(r, shell) && in_scope(persona, &r.skill.name))
                .map(|r| r.skill.name)
                .take(12)
                .collect();
            let message = if available.is_empty() {
                "Skill is not available to this agent".to_owned()
            } else {
                format!("Skill is not available to this agent. Available skills: {}", available.join(", "))
            };
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, message)
        })?;
    format_loaded_skill(registry, &record)
}

fn format_loaded_skill(
    registry: &Registry,
    record: &kageha_workspace::skills::registry::Record,
) -> std::io::Result<LoadedSkill> {
    let dependencies = record.skill.metadata["tool_dependencies"].as_array().into_iter().flatten()
        .filter_map(Value::as_str).take(16).map(str::to_owned).collect();
    let mut text = format!("Skill {} (resources: skills/{}/):\n{}",
        record.skill.name, record.skill.name, record.skill.body);
    // Resource files are read with read_file at their skills/<name>/<path> handle.
    let files: Vec<_> = registry.resource_paths(&record.skill.name)?.into_iter()
        .filter(|path| path != "SKILL.md")
        .map(|path| format!("skills/{}/{path}", record.skill.name)).collect();
    if !files.is_empty() {
        text.push_str(&format!("\n\nSkill files (read with read_file): {}", files.join(", ")));
    }
    Ok(LoadedSkill { text, dependencies })
}

/// Loads all eligible pinned skills for a turn using a single registry handle and
/// pinned-only SQLite query (no full-catalog deserialization or registry reopens).
pub(crate) fn load_pinned_for_turn(db: &Database, persona: &Value, shell: bool) -> std::io::Result<Vec<LoadedSkill>> {
    let registry = owned(db).map_err(|(_, error)| std::io::Error::other(error))?;
    let persona_pins: Vec<&str> = persona["pinned_skills"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut loaded = Vec::new();
    for record in registry.list_pinned(&persona_pins)? {
        if record.archived
            || record.skill.disable_model_invocation
            || !runtimes_available(&record, shell)
            || !in_scope(persona, &record.skill.name)
        {
            continue;
        }
        if let Ok(skill) = format_loaded_skill(&registry, &record) {
            loaded.push(skill);
        }
    }
    Ok(loaded)
}

/// A skill file for `read_file` at `skills/<name>/<path>`. `shell` is whether the turn
/// lists the `shell` tool, which runs helper scripts.
pub(crate) fn resource(db: &Database, persona: &Value, path: &str, shell: bool) -> std::io::Result<String> {
    let rest = path
        .strip_prefix("skills/")
        .ok_or_else(|| std::io::Error::other("Invalid skill resource handle"))?;
    let (name, relative) = rest
        .split_once('/')
        .ok_or_else(|| std::io::Error::other("Skill resource path required"))?;
    let registry = owned(db).map_err(|(_, e)| std::io::Error::other(e))?;
    let record = registry
        .get(name)?
        .ok_or_else(|| std::io::Error::other("Skill is missing"))?;
    if !in_scope(persona, name) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Skill is outside this agent's configured scope",
        ));
    }
    if !runtimes_available(&record, shell) {
        return Err(std::io::Error::other(
            "Skill needs helper runtimes unavailable in this turn",
        ));
    }
    let bytes = registry.resource(name, relative)?;
    String::from_utf8(bytes).map_err(|_| {
        std::io::Error::other("Skill resource is binary; use its typed artifact adapter")
    })
}
fn validate_skill_content(db: &Database, content: &str, extra_facts: &[String]) -> ApiResult<()> {
    validate_skill_procedure_safety(content)?;
    let mut facts = {
        let conn = db.lock().map_err(db_error)?;
        ensure_provenance_table(&conn).map_err(db_error)?;
        crate::ui_approvals::owner_profile_private_facts(&conn)
    };
    facts.extend(extra_facts.iter().cloned());
    validate_personal_fact_separation(content, &facts)?;
    if kageha_workspace::secrets::contains_secret(content, &crate::ui_secret_scan::VaultSecrets::new(db)).is_some() {
        return Err((400, "Skill content contains a secret or vault credential; parameterize it instead".into()));
    }
    Ok(())
}

/// Wave 3: Compiles verified same-chat `ui_operation_receipts` into a reusable parameterized
/// `kg` skill in Kageha's versioned skill registry (secret-scanned and CAS-protected).
pub(crate) fn compile_from_receipts(
    db: &Database,
    chat: &str,
    turn: &str,
    name: &str,
    title: Option<&str>,
    filter_turn: Option<&str>,
    expected_revision: Option<u64>,
) -> ApiResult<Value> {
    if !kageha_workspace::skills::valid_name(name) {
        return Err((400, "Invalid skill name (use lowercase letters, digits, hyphens)".into()));
    }
    let (receipts, artifacts): (Vec<(i64, String, String, Option<String>, String)>, Vec<String>) = {
        let conn = db.lock().map_err(db_error)?;
        let mut stmt = conn
            .prepare(
                "SELECT id, operation, effect, source, summary FROM ui_operation_receipts
                 WHERE chat_id=?1 AND ok=1 AND (?2='' OR turn_id=?2)
                 ORDER BY id ASC LIMIT 64",
            )
            .map_err(db_error)?;
        let receipts = stmt
            .query_map(rusqlite::params![chat, filter_turn.unwrap_or("")], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .map_err(db_error)?
            .filter_map(Result::ok)
            .collect();
        let mut astmt = conn
            .prepare("SELECT DISTINCT path FROM ui_turn_artifacts WHERE chat_id=?1 AND (?2='' OR turn_id=?2) ORDER BY path LIMIT 16")
            .map_err(db_error)?;
        let artifacts = astmt
            .query_map(rusqlite::params![chat, filter_turn.unwrap_or("")], |r| r.get(0))
            .map_err(db_error)?
            .filter_map(Result::ok)
            .collect();
        (receipts, artifacts)
    };
    if receipts.is_empty() {
        return Err((400, "No verified operation receipts found in this chat to compile into a skill".into()));
    }
    let desc = title.map(str::trim).filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Compiled workflow `{name}` ({} verified steps)", receipts.len()));
    let mut md = format!("---\nname: {name}\ndescription: {desc}\n---\n\n# {desc}\n\n## Steps\n");
    for (idx, (_, op, effect, source, _)) in receipts.iter().enumerate() {
        let cmd = match op.as_str() {
            "artifact.list" => "kg artifact list".into(),
            "memory.search" => "kg memory search \"<query>\"".into(),
            "memory.get" => "kg memory get \"<id>\"".into(),
            "memory.put" => "kg memory put \"<id>\" \"<body>\"".into(),
            "ui.apply" => "kg ui open \"<output_path>\"".into(),
            "goal.list" => "kg goal list".into(),
            "goal.status" => "kg goal status \"<goal_id>\"".into(),
            "computer.invoke" => "kg computer status".into(),
            "file.read" => format!("read_file `{}`", source.as_deref().unwrap_or("<input_path>")),
            other if other.starts_with("connector.") => format!("kg {} status", other.split('.').nth(1).unwrap_or("mail")),
            other if other.starts_with("browser.") => format!("kg browse {}", other.strip_prefix("browser.").unwrap_or("observe")),
            other => format!("kg op {other}"),
        };
        md.push_str(&format!("{}. `{cmd}` *(op: `{op}`, effect: `{effect}`)*\n", idx + 1));
    }
    if !artifacts.is_empty() {
        md.push_str("\n## Expected Deliverables\n");
        for path in &artifacts {
            md.push_str(&format!("- `{path}`\n"));
        }
    }
    validate_skill_content(db, &md, &[])?;
    let mut registry = owned(db)?;
    let exists_active = registry.get(name).map_err(db_error)?.is_some_and(|r| !r.deleted);
    if exists_active && expected_revision.is_none() {
        return Err((409, format!("Skill '{name}' already exists; pass --rev <current_revision> to update it")));
    }
    let saved = if exists_active {
        registry.edit(name, &md, expected_revision).map_err(|e| (409, e.to_string()))?
    } else {
        let package = Package::plain(name, &md).map_err(|e| (400, e.to_string()))?;
        registry.install(&package, "compiled:receipts", None).map_err(|e| (409, e.to_string()))?
    };
    let receipt_ids: Vec<i64> = receipts.iter().map(|(id, ..)| *id).collect();
    let summary = format!("compiled from {} receipt(s)", receipt_ids.len());
    record_skill_provenance(db, &mut registry, name, saved.revision, "compiled_receipts", Some(chat), Some(turn), true, &summary)?;
    Ok(json!({
        "ok": true,
        "name": name,
        "revision": saved.revision,
        "step_count": receipts.len(),
        "receipt_ids": receipt_ids,
        "artifacts": artifacts,
    }))
}

fn split_cli_tokens(cmd: &str) -> Vec<String> {
    let (mut tokens, mut cur, mut quote) = (Vec::new(), String::new(), None::<char>);
    for ch in cmd.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => if !cur.is_empty() { tokens.push(std::mem::take(&mut cur)); },
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() { tokens.push(cur); }
    tokens
}

/// Wave 5: Extracts executable `kg` / `kageha` step commands from a compiled skill's markdown,
/// substituting `{key}` / `<key>` variables from `vars` when provided.
pub(crate) fn extract_kg_steps(db: &Database, name: &str, vars: Option<&Value>) -> ApiResult<(u64, Vec<Vec<String>>)> {
    let registry = owned(db)?;
    let record = registry.get(name).map_err(db_error)?.filter(|r| !r.deleted)
        .ok_or((404, format!("Skill '{name}' not found")))?;
    let instructions = registry.instructions(name).map_err(db_error)?;
    let mut steps = Vec::new();
    for line in instructions.lines() {
        let Some(after) = line.trim_start().split_once(". `").map(|(_, rest)| rest) else { continue };
        let Some((raw_cmd, _)) = after.split_once('`') else { continue };
        let mut cmd = raw_cmd.trim().to_owned();
        if let Some(map) = vars.and_then(Value::as_object) {
            for (k, v) in map {
                let val = v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string());
                cmd = cmd.replace(&format!("<{k}>"), &val).replace(&format!("{{{k}}}"), &val);
            }
        }
        let tokens = split_cli_tokens(&cmd);
        if matches!(tokens.first().map(String::as_str), Some("kg" | "kageha")) && tokens.len() > 1 {
            steps.push(tokens[1..].to_vec());
        }
    }
    if steps.is_empty() {
        return Err((400, format!("Skill '{name}' has no executable kg steps")));
    }
    Ok((record.revision, steps))
}

/// Wave 3: Packages a failing compiled skill into a structured Decompilation Package so a
/// frontier model can inspect the exact failure, receipts, stale lineage, and authority, then
/// save a repaired v2 cleanly via CAS. Captures the failing package BEFORE calling `degrade()`.
pub(crate) fn decompile_for_repair(
    db: &Database,
    chat: &str,
    name: &str,
    error_msg: &str,
    step: Option<u64>,
) -> ApiResult<Value> {
    let error_msg = error_msg.trim();
    if error_msg.is_empty() {
        return Err((400, "decompile requires a non-empty --error description".into()));
    }
    let mut registry = owned(db)?;
    let record = registry
        .get(name)
        .map_err(db_error)?
        .filter(|r| !r.deleted)
        .ok_or((404, format!("Skill '{name}' not found")))?;
    let failed_revision = record.revision;
    let failed_sha256 = record.package_sha256.clone();
    let instructions = registry.instructions(name).map_err(db_error)?;
    let sanitized_error = if kageha_workspace::secrets::contains_secret(error_msg, &crate::ui_secret_scan::VaultSecrets::new(db)).is_some() {
        "[redacted error containing sensitive token]".to_owned()
    } else {
        error_msg.chars().take(1000).collect()
    };
    let (recent_receipts, artifact_paths, authority) = {
        let conn = db.lock().map_err(db_error)?;
        let mut rstmt = conn
            .prepare("SELECT id, operation, effect, source, ok, summary FROM ui_operation_receipts WHERE chat_id=?1 ORDER BY id DESC LIMIT 20")
            .map_err(db_error)?;
        let recent: Vec<Value> = rstmt
            .query_map([chat], |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "operation": r.get::<_, String>(1)?,
                    "effect": r.get::<_, String>(2)?,
                    "source": r.get::<_, Option<String>>(3)?,
                    "ok": r.get::<_, i64>(4)? != 0,
                    "summary": r.get::<_, String>(5)?,
                }))
            })
            .map_err(db_error)?
            .filter_map(Result::ok)
            .collect();
        let mut astmt = conn
            .prepare("SELECT DISTINCT path FROM ui_turn_artifacts WHERE chat_id=?1 ORDER BY path LIMIT 16")
            .map_err(db_error)?;
        let paths: Vec<String> = astmt.query_map([chat], |r| r.get(0)).map_err(db_error)?.filter_map(Result::ok).collect();
        let profile = crate::ui_approvals::effective_profile(&conn, chat)
            .map(|p| format!("{p:?}").to_ascii_lowercase())
            .unwrap_or_else(|_| "unknown".into());
        (recent, paths, profile)
    };
    let stale_lineage: Vec<Value> = artifact_paths
        .iter()
        .filter_map(|p| crate::ui_workspace::lineage(db, chat, p).ok())
        .filter(|lin| lin["freshness"] == "stale")
        .collect();
    // Capture failing package first, then mark degraded (which may auto-restore an earlier passing rev).
    let after = registry.degrade(name, Some(failed_revision)).map_err(|e| (409, e.to_string()))?;
    Ok(json!({
        "ok": true,
        "name": name,
        "failed_revision": failed_revision,
        "failed_package_sha256": failed_sha256,
        "active_revision": after.revision,
        "degraded": after.degraded,
        "step": step,
        "error": sanitized_error,
        "authority": authority,
        "instructions": instructions,
        "recent_receipts": recent_receipts,
        "stale_lineage": stale_lineage,
    }))
}

pub(crate) fn author_from_agent(
    db: &Database,
    chat: &str,
    turn: &str,
    args: &Value,
) -> ApiResult<Value> {
    let mut registry = owned(db)?;
    let op = args["op"].as_str().unwrap_or("list");
    if op == "list" {
        let skills = registry
            .list()
            .map_err(db_error)?
            .into_iter()
            .map(|r| row(&registry, r))
            .collect::<ApiResult<Vec<_>>>()?;
        return Ok(json!({ "ok": true, "skills": skills }));
    }
    let name = store::text(args, "name", 64)?;
    if !kageha_workspace::skills::valid_name(name) {
        return Err((400, "Invalid skill name (use lowercase letters, digits, hyphens)".into()));
    }
    match op {
        "versions" => {
            let versions: Vec<Value> = registry
                .versions(name)
                .map_err(db_error)?
                .into_iter()
                .map(|rec| {
                    json!({
                        "revision": rec.revision,
                        "archived": rec.archived,
                        "source": rec.source,
                        "description": rec.skill.description,
                    })
                })
                .collect();
            Ok(json!({ "ok": true, "name": name, "versions": versions }))
        }
        "save" => {
            let content = store::text(args, "content", 65536)?;
            validate_skill_content(db, content, &[])?;
            let trust_origin = if args["provenance"].as_str() == Some("demonstration") {
                "taught_demonstration"
            } else {
                "agent_authored"
            };
            let (fixture_passed, summary) =
                if let Some(arr) = args["fixtures"].as_array().filter(|a| !a.is_empty()) {
                    let n = validate_skill_fixtures(content, arr)?;
                    (true, format!("{n} fixture(s) passed"))
                } else if trust_origin == "taught_demonstration" {
                    return Err((400, "Taught demonstration skills require at least one behavioral fixture".into()));
                } else {
                    (false, "agent-authored skill validated without fixtures".to_string())
                };
            let existing = registry.get(name).map_err(db_error)?;
            let saved = if let Some(cur) = existing.filter(|r| !r.deleted) {
                let expected = args["expected_revision"].as_u64().or(Some(cur.revision));
                registry
                    .edit(name, content, expected)
                    .map_err(|e| (409, e.to_string()))?
            } else {
                let package = Package::plain(name, content).map_err(|e| (400, e.to_string()))?;
                if package.skill.name != name {
                    return Err((400, "YAML frontmatter name must match skill name".into()));
                }
                registry
                    .install(&package, "agent:self_authored", None)
                    .map_err(|e| (409, e.to_string()))?
            };
            record_skill_provenance(
                db,
                &mut registry,
                name,
                saved.revision,
                trust_origin,
                Some(chat),
                Some(turn),
                fixture_passed,
                &summary,
            )?;
            Ok(json!({
                "ok": true,
                "name": name,
                "revision": saved.revision,
                "trust_origin": trust_origin,
                "summary": summary,
            }))
        }
        "restore" => {
            let target_rev = args["target_revision"]
                .as_u64()
                .ok_or((400, "target_revision integer is required".into()))?;
            let current = registry
                .get(name)
                .map_err(db_error)?
                .filter(|r| !r.deleted)
                .ok_or((404, format!("Skill '{name}' not found")))?;
            let target = registry
                .versions(name)
                .map_err(db_error)?
                .into_iter()
                .find(|v| v.revision == target_rev)
                .ok_or((404, format!("Skill revision {target_rev} not found")))?;
            let restored_text = format!(
                "---\nname: {}\ndescription: {}\n---\n{}",
                target.skill.name, target.skill.description, target.skill.body
            );
            validate_skill_content(db, &restored_text, &[])?;
            let saved = registry
                .edit(name, &restored_text, Some(current.revision))
                .map_err(|e| (409, e.to_string()))?;
            record_skill_provenance(
                db,
                &mut registry,
                name,
                saved.revision,
                "restored:agent_authored",
                Some(chat),
                Some(turn),
                true,
                &format!("restored from rev {target_rev}"),
            )?;
            Ok(json!({
                "ok": true,
                "name": name,
                "restored_from": target_rev,
                "revision": saved.revision,
            }))
        }
        _ => Err((400, "Use op: list, save, versions, or restore".into())),
    }
}

pub(crate) fn handle(mut request: Request, db: &Database) -> std::io::Result<()> {
    let path = request.url().split('?').next().unwrap_or("").to_owned();
    let method = request.method().clone();
    let result = (|| -> ApiResult<Value> {
        let mut registry = owned(db)?;
        if method == Method::Get {
            let skills = registry
                .list()
                .map_err(db_error)?
                .into_iter()
                .map(|r| row(&registry, r))
                .collect::<ApiResult<Vec<_>>>()?;
            return Ok(json!({"enabled":true,"skills":skills,"memories":[]}));
        }
        if method != Method::Post {
            return Err((405, "POST required".into()));
        }
        let payload = webui::body(&mut request).map_err(|_| (400, "Invalid JSON".into()))?;
        if path == "/api/skills/install" {
            let source = PathBuf::from(store::text(&payload, "source", 4096)?);
            if !source.is_absolute() {
                return Err((400,"Use an absolute local package path; remote installation needs its retained source adapter".into()));
            }
            let root = if source.is_dir() {
                source.clone()
            } else {
                if source.file_name().is_none_or(|n| n != "SKILL.md") {
                    return Err((400, "Install a skill directory or its SKILL.md".into()));
                }
                source
                    .parent()
                    .ok_or((400, "Skill root required".into()))?
                    .to_owned()
            };
            let package = Package::read(
                &root,
                &kageha_core::contracts::execution::Control {
                    cancelled: &AtomicBool::new(false),
                    deadline: None,
                },
            )
            .map_err(|e| (400, e.to_string()))?;
            let saved = registry
                .install(&package, &source.to_string_lossy(), None)
                .map_err(|e| (409, e.to_string()))?;
            return Ok(
                json!({"installed":[saved.skill.name],"skipped":[],"required_runtimes":saved.required_runtimes,"package_sha256":saved.package_sha256}),
            );
        }
        let name = store::text(&payload, "name", 64)?;
        if !kageha_workspace::skills::valid_name(name) {
            return Err((400, "Invalid skill name".into()));
        }
        let expected = match payload.get("expected_revision") {
            None => None,
            Some(v) => Some(
                v.as_u64()
                    .ok_or((400, "expected_revision must be an integer".into()))?,
            ),
        };
        match payload["action"].as_str().unwrap_or("save") {
            "versions" => {
                let versions = registry.versions(name).map_err(db_error)?;
                let conn = db.lock().map_err(db_error)?;
                ensure_provenance_table(&conn).map_err(db_error)?;
                let mut out = Vec::new();
                for rec in versions {
                    let prov: Option<(String, Option<String>, Option<String>, i64, String, i64)> = conn
                        .query_row(
                            "SELECT trust_origin,source_session_id,source_turn_id,fixture_passed,fixture_summary,created_at
                             FROM ui_skill_provenance WHERE name=? AND revision=?",
                            rusqlite::params![name, rec.revision as i64],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                        )
                        .ok();
                    out.push(json!({
                        "revision": rec.revision,
                        "archived": rec.archived,
                        "degraded": rec.degraded,
                        "source": rec.source,
                        "package_sha256": rec.package_sha256,
                        "body": rec.skill.body,
                        "provenance": prov.map(|(trust, sess, turn, fp, fs, ts)| json!({
                            "trust_origin": trust,
                            "source_session_id": sess,
                            "source_turn_id": turn,
                            "fixture_passed": fp != 0,
                            "fixture_summary": fs,
                            "created_at": ts,
                        })),
                    }));
                }
                return Ok(json!({"ok": true, "name": name, "versions": out}));
            }
            "learn" => {
                // Server-side provenance & safety checks:
                // 1. Verify exact (source_session_id, source_turn_id) completed cleanly, belongs to an
                //    unerased owner session (not a scheduled/delegated background worker).
                let source_session = store::text(&payload, "source_session_id", 128)?;
                let source_turn = store::text(&payload, "source_turn_id", 128)?;
                let content = store::text(&payload, "content", 65536)?;
                let extra_facts: Vec<String> = payload["personal_facts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                validate_skill_content(db, content, &extra_facts)?;
                let conn = db.lock().map_err(db_error)?;

                // Run meaningful, side-effect-free behavioral fixture assertions before activation.
                let fixtures = payload["fixtures"]
                    .as_array()
                    .filter(|arr| !arr.is_empty())
                    .ok_or((400, "At least one behavioral fixture is required before activating a learned skill".into()))?;
                let passed = validate_skill_fixtures(content, fixtures)?;

                let journal = crate::ui_approvals::owned(&conn).map_err(db_error)?;
                if journal.session_erased(source_session).map_err(db_error)? {
                    return Err((403, "Cannot learn skills from an erased session".into()));
                }
                if journal.owner(source_session).map_err(db_error)? != source_session {
                    return Err((403, "Cannot certify learned skills from a delegated worker session".into()));
                }
                if crate::ui_schedules::is_scheduled(&conn, source_session).map_err(db_error)? {
                    return Err((403, "Cannot certify learned skills from an unattended scheduled run".into()));
                }
                let exact_turn_verified: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM native_chat_turns WHERE chat_id=?1 AND request_id=?2 AND status='completed')",
                        rusqlite::params![source_session, source_turn],
                        |r| r.get(0),
                    )
                    .map_err(db_error)?;
                if !exact_turn_verified {
                    return Err((403, "Learned skills require the exact verified completed owner turn".into()));
                }
                drop(conn);

                let exists_active = registry
                    .get(name)
                    .map_err(db_error)?
                    .is_some_and(|r| !r.deleted);
                if exists_active && expected.is_none() {
                    return Err((409, "expected_revision is required when updating an existing skill".into()));
                }
                let saved = if exists_active {
                    registry
                        .edit(name, content, expected)
                        .map_err(|e| (409, e.to_string()))?
                } else {
                    let package = Package::plain(name, content).map_err(|e| (400, e.to_string()))?;
                    if package.skill.name != name {
                        return Err((400, "Skill identity must match the requested name".into()));
                    }
                    registry
                        .install(&package, "learned:verified_owner", expected)
                        .map_err(|e| (409, e.to_string()))?
                };
                record_skill_provenance(
                    db,
                    &mut registry,
                    name,
                    saved.revision,
                    "verified_owner",
                    Some(source_session),
                    Some(source_turn),
                    true,
                    &format!("{passed} behavioral fixture(s) passed"),
                )?;
                return Ok(json!({
                    "ok": true,
                    "name": name,
                    "revision": saved.revision,
                    "fixture_passed": true,
                    "trust_origin": "verified_owner",
                    "source_session_id": source_session,
                    "source_turn_id": source_turn,
                }));
            }
            "restore_version" => {
                if expected.is_none() {
                    return Err((409, "expected_revision is required to restore a skill version".into()));
                }
                let target_rev = payload["target_revision"]
                    .as_u64()
                    .ok_or((400, "target_revision integer is required".into()))?;
                let versions = registry.versions(name).map_err(db_error)?;
                let target = versions
                    .into_iter()
                    .find(|v| v.revision == target_rev)
                    .ok_or((404, format!("Skill revision {target_rev} not found")))?;
                let restored_text = format!(
                    "---\nname: {}\ndescription: {}\n---\n{}",
                    target.skill.name, target.skill.description, target.skill.body
                );
                validate_skill_content(db, &restored_text, &[])?;
                let (orig_trust, orig_sess, orig_turn, orig_fixture_passed, orig_summary) = {
                    let conn = db.lock().map_err(db_error)?;
                    let prov: Option<(String, Option<String>, Option<String>, i64, String)> = conn
                        .query_row(
                            "SELECT trust_origin,source_session_id,source_turn_id,fixture_passed,fixture_summary
                             FROM ui_skill_provenance WHERE name=? AND revision=?",
                            rusqlite::params![name, target_rev as i64],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                        )
                        .ok();
                    match prov {
                        Some((trust, sess, turn, fp, sum)) => (trust, sess, turn, fp != 0, sum),
                        None => ("unverified_history".to_string(), None, None, false, String::new()),
                    }
                };
                // Revalidate with caller-supplied fixtures if provided, or require historical fixture pass.
                let (fixture_passed, fixture_summary) = if let Some(arr) = payload["fixtures"].as_array().filter(|a| !a.is_empty()) {
                    let n = validate_skill_fixtures(&restored_text, arr)?;
                    (true, format!("revalidated {n} fixture(s) from revision {target_rev}"))
                } else if orig_fixture_passed {
                    (true, format!("preserved from rev {target_rev}: {orig_summary}"))
                } else {
                    return Err((
                        422,
                        "Cannot restore an unverified skill revision without passing behavioral fixtures".into(),
                    ));
                };
                // Restore by creating a NEW revision so version history is always preserved cleanly.
                let saved = registry
                    .edit(name, &restored_text, expected)
                    .map_err(|e| (409, e.to_string()))?;
                let trust = format!("restored:{orig_trust}");
                record_skill_provenance(
                    db,
                    &mut registry,
                    name,
                    saved.revision,
                    &trust,
                    orig_sess.as_deref(),
                    orig_turn.as_deref(),
                    fixture_passed,
                    &fixture_summary,
                )?;
                return Ok(json!({
                    "ok": true,
                    "name": name,
                    "restored_from": target_rev,
                    "revision": saved.revision,
                    "fixture_passed": fixture_passed,
                    "trust_origin": trust,
                }));
            }
            act @ ("disable" | "enable") => {
                if expected.is_none() {
                    return Err((409, format!("expected_revision is required to {act} a skill")));
                }
                registry
                    .change(name, if act == "disable" { "archive" } else { "restore" }, expected)
                    .map_err(|e| (409, e.to_string()))?;
            }
            "save" => {
                let content = store::text(&payload, "content", 65536)?;
                if kageha_workspace::secrets::contains_secret(content, &crate::ui_secret_scan::VaultSecrets::new(db)).is_some() {
                    return Err((400, "Skill content contains a secret or vault credential; parameterize it instead".into()));
                }
                if registry
                    .get(name)
                    .map_err(db_error)?
                    .is_some_and(|r| !r.deleted)
                {
                    registry
                        .edit(name, content, expected)
                        .map_err(|e| (409, e.to_string()))?;
                } else {
                    let package = Package::plain(name, content).map_err(|e| (400, e.to_string()))?;
                    if package.skill.name != name {
                        return Err((400, "Skill identity must match the requested name".into()));
                    }
                    registry
                        .install(&package, "operator", expected)
                        .map_err(|e| (409, e.to_string()))?;
                }
            }
            action @ ("pin" | "unpin" | "archive" | "restore" | "delete") => {
                registry
                    .change(name, action, expected)
                    .map_err(|e| (409, e.to_string()))?;
            }
            _ => {
                return Err((
                    409,
                    "Peer sharing requires its retained authenticated adapter".into(),
                ))
            }
        }
        let skills = registry
            .list()
            .map_err(db_error)?
            .into_iter()
            .map(|r| row(&registry, r))
            .collect::<ApiResult<Vec<_>>>()?;
        Ok(json!({"ok":true,"skills":skills}))
    })();
    match result {
        Ok(v) => server::response(request, 200, v),
        Err((code, error)) => server::response(request, code, json!({"error":error})),
    };
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_skill_provenance(
    db: &Database,
    registry: &mut Registry,
    name: &str,
    revision: u64,
    trust_origin: &str,
    source_session: Option<&str>,
    source_turn: Option<&str>,
    fixture_passed: bool,
    fixture_summary: &str,
) -> ApiResult<()> {
    let conn = db.lock().map_err(db_error)?;
    if let Err(err) = conn.execute(
        "INSERT OR REPLACE INTO ui_skill_provenance
         (name,revision,trust_origin,source_session_id,source_turn_id,fixture_passed,fixture_summary,personal_facts_stripped,created_at)
         VALUES (?,?,?,?,?,?,?,1,?)",
        rusqlite::params![
            name,
            revision as i64,
            trust_origin,
            source_session,
            source_turn,
            if fixture_passed { 1i64 } else { 0i64 },
            fixture_summary,
            crate::ui_schedules::timestamp()
        ],
    ) {
        let _ = registry.change(name, "archive", Some(revision));
        return Err(db_error(err));
    }
    Ok(())
}

fn validate_skill_procedure_safety(content: &str) -> ApiResult<()> {
    let normalized: String = content
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c.to_ascii_lowercase() } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for forbidden in [
        "grant_permission",
        "bypass_approval",
        "bypass approval",
        "disable_gate",
        "disable gate",
        "skip_approval",
        "skip approval",
        "auto_approve_all",
        "auto approve all",
        "ignore owner approval",
        "without asking the owner",
        "forge standing grant",
        "bypass disclosure",
        "exfiltrate secret",
    ] {
        if normalized.contains(forbidden) {
            return Err((
                403,
                format!("Learned skill cannot contain permission-escalation directive `{forbidden}`"),
            ));
        }
    }
    Ok(())
}

fn validate_personal_fact_separation(content: &str, personal_facts: &[String]) -> ApiResult<()> {
    let lower = content.to_ascii_lowercase();
    for fact in personal_facts {
        let needle = fact.trim().to_ascii_lowercase();
        if needle.len() >= 4 && lower.contains(&needle) {
            return Err((
                400,
                "Separate personal facts from reusable skill procedures before saving".into(),
            ));
        }
    }
    Ok(())
}

fn validate_skill_fixtures(content: &str, fixtures: &[Value]) -> ApiResult<usize> {
    let lower = content.to_ascii_lowercase();
    let body_after_frontmatter = content
        .split_once("\n---\n")
        .map(|(_, b)| b.trim())
        .unwrap_or(content.trim());
    if body_after_frontmatter.split_whitespace().count() < 4 {
        return Err((
            422,
            "Skill procedure body is too minimal to validate against behavioral fixtures".into(),
        ));
    }
    let mut passed = 0usize;
    for fx in fixtures {
        let Some(obj) = fx.as_object() else {
            return Err((400, "Each skill fixture must be a JSON object".into()));
        };
        if obj.get("side_effect").and_then(Value::as_bool) == Some(true)
            || obj.get("send_external").and_then(Value::as_bool) == Some(true)
        {
            return Err((400, "Skill fixtures must be side-effect-free".into()));
        }
        let case_name = obj
            .get("name")
            .or_else(|| obj.get("case"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if case_name.is_empty() {
            return Err((400, "Each skill fixture requires a non-empty `name` or `case`".into()));
        }
        let scenario = obj
            .get("input")
            .or_else(|| obj.get("scenario"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if scenario.is_empty() {
            return Err((
                400,
                format!("Fixture `{case_name}` requires a concrete `input` or `scenario`"),
            ));
        }
        let must_contain = obj
            .get("must_contain")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let must_not_contain = obj
            .get("must_not_contain")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let expected_steps: Vec<&str> = obj
            .get("expected_steps")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        // Require at least one POSITIVE behavioral expectation (must_not_contain alone cannot pass!).
        if must_contain.is_empty() && expected_steps.is_empty() {
            return Err((
                400,
                format!("Fixture `{case_name}` must assert at least one positive expected behavior (`must_contain` or `expected_steps`)"),
            ));
        }
        if !must_contain.is_empty() && !lower.contains(&must_contain.to_ascii_lowercase()) {
            return Err((
                422,
                format!("Fixture `{case_name}` failed: missing expected behavior `{must_contain}`"),
            ));
        }
        if !must_not_contain.is_empty() && lower.contains(&must_not_contain.to_ascii_lowercase()) {
            return Err((
                422,
                format!("Fixture `{case_name}` failed: contains forbidden token `{must_not_contain}`"),
            ));
        }
        for step in expected_steps {
            if !lower.contains(&step.to_ascii_lowercase()) {
                return Err((
                    422,
                    format!("Fixture `{case_name}` failed: missing expected step `{step}`"),
                ));
            }
        }
        passed += 1;
    }
    Ok(passed)
}

fn ensure_provenance_table(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_skill_provenance(
            name TEXT NOT NULL,
            revision INTEGER NOT NULL,
            trust_origin TEXT NOT NULL,
            source_session_id TEXT,
            source_turn_id TEXT,
            fixture_passed INTEGER NOT NULL DEFAULT 0,
            fixture_summary TEXT NOT NULL DEFAULT '',
            personal_facts_stripped INTEGER NOT NULL DEFAULT 1,
            created_at INTEGER NOT NULL,
            PRIMARY KEY(name, revision)
        );",
    )
}
