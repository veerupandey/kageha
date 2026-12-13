use super::*;


/// A discovered capability: its name, description and how to call it with the fixed
/// tool list. MCP tools go through `mcp_call` (with the server, tool and parameter
/// schema it needs), skills through `skill_read`, and built-in tools are called directly.
pub(super) fn callable(entry: &crate::ui_discovery::Entry, catalog: &[Value]) -> Value {
    let mut result = entry.result();
    if entry.kind == "skill" {
        result["call"] = json!(format!("Read it with skill_read {{\"name\":{}}}.", json!(entry.id)));
        return result;
    }
    let spec = catalog.iter().find(|spec| spec["function"]["name"] == entry.id.as_str());
    match spec.filter(|spec| spec["mcp_server"].is_string()) {
        Some(spec) => {
            result["server"] = spec["mcp_server"].clone();
            result["tool"] = spec["mcp_tool"].clone();
            result["parameters"] = spec["function"]["parameters"].clone();
            result["call"] = json!(format!(
                "Call mcp_call with {{\"server\":{},\"tool\":{},\"arguments\":{{...}}}}, with arguments matching these parameters.",
                spec["mcp_server"], spec["mcp_tool"]
            ));
        }
        None => result["call"] = json!(format!("Call {} directly; it is in your tool list.", entry.id)),
    }
    result
}

pub(super) const PLUGIN_ACTIVATION: &str = "plugin-mcp-activation";

pub(super) fn plugin_bridge_candidates(record:&Value, servers:&[Value], allowed:impl Fn(&str)->bool) -> Vec<Value> {
    let mut candidates=Vec::new();
    for server in servers.iter().filter(|v|v["enabled"]==true && v["connected"]==true).take(256) {
        let Some(name)=server["name"].as_str().filter(|s|crate::server::identifier(s)) else {continue};
        let Some(revision)=server["revision"].as_u64() else {continue};
        let mut tools=Vec::new();
        let raw=server["tools"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let Ok(specs)=kageha_execution::mcp::specs(name,raw) else {continue};
        for (spec, item) in specs.iter().zip(raw).take(128) {
            let Some(tool)=item["name"].as_str().filter(|s|!s.is_empty() && s.len()<=256 && !s.chars().any(char::is_control)) else {continue};
            let id=kageha_execution::mcp::tool_id(name,tool);
            if !allowed(&id) {continue}
            let description=spec["function"]["description"].as_str().unwrap_or("").chars().filter(|c|!c.is_control()).take(400).collect::<String>();
            tools.push(json!({"name":tool,"description":description}));
            if tools.len()==64 {break}
        }
        if tools.is_empty() {continue}
        let same_plugin=server["origin"]=="plugin" && server["plugin"]==record["name"]
            && record["mcp"].as_array().is_some_and(|items|items.iter().any(|item|item["name"]==name));
        candidates.push(json!({"server":name,"revision":revision,"source":if same_plugin {"same_plugin"} else {"independent"},"tools":tools}));
        if candidates.len()==32 {break}
    }
    candidates
}

pub(super) fn plugin_connection_key(plugin: &str, server: &str) -> String {
    format!("{:x}",<sha2::Sha256 as sha2::Digest>::digest(json!([plugin,server]).to_string().as_bytes()))
}

/// Verify ownership against both the installed component list and current MCP
/// configuration. An unrelated or replaced server is never exposed or activated.
pub(super) fn plugin_connection_rows(db: &rusqlite::Connection, plugin: &str, server: &str) -> io::Result<(Value,Value)> {
    let installed=crate::ui_store::get(db,"plugin-installed",plugin).map_err(io::Error::other)?
        .filter(|row|row["name"]==plugin && row["status"]=="installed" && row["mcp"].as_array().is_some_and(|items|items.iter().any(|item|item["name"]==server)))
        .ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"Installed plugin connection not found"))?;
    let config=crate::ui_store::get(db,"config:mcp:servers",server).map_err(io::Error::other)?
        .filter(|row|row["name"]==server && row["origin"]=="plugin" && row["plugin"]==plugin)
        .ok_or_else(||io::Error::new(io::ErrorKind::NotFound,"Installed plugin connection is unavailable or replaced"))?;
    Ok((installed,config))
}

