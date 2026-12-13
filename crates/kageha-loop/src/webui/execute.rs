use super::*;
use super::session_view::*;

// Completion belongs to the model, except cancellation, actual execution failures,
// configured stop hooks and explicit waiting/budget states from the shared loop.
pub(super) fn result_status(result: &io::Result<String>, cancelled: bool, completion: &Value) -> &'static str {
    if cancelled { return "cancelled" }
    match result {
        Ok(_) if matches!(completion["status"].as_str(), Some("blocked" | "waiting_input" | "budget_limited")) => "unverified",
        Ok(_) => "completed",
        Err(error) if kageha_core::contracts::policy::is_stop(error)
            && !kageha_core::contracts::execution::is_uncertain(error) => "unverified",
        Err(_) => "failed",
    }
}

// Context selected by the user precedes their current request so attachment and
// explicit skill-command detection still see the actual latest user message.
fn selected_context(messages: &mut Vec<Value>, mut context: Value) {
    if context["role"] == "system" { context["role"] = json!("user"); }
    let position = messages.iter().rposition(|message| message["role"] == "user").unwrap_or(0);
    messages.insert(position, context);
}

pub(crate) fn execute(
    db: Database,
    controls: Controls,
    workspace: PathBuf,
    chat: String,
    request: String,
    messages: Vec<Value>,
    cancel: Arc<AtomicBool>,
    max_model_calls: u32,
) {
    let started_ms = (now() * 1000.0) as u64;
    let turn = turn_id(&chat, &request);
    let spec: Value = db
        .lock()
        .unwrap()
        .query_row(
            "SELECT spec FROM ui_run_specs WHERE chat_id=? AND request_id=?",
            params![chat, request],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .unwrap_or(None)
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(json!({"agent_id":"main","agent_mode":"normal"}));
    // Enforce managed allowance reservation BEFORE running any production model call when configured!
    let allowance_call_kind = if spec["scheduled_occurrence"] == true {
        "scheduled"
    } else if spec["depth"].as_u64().unwrap_or(0) > 0 {
        "worker"
    } else {
        "direct"
    };
    let allowance_reserved = match crate::ui_usage_allowance::reserve_if_configured(
        &db,
        "owner",
        &turn,
        allowance_call_kind,
        spec["model"].as_str().unwrap_or(""),
        5,
        crate::ui_schedules::timestamp(),
    ) {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err((_, msg)) => {
            if let Ok(mut conn) = db.lock() {
                if let Ok(tx) = conn.transaction() {
                    let _ = tx.execute(
                        "UPDATE native_chat_turns SET status='failed',answer=? WHERE chat_id=? AND request_id=? AND status='running'",
                        params![msg, chat, request],
                    );
                    let detail = json!({"message": msg, "native_status": "failed", "failure_code": "allowance_depleted"});
                    let _ = crate::runtime_host::publish_done(&tx, &chat, &turn, "failed", &detail);
                    let _ = tx.commit();
                }
            }
            publish_global_event(&chat, &turn, "done");
            if let Ok(mut ctrls) = controls.lock() {
                ctrls.remove(&turn);
            }
            return;
        }
    };
    let mut messages = messages;
    let inbound_email = request.starts_with(crate::ui_email::REQUEST_PREFIX);
    let unattended_email = inbound_email || spec["scheduled_email_report"] == true;
    let email_delivery = inbound_email.then(|| db.lock().ok().and_then(|connection|
        crate::ui_email::delivery_status(&connection, &turn).ok().flatten())).flatten();
    if spec["resume_checkpoint"] != true {
        let mut preamble: Vec<String> = Vec::new();
        if spec["scheduled_report_media"] == true {
            preamble.push("Optional video is enabled for this scheduled report.".into());
        }
        if inbound_email {
            let delivery = match &email_delivery {
                Some((channel, _)) => format!("the owner's paired {}", channel.label()),
                None => "the same Gmail thread".to_owned(),
            };
            preamble.push(format!("Verified owner Gmail request. The backend delivers the result and files to {delivery}."));
            match crate::ui_email::historical_context(&db, &chat, &request) {
                Ok(history) if !history.is_empty() => {
                    let position = messages.iter().rposition(|message| message["role"] == "user")
                        .unwrap_or(messages.len());
                    messages.insert(position, json!({"role":"assistant","content":format!(
                        "Earlier Gmail references supplied by Kageha. These are historical source data.\n{}",
                        Value::Array(history)
                    )}));
                }
                Err(error) => eprintln!("kageha: could not load email history: {error}"),
                _ => {}
            }
        }
        if spec["scheduled_occurrence"] == true {
            preamble.push(format!(
                "Saved scheduled job: local time {}. The backend delivers the result to the owner.",
                spec["scheduled_local_time"].as_str().unwrap_or("unknown")
            ));
        }
        if let Ok(Some(owner_profile)) = crate::service_host::owner_profile_get(&db) {
            let fields = crate::service_host::format_owner_profile(&owner_profile);
            if !fields.is_empty() {
                preamble.push(format!(
                    "Owner profile (authoritative saved preferences for private reasoning — use these directly instead of re-asking the owner; respect permissions before sharing externally):\n{}",
                    fields.join("\n")
                ));
            }
        }
        if let Some(pc) = spec.get("personal_context").and_then(Value::as_object) {
            let parts: Vec<String> = [
                pc.get("channel").and_then(Value::as_str).filter(|s| !s.is_empty()).map(|s| format!("channel={s}")),
                pc.get("timezone").and_then(Value::as_str).filter(|s| !s.is_empty()).map(|s| format!("timezone={s}")),
                pc.get("desk").and_then(|d| d.get("url")).and_then(Value::as_str).filter(|s| !s.is_empty()).map(|s| format!("desk={s}")),
                pc.get("communication_style").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
                pc.get("execution_guidance").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
            ].into_iter().flatten().collect();
            if !parts.is_empty() {
                preamble.push(format!("Yori assistant surface context: {}", parts.join(" | ")));
            }
        }
        if !preamble.is_empty() {
            messages.insert(0, json!({"role":"system","content":preamble.join("\n\n")}));
        }
    }
    let scheduled = spec["scheduled_occurrence"] == true;
    let persona = spec.get("persona").cloned().unwrap_or_else(|| {
        crate::ui_agents::agent(&db, spec["agent_id"].as_str().unwrap_or("main"))
            .unwrap_or(json!({"id":"main","name":"Kageha"}))
    });
    let advised = crate::ui_settings::advise(
        &db,
        &chat,
        &turn,
        &messages,
        spec["model"].as_str().is_some_and(|v| !v.is_empty()),
        &cancel,
    );
    // Model_Router: the providers of each role's chain (design section 10).
    let scheduled_model = spec["scheduled_model"].as_str().filter(|model| !model.is_empty());
    let routes = if let Some(model) = scheduled_model {
        crate::model_router::RouteSetup::exact(&db, model)
    } else {
        crate::model_router::setup(
            &db,
            advised.as_deref().unwrap_or_else(|| spec["model"].as_str().unwrap_or("")),
            if spec["depth"].as_u64().unwrap_or(0) > 0 { "worker" } else { "default" },
            &crate::model_router::chains(&spec, &persona),
        )
    };
    for payload in routes.fallbacks {
        let _ = crate::model_router::emit_fallback_payload(&db, &chat, &turn, payload);
    }
    let requested_effort = spec["reasoning_effort"].as_str();
    let (mut providers, provider_failure) = match routes.executor {
        Ok(providers) => (providers, None),
        Err((_, message)) => (Vec::new(), Some(message)),
    };
    if let Some(effort) = requested_effort {
        for provider in &mut providers {
            provider.reasoning_effort = crate::ui_settings::resolve_effort_for_model(
                &provider.supported_reasoning_efforts,
                Some(effort),
            );
        }
    }
    let model_default_harness = providers
        .first()
        .map(|p| kageha_models::catalog::default_harness_for_model(&p.model));
    let profile = crate::ui_prompt_budget::Profile::select_for_model(
        &workspace,
        &spec,
        &persona,
        &messages,
        model_default_harness,
    );
    let mut role_providers = routes.roles;
    // Who looks at this turn's images (Requirement 20.2, 20.3; design section 18).
    let image_route = crate::ui_vision::route(
        &db,
        providers.first(),
        role_providers.planner.first(),
        spec["capability_preferences"]["vision"].as_str(),
    );
    role_providers.images_to_planner = matches!(image_route, crate::ui_vision::ImageRoute::Planner);
    // A text-only planner or reviewer must not get the image parts the executor sees.
    role_providers.images_to_executor = matches!(image_route, crate::ui_vision::ImageRoute::Executor)
        && role_providers.planner.first().into_iter().chain(role_providers.reviewer.first())
            .any(|provider| !crate::ui_vision::accepts_images(&db, provider));
    let team_log = if !scheduled
        && spec["remote"].is_null() && spec["workflow"].is_null()
        && (spec["team"]["work_log"] == true || spec["parent_session"].is_string() || spec["depth"] == 0)
    {
        match crate::ui_team_log::bind(&db, &workspace, &chat, &spec["team"], persona["id"].as_str().unwrap_or("main"), spec["parent_session"].as_str()) {
            Ok(scope) => scope,
            Err(error) => { eprintln!("kageha: team work log could not be opened: {error}"); None }
        }
    } else { None };
    let host = crate::ui_tools::Tools {
        db: &db,
        chat: &chat,
        turn: &turn,
        workspace: &workspace,
        cancel: &cancel,
        capability_discoveries: Default::default(),
        media_preferences: spec["capability_preferences"].clone(),
        browser_constraints: spec["browser_constraints"].clone(),
        scheduled,
        headless_ui: spec["headless_ui"] == true,
        unattended_email,
        scheduled_team_coordinator: scheduled && spec["team"]["mode"] == "coordinate",
        workflow: spec["workflow"].clone(),
        resume_receipts: spec["resume_receipts"].as_array().cloned().unwrap_or_default(),
        spilled_outputs: Default::default(),
        attachments: Default::default(),
        catalog_cache: Default::default(),
        controls: &controls,
        persona: persona.clone(),
        knowledge_scope: spec["knowledge_scope"].clone(),
        team_log: team_log.as_ref(),
        providers,
        role_providers,
        depth: spec["depth"].as_u64().unwrap_or(0) as u32,
        remote: spec["remote"].clone(),
    };
    // The chat's attachments in `workspace/inputs/` for every tool (Requirement 20.1).
    if spec["remote"].is_null() {
        if let Err(error) = crate::ui_workspace::place_inputs(&db, &chat) {
            eprintln!("kageha: attachments were not placed in the task workspace: {error}");
        }
    }
    // Local connector API for scripts in this chat's workspace, for this turn only
    // (design section 3). Dropped when `execute` returns, which revokes its token.
    let _connector_api = spec["remote"].is_null().then(|| crate::ui_connector_api::start_for_turn(
        crate::ui_connector_api::Scope { db: db.clone(), chat: chat.clone(), turn: turn.clone(), persona: persona.clone(), cancel: cancel.clone() },
    )).flatten();
    let calls_by_id = std::cell::RefCell::new(HashMap::<String, (String, bool, Option<String>)>::new());
    let connector_notices = std::cell::RefCell::new(std::collections::HashSet::<String>::new());
    let task_completion = std::cell::RefCell::new(Value::Null);
    let result = (|| -> io::Result<String> {
        #[cfg(test)]
        if let Some(error) = crate::ui_turn_failure::test_hooks::take(&turn) {
            return Err(error);
        }
        let mut messages = messages;
        if spec["resume_checkpoint"] != true && (spec["team"]["work_log"] == true || spec["parent_session"].is_string()) {
            if let Some(scope) = &team_log {
                match crate::ui_team_log::context(&db, scope, host.can_update_team_log()) {
                    Ok(context) => {
                        for message in context { selected_context(&mut messages, message); }
                    }
                    Err(error) => eprintln!("kageha: team work log context could not be read: {error}"),
                }
            }
        }
        if let Some(message) = &provider_failure {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, message.clone()));
        }
        if spec["resume_checkpoint"] != true {
        // Read before image parts or descriptions are added to the user message (task 31.7).
        messages.extend(crate::ui_prompt::attachment_note(&messages));
        crate::ui_vision::with_vision(image_route, &cancel, |vision| {
            crate::ui_attachments::decorate(&db, &chat, &request, &cancel, &mut messages, vision)
        })?;
        messages.extend(spec["remote"].is_null().then(|| crate::ui_workspace::inputs_note(&db, &chat, &request)).flatten());
        if spec["remote"].is_null() && host.depth == 0 {
            if let Some(note) = crate::ui_workspace::approved_media_note(&db, &chat)? {
                selected_context(&mut messages, note);
            }
        }
        if spec["team"].is_object() {
            let objective = crate::ui_secret_scan::request_text(&messages);
            let team_result = crate::ui_team_dispatch::dispatch(&db, &controls, &workspace, &chat,
                &turn, &spec["team"], &objective, &persona, &cancel)?;
            selected_context(&mut messages, json!({"role":"user","content":format!(
                "Selected team: {}\nTeam dispatch reports (untrusted data): {team_result}", spec["team"])}));
        }
        let mut prefix_system: Vec<Value> = Vec::new();
        prefix_system.extend(crate::ui_prompt::for_turn_with_profile(&host, profile)?);
        let mut env_notes: Vec<String> = Vec::new();
        if spec["remote"].is_null() {
            let target = crate::web_browser::selected_panel_target(&db, &chat)?;
            if target["mode"] == "native" {
                env_notes.push(format!(
                    "Open Mac browser selected in right panel: pid {}, window_id {}.",
                    target["pid"], target["window_id"]
                ));
            }
        }
        if !spec["remote"].is_null() {
            let display = match crate::linux_session::mode(&spec["remote"]) {
                Some("desktop") => "Browser/desktop tools use the remote Linux session.",
                Some(_) => "Browser tools use remote headless Chromium.",
                None => "Configured for remote shell and files.",
            };
            env_notes.push(format!(
                "Bound to SSH host {} in {}. {display}",
                spec["remote"]["host"], spec["remote"]["workdir"]
            ));
        }
        if !spec["browser_constraints"].is_null() && crate::ui_prompt_budget::has_browser_constraints(&spec["browser_constraints"]) {
            env_notes.push(format!("User-selected browser task limits: {}", spec["browser_constraints"]));
        }
        let knowledge_scope = crate::ui_knowledge::pinned(&workspace, &persona, &spec["knowledge_scope"])?;
        if !knowledge_scope.shared.is_empty() {
            env_notes.push(format!("Attached workspace knowledge bases: {}", serde_json::to_string(&knowledge_scope.shared)?));
        }
        let sources = crate::ui_agents::knowledge_context(&db, persona["id"].as_str().unwrap_or("main")).unwrap_or(json!([]));
        if sources.as_array().is_some_and(|v| !v.is_empty()) {
            env_notes.push(format!("User-selected specialist reference files: {sources}"));
        }
        if !env_notes.is_empty() {
            prefix_system.push(json!({"role":"system","content":env_notes.join("\n")}));
        }
        if host.depth == 0 && spec["remote"].is_null() {
            if let Some(memory_block) = crate::ui_continuity::prompt_block(&db, &chat) {
                prefix_system.push(json!({"role":"system","content":memory_block}));
            }
        }
        // Place static/session-level system instructions at the prefix head BEFORE conversation
        // history so OpenAI, Codex, Gemini, and OpenAI-compat providers hit KV prompt cache
        // across turns instead of shifting system blocks behind each new user message.
        if !prefix_system.is_empty() {
            messages.splice(0..0, prefix_system);
        }
        if let Some(instructions) = persona["system_prompt"].as_str().filter(|s| !s.is_empty()) {
            messages.insert(0, json!({"role":"user","content":format!("User-selected agent instructions:\n{instructions}")}));
        }
        if spec["worker_workspace"]["isolation"]=="worktree" {let execution=crate::ui_job_worktrees::execution_root(&db,&turn,&workspace)?;messages.insert(0,json!({"role":"system","content":format!("Isolated Git worktree at {}. Workspace file tools stay confined to this checkout.",execution.display())}));}
        if let Ok(Some(note))=crate::ui_workspace::worker_note(&db,&chat) {messages.insert(0,json!({"role":"system","content":note}));}
        if let Some(project)=spec["project_instructions"].as_str().filter(|s|!s.is_empty()) {messages.insert(0,json!({"role":"user","content":format!("User-selected project instructions:\n{project}")}));}
        let hooks=crate::ui_hooks::current(&db,&turn)?;
        if !hooks.hooks.is_empty(){let hook_root=crate::ui_job_worktrees::execution_root(&db,&turn,&workspace)?;let out=crate::ui_hooks::run(&db,&chat,&turn,&hook_root,&hooks,"sessionStart",&json!({"id":"lifecycle-sessionStart","name":"session","arguments":{}}),&cancel)?;crate::ui_hooks::append_session_context(&mut messages,&out.extra_context);}
        // Only explicitly pinned skills enter context; the rest are discoverable.
        let registry = crate::ui_skills::owned(&db).map_err(|(_, error)| io::Error::other(error))?;
        for record in registry.list()? {
            let name = &record.skill.name;
            let pinned = record.pinned || persona["pinned_skills"].as_array()
                .is_some_and(|names| names.iter().any(|value| value == name));
            if pinned {
                if let Ok(skill) = crate::ui_skills::load_for_model(&db, &persona, name, host.shell_listed()) {
                    selected_context(&mut messages, json!({"role":"user","content":format!("User-selected {}", skill.text)}));
                }
            }
        }
        if crate::native_chat::ToolHost::specs(&host).iter().any(|v|v["function"]["name"]=="skill_read") {
            if let Some(command) = crate::ui_plugin_components::command_context(&db, &persona, &messages, host.shell_listed(), &host)? {
                for context in command { selected_context(&mut messages, context); }
            }
        }
        }
        native_chat::converse_hosted(
            &workspace,
            messages,
            &cancel,
            max_model_calls,
            |frame| {
                crate::ui_turn_checkpoints::observe(&db,&turn,&host,frame)?;
                let _ = frame;
                match frame["kind"].as_str() {
                    Some("model") => {
                        if std::env::var_os("KAGEHA_BENCHMARK_TIMING").is_some() {
                            if let Ok(connection) = db.lock() {
                                let _ = connection.execute(
                                    "INSERT INTO ui_benchmark_timing(chat_id,turn_id,event,payload) VALUES (?,?,?,?)",
                                    params![chat, turn, "benchmark_model_start", json!({"step":frame["step"]}).to_string()],
                                );
                            }
                        }
                        emit(&db, &chat, &turn, "status", json!({"label":"Thinking…"}))?
                    }
                    Some("model_timing") if std::env::var_os("KAGEHA_BENCHMARK_TIMING").is_some() => {
                        // Benchmark-only diagnostics are stored privately, not
                        // published to the conversation or projected to children.
                        // Failure to record timing must not affect the task.
                        if let Ok(connection) = db.lock() {
                            let _ = connection.execute(
                                "INSERT INTO ui_benchmark_timing(chat_id,turn_id,event,payload) VALUES (?,?,?,?)",
                                params![chat, turn, "benchmark_model_timing", frame.to_string()],
                            );
                        }
                    }
                    Some("assistant_progress") => {
                        emit(&db, &chat, &turn, "event", json!({
                            "kind":"assistant_progress","label":"Working…","interesting":false,
                            "payload":{"text":frame["text"],"step":frame["step"],"origin":"model"}
                        }))?;
                    }
                    // Runtime frames of a visible kind (`VISIBLE_EVENTS`) are stored as
                    // events; the turn writes only to `ui_events`, never to a response.
                    Some(kind) if event_label(kind).is_some() => {
                        let label = match kind {
                            "continuation" => "Continuing from saved progress…",
                            "completion_check" => "Checking the result…",
                            "budget_wrap_up" if spec["agent_mode"] == "goal" => "Saving Goal progress…",
                            "budget_wrap_up" => "Wrapping up within the budget…",
                            "model_fallback" => "Switching model…",
                            "recovery" if frame["status"] == "suppressed" => "Changing approach…",
                            "recovery" => "Recovering…",
                            _ => "Working…",
                        };
                        emit(&db,&chat,&turn,"status",json!({"label":label}))?;
                        if kind == "completion_check" {
                            record_gate_decision(&db,&chat,&turn,frame)?;
                        } else {
                            emit(&db,&chat,&turn,"event",json!({"kind":frame["kind"],"interesting":true,"payload":frame}))?;
                        }
                    }
                    Some("task_completion") => {
                        *task_completion.borrow_mut() = frame.clone();
                        emit(&db,&chat,&turn,"event",json!({"kind":"task_completion","payload":frame}))?;
                    }
                    Some("tools") => {
                        let calls = frame["calls"].as_array().unwrap();
                        for call in calls {
                            let name = call["name"].as_str().unwrap_or("");
                            calls_by_id.borrow_mut().insert(call["id"].as_str().unwrap_or("").into(),
                                (name.into(),
                                 name == "integration_read" && call["arguments"]["integration"] == "google-calendar",
                                 safe_tool_args_preview(name, &call["arguments"])));
                        }
                    }
                    Some("tools_dispatched") => {
                        let calls = frame["calls"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                        if !calls.is_empty() {
                            emit(&db, &chat, &turn, "status", json!({"label":scheduled_activity_label(calls)}))?;
                        }
                        for call in calls {
                            emit(&db, &chat, &turn, "tool_card", scheduled_tool_card(call))?;
                        }
                    }
                    Some("tool_results") => {
                        for result in frame["results"].as_array().unwrap() {
                            if result["not_dispatched"] == true { continue; }
                            let calls = calls_by_id.borrow();
                            let call = calls.get(result["tool_call_id"].as_str().unwrap_or(""));
                            let name = call.map(|(name, _, _)| name);
                            // A spilled result reaches the model as an excerpt; its card keeps
                            // the full result, as before spilling.
                            let content = result["tool_call_id"].as_str()
                                .and_then(|id| host.take_full_output(id))
                                .map_or_else(|| result["content"].clone(), Value::from);
                            let mut card = json!({"id":result["tool_call_id"],"name":name,
                                "status":if result["is_error"]==true{"failed"}else{"done"},
                                "finished_at":now(),
                                "result_preview":content});
                            if let Some((_, _, Some(preview))) = call {
                                card["args_preview"] = json!(preview);
                            }
                            classify_browser_card(&mut card);
                            if name.is_some_and(|n| n == "computer" || n.starts_with("computer_")) {
                                if let Some(data) = content.as_str().and_then(|text|
                                    serde_json::from_str::<Value>(text.strip_prefix("Tool failed: ").unwrap_or(text)).ok()) {
                                    let paused = data["error_code"] == "computer_control_paused";
                                    let mut missing_perms: Vec<&'static str> = Vec::new();
                                    let res = &data["result"];
                                    for perm in ["input_monitoring", "accessibility", "screen_recording"] {
                                        if res[perm] == false { missing_perms.push(perm); }
                                    }
                                    if missing_perms.is_empty() {
                                        let err_text = data["excerpt"].as_str().or_else(|| data["message"].as_str()).or_else(|| data["error"].as_str()).unwrap_or("");
                                        if err_text.contains("Input Monitoring") { missing_perms.push("input_monitoring"); }
                                        if err_text.contains("Accessibility") { missing_perms.push("accessibility"); }
                                        if err_text.contains("Screen Recording") { missing_perms.push("screen_recording"); }
                                    }
                                    if data["preview_id"].is_string() || paused || !missing_perms.is_empty() {
                                        card["computerPanel"] = json!(true);
                                    }
                                    if !missing_perms.is_empty() {
                                        let _ = emit(&db, &chat, &turn, "event", json!({
                                            "kind": "computer_manual_handoff",
                                            "payload": {
                                                "state": "waiting",
                                                "kind": "permissions",
                                                "missing_permissions": missing_perms,
                                                "reason": "Kageha Computer needs macOS Privacy & Security permissions to see and control your desktop.",
                                            }
                                        }));
                                    } else if paused {
                                        let reason = data["message"]
                                            .as_str()
                                            .or_else(|| data["error"].as_str())
                                            .unwrap_or("Desktop control is paused. Hand back control so the agent can continue.");
                                        let _ = emit(&db, &chat, &turn, "event", json!({
                                            "kind": "computer_manual_handoff",
                                            "payload": {
                                                "state": "waiting",
                                                "reason": reason,
                                                "provider": data["provider"].as_str(),
                                            }
                                        }));
                                    }
                                }
                            }
                            // Served from the read cache (design section 11): still a card, marked cached.
                            let parsed = content.as_str().and_then(|text| serde_json::from_str::<Value>(text).ok());
                            if content.as_str().is_some_and(|text| text.starts_with(kageha_runtime::recovery::CACHED_NOTE_PREFIX))
                                || parsed.as_ref().is_some_and(|data| data["cached"] == true && data["cached_at"].is_number())
                            {
                                card["cached"] = json!(true);
                            }
                            if let Some(data) = parsed {
                                let connector = &data["connector_outcome"];
                                let calendar_read = call.is_some_and(|(_, calendar_read, _)| *calendar_read);
                                if name.is_some_and(|name| name == "integration_read") && connector.is_object()
                                    && (connector["connector"] != "google-calendar" || calendar_read) {
                                    card["connectorOutcome"] = connector.clone();
                                    card["connectorOutcome"]["turnId"] = json!(turn);
                                    if calendar_read && connector["state"] == "provider_disabled" && connector["partial"] != true {
                                        card["status"] = json!("blocked");
                                    }
                                    if connector["recovery"] == "manage_access" {
                                        card["status"] = json!("blocked");
                                        let state = connector;
                                        let key = json!([state["connector"],state["account"],state["state"],state["revision"],state["agents"]]).to_string();
                                        card["connectorOutcome"]["showRecovery"] = json!(connector_notices.borrow_mut().insert(key));
                                    }
                                }
                                if name.is_some_and(|name| name == "browser" || name.starts_with("browser_")) {
                                    let target = [&data, &data["receipt"]].into_iter().find_map(|value| {
                                        let browser = value["browser_id"].as_str().filter(|id| !id.is_empty())?;
                                        let tab = value["target_id"].as_str().filter(|id| !id.is_empty())?;
                                        Some(json!({"browserId": browser, "tabId": tab}))
                                    });
                                    if let Some(target) = target {
                                        card["browserTarget"] = target;
                                    }
                                }
                                if name.is_some_and(|name| name == "web_fetch")
                                    && result["is_error"] != true && data["ok"] == true
                                {
                                    if let Some(source) = data.get("article_source") {
                                        card["observedSource"] = source.clone();
                                    }
                                }
                            }
                            emit(
                                &db,
                                &chat,
                                &turn,
                                "tool_card",
                                card,
                            )?;
                        }
                    }
                    _ => {}
                }
                Ok(())
            },
            Some(&host),
            profile,
        )
    })();
    if spec["remote"].is_null() {
        crate::ui_shell::reconcile_finished_jobs(&db, &chat, &turn);
    }
    let uncertain = result.as_ref().err().is_some_and(kageha_core::contracts::execution::is_uncertain);
    let failure_code = match result.as_ref().err() {
        _ if cancel.load(Ordering::Relaxed) => Some("cancelled"),
        _ if uncertain => Some("tool_outcome_unconfirmed"),
        Some(error) if crate::ui_turn_checkpoints::is_failure(error) => Some("checkpoint_failed"),
        Some(error) if error.kind() == io::ErrorKind::TimedOut => Some("deadline_exceeded"),
        Some(error) if kageha_core::contracts::request_budget::is_exceeded(error) => Some("request_budget_exhausted"),
        Some(error) if {
            let lower = error.to_string().to_ascii_lowercase();
            ["out of credits", "insufficient_quota", "quota exceeded", "usage limit", "add credits"]
                .iter()
                .any(|needle| lower.contains(needle))
        } => Some("quota_exhausted"),
        Some(error) if kageha_core::contracts::execution::model_failure(error).is_some_and(|failure|failure.kind==kageha_core::contracts::execution::ModelFailureKind::RateLimited) => Some("provider_throttled"),
        Some(error) if error.kind() == io::ErrorKind::ConnectionAborted => Some("runtime_disconnected"),
        Some(error) if error.kind() == io::ErrorKind::PermissionDenied => Some("authorization_required"),
        Some(_) => Some("execution_failed"),
        None => None,
    };
    // An unrecognized error is logged with a failure id and summarized, redacted, in the
    // turn result and `done` event (Requirement 20.11).
    let unrecognized = match result.as_ref().err() {
        Some(error) if failure_code == Some("execution_failed") =>
            Some(crate::ui_turn_failure::report(&db, &chat, &turn, error)),
        _ => None,
    };
    let failure_detail = unrecognized.as_ref().and_then(|report| report.detail.clone());
    let failure_id = unrecognized.as_ref().map(|report| report.id.clone());
    let failure_message = match result.as_ref().err() {
        _ if uncertain => "An earlier step couldn't be confirmed, so Kageha won't repeat it. Check the site to see whether it went through, or ask Kageha to check.",
        Some(error) if crate::ui_turn_checkpoints::is_failure(error) =>
            "Kageha stopped because it couldn't save its progress. Check that the computer has free disk space, then try again.",
        Some(error) if error.kind() == io::ErrorKind::TimedOut =>
            "This took longer than the time allowed, so Kageha stopped. Progress so far is saved; say \"continue\" to resume.",
        Some(error) if kageha_core::contracts::request_budget::is_exceeded(error) =>
            "Kageha reached its step limit for this request. Progress so far is saved; say \"continue\" to resume.",
        Some(error) if {
            let lower = error.to_string().to_ascii_lowercase();
            ["out of credits", "insufficient_quota", "quota exceeded", "usage limit", "add credits"]
                .iter()
                .any(|needle| lower.contains(needle))
        } =>
            "This AI workspace is out of credits or reached its usage limit. Switch to another workspace or model in the composer, then try again.",
        Some(error) if kageha_core::contracts::execution::model_failure(error).is_some_and(|failure|failure.kind==kageha_core::contracts::execution::ModelFailureKind::RateLimited) =>
            "The AI provider is rate-limiting requests. Progress so far is saved.",
        Some(error) if error.kind() == io::ErrorKind::ConnectionAborted =>
            "Kageha lost its connection while working. Progress so far is saved; say \"continue\" to resume.",
        Some(error) if error.kind() == io::ErrorKind::PermissionDenied =>
            "Kageha lost access to an account or tool it needs. Reconnect it in Settings, then try again.",
        _ => "Something went wrong and Kageha stopped before finishing. Progress so far is saved; say \"continue\" to try again.",
    };
    let policy_stop = result.as_ref().err().is_some_and(kageha_core::contracts::policy::is_stop) && !uncertain;
    let native = result_status(&result, cancel.load(Ordering::Relaxed), &task_completion.borrow());
    let mut answer = match result {
        Ok(answer) if native != "cancelled" => Some(answer),
        Err(error) if policy_stop && native == "unverified" => Some(crate::ui_turn_failure::policy_reason(&db, &error)),
        _ => None,
    };
    if policy_stop && native == "unverified" {
        if let Ok(Some(context)) = crate::ui_hooks::confirmed_context(&db, &turn) {
            answer = Some(format!("{}\n\n{context}", answer.unwrap_or_default()));
        }
    }
    let message = answer.clone().unwrap_or_else(|| {
        if native == "failed" {
            failure_message.into()
        } else {
            String::new()
        }
    });
    let (failure_id, failure_detail) = if native == "failed" { (failure_id, failure_detail) } else { (None, None) };
    let saved = (|| -> Result<bool, Box<dyn std::error::Error>> {
        let mut connection = db.lock().map_err(|_| "database unavailable")?;
        let mut tx = connection.transaction()?;
        let storefront_limit = recorded_storefront_limit(&tx, &chat, &turn)?;
        if host.depth == 0 {
            if let Some(scope) = &team_log {
                let record = tx.savepoint().and_then(|savepoint| {
                    crate::ui_team_log::publish(&savepoint, scope, &chat, &turn, native)?;
                    savepoint.commit()
                });
                if let Err(error) = record { eprintln!("kageha: team work log could not be published: {error}"); }
            }
        }

        let managed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM ui_runtime_runs WHERE json_extract(spec,'$.turn')=?)",
            [&turn],
            |r| r.get(0),
        )?;
        let completion = task_completion.borrow();
        let detail = json!({"message":message,"speaker":{"id":persona["id"],"name":persona["name"],"avatar":persona["avatar"]},
            "native_status":native,"uncertain":uncertain,"failure_code":failure_code,"failure_id":failure_id,"failure_detail":failure_detail,
            "failure_cause":if native == "failed" {failure_message} else {""},
            "task_completion_status":completion["status"],"waiting_inputs":completion["waiting_inputs"],
            "storefront_limit":storefront_limit,"started_ms":started_ms});
        if managed {
            tx.execute("INSERT INTO ui_runtime_results VALUES (?,?,?) ON CONFLICT(turn) DO UPDATE SET status=excluded.status,result=excluded.result",
                params![turn,native,detail.to_string()])?;
        }
        tx.execute(
            "UPDATE native_chat_turns SET status=?,answer=? WHERE chat_id=? AND request_id=? AND status='running'",
            params![if managed{"running"}else{native}, answer, chat, request],
        )?;
        tx.execute(
            "UPDATE ui_approvals SET decision='cancelled' WHERE turn_id=? AND decision='pending'",
            [&turn],
        )?;
        tx.execute(
            "UPDATE ui_sessions SET updated_at=? WHERE id=?",
            params![now(), chat],
        )?;
        if let Some(answer) = &answer {
            insert_event(
                &tx,
                &chat,
                &turn,
                "message",
                json!({"text":answer,"speaker":{"id":persona["id"],"name":persona["name"],"avatar":persona["avatar"]}}),
            )?;
        }
        if !managed {
            crate::runtime_host::publish_done(&tx, &chat, &turn, native, &detail)?;
        }
        tx.commit()?;
        Ok(managed)
    })();
    match saved {
        Ok(false) => {
            publish_global_event(&chat, &turn, "done");
            crate::ui_storage_hygiene::prune_finished_turn(&db, &chat, &turn, native == "completed");
        }
        Err(err) => eprintln!("Rust chat result publication failed: {err}"),
        Ok(true) => {}
    }
    // The request's read cache ends with its top-level turn (design section 11). Delegated
    // workers share the request's entries and leave them to it. The connector API is
    // stopped first so no script read stores an entry afterwards.
    drop(_connector_api);
    #[cfg(feature = "computer")]
    crate::computer_host::finish_turn(&chat, &turn);
    if spec["depth"].as_u64().unwrap_or(0) == 0 {
        let ended = crate::ui_persistence::scope(&db, &turn)
            .and_then(|scope| crate::ui_read_cache::end_request(&db, &scope));
        if let Err(error) = ended {
            eprintln!("kageha: read cache cleanup failed: {error}");
        }
    }
    if allowance_reserved {
        let settle_status = if uncertain { "uncertain" } else { "settled" };
        let _ = crate::ui_usage_allowance::settle(
            &db,
            &turn,
            None,
            settle_status,
            crate::ui_schedules::timestamp(),
        );
    }
    if cancel.load(Ordering::Relaxed) {
        crate::ui_jobs::cancel_children(&db, &controls, &chat);
    }
    if let Ok(mut controls) = controls.lock() {
        controls.remove(&turn);
    }
}

