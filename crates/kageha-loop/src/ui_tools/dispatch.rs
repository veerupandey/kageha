use super::*;

/// Model-facing worker summary: keeps identity, status, result, and artifacts while
/// omitting echoed `objective`, UI controls, and `progress.last_tool` (raw tool cards).
fn compact_job(job: Value) -> Value {
    let mut out = serde_json::Map::new();
    for k in ["id", "state", "label", "session_id"] {
        if let Some(v) = job.get(k).filter(|v| !v.is_null()) { out.insert(k.into(), v.clone()); }
    }
    if let Some(v) = job.get("title").filter(|v| v.as_str().is_some_and(|s| !s.is_empty())) { out.insert("title".into(), v.clone()); }
    if let Some(persona) = job["spec"]["persona_id"].as_str() { out.insert("spec".into(), json!({"persona_id": persona})); }
    if job["workspace"]["mode"] == "worktree" { out.insert("workspace".into(), job["workspace"].clone()); }
    if job["artifacts"].as_array().is_some_and(|a| !a.is_empty()) { out.insert("artifacts".into(), job["artifacts"].clone()); }
    if job["result"].as_object().is_some_and(|m| !m.is_empty()) { out.insert("result".into(), job["result"].clone()); }
    if job["error"]["code"].as_str().is_some_and(|s| !s.is_empty()) || !job["error"]["approval_id"].is_null() {
        out.insert("error".into(), job["error"].clone());
    }
    if !job["question"].is_null() { out.insert("question".into(), job["question"].clone()); }
    if matches!(job["state"].as_str(), Some("queued" | "running" | "cancelling" | "waiting_input")) {
        let mut prog = json!({"steps": job["progress"]["steps"]});
        if !job["progress"]["current_tool"].is_null() { prog["current_tool"] = job["progress"]["current_tool"].clone(); }
        out.insert("progress".into(), prog);
    }
    Value::Object(out)
}