/// Return only non-secret state. `connected` is saved state, not a live probe.
pub(super) fn plugin_connection_state(db: &Database, plugin: &str, server: &str) -> io::Result<(Value,Value)> {
    let (installed,config,pending)={
        let connection=db.lock().map_err(|_|io::Error::other("Plugin connection state unavailable"))?;
        let (installed,config)=plugin_connection_rows(&connection,plugin,server)?;
        let pending=crate::ui_store::get(&connection,PLUGIN_ACTIVATION,&plugin_connection_key(plugin,server))
            .map_err(io::Error::other)?.is_some_and(|row|row["state"]=="pending");
        (installed,config,pending)
    };
    let authorization=if config["oauth"].is_null() {"not_configured"} else {
        match crate::ui_mcp_oauth::status(db,server) {
            Ok(value) if value["status"]=="ready" && value["pending"]!=true => "ready",
            Ok(_) => "needs_authorization",
            Err(_) => "unavailable",
        }
    };
    // An OAuth status call must not be paired with a different configuration.
    let current={let connection=db.lock().map_err(|_|io::Error::other("Plugin connection state unavailable"))?;
        plugin_connection_rows(&connection,plugin,server)?};
    if current.0["revision"]!=installed["revision"] || current.1["revision"]!=config["revision"] {
        return Err(io::Error::other("Plugin connection changed; check its status again"));
    }
    let ready=config["enabled"]==true && config["connected"]==true && (config["oauth"].is_null() || authorization=="ready");
    let next=if pending {"A previous activation is unresolved. Review and connect manually in Settings → Extensions → Connections; automatic activation remains blocked."}
        else if ready {"Discover the server's eligible tools; the saved connection state is not a live probe."}
        else if authorization!="ready" {"Complete connection setup or authorization in Settings → Extensions → Connections."}
        else {"The authorized HTTPS connection can be activated under the configured policy."};
    Ok((config,json!({"plugin":plugin,"server":server,"plugin_revision":installed["revision"],
        "enabled":current.1["enabled"]==true,"recorded_connected":current.1["connected"]==true,
        "authorization":authorization,"activation":if pending {"uncertain"} else {"none"},"ready":ready,"next_step":next})))
}

/// Persist an intent before requesting MCP discovery. A crash or uncertain result
/// leaves it pending and forbids another automatic attempt.
pub(crate) fn reserve_plugin_activation(db: &Database, plugin: &str, server: &str, plugin_revision:u64, revision:u64, attempt:&str) -> io::Result<()> {
    let mut connection=db.lock().map_err(|_|io::Error::other("Plugin connection state unavailable"))?;
    let tx=connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(io::Error::other)?;
    let (installed,config)=plugin_connection_rows(&tx,plugin,server)?;
    if installed["revision"].as_u64()!=Some(plugin_revision) || config["revision"].as_u64()!=Some(revision) {
        return Err(io::Error::other("Plugin connection changed during approval"));
    }
    let (authorized, pending) = crate::ui_mcp_oauth::authorization_state(&tx, server, &config)
        .map_err(|_| io::Error::other("OAuth authorization state unavailable"))?;
    if pending.is_some() {
        return Err(io::Error::other("OAuth authorization is pending; automatic activation is unavailable"));
    }
    if !authorized {
        return Err(io::Error::other("Authorize the current MCP connection in Settings before activating it"));
    }
    let key=plugin_connection_key(plugin,server);
    if crate::ui_store::get(&tx,PLUGIN_ACTIVATION,&key).map_err(io::Error::other)?.is_some_and(|row|row["state"]=="pending") {
        return Err(io::Error::other("A previous plugin activation is unresolved"));
    }
    crate::ui_store::put(&tx,PLUGIN_ACTIVATION,&key,json!({"plugin":plugin,"server":server,"attempt":attempt,"state":"pending","revision":revision})).map_err(io::Error::other)?;
    tx.commit().map_err(io::Error::other)
}
pub(crate) fn complete_plugin_activation(db: &Database, plugin: &str, server: &str, attempt:&str) -> io::Result<()> {
    let mut connection=db.lock().map_err(|_|io::Error::other("Plugin connection state unavailable"))?;
    let tx=connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(io::Error::other)?;
    let key=plugin_connection_key(plugin,server);
    let mut receipt=crate::ui_store::get(&tx,PLUGIN_ACTIVATION,&key).map_err(io::Error::other)?
        .filter(|row|row["attempt"]==attempt && row["state"]=="pending")
        .ok_or_else(||io::Error::other("Plugin activation result could not be recorded"))?;
    receipt["state"]=json!("completed");
    crate::ui_store::put(&tx,PLUGIN_ACTIVATION,&key,receipt).map_err(io::Error::other)?;
    tx.commit().map_err(io::Error::other)
}

/// Chat-root relative prefix of Task_Workspace artifact paths.
pub(super) const WORKSPACE_PREFIX: &str = "workspace/";
/// Bounds on the `workspace` section of `list_workspace_files` (listing size, not file size).
pub(super) const WORKSPACE_LIST_FILES: usize = 500;
pub(super) const WORKSPACE_SCAN_ENTRIES: usize = 20_000;
/// One ranged `read_file` window. Below the spill bound, so a window is never spilled again.
pub(super) const WORKSPACE_READ_WINDOW: usize = crate::ui_tool_spill::SPILL_BYTES - 1024;

/// Accepts both `outputs/a.md` and the artifact form `workspace/outputs/a.md`.
pub(crate) fn workspace_relative(path: &str) -> &str {
    path.strip_prefix(WORKSPACE_PREFIX).unwrap_or(path)
}

/// The `integration_read` tool body: connector access checks, agent assignment and
/// revisions live in `native_auth`. The local connector API (`ui_connector_api`) calls this
/// same function, so shell scripts and the tool read through identical checks.
pub(crate) fn integration_read(db: &Database, agent: &str, args: &Value, cancel: &AtomicBool) -> io::Result<String> {
    let integration = args["integration"].as_str().unwrap_or("");
    let resolved;
    let (args, connection) = match crate::native_auth::account_for(integration, args) {
        Ok(id) => (args, id),
        Err((_, error)) => {
            let label = crate::native_auth::account_label_argument(args)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, error))?;
            let id = crate::native_auth::resolve_account_label(db, agent, integration, label)
                .map_err(|(_, error)| io::Error::new(io::ErrorKind::InvalidInput, error))?;
            let mut canonical = args.clone();
            canonical["account"] = json!(id);
            resolved = canonical;
            (&resolved, resolved["account"].as_str().unwrap_or_default())
        }
    };
    if crate::native_auth::drive_content::requested(args) {
        return crate::native_auth::drive_content::read_file(db, agent, connection, args, None, cancel)
            .map(|value| value.to_string()).map_err(api_failure);
    }
    if let Some(results) = crate::native_auth::account_search::search(db, agent, args, cancel)
        .map_err(api_failure)? {
        return Ok(results.to_string());
    }
    if integration == "gmail" && !args["operation"].is_null() {
        if args["operation"] == "search" && args["query"].as_str().map(str::trim).unwrap_or("").is_empty() {
            let mut defaulted = args.clone();
            defaulted["query"] = json!("in:inbox");
            return gmail_integration_read(db, agent, &defaulted, None, cancel);
        }
        return gmail_integration_read(db, agent, args, None, cancel);
    }
    if integration == "gmail" && args["path"].as_str().map(str::trim).unwrap_or("").is_empty() {
        let mut inferred = args.clone();
        inferred["operation"] = json!(if args["query"].as_str().is_some_and(|s| !s.trim().is_empty()) {
            "search"
        } else if args["id"].as_str().is_some_and(|s| !s.trim().is_empty()) {
            "message"
        } else {
            "status"
        });
        return gmail_integration_read(db, agent, &inferred, None, cancel);
    }
    if crate::native_auth::multi_account(integration) && args["operation"] == "status" {
        return crate::native_auth::read_account_status(db, agent, integration, args)
            .map(|value| value.to_string())
            .map_err(api_failure);
    }
    let path = with_page_token(args["path"].as_str().unwrap_or(""), args);
    if integration == "gmail" {
        return crate::native_auth::gmail_path_read(db, agent, connection, &path, cancel)
            .map(|value| value.to_string()).map_err(api_failure);
    }
    crate::native_auth::read(
        db,
        agent,
        connection,
        &path,
        cancel,
    )
    .map(|v| v.to_string())
    .map_err(api_failure)
}