impl Tools<'_> {
    fn metered_media<T>(&self, suffix: &str, provider: &str, est: i64, f: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let key = crate::ui_usage_allowance::next_attempt_key(&format!("{}:media:{suffix}", self.turn));
        let reserved = match crate::ui_usage_allowance::reserve_if_configured(self.db, "owner", &key, "media", provider, est, crate::ui_schedules::timestamp()) {
            Ok(opt) => opt.is_some(),
            Err((_, msg)) => return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("allowance_depleted: {msg}"))),
        };
        let res = f();
        if reserved {
            let _ = crate::ui_usage_allowance::settle(self.db, &key, None, if res.is_ok() { "settled" } else { "released" }, crate::ui_schedules::timestamp());
        }
        res
    }
    /// Returns the browser tool spec(s) for this turn: lean `browser` (+ conditional `browser_secret`)
    /// on interactive/unattended turns, or the legacy workflow-scoped suite when constrained.
    pub(crate) fn lean_browser_specs(&self, protected_mailboxes: &[String], mailbox_help: &str) -> Vec<Value> {
        let mut out = vec![crate::lean_browser::browser_spec()];
        if crate::lean_browser::secret_tool_needed(self.db, &self.persona, protected_mailboxes) {
            out.push(crate::lean_browser::browser_secret_spec(mailbox_help));
        }
        out
    }

    pub(super) fn invoke_tool(
        &self, call: &Value, control: &kageha_core::contracts::execution::Control<'_>,
        native_search: Option<&kageha_models::native_search::Call>,
    ) -> io::Result<String> {
        let name = call["name"].as_str().unwrap_or("");
        let args = &call["arguments"];
        if name == "skill_author" {
            if !self.local_admin_allowed() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Author skills from the local main chat"));
            }
            return crate::ui_skills::author_from_agent(self.db, self.chat, self.turn, args)
                .map(|result| result.to_string())
                .map_err(api_failure);
        }
        if name == "mcp_manage" {
            if !self.local_admin_allowed() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Manage MCP servers from the local main chat"));
            }
            let op = args["op"].as_str().unwrap_or("list");
            if op == "list" {
                return crate::ui_mcp::catalog(self.db)
                    .map(|servers| json!({"ok": true, "servers": servers}).to_string())
                    .map_err(api_failure);
            }
            let policy = {
                let db = self.db.lock().map_err(|_| io::Error::other("Policy unavailable"))?;
                crate::ui_approvals::owned(&db)?
            };
            if policy.requires_manual("mcp_manage")
                && !ui_approvals::require(
                    self.db,
                    self.chat,
                    self.turn,
                    "mcp_manage",
                    &format!("MCP {op}: {}", args["name"].as_str().unwrap_or("")),
                    &json!({"op": op, "name": args["name"], "transport": args["transport"], "command": args["command"], "url": args["url"]}),
                    self.cancel,
                )?
            {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "MCP change was declined"));
            }
            return match op {
                "save" | "test" => {
                    let dry_run = op == "test";
                    let mut payload = args.clone();
                    if let Some(obj) = payload.as_object_mut() {
                        obj.remove("op");
                        obj.entry("enabled".to_string()).or_insert(json!(true));
                    }
                    crate::ui_mcp::save(self.db, &payload, dry_run)
                        .map(|result| result.to_string())
                        .map_err(api_failure)
                }
                "remove" => {
                    let server = argument_text(&args["name"], crate::server::identifier, "Provide a valid MCP server name")?;
                    crate::ui_mcp::remove(self.db, server)
                        .map(|result| result.to_string())
                        .map_err(api_failure)
                }
                _ => Err(io::Error::new(io::ErrorKind::InvalidInput, "Use op: list, save, test, or remove")),
            };
        }
        if name == "scheduled_jobs" {
            if self.depth != 0 || self.scheduled || !self.remote.is_null() || !self.workflow.is_null() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Manage schedules from the owning chat"));
            }
            let key = call["id"].as_str().filter(|id| !id.is_empty())
                .map(|id| format!("turn:{}:{id}", self.turn));
            return crate::ui_schedules::execute(self.db, self.workspace, args, key.as_deref(), Some((self.chat,self.turn)))
                .map(|result| result.to_string()).map_err(api_failure);
        }
        if name == "event_trigger" {
            if !self.canvas_allowed() {
                return Err(tool_error(io::ErrorKind::PermissionDenied, "tool_unavailable", false,
                    "event_trigger is only available to the main agent of a local turn"));
            }
            return crate::ui_triggers::execute_tool(self.db, self.workspace, self.chat, args)
                .map(|r| r.to_string()).map_err(api_failure);
        }
        if name == "workspace_recall" {
            let q = args["query"].as_str().unwrap_or("");
            let limit = args["limit"].as_u64().unwrap_or(10) as usize;
            return crate::ui_recall::search(self.db, self.workspace, q, limit)
                .map(|r| r.to_string()).map_err(api_failure);
        }
        if matches!(name, "canvas" | "ui") {
            if !self.canvas_allowed() {
                return Err(tool_error(io::ErrorKind::PermissionDenied, "tool_unavailable", false,
                    &format!("The {name} tool is only available to the main agent of a local turn")));
            }
            return (if name == "canvas" { crate::ui_canvas::apply(self.db, self.chat, self.turn, args) }
                else { crate::ui_control::apply(self.db, self.chat, self.turn, args, Some(self.workspace)) }).map(|r| r.to_string());
        }
        if name == "ask_human" && self.depth == 0 {
            let call_id = call["id"].as_str();
            return crate::ui_questions::ask_with_wait(
                self.db,
                self.chat,
                self.turn,
                call_id,
                args,
                self.cancel,
                !self.scheduled,
            );
        }
        if name == "task_plan" && self.depth == 0 {
            return crate::ui_task_plan::update(self.db, self.chat, self.turn, args, self.cancel);
        }
        // load_skill is the earlier name of skill_read, kept for old checkpoints and transcripts.
        if matches!(name, "skill_read" | "load_skill") {
            let name = argument_text(&args["name"], |_| true, "Skill name required")?;
            let crate::ui_skills::LoadedSkill { text: body, dependencies } =
                crate::ui_skills::load_for_model(self.db, &self.persona, name, self.shell_listed())?;
            if dependencies.is_empty() { return Ok(body); }
            let catalog = self.mcp_catalog();
            let loaded: Vec<_> = catalog.iter().filter_map(crate::ui_discovery::Entry::tool)
                .filter(|entry| dependencies.contains(&entry.name) || dependencies.contains(&entry.id))
                .map(|entry| callable(&entry, &catalog)).collect();
            return Ok(format!("{body}\n\nAvailable tool dependencies: {}", json!(loaded)));
        }
        if name == "discover_capabilities" {
            return self.discover_capabilities(args);
        }
        if name == "plugin_app_bridge" {
            if !self.main_or_full() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied,"App connection setup is available to the local main agent"));
            }
            let plugin=argument_text(&args["plugin"], crate::server::identifier, "Provide the installed plugin name")?;
            let app=argument_text(&args["app"], |s| !s.is_empty() && s.len() <= 80, "Provide the installed app name")?;
            let action=args["action"].as_str().unwrap_or("discover");
            let installed=crate::ui_plugins::list(self.db)?;
            let record=installed["plugins"].as_array().into_iter().flatten().find(|v|v["name"]==plugin && v["status"]=="installed").ok_or_else(||io::Error::other("Installed plugin not found"))?;
            let app_row=record["apps"].as_array().into_iter().flatten().find(|v|v["name"]==app && v["integration"].is_null()).ok_or_else(||io::Error::other("Installed app requiring a bridge not found"))?;
            let connector=app_row["connector_id"].as_str().ok_or_else(||io::Error::other("Installed app identity unavailable"))?;
            let package=record["package_sha256"].as_str().filter(|s|!s.is_empty()).ok_or_else(||io::Error::other("Installed plugin package identity unavailable"))?;
            let policy={let db=self.db.lock().map_err(|_|io::Error::other("Policy unavailable"))?;crate::ui_approvals::owned(&db)?};
            if !self.allowed("mcp_call") {return Err(io::Error::new(io::ErrorKind::PermissionDenied,"MCP access is excluded by this agent's policy"));}
            policy.check_action("mcp_call")?;
            let servers=crate::ui_mcp::catalog(self.db).map_err(|_|io::Error::other("MCP catalog unavailable"))?;
            let candidates=plugin_bridge_candidates(record,&servers,|name|self.workflow.is_null() && self.allowed(name));
            if action=="discover" {
                return Ok(json!({"plugin":plugin,"app":app,"connector_id":connector,"bridge":app_row["bridge"],
                    "candidates":candidates,"note":"Candidates are already connected MCP servers, not proof of compatibility. Inspect their tool descriptions with discover_capabilities, select only the operations needed, and link under policy. Existing grants and tool-call approvals remain in force."}).to_string());
            }
            if action!="link" {return Err(io::Error::other("Use discover or link"));}
            let server=argument_text(&args["server"], crate::server::identifier, "Provide a candidate MCP server")?;
            let selected=args["tools"].as_array().filter(|v|!v.is_empty() && v.len()<=16).ok_or_else(||io::Error::other("Select one to sixteen needed MCP tools"))?;
            let reason=argument_text(&args["reason"], |s| !s.trim().is_empty() && s.len() <= 500 && !s.chars().any(char::is_control), "Explain why the server matches the app and task")?;
            let candidate=candidates.iter().find(|v|v["server"]==server).ok_or_else(||io::Error::other("The server is not currently eligible"))?;
            let mut chosen=std::collections::BTreeSet::new();
            for item in selected {
                let tool=item.as_str().ok_or_else(||io::Error::other("Invalid selected tool"))?;
                if !candidate["tools"].as_array().is_some_and(|list|list.iter().any(|v|v["name"]==tool)) || !chosen.insert(tool.to_owned()) {
                    return Err(io::Error::other("Selected tools must be distinct eligible tools on the candidate server"));
                }
            }
            if !app_row["bridge"]["server"].is_null() {
                return Err(io::Error::other("This app already has a bridge. Review or change it in Settings → Extensions → Plugins."));
            }
            let revision=candidate["revision"].as_u64().ok_or_else(||io::Error::other("MCP server revision unavailable"))?;
            let payload=json!({"plugin":plugin,"app":app,"connector_id":connector,"package_sha256":package,"server":server,"expected_server_revision":revision,"tools":chosen.into_iter().collect::<Vec<_>>()});
            let context=json!({"bridge":payload,"reason":reason,"class":"external_write","call_id":call["id"]});
            let detail=format!("Link plugin {plugin}, app {app} to MCP server {server} using tools {}. The agent's reason: {reason}. This does not create an account grant.",payload["tools"]);
            if !ui_approvals::require(self.db,self.chat,self.turn,name,&detail,&context,self.cancel)? {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied,"App connection was declined"));
            }
            if self.cancel.load(Ordering::Relaxed) {return Err(io::Error::new(io::ErrorKind::Interrupted,"Turn cancelled"));}
            let current=self.mcp_catalog();
            for tool in payload["tools"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                let id=kageha_execution::mcp::tool_id(server,tool);
                policy.check_action(&id)?;
                if !current.iter().any(|v|v["mcp_server"]==server && v["mcp_tool"]==tool) {
                    return Err(io::Error::other("MCP tool access changed; discover candidates again"));
                }
            }
            let result=crate::ui_plugin_apps::set_new_bridge(self.db,&payload)?;
            return Ok(result.to_string());
        }
        if name == "plugin_connection" {
            if !self.main_or_full() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Plugin connection setup is available to the local main agent"));
            }
            let plugin=args["plugin"].as_str().filter(|s|crate::server::identifier(s))
                .ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"Provide the installed plugin name"))?;
            let server=args["server"].as_str().filter(|s|crate::server::identifier(s))
                .ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"Provide its installed MCP server name"))?;
            let action=args["action"].as_str().unwrap_or("status");
            let (config, status)=plugin_connection_state(self.db,plugin,server)?;
            if action=="status" { return Ok(status.to_string()); }
            if action!="activate" {return Err(io::Error::new(io::ErrorKind::InvalidInput,"Use status or activate"));}
            if status["activation"]=="uncertain" {
                return Err(io::Error::other("A previous activation is unresolved. Review and connect manually in Settings → Extensions → Connections; automatic activation remains blocked."));
            }
            if status["ready"]==true {return Ok(status.to_string());}
            if status["authorization"]!="ready" || !matches!(config["transport"].as_str(),Some("http"|"streamable_http")) || config["oauth"].is_null() {
                return Err(io::Error::other("This server needs connection setup or authorization in Settings → Extensions → Connections before automatic activation."));
            }
            let revision=config["revision"].as_u64().ok_or_else(||io::Error::other("MCP configuration revision is unavailable"))?;
            let policies=kageha_core::policy::specialist::policies(&self.persona)?;
            let dependency=kageha_core::policy::specialist::evaluate(&policies,"mcp_call")?;
            if !dependency.allowed {return Err(io::Error::new(io::ErrorKind::PermissionDenied,"MCP access is excluded by this agent's policy"));}
            let policy={let db=self.db.lock().map_err(|_|io::Error::other("Policy unavailable"))?;crate::ui_approvals::owned(&db)?};
            policy.check_action("mcp_call")?;
            let plugin_revision=status["plugin_revision"].as_u64().ok_or_else(||io::Error::other("Plugin revision is unavailable"))?;
            let context=json!({"plugin":plugin,"server":server,"revision":revision,"plugin_revision":plugin_revision,"transport":config["transport"],
                "endpoint":config["url"],"class":"external_write","call_id":call["id"]});
            if dependency.review && !ui_approvals::require_specialist(self.db,self.chat,self.turn,"mcp_call",&context,self.cancel)? {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied,"MCP access was declined"));
            }
            if policy.requires_manual("mcp_call") && !ui_approvals::require(self.db,self.chat,self.turn,"mcp_call","Connect the reviewed plugin MCP server",&context,self.cancel)? {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied,"MCP access was declined"));
            }
            if !ui_approvals::require(self.db,self.chat,self.turn,name,"Activate the reviewed plugin MCP connection",&context,self.cancel)? {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied,"Plugin connection activation was declined"));
            }
            if self.cancel.load(Ordering::Relaxed) {return Err(io::Error::new(io::ErrorKind::Interrupted,"Turn cancelled"));}
            let attempt=crate::browser_client::unique_id();
            reserve_plugin_activation(self.db,plugin,server,plugin_revision,revision,&attempt)?;
            match crate::ui_mcp::activate(self.db,server,revision) {
                Ok(_) => {
                    complete_plugin_activation(self.db,plugin,server,&attempt)?;
                    let (_,state)=plugin_connection_state(self.db,plugin,server)?;
                    return Ok(state.to_string());
                }
                Err(_) => return Err(io::Error::other("Plugin activation could not be confirmed. Check plugin_connection status; do not repeat the activation.")),
            }
        }
        if matches!(name, "skill_search" | "skill_preview" | "skill_install" | "skill_status") {
            use crate::ui_remote_skills as skills;
            if !self.remote_skills_available() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Remote skills are available in the local main chat"));
            }
            if name == "skill_search" {
                let web = |query: &str, control: &kageha_core::contracts::execution::Control<'_>| {
                    crate::ui_web_search::search(self.db, self.workspace,
                        self.media_preferences["web_search"].as_str(), query, control, native_search)
                };
                let web_allowed = kageha_core::policy::specialist::policies(&self.persona)
                    .and_then(|policies| kageha_core::policy::specialist::evaluate(&policies, "web_search"))
                    .is_ok_and(|gate| gate.allowed && !gate.review)
                    && self.db.lock().ok().and_then(|db| ui_approvals::owned(&db).ok())
                        .is_some_and(|policy| !policy.requires_manual("web_search") && policy.check_action("web_search").is_ok());
                return skills::search(self.db, args, control, web_allowed.then_some(&web))
                    .map(|result| result.to_string());
            }
            if name == "skill_preview" {
                return skills::preview(self.db, self.chat, args["source"].as_str().unwrap_or_default(), control)
                    .map(|result| result.to_string());
            }
            let id = args["preview_id"].as_str().filter(|id| !id.is_empty() && id.len() <= 64)
                .ok_or_else(|| io::Error::other("Provide the skill preview_id"))?;
            if name == "skill_status" {
                return skills::status(self.db, self.chat, id).map(|result| result.to_string());
            }
            let status = skills::status(self.db, self.chat, id)?;
            let overwrite = args["overwrite"] == true;
            let detail = format!("Install the skill package: {}", status["preview"]);
            let context = json!({"preview":status["preview"],"overwrite":overwrite,"resource":id,"call_id":call["id"]});
            if !ui_approvals::require_control(self.db, self.chat, self.turn, name, &detail, &context, control)? {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Skill installation was declined"));
            }
            return skills::install(self.db, self.chat, id, overwrite, control)
                .map(|result| result.to_string());
        }
        if matches!(name, "plugin_preview" | "plugin_install" | "plugin_status") {
            if !self.main_or_full() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Plugin installation is available to the local main agent"));
            }
            if name == "plugin_preview" {
                let plugin = args["name"].as_str().filter(|name| !name.is_empty() && name.len() <= 80)
                    .ok_or_else(|| io::Error::other("Provide the official plugin name"))?;
                return crate::ui_plugins::preview(self.db, self.chat, plugin, self.cancel).map(|value| value.to_string());
            }
            let preview_id = args["preview_id"].as_str().filter(|id| !id.is_empty() && id.len() <= 256)
                .ok_or_else(|| io::Error::other("Provide the plugin preview_id"))?;
            if name == "plugin_status" {
                return crate::ui_plugins::status(self.db, self.chat, preview_id).map(|value| value.to_string());
            }
            let preview = crate::ui_plugins::summary(self.db, self.chat, preview_id)?;
            if preview["installable"] != true {
                return Err(io::Error::other("This plugin has no supported components to install; inspect its preview for limitations."));
            }
            let context = json!({"preview":preview, "arguments_sha256":kageha_core::policy::input_digest(args),
                "call_id":call["id"], "class":"external_write"});
            let detail = format!("Install the inspected plugin package and supported components: {}", context["preview"]);
            if !ui_approvals::require(self.db, self.chat, self.turn, name, &detail, &context, self.cancel)? {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Plugin installation was declined"));
            }
            return crate::ui_plugins::install(self.db, self.chat, preview_id, &context["preview"], self.cancel)
                .map(|value| value.to_string());
        }
        if matches!(name, "find_past_files" | "attach_past_file" | "attach_past_files") {
            if !self.main_or_full() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Past file search is available to the local main agent"));
            }
            if name == "find_past_files" {
                let query = args["query"].as_str().unwrap_or("");
                let result = match args["kind"].as_str() {
                    Some(kind) => ui_uploads::media_references(self.db, self.chat, query, kind),
                    None => ui_uploads::past_files(self.db, self.chat, query, true),
                }?;
                return Ok(result.to_string());
            }
            if !self.workflow.is_null() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Past-file access requires the local owning chat"));
            }
            let legacy = name == "attach_past_file";
            let selection = if legacy {
                json!([{"filename":args["filename"],"version":args["version"]}])
            } else {
                args["files"].clone()
            };
            let (selected, mut attachments) = ui_uploads::current_past_file_receipts(
                self.db, self.chat, &selection, control,
            )?;
            let missing: Vec<_> = selected.iter().zip(&attachments)
                .filter(|(_, receipt)| receipt.is_none())
                .map(|(file, _)| file.clone())
                .collect();
            if missing.is_empty() {
                let mut files: Vec<_> = attachments.into_iter().flatten().collect();
                return Ok(if legacy { files.remove(0) } else { json!({"files":files}) }.to_string());
            }
            let files = ui_uploads::preflight_past_files(self.db, self.chat, &Value::Array(missing), control)?;
            let detail = if legacy {
                format!("Copy {} from an earlier chat into this chat", files[0].filename)
            } else {
                let filenames = files.iter().map(|file| {
                    if selected.iter().any(|other| other["filename"] == file.filename && other["version"] != file.version) {
                        format!("{} (version {})", file.filename, &file.version[..12])
                    } else {
                        file.filename.clone()
                    }
                }).collect::<Vec<_>>();
                format!("Copy these files from earlier chats into this chat\n- {}", filenames.join("\n- "))
            };
            let context = if legacy {
                json!({"resource":args["filename"],"version":args["version"],"class":"external_write",
                    "arguments_sha256":kageha_core::policy::input_digest(args),"call_id":call["id"]})
            } else {
                ui_approvals::past_file_copy_context(&selection, &call["id"])
            };
            if !ui_approvals::require_control(self.db, self.chat, self.turn, name, &detail, &context, control)? {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Past-file attachment declined. Respect this decision and continue with available files."));
            }
            if attachments.iter().any(Option::is_some) {
                let (_, available) = ui_uploads::current_past_file_receipts(self.db, self.chat, &selection, control)?;
                for (receipt, current) in attachments.iter_mut().zip(available) {
                    if receipt.is_some() {
                        *receipt = Some(current.ok_or_else(|| io::Error::new(
                            io::ErrorKind::NotFound,
                            "A reference already in this chat changed while awaiting approval. No additional files were copied.",
                        ))?);
                    }
                }
            }
            let copied = ui_uploads::attach_past_files(self.db, self.chat, &files, control)?;
            for (receipt, file) in attachments.iter_mut().filter(|receipt| receipt.is_none()).zip(copied) {
                *receipt = Some(file);
            }
            let mut files: Vec<_> = attachments.into_iter().flatten().collect();
            return Ok(if legacy { files.remove(0) } else { json!({"files":files}) }.to_string());
        }
        if name == "search_past_chats" {
            if !self.main_or_full() {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Past chat search is available to the local main agent"));
            }
            let query = args["query"].as_str().unwrap_or("");
            if args["scope"] == "current" {
                return crate::ui_history::search_current(self.db, self.chat, query).map(|result| result.to_string());
            }
            return crate::ui_history::search(self.db, self.chat, query)
                .map(|result| result.to_string());
        }
        if name == "web_search" {
            let query = args["query"].as_str().map(str::trim)
                .filter(|query| (2..=400).contains(&query.chars().count()))
                .ok_or_else(|| io::Error::other("Provide a web search query of 2 to 400 characters"))?;
            return crate::ui_web_search::search(self.db, self.workspace, self.media_preferences["web_search"].as_str(), query, control, native_search);
        }
        if name == "web_fetch" && browser_client::configured() {
            let scope = crate::ui_research::source_scope(self.chat, self.turn, &self.persona["id"], &self.browser_constraints);
            let mut window = args.clone();
            let records = args.get("records");
            if records.is_none() && window.get("window_chars").is_none() && std::env::var("KAGEHA_CONTEXT_ASSEMBLY").as_deref() == Ok("stable") {
                window["window_chars"] = json!(2400);
            }
            let page = crate::ui_research::progressive_stored(self.db, self.chat, &scope, &window, self.cancel, || {
                let url = args["url"].as_str().filter(|url| url.starts_with("https://") && url.len() <= 2048)
                    .ok_or_else(|| io::Error::other("Provide an HTTPS URL for the public source"))?;
                let read_deadline = std::time::Instant::now() + std::time::Duration::from_secs(16);
                let read_control = kageha_core::contracts::execution::Control {
                    cancelled: self.cancel,
                    deadline: Some(control.deadline.map_or(read_deadline, |deadline| deadline.min(read_deadline))),
                };
                read_control.check()?;
                let mut client = if self.remote.is_null() { web_browser::connect(self.db, self.chat, "agent")? }
                    else { browser_client::Client::connect(self.chat, "agent")? };
                let mut params = json!({"url":url,"backend":"http","max_chars":8000,
                    "offset":args["offset"].as_u64().unwrap_or(0),"retain_text":records.is_none()});
                if let Some(records) = records { params["records"] = records.clone(); }
                let page = client.call_controlled("read_page", params, None, &browser_client::unique_id(), &read_control)?;
                if records.is_some() && page["ok"] == true && page["format"] != "json_records" {
                    return Err(tool_error(io::ErrorKind::InvalidData, "research_record_query_unavailable", false,
                        "This read did not return the requested JSON records."));
                }
                Ok(page)
            })?;
            return Ok(page.to_string());
        }
        if name=="knowledge_search" {
            let scope=crate::ui_knowledge::pinned(self.workspace,&self.persona,&self.knowledge_scope)?;
            return crate::ui_agents::search_knowledge_scoped(self.db,self.persona["id"].as_str().unwrap_or("main"),args,self.cancel,Some(&scope)).map(|v|v.to_string());
        }
        if name=="knowledge_list" {
            let scope=crate::ui_knowledge::pinned(self.workspace,&self.persona,&self.knowledge_scope)?;
            let shared=crate::ui_knowledge::list_scoped(self.db,&scope)?;
            return crate::ui_agents::knowledge_context(self.db,self.persona["id"].as_str().unwrap_or("main"))
                .map(|v|json!({"files":v,"shared":shared,"capabilities":kageha_workspace::knowledge::capabilities()}).to_string()).map_err(|(_,e)|io::Error::other(e));
        }
        if name.starts_with("computer_") || matches!(name, "overlay_draw" | "overlay_clear") {
            if crate::linux_session::mode(&self.remote) == Some("desktop") {
                return crate::docker_desktop::tool(self, call);
            }
            if !self.remote.is_null() { return Err(io::Error::other("Desktop control is unavailable on the selected SSH destination")); }
            crate::supervisor::require("computer")?;
            let reply = crate::computer_host::tool(self.db, self.chat, self.turn, call, self.cancel)?;
            if matches!(name, "computer_display" | "computer_observe" | "computer_inspect" | "computer_inspect_region") {
                if let Ok(mut parsed) = serde_json::from_str::<Value>(&reply) {
                    if let Some(shot) = parsed["result"]["screenshot_file_path"]
                        .as_str()
                        .or_else(|| parsed["screenshot_file_path"].as_str())
                        .filter(|p| !p.trim().is_empty())
                    {
                        let vision = crate::ui_vision::read_file(self, shot, None);
                        if parsed["result"].is_object() {
                            parsed["result"]["vision"] = json!(vision);
                            return Ok(parsed.to_string());
                        }
                    }
                }
            }
            return Ok(reply);
        }
        if name.starts_with("memory_") {
            return crate::service_host::tool(
                self.db,
                self.workspace,
                self.chat,
                self.persona["id"].as_str().unwrap_or("main"),
                self.turn,
                call,
                self.cancel,
            );
        }
        if name == crate::ui_team_log::UPDATE {
            let scope = self.team_log.filter(|_| self.can_update_team_log())
                .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "Only the active team coordinator can update this work log"))?;
            return crate::ui_team_log::stage(self.db, scope, self.chat, self.turn, args).map(|value| value.to_string());
        }
        if name == crate::ui_team_log::SEARCH {
            let scope = self.team_log.ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "This chat has no team work log"))?;
            return crate::ui_team_log::search(self.db, scope, args).map(|value| value.to_string());
        }
        if name == "gmail_prepare_send" {
            let mut scheduled_args;
            let args = if self.scheduled {
                let key = crate::ui_store::text(args, "request_key", 120)
                    .map_err(api_failure)?;
                scheduled_args = args.clone();
                scheduled_args["request_key"] = json!(format!("scheduled:{}", crate::webui::turn_id(self.turn, key)));
                &scheduled_args
            } else {
                args
            };
            return crate::gmail_send::prepare_for_chat(self.db, self.integration_agent(), args, Some((self.chat,self.turn)))
                .map(|value| value.to_string()).map_err(api_failure);
        }
        if name == "gmail_download_attachment" {
            let agent = self.integration_agent();
            let account = crate::native_auth::gmail_account(args)
                .map_err(|(_, error)| io::Error::new(io::ErrorKind::InvalidInput, error))?;
            let message = args["message_id"].as_str().unwrap_or_default();
            let part = args["part_id"].as_str().unwrap_or_default();
            let result = crate::native_auth::gmail_attachment(self.db, agent, account, message, part, self.cancel)
                .map_err(|(status, message)| {
                let (kind, code) = match status {
                    400 => (io::ErrorKind::InvalidInput, "invalid_arguments"),
                    403 => (io::ErrorKind::PermissionDenied, "gmail_access_required"),
                    404 => (io::ErrorKind::NotFound, "gmail_attachment_not_found"),
                    413 => (io::ErrorKind::InvalidData, "gmail_attachment_too_large"),
                    _ => (io::ErrorKind::Other, "gmail_attachment_read_failed"),
                };
                tool_error(kind, code, status == 502 && (message.contains("HTTP 429")
                    || message.contains("HTTP 5") || message.contains("transport")), &message)
            })?;
            if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Attachment download cancelled"));
            }
            return save_gmail_attachment(self.db, self.chat, self.turn, &result.0, &result.1);
        }
        if name == "integration_read" {
            return integration_read(self.db, self.integration_agent(), args, self.cancel);
        }
        if name == "mcp_receipts" {
            return crate::ui_mcp::receipts(self.db, self.chat).map(|v| v.to_string());
        }
        // An MCP tool by id: from mcp_call (rewritten by `invoke`), or a direct call kept
        // for old checkpoints and transcripts.
        if name.starts_with("mcp_") {
            if !self.mcp_catalog().iter().any(|tool| tool["function"]["name"] == name) {
                return Err(tool_error(io::ErrorKind::PermissionDenied, "mcp_tool_unavailable", false,
                    "This MCP tool is not available to this agent. Use discover_capabilities to find an eligible tool."));
            }
            let (config, tool) =
                crate::ui_mcp::resolve(self.db, name).map_err(api_failure)?;
            let detail = format!(
                "Use MCP tool {} on server {}",
                tool,
                config["name"].as_str().unwrap_or("")
            );
            let hash = format!(
                "{:x}",
                <sha2::Sha256 as sha2::Digest>::digest(args.to_string().as_bytes())
            );
            if !ui_approvals::require(
                self.db,
                self.chat,
                self.turn,
                name,
                &detail,
                &json!({"tool":tool,"server":config["name"],"revision":config["revision"],"arguments_sha256":hash}),
                self.cancel,
            )? {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "The user declined this MCP action",
                ));
            }
            let (fresh, _) =
                crate::ui_mcp::resolve(self.db, name).map_err(api_failure)?;
            if fresh != config {
                return Err(io::Error::other(
                    "MCP configuration changed during approval",
                ));
            }
            return crate::ui_mcp::invoke(
                self.db,
                self.chat,
                self.turn,
                call["id"].as_str().unwrap_or(""),
                &config,
                &tool,
                args.clone(),
                self.cancel,
            )
            .and_then(|v| {
                if v["isError"] == true {
                    let detail: String = v["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|item| item["text"].as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(400)
                        .collect();
                    Err(io::Error::other(if detail.is_empty() {
                        "MCP tool reported failure".to_owned()
                    } else {
                        format!("MCP tool error: {detail}")
                    }))
                } else {
                    Ok(v.to_string())
                }
            });
        }
        if name == "agent_spawn" {
            if self.depth >= 3 {
                return Err(io::Error::other("Specialist nesting limit reached"));
            }
            let agent_id = args["agent_id"].as_str().unwrap_or("main");
            let mut options = args.clone();
            // A coordinating team delegates through the normal tool path. Pin
            // each named member to the definition captured at team admission.
            let team = {
                let db = self.db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
                let raw: Option<String> = db.query_row("SELECT spec FROM ui_runtime_runs WHERE id=?", [self.turn], |row| row.get(0)).optional().map_err(io::Error::other)?;
                raw.map(|spec| serde_json::from_str::<Value>(&spec)).transpose()?
                    .map(|spec| spec["input"]["configuration"]["team"].clone())
            };
            if let Some(team) = team.filter(|team| team["mode"] == "coordinate") {
                let profile = team["profiles"].get(agent_id).filter(|profile| profile.is_object())
                    .ok_or_else(|| io::Error::other("This agent is not a pinned member of the selected team"))?;
                if self.scheduled_team_coordinator {
                    options = json!({});
                }
                options["team_persona"] = profile.clone();
            } else if self.scheduled {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Only the selected scheduled team may delegate"));
            }
            return crate::ui_jobs::spawn_configured(
                self.db,
                self.controls,
                self.workspace,
                self.chat,
                agent_id,
                args["objective"].as_str().unwrap_or(""),
                &format!("{}:{}", self.turn, call["id"].as_str().unwrap_or("")),
                self.depth + 1,
                Some(self.turn),
                &options,
            )
            .map(|v| compact_job(v).to_string())
            .map_err(api_failure);
        }
        if name == "agent_handoff_preview" {
            self.handoff_dependency("read_file", call, false)?;
            return crate::ui_handoff::preview(self.db,self.chat,self.turn,self.workspace,self.depth,&self.remote,args,self.cancel)
                .map(|value|value.to_string());
        }
        if name == "agent_handoff_apply" {
            let id=args["preview_id"].as_str().unwrap_or("");
            crate::ui_handoff::require_applicable(self.db,self.chat,id)?;
            let (target,status)=crate::ui_handoff::target(self.db,self.chat,id)?;
            let project=target=="project";
            if project && (self.depth != 0 || !self.remote.is_null()) {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied,"Project handoff is only available to a local owning chat"));
            }
            if !matches!(status.as_str(),"applied"|"conflict"|"rolled_back") { self.handoff_dependency(if project {"shell"} else {"write_file"},call,project)?; }
            return crate::ui_handoff::apply(self.db,self.chat,self.turn,self.workspace,args,call,self.cancel)
                .map(|value|value.to_string());
        }
        if matches!(name, "agent_wait_any" | "agent_wait_all" | "agent_wait") {
            let ids: Vec<String> = if name == "agent_wait" {
                vec![args["job_id"].as_str().unwrap_or("").to_owned()]
            } else {
                serde_json::from_value(args["job_ids"].clone())?
            };
            let timeout_ms = args
                .get("timeout_ms")
                .map(|v| {
                    v.as_u64()
                        .filter(|v| *v <= 30000)
                        .ok_or_else(|| io::Error::other("Invalid worker wait timeout"))
                })
                .transpose()?
                .unwrap_or(if name == "agent_wait_all" { 30000 } else { 5000 });
            let run_ids=ids.iter().map(|id|{let job=crate::ui_jobs::get(self.db,id).map_err(|(_,e)|io::Error::other(e))?;if job["parent_session"]!=self.chat{return Err(io::Error::other("Worker belongs to another chat"))}Ok(job["run_id"].as_str().unwrap_or(id).to_owned())}).collect::<io::Result<Vec<_>>>()?;
            let host = crate::runtime_host::get(self.db).map_err(api_failure)?;
            let finished = kageha_core::contracts::request_budget::waiting(|| {
                let control = kageha_runtime::execution::Control {
                    cancelled: self.cancel,
                    deadline: None,
                };
                let result = if name == "agent_wait_all" {
                    host.supervisor.wait_all_children(self.chat, &run_ids, &control, std::time::Duration::from_millis(timeout_ms))
                } else {
                    host.supervisor.wait_children(self.chat, &run_ids, &control, std::time::Duration::from_millis(timeout_ms))
                };
                result.map_err(|e| {
                    io::Error::new(
                        if e.code == kageha_core::contracts::ErrorCode::Cancelled {
                            io::ErrorKind::Interrupted
                        } else {
                            io::ErrorKind::Other
                        },
                        e.message,
                    )
                })
            })?;
            host.supervisor.flush().map_err(io::Error::other)?;
            if name == "agent_wait" {
                return crate::ui_jobs::get(self.db, &ids[0])
                    .map(|v| compact_job(v).to_string())
                    .map_err(api_failure);
            }
            let jobs = finished
                .iter()
                .map(|run| {
                    crate::ui_jobs::get(self.db, run.spec.input["configuration"]["job_id"].as_str().unwrap_or(&run.spec.id))
                        .map(compact_job)
                        .map_err(api_failure)
                })
                .collect::<io::Result<Vec<_>>>()?;
            if name == "agent_wait_all" {
                let pending: Vec<&String> = ids.iter().zip(&run_ids)
                    .filter_map(|(job, run)| (!finished.iter().any(|done| &done.spec.id == run)).then_some(job))
                    .collect();
                return Ok(json!({"jobs":jobs,"pending_job_ids":pending,"timed_out":!pending.is_empty()}).to_string());
            }
            return Ok(json!({"jobs":jobs,"timed_out":jobs.is_empty()}).to_string());
        }
        if matches!(name, "agent_status" | "agent_cancel") {
            let id = args["job_id"].as_str().unwrap_or("");
            let job = crate::ui_jobs::get(self.db, id).map_err(api_failure)?;
            if job["parent_session"] != self.chat {
                return Err(io::Error::other("Worker belongs to another chat"));
            }
            if name == "agent_cancel" {
                return crate::ui_jobs::cancel(self.db, self.controls, id)
                    .map(|v| v.to_string())
                    .map_err(api_failure);
            }
            return Ok(compact_job(job).to_string());
        }
        if matches!(
            name,
            "text_to_speech" | "generate_image" | "transcribe_audio"
        ) {
            let default_image = if name == "generate_image" {
                self.db
                    .lock()
                    .map(|conn| crate::native_media::configured_image_default(&conn))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let requested = args["provider"].as_str();
            let provider = match name {
                "generate_image" => crate::native_media::image_provider(requested, &self.media_preferences, &default_image),
                "text_to_speech" => requested.or(self.media_preferences["tts"].as_str()).unwrap_or("auto"),
                _ => requested.or(self.media_preferences["stt"].as_str()).unwrap_or("auto"),
            };
            if name == "transcribe_audio" {
                let (file, metadata) =
                    ui_uploads::pinned(self.db, self.chat, args["path"].as_str().unwrap_or(""))?;
                let bytes = std::fs::read(file)?;
                return self.metered_media("stt", provider, 2, || {
                    crate::native_media::transcribe(self.db, provider, &bytes, metadata["filename"].as_str().unwrap_or("audio.wav"), self.cancel).map_err(api_failure)
                });
            }
            let prompt = args["prompt"].as_str().unwrap_or("");
            let edit = if name == "generate_image" {
                args.get("reference_paths").map(|paths| {
                    crate::native_media::validate_image_prompt(prompt).map_err(api_failure)?;
                    let provider = crate::native_media::ImageEditProvider::resolve_for(
                        self.db,
                        provider,
                        self.providers.first(),
                    )
                        .map_err(api_failure)?;
                    let references = crate::native_media::pin_image_references(self.db, self.chat, paths, control)?;
                    Ok::<_, io::Error>((provider, references))
                }).transpose()?
            } else {
                None
            };
            let scope = match &edit {
                Some((provider, references)) => json!({
                    "provider":provider.scope(),
                    "arguments":args,
                    "reference_sha256":references.iter().map(|reference| &reference.sha256).collect::<Vec<_>>(),
                }),
                None => json!({"provider":provider,"arguments":args}),
            };
            return crate::ui_effects::run(self.db, self.turn, call, &scope, || {
                let (bytes, filename) = self.metered_media(name, provider, if name == "generate_image" { 5 } else { 2 }, || {
                    if name == "text_to_speech" {
                        crate::native_media::speech(self.db, provider, args["text"].as_str().unwrap_or(""), args["voice"].as_str().or_else(|| self.media_preferences["tts_voice"].as_str()).unwrap_or(""), self.cancel)
                            .map(|b| (b, "speech.wav")).map_err(api_failure)
                    } else if let Some((provider, references)) = &edit {
                        provider.edit(prompt, references, self.cancel).map_err(api_failure)
                    } else {
                        crate::native_media::image_for(self.db, provider, self.providers.first(), prompt, self.cancel).map_err(api_failure)
                    }
                })?;
                crate::native_media::artifact(self.db, self.chat, self.turn, &bytes, filename)
            })
            .map(|v| v.to_string());
        }
        if name == "remote_receipts" {return crate::ui_remote::receipts(self.db,self.chat).map(|v|v.to_string());}
        if matches!(name,"remote_job_start" | "remote_job" | "remote_job_stop") {
            if self.remote["enable_jobs"] != true { return Err(io::Error::other("Managed jobs are unavailable on the selected SSH destination")); }
            if name == "remote_job_start" { return crate::ui_remote::start_job(self,call).map(|value|value.to_string()); }
            let mut request = call.clone();
            if name == "remote_job_stop" { request["arguments"]["action"] = json!("stop"); }
            else if request["arguments"]["action"] == "stop" { return Err(io::Error::other("Use the approved remote_job_stop tool")); }
            return crate::ui_remote::job(self,&request).map(|value|value.to_string());
        }
        if matches!(name, "remote_list_files" | "remote_verify_file" | "remote_download") {
            if self.remote.is_null() { return Err(io::Error::other("No remote destination is pinned")); }
            let path = args["path"].as_str();
            if name == "remote_download" {
                let path = path.ok_or_else(|| io::Error::other("A workspace-relative SSH path is required"))?;
                kageha_execution::remote::relative(path)?;
                let scope = json!({"host":self.remote,"path":path});
                return crate::ui_effects::run(self.db, self.turn, call, &scope, || {
                    crate::ui_remote::download(self.db, self.chat, self.turn, &self.remote, path, self.cancel)
                }).map(|value| value.to_string());
            }
            let mut result = crate::ui_remote::files(&self.remote, name, path, self.cancel)?;
            if name == "remote_verify_file" {
                result["evidence_reference"] = json!(format!("tool:{}", call["id"].as_str().unwrap_or_default()));
                result["proof"] = json!({"type":"remote_file","path":result["path"],"host_id":result["host_id"],"sha256":result["sha256"]});
            }
            return Ok(result.to_string());
        }
        if name == "remote_upload" {
            if self.remote.is_null() {
                return Err(io::Error::other("No remote destination is pinned"));
            }
            let path = args["path"].as_str().unwrap_or("");
            let destination = args["destination"].as_str().unwrap_or("");
            let pin_local = || -> io::Result<(std::path::PathBuf, Value)> {
                if let Ok(found) = ui_uploads::pinned(self.db, self.chat, path) {
                    return Ok(found);
                }
                let ws_root = ui_uploads::root(self.db, self.chat)?.join("workspace");
                let rel = path.strip_prefix("workspace/").unwrap_or(path);
                if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
                    return Err(io::Error::other("File is not owned by this chat"));
                }
                let full = std::fs::canonicalize(ws_root.join(rel))?;
                let canon_root = std::fs::canonicalize(&ws_root)?;
                if !full.starts_with(&canon_root) || !full.is_file() {
                    return Err(io::Error::other("File is not owned by this chat"));
                }
                let bytes = std::fs::read(&full)?;
                let sha = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(&bytes));
                let name = full.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_owned();
                Ok((full, json!({"path": path, "filename": name, "sha256": sha, "bytes": bytes.len()})))
            };
            let (_, metadata) = pin_local()?;
            let scope = json!({"host":self.remote,"source":metadata,"destination":destination});
            if !ui_approvals::require(
                self.db,
                self.chat,
                self.turn,
                name,
                &format!(
                    "Upload {} to {}:{}",
                    metadata["filename"].as_str().unwrap_or("file"),
                    self.remote["host"].as_str().unwrap_or(""),
                    destination
                ),
                &scope,
                self.cancel,
            )? {
                return Err(io::Error::other("Remote upload declined"));
            }
            let (file, fresh) = pin_local()?;
            if fresh != metadata {
                return Err(io::Error::other("Upload bytes changed during approval"));
            }
            let snapshot=kageha_workspace::file_snapshot(&file,metadata["sha256"].as_str(),&kageha_core::contracts::execution::Control{cancelled:self.cancel,deadline:None})?;
            let upload=kageha_execution::PreparedUpload::new(path.into(),snapshot);
            return crate::ui_effects::run(self.db, self.turn, call, &scope, || {
                crate::ui_remote::tool(self.db,self.chat,self.turn,&self.remote,call,Some(upload),self.cancel)
            })
            .map(|v| v.to_string());
        }
        if name == "remote_exec" {
            if self.remote.is_null() {
                return Err(io::Error::other("No remote destination is pinned"));
            }
            let command = args["command"]
                .as_str()
                .filter(|v| !v.is_empty() && v.len() <= 32768)
                .ok_or_else(|| io::Error::other("A bounded command is required"))?;
            let scope = json!({"host":self.remote,"command":command});
            if !ui_approvals::require(
                self.db,
                self.chat,
                self.turn,
                name,
                &format!(
                    "Run on {}: {}",
                    self.remote["host"].as_str().unwrap_or(""),
                    command
                ),
                &scope,
                self.cancel,
            )? {
                return Err(io::Error::other("Remote command was declined"));
            }
            return crate::ui_effects::run(self.db, self.turn, call, &scope, || {
                crate::ui_remote::tool(self.db,self.chat,self.turn,&self.remote,call,None,self.cancel)
            })
            .and_then(|v| {
                if v["ok"] == true {
                    Ok(v.to_string())
                } else {
                    Err(io::Error::other(json!({"error_code":"remote_command_failed",
                        "summary":format!("Remote command exited with code {}", v["exit_code"]),
                        "exit_code":v["exit_code"],"stdout":v["stdout"],"retryable":false}).to_string()))
                }
            });
        }
        if matches!(name, "write_file" | "edit_file") {
            if !self.remote.is_null() { return Err(io::Error::other("SSH workspace is active: use remote_exec to create/edit files on the remote host, or remote_file(action='upload') for an existing local chat file")); }
            return workspace_change(self.db, self.chat, self.turn, name, args);
        }
        if name == "host_import_files" {
            return crate::ui_host_files::import(self.db,self.chat,self.turn,args,self.cancel);
        }
        if matches!(name, "shell" | "shell_job") {
            if let Some(api) = self.connector_api {
                api.ensure_started();
            }
            return crate::ui_shell::tool(self.db, self.chat, self.turn, call, self.cancel);
        }
        if name == "list_workspace_files" && self.remote.is_null() {
            // Before the database lock below: opening the workspace reads the chat root.
            let task_workspace = workspace_listing(self.db, self.chat, self.cancel)
                .unwrap_or_else(|error| if error.kind() == io::ErrorKind::Interrupted { Value::Null }
                    else { json!({"error":error.to_string()}) });
            if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Turn cancelled"));
            }
            let root = crate::ui_job_worktrees::execution_root(self.db, self.turn, self.workspace)?;
            let mut entries = Vec::new();
            let mut truncated = false;
            for (index, entry) in std::fs::read_dir(root)?.enumerate() {
                if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "Turn cancelled"));
                }
                if index >= 4096 || entries.len() >= 200 {
                    truncated = true;
                    break;
                }
                let entry = entry?;
                let Ok(name) = entry.file_name().into_string() else { continue };
                if name.starts_with('.') || name.chars().any(char::is_control) { continue; }
                let kind = entry.file_type()?;
                if kind.is_file() || kind.is_dir() {
                    entries.push((name, if kind.is_dir() { "directory" } else { "file" }));
                }
            }
            entries.sort_unstable();
            let db = self.db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
            let mut files = db.prepare(
                "SELECT path FROM (
                    SELECT path FROM ui_uploads WHERE chat_id=?1
                    UNION SELECT path FROM ui_legacy_files WHERE chat_id=?1
                    AND (path LIKE 'inputs/%' OR path LIKE 'artifacts/%')
                ) ORDER BY path LIMIT 201",
            ).map_err(io::Error::other)?;
            let mut chat_files = files.query_map([self.chat], |row| row.get::<_, String>(0))
                .map_err(io::Error::other)?
                .collect::<Result<Vec<_>, _>>().map_err(io::Error::other)?;
            let chat_files_truncated = chat_files.len() > 200;
            chat_files.truncate(200);
            return Ok(json!({"entries":entries,"truncated":truncated,
                "chat_files":chat_files,"chat_files_truncated":chat_files_truncated,
                "workspace":task_workspace}).to_string());
        }
        if name == "view_image" {
            let path = args["path"].as_str().filter(|path| !path.trim().is_empty())
                .ok_or_else(|| tool_error(io::ErrorKind::InvalidInput, "invalid_arguments", false, "path required"))?;
            let question = args["question"].as_str().filter(|question| !question.trim().is_empty());
            let result = crate::ui_vision::read_file(self, path, question).ok_or_else(|| tool_error(io::ErrorKind::NotFound, "not_found", false,
                &format!("No image at {path}. Pass a chat upload, workspace/<path> (including inputs/) or project path ending in .png, .jpg, .jpeg, .gif, .webp or .heic.")))?;
            ui_workspace::record_verification(self.db, self.chat, self.turn, path, "view_image");
            return Ok(result);
        }
        if name == "view_video" && self.remote.is_null() {
            let path = args["path"].as_str().filter(|path| !path.trim().is_empty())
                .ok_or_else(|| tool_error(io::ErrorKind::InvalidInput, "invalid_arguments", false, "path required"))?;
            let question = args["question"].as_str().filter(|question| !question.trim().is_empty());
            let result = crate::ui_vision::read_video(self, path, question, control)?;
            ui_workspace::record_verification(self.db, self.chat, self.turn, path, "view_video");
            return Ok(result);
        }
        if name == "read_file" {
            let path = args["path"]
                .as_str()
                .ok_or_else(|| io::Error::other("path required"))?;
            let offset = match args.get("offset").filter(|offset| !offset.is_null()) {
                None => None,
                Some(offset) => Some(offset.as_u64().ok_or_else(|| tool_error(io::ErrorKind::InvalidInput,
                    "invalid_arguments", false, "offset must be a non-negative integer"))?),
            };
            if let Some(hash) = gmail_preparation_document(path).filter(|_| offset.is_none()) {
                let (file, _) = ui_uploads::pinned(self.db, self.chat, path).map_err(ui_uploads::read_failure)?;
                let text = crate::documents::read_verified(&file, Some(hash), self.cancel).map_err(ui_uploads::read_failure)?;
                return Ok(text);
            }
            // Images get a description by a model that can see them (Requirement 20.5).
            if let Some(result) = crate::ui_vision::read_file(self, path, None) {
                return Ok(result);
            }
            // A delegated worker reads its parent's task workspace under `parent/`.
            if let Some(result) = read_parent(self.db, self.chat, path, offset)? {
                return result;
            }
            // `workspace/<path>` names the task workspace. A missing task file falls through
            // to the earlier project-root behavior so existing `workspace/` paths keep working.
            // Spilled tool output is always in the task workspace, never the project root.
            let task_path = path.strip_prefix(WORKSPACE_PREFIX)
                .or_else(|| path.starts_with(crate::ui_tool_spill::SPILL_DIR).then_some(path));
            if let Some(relative) = task_path {
                if generated_document(relative) {
                    let text = if let Ok((file, metadata)) = ui_uploads::pinned(self.db, self.chat, path) {
                        crate::documents::read_verified(&file, metadata["sha256"].as_str(), self.cancel)
                            .map_err(ui_uploads::read_failure)?
                    } else if let Ok(ws) = crate::ui_workspace::open_for_chat(self.db, self.chat) {
                        let file = ws.resolve(relative).map_err(|e| ui_uploads::read_failure(io::Error::other(e.to_string())))?;
                        crate::documents::read_verified(&file, None, self.cancel)
                            .map_err(ui_uploads::read_failure)?
                    } else {
                        return Err(ui_uploads::read_failure(io::Error::new(io::ErrorKind::NotFound, "file not found")));
                    };
                    return if offset.is_some() || text.len() > WORKSPACE_READ_WINDOW {
                        text_window(path, &text, offset.unwrap_or(0))
                    } else {
                        Ok(text)
                    };
                }
                match read_workspace_file(self.db, self.chat, relative, offset) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Ok(content) => {
                        ui_workspace::record_file_read(self.db, self.chat, self.turn, path, None);
                        return Ok(content);
                    }
                    Err(error) => return Err(error),
                }
            }
            if path.starts_with("skills/") {
                return crate::ui_skills::resource(self.db, &self.persona, path, self.shell_listed());
            }
            if path.starts_with("knowledge-bases/") {
                let scope=crate::ui_knowledge::pinned(self.workspace,&self.persona,&self.knowledge_scope)?;
                return crate::ui_knowledge::read_scoped(self.db,&scope,path,self.cancel);
            }
            if path.starts_with("knowledge/") {
                return crate::ui_agents::read_knowledge(
                    self.db,
                    self.persona["id"].as_str().unwrap_or("main"),
                    path,
                );
            }
            if path.starts_with("inputs/") || path.starts_with("artifacts/") {
                let pinned = ui_uploads::pinned(self.db, self.chat, path);
                // `inputs/<name>` also names an attachment's copy in the task workspace
                // (Requirement 20.1); the stored `inputs/<id>-<name>` form reads the upload.
                if pinned.is_err() && path.starts_with("inputs/") {
                    if generated_document(path) {
                        if let Ok(ws) = crate::ui_workspace::open_for_chat(self.db, self.chat) {
                            if let Ok(file) = ws.resolve(path) {
                                let text = crate::documents::read_verified(&file, None, self.cancel)
                                    .map_err(ui_uploads::read_failure)?;
                                return if offset.is_some() || text.len() > WORKSPACE_READ_WINDOW {
                                    text_window(path, &text, offset.unwrap_or(0))
                                } else {
                                    Ok(text)
                                };
                            }
                        }
                    }
                    match read_workspace_file(self.db, self.chat, path, offset) {
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        result => return result,
                    }
                }
                let (file, metadata) = pinned.map_err(ui_uploads::read_failure)?;
                let content = crate::documents::read_verified(&file,metadata["sha256"].as_str(),self.cancel)?;
                ui_workspace::record_file_read(self.db, self.chat, self.turn, path, metadata["sha256"].as_str());
                return Ok(content);
            }
            if !self.remote.is_null() {
                return crate::ui_remote::read(&self.remote, path, self.cancel);
            }
            let root=crate::ui_job_worktrees::execution_root(self.db,self.turn,self.workspace)?;
            return match native_chat::read_file(&root, path) {
                // A relative path missing from the project root may name a task workspace file.
                Err(error) if error.kind() == io::ErrorKind::NotFound => read_workspace_file(self.db, self.chat, path, offset)
                    .map_err(|_| ui_uploads::read_failure(error)),
                result => result.map_err(ui_uploads::read_failure),
            };
        }
        if name == "browser" {
            let ctx = crate::lean_browser::Context {
                db: self.db,
                chat: self.chat,
                turn: self.turn,
                cancel: self.cancel,
                interactive: !self.scheduled && !self.unattended_email,
                depth: self.depth,
            };
            let value = crate::lean_browser::invoke(&ctx, args)?;
            if args["action"] == "observe" {
                if let Some(shot) = value["screenshot_path"].as_str().filter(|p| !p.trim().is_empty()) {
                    let _ = crate::ui_vision::read_file(self, shot, None);
                }
            }
            return Ok(value.to_string());
        }
        if name == "browser_secret" {
            return self.invoke_browser_secret(call, args, control);
        }
        if name.starts_with("browser_") {
            return Err(tool_error(
                io::ErrorKind::Unsupported,
                "tool_unavailable",
                false,
                &format!("`{name}` is retired. Use the unified `browser` tool (actions: status, tab, observe, run, handoff), `browser_secret`, or `kageha browser` in shell."),
            ));
        }
        Err(io::Error::other("Unsupported tool"))
    }

}