pub(crate) fn with_page_token(path: &str, args: &Value) -> String {
    let cursor = args["cursor"]
        .as_str()
        .or_else(|| args["page_token"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control));
    let Some(cursor) = cursor else {
        return path.to_owned();
    };
    let (_, query) = path.split_once('?').unwrap_or((path, ""));
    if url::form_urlencoded::parse(query.as_bytes()).any(|(k, _)| k == "pageToken") {
        return path.to_owned();
    }
    let sep = if path.contains('?') { '&' } else { '?' };
    let encoded: String = url::form_urlencoded::byte_serialize(cursor.as_bytes()).collect();
    format!("{path}{sep}pageToken={encoded}")
}

pub(super) fn gmail_read_view(args: &Value,mut value: Value) -> Value {
    if value["status"] == "ok" {
        match args["operation"].as_str() {
            Some("message") => crate::native_auth::gmail_body::add_message_text(&mut value["data"]),
            Some("thread") => crate::native_auth::gmail_body::add_thread_text(&mut value["data"]),
            _ => {}
        }
    }
    value
}

pub(super) fn gmail_integration_read(db: &Database, agent: &str, args: &Value, authority: Option<&str>, cancel: &AtomicBool) -> io::Result<String> {
    crate::native_auth::gmail_read_with_authority(db, agent, args, authority, cancel)
        .map(|value| gmail_read_view(args,value).to_string())
        .map_err(api_failure)
}

pub(super) fn api_failure((_, message): (u16, String)) -> io::Error {
    io::Error::other(message)
}

pub(super) fn argument_text<'a>(value: &'a Value, valid: impl FnOnce(&str) -> bool, message: &str) -> io::Result<&'a str> {
    value.as_str().and_then(|text| valid(text).then_some(text)).ok_or_else(|| io::Error::other(message))
}

pub(crate) fn tool_error(kind: io::ErrorKind, code: &str, retryable: bool, summary: &str) -> io::Error {
    io::Error::new(kind, json!({"error_code":code,"retryable":retryable,"summary":summary}).to_string())
}

/// The refusal of a listed tool that cannot run at this point of the turn
/// (Requirement 11.5). Classified `Blocked` by `ui_tool_outcomes::classify`.
pub(super) fn unavailable_now(call: &Value, summary: &str) -> io::Error {
    io::Error::other(json!({"error_code":"tool_unavailable_now","tool":call["name"],"retryable":false,"summary":summary}).to_string())
}

/// Converts a workspace error into the standard tool error envelope.
pub(crate) fn workspace_failure(error: WorkspaceError) -> io::Error {
    let code = error.code();
    let retryable = error.retryable();
    let guidance = match code {
        "path_outside_workspace" => " Use a path relative to the task workspace, for example outputs/report.md.",
        "path_reserved" => " The .kageha/ directory is managed by the host. Choose another path.",
        "edit_ambiguous" => " Include more surrounding text in `old` so it matches exactly once.",
        "edit_not_found" => " Read the file again and copy `old` exactly, including whitespace.",
        "file_not_found" => " Create it with write_file, or call list_workspace_files for the exact path.",
        "not_utf8" => " edit_file only changes UTF-8 text. Replace the whole file with write_file.",
        _ => "",
    };
    let message = error.to_string();
    let summary = format!("{}.{guidance}", message.strip_prefix(&format!("{code}: ")).unwrap_or(&message));
    tool_error(io::Error::from(error).kind(), code, retryable, &summary)
}

/// Pauses writes when free space is below [`DISK_LOW_BYTES`] (Requirement 3.7). The Host
/// emits `disk_low`; the returned `disk_low` error is classified Blocked / RequestInput,
/// so the runtime stops the turn with this summary as its input blocker and the user is
/// asked before any further write. A tool cannot call `ask_human` itself mid-dispatch,
/// so the input-blocker path is the Host's way of asking.
pub(crate) fn ensure_disk_space(db: &Database, chat: &str, turn: &str, path: &str, free: u64) -> io::Result<()> {
    if free >= DISK_LOW_BYTES {
        return Ok(());
    }
    // Event publication is advisory; the write stays paused either way.
    let _ = crate::webui::emit(db, chat, turn, "event", json!({
        "kind":"disk_low","payload":{"free_bytes":free,"threshold_bytes":DISK_LOW_BYTES,"path":path}
    }));
    let gib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    Err(tool_error(io::ErrorKind::Other, "disk_low", false, &format!(
        "Free disk space is {:.1} GiB, below the {:.0} GiB minimum, so workspace writes are paused. Free up disk space, then continue the saved task.",
        gib(free), gib(DISK_LOW_BYTES))))
}

/// `write_file` and `edit_file`: change a Task_Workspace file and register it as an
/// artifact of `turn` (Requirements 3.2, 3.3, 3.4, 3.7).
pub(crate) fn workspace_change(db: &Database, chat: &str, turn: &str, name: &str, args: &Value) -> io::Result<String> {
    let workspace = ui_workspace::open_for_chat(db, chat)?;
    #[cfg(test)]
    let free = test_free_disk::get(workspace.root());
    #[cfg(not(test))]
    let free = None;
    let free = match free { Some(free) => free, None => workspace.free_disk_bytes().map_err(workspace_failure)? };
    apply_workspace_change(db, chat, turn, &workspace, name, args, free)
}

/// Free disk space reported for a Task_Workspace root in tests, so tests that write
/// through the tools do not depend on the test machine's free space. Keyed by root, so
/// tests in other temp directories are unaffected.
#[cfg(test)]
pub(crate) mod test_free_disk {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    static OVERRIDES: Mutex<Vec<(PathBuf, u64)>> = Mutex::new(Vec::new());
    pub(crate) fn set(root: &Path, free: u64) {
        let mut overrides = OVERRIDES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        overrides.retain(|(path, _)| path != root);
        overrides.push((root.to_path_buf(), free));
    }
    pub(crate) fn get(root: &Path) -> Option<u64> {
        OVERRIDES.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter().find(|(path, _)| path == root).map(|(_, free)| *free)
    }
}

#[cfg(test)]
#[test]
pub(super) fn gmail_attachment_filenames_are_confined_and_same_names_keep_distinct_contents() {
    let first = gmail_attachment_path("../private/top.pdf", b"first");
    assert!(first.starts_with("outputs/gmail/"));
    assert!(first.ends_with("/top.pdf"));
    assert!(!first.contains("private"));
    assert_ne!(first, gmail_attachment_path("top.pdf", b"second"));
    assert!(gmail_attachment_path("C:\\evil\\..", b"first").ends_with("/attachment"));
}