#[cfg(test)]
mod permission_tests {
    use super::*;
    use kageha_core::contracts::{execution::Control, policy::{ApprovalDecision, GrantScope, PermissionProfile}};
    use kageha_workspace::skills::Package;
    use std::time::{Duration, Instant};

    #[test]
    fn skill_install_and_browser_mutations_obey_configured_permissions() {
        let fixture = crate::audited_session_tests::Fixture::session("tool-permissions");
        let tools = fixture.tools(json!({"id":"main"}));
        let journal = ui_approvals::owned(&fixture.db.lock().unwrap()).unwrap();
        let package = Package::plain("fixture-skill", "Use these instructions.").unwrap();
        let preview = crate::ui_remote_skills::stage(
            &fixture.db, &fixture.chat, &url::Url::parse("https://example.com/SKILL.md").unwrap(), None, &package,
        ).unwrap();
        let install = json!({"id":"install","name":"skill_install","arguments":{"preview_id":preview["preview_id"]}});
        let control = Control { cancelled: &fixture.cancel, deadline: Some(Instant::now() + Duration::from_secs(3)) };
        let installed: Value = serde_json::from_str(&tools.invoke_tool(&install, &control, None).unwrap()).unwrap();
        assert_eq!(installed["package_sha256"], package.sha256);
        assert!(journal.pending_family(&fixture.chat).unwrap().is_empty());

        journal.set_profile(&fixture.chat, PermissionProfile::Ask).unwrap();
        let other = Package::plain("ask-skill", "Ask before installing.").unwrap();
        let preview = crate::ui_remote_skills::stage(
            &fixture.db, &fixture.chat, &url::Url::parse("https://example.com/SKILL.md").unwrap(), None, &other,
        ).unwrap();
        for call in [
            json!({"id":"ask-install","name":"skill_install","arguments":{"preview_id":preview["preview_id"]}}),
            json!({"id":"checkout","name":"browser","arguments":{"action":"run","url":"https://www.tbdine.com/book/restaurant/example","js":"1"}}),
        ] {
            let control = Control { cancelled: &fixture.cancel, deadline: Some(Instant::now() + Duration::from_secs(3)) };
            std::thread::scope(|scope| {
                let runner = scope.spawn(|| tools.invoke_tool(&call, &control, None));
                let deadline = Instant::now() + Duration::from_secs(2);
                let pending = loop {
                    if let Some(record) = journal.pending_family(&fixture.chat).unwrap().into_iter().next() {
                        break Some(record);
                    }
                    if Instant::now() >= deadline { break None; }
                    std::thread::sleep(Duration::from_millis(10));
                };
                let observed = pending.is_some();
                if let Some(record) = pending {
                    assert_eq!(record.request.action, call["name"].as_str().unwrap());
                    journal.decide(&record.id, &ApprovalDecision {
                        expected_revision: record.revision, authority: record.request.authority,
                        approved: false, scope: GrantScope::Once,
                    }).unwrap();
                }
                let error = runner.join().unwrap().unwrap_err();
                assert!(observed, "Ask permissions must prompt before dispatch");
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            });
        }
        assert!(crate::ui_skills::owned(&fixture.db).unwrap().get("ask-skill").unwrap().is_none());
    }
}