pub(super) fn gmail_attachment_path(filename: &str, bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let hash = format!("{:x}", Sha256::digest(bytes));
    let leaf = filename.rsplit(['/', '\\']).next().unwrap_or_default();
    let safe: String = leaf.chars()
        .map(|c| if c.is_control() || matches!(c, ':' | '?' | '#' | '%' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') { '_' } else { c })
        .collect();
    let safe = safe.trim().trim_matches('.');
    let name = if safe.is_empty() || safe.len() > 180 { "attachment" } else { safe };
    format!("outputs/gmail/{hash}/{name}")
}

pub(crate) fn gmail_preparation_document(path: &str) -> Option<&str> {
    let (hash, filename) = path.strip_prefix("workspace/outputs/gmail/")?.split_once('/')?;
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || filename.contains('/') {
        return None;
    }
    let suffix = filename.rsplit_once('.')?.1.to_ascii_lowercase();
    matches!(suffix.as_str(), "pdf" | "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "csv" | "tsv"
        | "xls" | "xlsx" | "xlsm" | "ods" | "ppt" | "pptx" | "odp" | "html" | "htm" | "xml").then_some(hash)
}

pub(super) fn save_gmail_attachment(db: &Database, chat: &str, turn: &str, filename: &str, bytes: &[u8]) -> io::Result<String> {
    let workspace = ui_workspace::open_for_chat(db, chat)?;
    let path = gmail_attachment_path(filename, bytes);
    ensure_disk_space(db, chat, turn, &path, workspace.free_disk_bytes().map_err(workspace_failure)?)?;
    let change = workspace.write(&path, bytes).map_err(workspace_failure)?;
    let artifact_path = ui_workspace::register_changes(db, chat, turn, std::slice::from_ref(&change))?
        .into_iter().next().ok_or_else(|| io::Error::other("The Gmail attachment could not be registered as an artifact"))?;
    Ok(json!({"path":change.path,"artifact_path":artifact_path,"sha256":change.sha256,"size":change.size}).to_string())
}

pub(super) fn apply_workspace_change(
    db: &Database,
    chat: &str,
    turn: &str,
    workspace: &TaskWorkspace,
    name: &str,
    args: &Value,
    free: u64,
) -> io::Result<String> {
    let invalid = |summary: &str| tool_error(io::ErrorKind::InvalidInput, "invalid_arguments", false, summary);
    let path = args["path"].as_str().ok_or_else(|| invalid("path is required"))?;
    let relative = workspace_relative(path);
    // A delegated worker's `parent/` names its parent's workspace, which it only reads.
    if ui_workspace::names_parent(db, chat, relative)? {
        return Err(workspace_failure(WorkspaceError::PathOutsideWorkspace { path: path.into() }));
    }
    let inline_report = args["inline_email"] == true;
    if inline_report && (name != "write_file" || args["format"] != "markdown-report"
        || !relative.starts_with("outputs/") || ui_workspace::artifact_path(relative).is_none())
    {
        return Err(invalid("inline_email requires a Markdown report saved under outputs/."));
    }
    let inline_source = if inline_report {
        let content = args["content"].as_str().ok_or_else(|| invalid("content must be a string"))?;
        if !crate::gmail_send::inline_report_fits(content) {
            return Err(invalid("The full report is too large for the email body. Save it as an attachment and provide an email summary."));
        }
        Some(content)
    } else {
        None
    };
    let change = match name {
        "write_file" => {
            let content = args["content"].as_str().ok_or_else(|| invalid("content must be a string"))?;
            ensure_disk_space(db, chat, turn, relative, free)?;
            if args["format"] == "markdown-report" {
                let raw_md = !inline_report
                    && Path::new(relative)
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"));
                if raw_md {
                    workspace.write(relative, content.as_bytes())
                } else {
                    workspace.resolve(relative).map_err(workspace_failure)?;
                    let bytes = crate::gmail_send::render_report(relative, content)?;
                    workspace.write(relative, &bytes)
                }
            } else {
                workspace.write(relative, content.as_bytes())
            }
        }
        "edit_file" => {
            let edits: Vec<TextEdit> = serde_json::from_value(args["edits"].clone())
                .map_err(|_| invalid("edits must be a list of {old, new} strings"))?;
            ensure_disk_space(db, chat, turn, relative, free)?;
            workspace.edit(relative, &edits)
        }
        _ => return Err(invalid("unknown workspace tool")),
    }
    .map_err(workspace_failure)?;
    let registered = if let Some(source) = inline_source {
        ui_workspace::register_inline_report(db, chat, turn, &change, source)?
    } else {
        ui_workspace::register_changes(db, chat, turn, std::slice::from_ref(&change))?
    };
    let artifact_path = registered.into_iter().next();
    Ok(json!({"path":change.path,"artifact_path":artifact_path,"sha256":change.sha256,"size":change.size}).to_string())
}

/// Reads a UTF-8 text file from the Task_Workspace. Errors use the workspace envelope;
/// a missing file keeps `NotFound` so callers can fall back to other roots.
/// With `offset`, or when the file exceeds the full-read limit, read one window of at
/// most [`WORKSPACE_READ_WINDOW`] bytes, headed by its byte range and `next_offset`.
pub(super) fn read_workspace_file(db: &Database, chat: &str, path: &str, offset: Option<u64>) -> io::Result<String> {
    let workspace = ui_workspace::open_for_chat(db, chat)?;
    let path = workspace_relative(path);
    // Spilled output is in the state directory, which a worktree keeps outside its root.
    if path.starts_with(crate::ui_tool_spill::SPILL_DIR) && !workspace.state_inside() {
        let file = workspace.host_path(path).ok_or_else(|| {
            workspace_failure(WorkspaceError::InvalidPath { path: path.into(), reason: "expected a plain relative path" })
        })?;
        if std::fs::symlink_metadata(&file).is_err() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "workspace file not found"));
        }
        let inside = &path[STATE_DIR.len() + 1..];
        return read_window(workspace.state_dir(), inside, path, offset.unwrap_or(0));
    }
    let resolved = workspace.resolve(path).map_err(workspace_failure)?;
    read_resolved(workspace.root(), &resolved, path, offset)
}

pub(super) fn generated_document(path: &str) -> bool {
    Path::new(path).extension().and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension.to_ascii_lowercase().as_str(), "pdf" | "docx" | "pptx" | "xlsx" | "xlsm"))
}

/// `read_file` of `parent/<path>` (or `workspace/parent/<path>`) in a delegated worker's
/// chat: the read's result. `None` when the path has no such prefix or `chat` is not a
/// worker, so the read continues as for any other path.
pub(crate) fn read_parent(db: &Database, chat: &str, path: &str, offset: Option<u64>) -> io::Result<Option<io::Result<String>>> {
    let Some(relative) = workspace_relative(path).strip_prefix(ui_workspace::PARENT_PREFIX) else { return Ok(None) };
    let Some(parent) = ui_workspace::parent_workspace(db, chat)? else { return Ok(None) };
    Ok(Some(read_parent_file(&parent, relative, offset)))
}

/// A delegated worker's read of `relative` in its parent's workspace (`parent/<relative>`).
/// Confined to the parent's root; the parent's `.kageha/` and other workers' workspaces are
/// refused with `path_outside_workspace`. Read-only: no write path takes this prefix.
pub(super) fn read_parent_file(parent: &TaskWorkspace, relative: &str, offset: Option<u64>) -> io::Result<String> {
    let resolved = ui_workspace::resolve_in_parent(parent, relative).map_err(workspace_failure)?;
    read_resolved(parent.root(), &resolved, relative, offset).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            workspace_failure(WorkspaceError::NotFound { path: format!("{}{relative}", ui_workspace::PARENT_PREFIX) })
        } else {
            error
        }
    })
}

/// Reads `resolved`, a path [`TaskWorkspace::resolve`] returned for `path` in the workspace
/// at `root`: whole text, or one window with `offset` and always for spilled output.
pub(super) fn read_resolved(root: &Path, resolved: &Path, path: &str, offset: Option<u64>) -> io::Result<String> {
    let relative = resolved.strip_prefix(root).map_err(|_| {
        workspace_failure(WorkspaceError::PathOutsideWorkspace { path: path.into() })
    })?;
    if !resolved.exists() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "workspace file not found"));
    }
    let relative = relative.to_str().ok_or_else(|| io::Error::other("path is not UTF-8"))?;
    if offset.is_none() && !relative.starts_with(crate::ui_tool_spill::SPILL_DIR)
        && std::fs::metadata(resolved)?.len() <= kageha_workspace::TEXT_LIMIT as u64
    {
        return native_chat::read_file(root, relative).map_err(ui_uploads::read_failure);
    }
    read_window(root, relative, relative, offset.unwrap_or(0))
}

/// One window of at most [`WORKSPACE_READ_WINDOW`] bytes of `relative` under `base`, headed
/// by its byte range (named `shown`) and `next_offset`.
pub(super) fn read_window(base: &Path, relative: &str, shown: &str, offset: u64) -> io::Result<String> {
    let control = kageha_runtime::execution::Control { cancelled: &AtomicBool::new(false), deadline: None };
    let range = kageha_workspace::ReadWorkspace::new(base)?
        .read_text_range(relative, offset, WORKSPACE_READ_WINDOW, &control)
        .map_err(|error| match error.kind() {
            io::ErrorKind::InvalidInput => tool_error(io::ErrorKind::InvalidInput, "invalid_arguments", false, &error.to_string()),
            _ => ui_uploads::read_failure(error),
        })?;
    let next = if range.end < range.total { format!("next_offset {}", range.end) } else { "end of file".into() };
    Ok(format!("[{shown} bytes {}-{} of {}; {next}]\n{}", range.start, range.end, range.total, range.text))
}

/// Returns a window from the same bytes whose digest the spill reader verified.
pub(super) fn text_window(path: &str, text: &str, offset: u64) -> io::Result<String> {
    let total = text.len();
    let mut start = usize::try_from(offset).ok().filter(|offset| *offset <= total)
        .ok_or_else(|| tool_error(io::ErrorKind::InvalidInput, "invalid_arguments", false,
            "The offset is past the end of the extracted text."))?;
    while !text.is_char_boundary(start) { start += 1; }
    let mut end = (start + WORKSPACE_READ_WINDOW).min(total);
    while !text.is_char_boundary(end) { end -= 1; }
    let next = if end < total { format!("next_offset {end}") } else { "end of file".into() };
    Ok(format!("[{path} bytes {start}-{end} of {total}; {next}]\n{}", &text[start..end]))
}

/// The Task_Workspace tree for `list_workspace_files`, excluding the host-owned `.kageha/`
/// directory (with external state: a top-level `.git`), write temp files and symbolic
/// links. Nested worker workspaces under `agents/` are listed as directories without their
/// files, which belong to the worker. A worker's listing names its read-only parent prefix.
pub(super) fn workspace_listing(db: &Database, chat: &str, cancel: &AtomicBool) -> io::Result<Value> {
    let workspace = ui_workspace::open_for_chat(db, chat)?;
    let mut files = Vec::new();
    let mut directories = Vec::new();
    let mut truncated = false;
    let mut visited = 0;
    let mut pending = vec![(workspace.root().to_path_buf(), String::new())];
    'scan: while let Some((directory, prefix)) = pending.pop() {
        for entry in std::fs::read_dir(&directory)? {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Turn cancelled"));
            }
            visited += 1;
            if visited > WORKSPACE_SCAN_ENTRIES {
                truncated = true;
                break 'scan;
            }
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else { continue };
            let hidden = if workspace.state_inside() { STATE_DIR } else { ".git" };
            if name.chars().any(char::is_control) || name.starts_with(".kageha-tmp-")
                || (prefix.is_empty() && name == hidden)
            {
                continue;
            }
            let nested = workspace.state_inside() && prefix == kageha_workspace::task::AGENTS_DIR
                && kageha_workspace::task::is_nested_root(&entry.path());
            let path = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            let kind = entry.file_type()?;
            if kind.is_dir() && kageha_workspace::task::is_dependency_dir(&entry.file_name().to_string_lossy()) {
                continue;
            }
            if kind.is_dir() {
                if !nested {
                    pending.push((entry.path(), path.clone()));
                }
                directories.push(path);
            } else if kind.is_file() {
                if files.len() >= WORKSPACE_LIST_FILES {
                    truncated = true;
                    continue;
                }
                let size = entry.metadata()?.len();
                files.push((path, size));
            }
        }
    }
    files.sort_unstable();
    directories.sort_unstable();
    // The user's attachments in `inputs/` (Requirement 20.1) are marked: not artifacts.
    let inputs: std::collections::HashSet<String> =
        workspace.inputs().map_err(workspace_failure)?.into_iter().map(|input| input.path).collect();
    let files: Vec<_> = files.into_iter().map(|(path, size)| {
        let mut file = json!({"path":path,"artifact_path":format!("{WORKSPACE_PREFIX}{path}"),"size":size});
        if inputs.contains(&path) {
            file["input"] = json!(true);
        }
        file
    }).collect();
    let mut listing = json!({"root":kageha_workspace::task::WORKSPACE_DIR,"directories":directories,"files":files,"truncated":truncated});
    if ui_workspace::parent_chat(db, chat)?.is_some() {
        listing["parent_read_prefix"] = json!(ui_workspace::PARENT_PREFIX);
    }
    Ok(listing)
}

