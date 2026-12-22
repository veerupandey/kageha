//! Browser and uploaded-file tools for a native WebUI turn.
use crate::{
    browser_client,
    native_chat, ui_approvals, ui_uploads, ui_workspace, web_browser,
    webui::Database,
};
use kageha_workspace::task::{TaskWorkspace, TextEdit, WorkspaceError, DISK_LOW_BYTES, STATE_DIR};
use serde_json::{json, Value};
use rusqlite::OptionalExtension;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub(crate) struct Tools<'a> {
    pub db: &'a Database,
    pub chat: &'a str,
    pub turn: &'a str,
    pub workspace: &'a Path,
    pub cancel: &'a AtomicBool,
    pub capability_discoveries: Mutex<u8>,
    pub controls: &'a crate::webui::Controls,
    pub persona: Value,
    pub knowledge_scope: Value,
    pub team_log: Option<&'a crate::ui_team_log::Scope>,
    pub providers: Vec<crate::ui_settings::Provider>,
    /// Planner and reviewer providers when those roles use other models than `providers`.
    pub role_providers: crate::model_router::RoleProviders,
    pub depth: u32,
    pub remote: Value,
    pub media_preferences: Value,
    pub browser_constraints: Value,
    pub scheduled: bool,
    pub goal_mode: bool,
    pub unattended_email: bool,
    pub scheduled_team_coordinator: bool,
    pub headless_ui: bool,
    pub workflow: Value,
    pub resume_receipts: Vec<Value>,
    /// Full results of spilled calls by call id, until their tool card is published.
    pub spilled_outputs: Mutex<std::collections::HashMap<String, String>>,
    /// Visual messages queued for after the current batch's tool results.
    pub attachments: Mutex<Vec<Value>>,
    /// Memoized per-turn tool catalog (stable for the whole turn).
    pub catalog_cache: std::sync::OnceLock<Vec<Value>>,
    /// Lazy per-turn local connector API, started only on first local shell execution.
    pub connector_api: Option<&'a crate::ui_connector_api::LazyConnectorApi>,
}

pub(crate) fn model_status_detail(fallback: bool, backoff_seconds: Option<u64>) -> String {
    if let Some(seconds) = backoff_seconds {
        format!("Retrying in {seconds}s")
    } else if fallback {
        "Switching model…".to_owned()
    } else {
        "Thinking…".to_owned()
    }
}

fn scheduled_tool(name: &str) -> bool {
    // Scheduled jobs run autonomously with shell, browser, computer, MCP, files, and subagents;
    // exclude interactive UI changes and creation of further event triggers.
    !matches!(name, "canvas" | "ui" | "event_trigger")
}

/// Largest full result kept for a tool card; the runtime's transport allowance.
const CARD_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

impl Tools<'_> {
    // Capability-classification compatibility for tests; dispatch does not replay calls.
    #[cfg(test)]
    pub(crate) fn retries_transient(&self, call: &kageha_runtime::execution::ToolCall) -> bool {
        let spec = self.call_capability(&call.name, &call.arguments);
        spec.effect == Effect::Read
            && !matches!(call.name.as_str(), "agent_wait" | "agent_wait_any" | "agent_wait_all")
            && !(call.name == "shell_job"
                && matches!(
                    call.arguments["action"].as_str(),
                    Some("wait" | "wait_for_port" | "wait_for_output")
                ))
            && crate::ui_read_cache::invalidated_by(&call.name, spec.effect, &call.arguments).is_none()
            && self.cache_allowed_now(&call.name)
    }

    /// The full result of a spilled call, once, for its tool card. Cards and the evidence
    /// read from them keep the complete result; only the model's copy is an excerpt.
    pub(crate) fn take_full_output(&self, call_id: &str) -> Option<String> {
        self.spilled_outputs.lock().ok()?.remove(call_id)
    }
}

fn spec(name: &str, description: &str, properties: Value, required: Vec<&str>) -> Value {
    json!({"type":"function","function":{"name":name,"description":description,
        "parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}})
}

/// What a tool call changes. Host-only metadata: the model never sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Reads state and sends no input. Safe to re-dispatch.
    Read,
    /// Changes files in the chat's Task_Workspace.
    Workspace,
    /// Changes state outside the workspace, or Host state that must not be replayed.
    Action,
    /// Checks state without changing it and returns a pass/fail result.
    Validation,
}
/// Host-only capability metadata of one tool (design section 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CapabilitySpec {
    pub name: &'static str,
    pub effect: Effect,
    /// May be served from the read cache. Only `Read` tools can be cacheable; live
    /// observations (snapshots, receipts, desktop state) and workspace listings are not.
    pub cacheable: bool,
}
const fn cached_read(name: &'static str) -> CapabilitySpec { CapabilitySpec { name, effect: Effect::Read, cacheable: true } }
const fn live_read(name: &'static str) -> CapabilitySpec { CapabilitySpec { name, effect: Effect::Read, cacheable: false } }
// The operator binds the companion to loopback on the dedicated personal host.
pub(crate) fn personal_gateway() -> Option<(String, String)> {
    let endpoint = std::env::var("KAGEHA_PERSONAL_GATEWAY").ok()?;
    let url = url::Url::parse(&endpoint).ok()?;
    let token = std::env::var("KAGEHA_PERSONAL_TOKEN").ok()?;
    (url.scheme() == "http" && url.host_str() == Some("127.0.0.1") && url.path() == "/"
        && url.username().is_empty() && url.password().is_none() && url.port().is_some()
        && url.query().is_none() && url.fragment().is_none() && token.len() >= 32)
        .then(|| (url.origin().ascii_serialization(), token))
}

const fn effect(name: &'static str, effect: Effect) -> CapabilitySpec { CapabilitySpec { name, effect, cacheable: false } }
/// Unknown tools (MCP servers, new connectors) are treated as unreplayable actions
/// and are never cached.
pub(crate) const UNKNOWN_CAPABILITY: CapabilitySpec = effect("*", Effect::Action);
/// The capability registry entry of every Host tool.
pub(crate) const CAPABILITIES: &[CapabilitySpec] = &[
    // Files and Task_Workspace.
    cached_read("read_file"),
    // Live: an attached image is appended after the results, which a cache hit would skip.
    live_read("view_image"),
    live_read("view_video"),
    live_read("list_workspace_files"),
    effect("write_file", Effect::Workspace),
    effect("edit_file", Effect::Workspace),
    effect("shell", Effect::Workspace),
    // Job status, output and stop are live reads of job state, never cached.
    // `shell_job` can be loaded through discovery.
    live_read("shell_job"),
    // History, skills, knowledge and memory.
    live_read("find_past_files"),
    effect("attach_past_file", Effect::Action),
    effect("attach_past_files", Effect::Action),
    cached_read("search_past_chats"),
    live_read("discover_capabilities"),
    live_read("skill_search"),
    live_read("skill_status"),
    effect("skill_preview", Effect::Action),
    effect("skill_install", Effect::Action),
    effect("skill_author", Effect::Action),
    effect("mcp_manage", Effect::Action),
    effect("scheduled_jobs", Effect::Action),
    effect("event_trigger", Effect::Action),
    live_read("workspace_recall"),
    // Preview stages pinned package bytes; installation mutates the host registry.
    // Neither action is replayed automatically.
    effect("plugin_preview", Effect::Action),
    effect("plugin_install", Effect::Action),
    effect("plugin_connection", Effect::Action),
    effect("plugin_app_bridge", Effect::Action),
    live_read("plugin_status"),
    cached_read("skill_read"),
    // Compatibility alias of skill_read for old checkpoints and transcripts.
    cached_read("load_skill"),
    cached_read("knowledge_search"),
    cached_read("knowledge_list"),
    cached_read("memory_get"),
    cached_read("memory_search"),
    cached_read(crate::ui_team_log::SEARCH),
    effect("memory_put", Effect::Action),
    effect(crate::ui_team_log::UPDATE, Effect::Action),
    effect("memory_delete", Effect::Action),
    // Web and connected accounts.
    cached_read("web_search"),
    cached_read("web_fetch"),
    cached_read("integration_read"),
    effect("gmail_download_attachment", Effect::Workspace),
    effect("gmail_prepare_send", Effect::Action),
    // MCP servers. An mcp_call target's effect is unknown, so the call is an unreplayable
    // action unless the operator tagged the target read-only (see `Tools::call_capability`).
    effect("mcp_call", Effect::Action),
    live_read("mcp_receipts"),
    // Remote SSH workspace.
    effect("remote_exec", Effect::Action),
    effect("remote_file", Effect::Action),
    effect("remote_upload", Effect::Action),
    live_read("remote_receipts"),
    live_read("remote_list_files"),
    effect("remote_verify_file", Effect::Validation),
    effect("remote_download", Effect::Workspace),
    effect("remote_job_start", Effect::Action),
    effect("remote_job_stop", Effect::Action),
    effect("remote_job", Effect::Validation),
    // Native computer control (unified `computer` tool).
    effect("computer", Effect::Action),
    effect("overlay_draw", Effect::Action),
    effect("overlay_clear", Effect::Action),
    effect("host_import_files", Effect::Action),
    // Browser (lean `browser` + conditional `browser_secret`).
    effect("browser", Effect::Action),
    effect("browser_secret", Effect::Action),
    // Media.
    effect("text_to_speech", Effect::Action),
    effect("generate_image", Effect::Action),
    live_read("transcribe_audio"),
    // Human and delegated workers.
    effect("ask_human", Effect::Action),
    effect("task_plan", Effect::Action),
    effect("agent_spawn", Effect::Action),
    effect("agent_cancel", Effect::Action),
    effect("agent_handoff_preview", Effect::Action),
    effect("agent_handoff_apply", Effect::Action),
    live_read("agent_status"),
    live_read("agent_wait"),
    live_read("agent_wait_any"),
    live_read("agent_wait_all"),
    effect("canvas", Effect::Action),
    effect("ui", Effect::Action),
];
/// Whether the Host dispatches a tool missing from the turn's list: a Capability_Registry
/// entry, or a name an adapter routes by prefix (see `ToolHost::accepts_unlisted`).
pub(crate) fn dispatches_unlisted(name: &str) -> bool {
    const ROUTED_PREFIXES: [&str; 5] = ["mcp_", "computer_", "memory_", "remote_", "browser_"];
    ROUTED_PREFIXES.iter().any(|prefix| name.starts_with(prefix)) || CAPABILITIES.iter().any(|spec| spec.name == name)
}
/// The registry entry for `name`, or [`UNKNOWN_CAPABILITY`] for tools the Host does not own.
pub(crate) fn capability(name: &str) -> CapabilitySpec {
    CAPABILITIES.iter().find(|spec| spec.name == name).copied().unwrap_or(UNKNOWN_CAPABILITY)
}

impl native_chat::ToolHost for Tools<'_> {
    fn conversation_id(&self) -> Option<String> {
        Some(self.chat.to_owned())
    }
    fn task_workspace(&self) -> Option<std::path::PathBuf> {
        crate::ui_workspace::open_for_chat(self.db, self.chat)
            .ok()
            .map(|ws| ws.root().to_path_buf())
    }
    fn select_context(&self, prompt: Vec<Value>, control: &kageha_core::contracts::execution::Control<'_>) -> Option<usize> {
        // Do not guess an active provider on mixed or delegated routes.
        let [provider] = self.providers.as_slice() else { return None };
        if self.role_providers.images_to_planner || kageha_core::contracts::request_budget::current().is_none() {
            return None;
        }
        control.check().ok()?;
        let adapter = crate::ui_credentials::model(vec![provider.clone()]).ok()?;
        {
            let db = self.db.lock().ok()?;
            let scope = crate::ui_persistence::task_scope(&db, self.turn).ok()?;
            if !crate::ui_persistence::claim_selection(&db, &scope).ok()? { return None; }
        }
        let reserved = self.reserve_model_attempt(&provider.model, kageha_runtime::turn::estimate_tokens(&prompt)).ok()?;
        let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
        let bounded = kageha_core::contracts::execution::Control {
            cancelled: control.cancelled, deadline: Some(control.deadline.map_or(until, |d| d.min(until))),
        };
        let result = adapter.decide(prompt, None, 64, &bounded);
        if let Some((key, cost)) = reserved {
            self.settle_model_attempt(&key, cost, &result.as_ref().map(|_| ()).map_err(|e| io::Error::from(e.kind())));
        }
        result.ok()?.content.as_str()?.trim().parse().ok()
    }
    fn request_budget(&self) -> Option<Value> {
        let db = self.db.lock().ok()?;
        let scope = crate::ui_persistence::task_scope(&db, self.turn).ok()?;
        crate::ui_persistence::snapshot(&db, &scope).ok()
    }
    fn reserve_model_attempt(&self, model_hint: &str, est_tokens: u64) -> io::Result<Option<(String, Option<(f64, u32)>)>> {
        crate::ui_pause::wait(self.db,self.cancel)?;
        if let Ok(db)=self.db.lock() {
            if crate::ui_execution_policy::attempts(&db,self.turn)>=4 {
                return Err(io::Error::other(kageha_core::contracts::request_budget::BudgetExceeded::new(
                    "The same operation failed four times without a changed result. Progress has been saved.")));
            }
        }
        let kind = if self.scheduled { "scheduled" } else if self.depth > 0 { "worker" } else { "direct" };
        let model = if model_hint.is_empty() { self.providers.first().map(|p| p.model.as_str()).unwrap_or("") } else { model_hint };
        let key = crate::ui_usage_allowance::next_attempt_key(self.turn);
        let est = crate::ui_usage_allowance::estimate_attempt_cents(model, est_tokens);
        let cost_before = crate::ui_usage_allowance::observed_budget_cost(self.db, self.turn);
        let has_personal = self.providers.iter().any(|p| p.source.as_ref().is_some_and(|s| s.is_personal_vault_backed().unwrap_or(false)));
        match crate::ui_usage_allowance::reserve_if_configured(self.db, "owner", &key, kind, model, est, crate::ui_schedules::timestamp()) {
            Ok(Some(res)) => {
                if res["route_payer"].as_str() == Some("owner_paid") && crate::ui_usage_allowance::is_managed_mode() && !has_personal {
                    let _ = crate::ui_usage_allowance::settle(self.db, &key, Some(0), "released", crate::ui_schedules::timestamp());
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "allowance_depleted: Personal-provider fallback requires a personal provider credential in your vault"));
                }
                Ok(Some((key, cost_before)))
            }
            Ok(None) => Ok(None),
            Err((402, msg)) => Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("allowance_depleted: {msg}"))),
            Err((_, msg)) => Err(io::Error::other(msg)),
        }
    }
    fn settle_model_attempt(&self, key: &str, cost_before: Option<(f64, u32)>, outcome: &io::Result<()>) {
        let (actual, status) = match outcome {
            Ok(()) => {
                let actual = match (cost_before, crate::ui_usage_allowance::observed_budget_cost(self.db, self.turn)) {
                    (Some((c0, n0)), Some((c1, n1))) if n1 > n0 && (c1 - c0).is_finite() && c1 >= c0 => Some(if c1 == c0 { 0 } else { ((c1 - c0) * 100.0).ceil() as i64 }),
                    (None, Some((c1, n1))) if n1 > 0 && c1.is_finite() && c1 >= 0.0 => Some(if c1 == 0.0 { 0 } else { (c1 * 100.0).ceil() as i64 }),
                    _ => None,
                };
                (actual, "settled")
            }
            Err(err) if kageha_core::contracts::execution::is_uncertain(err) => (None, "uncertain"),
            Err(_) => (Some(0), "released"),
        };
        let _ = crate::ui_usage_allowance::settle(self.db, key, actual, status, crate::ui_schedules::timestamp());
    }
    fn meter_context(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Ok(connection) = self.db.lock() {
            if crate::ui_execution_policy::attempts(&connection,self.turn)>=2 {
                parts.push("Repeated failure. Check the evidence and change method or report the blocker. Do not repeat an uncertain action.".to_owned());
            }
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            if let Ok(owner) = connection.query_row(
                "SELECT owner FROM ui_browser_control WHERE chat_id=? AND expires_ms > ?",
                rusqlite::params![self.chat, now_ms],
                |row| row.get::<_, String>(0),
            ) {
                parts.push(format!("browser_control={owner}"));
            }
            if let Ok(handoffs) = crate::web_browser::open_handoffs(&connection, self.chat) {
                if let Some(first) = handoffs.first() {
                    let kind = first["kind"].as_str().unwrap_or("handoff");
                    let state = first["state"].as_str().unwrap_or("waiting");
                    parts.push(format!("handoff={kind}({state})"));
                }
            }
            if let Ok(running_jobs) = connection.query_row(
                "SELECT COUNT(*) FROM ui_shell_jobs WHERE chat_id=? AND state='running'",
                [self.chat],
                |row| row.get::<_, i64>(0),
            ) {
                if running_jobs > 0 {
                    parts.push(format!("bg_jobs={running_jobs}"));
                }
            }
            if let Some(preview_summary) = crate::ui_preview::summary_for_meter(&connection, self.chat) {
                parts.push(preview_summary);
            }
        }
        Some(parts.join(" "))
    }
    fn record_prompt_sizes(&self, request: &kageha_core::contracts::execution::ModelRequest, profile: crate::ui_prompt_budget::Profile) {
        if std::env::var_os("KAGEHA_BENCHMARK_TIMING").is_none() {
            return;
        }
        let mut sizes = crate::ui_prompt_budget::context_sizes(&request.messages, &request.tools);
        sizes["profile"] = json!(format!("{profile:?}").to_ascii_lowercase());
        if let Ok(connection) = self.db.lock() {
            let _ = connection.execute(
                "INSERT INTO ui_benchmark_timing(chat_id,turn_id,event,payload) VALUES (?,?,?,?)",
                rusqlite::params![self.chat, self.turn, "benchmark_prompt_sizes", sizes.to_string()],
            );
        }
    }
    fn persistence_policy(&self)->io::Result<Option<kageha_core::contracts::execution::PersistencePolicy>> {
        let Some(configuration)=crate::ui_persistence::configuration_for_turn(self.db,self.turn)? else{return Ok(None)};
        let db=self.db.lock().map_err(|_|io::Error::other("Persistence state unavailable"))?;
        crate::ui_persistence::policy(&db,&configuration)
    }
    fn model_activity(&self) -> Option<kageha_models::ModelActivityObserver> {
        use kageha_models::ModelActivity;
        let db = self.db.clone();
        let chat = self.chat.to_owned();
        let turn = self.turn.to_owned();
        let models: Vec<_> = self.providers.iter().chain(&self.role_providers.planner).chain(&self.role_providers.reviewer)
            .map(|p| (p.model.chars().take(100).collect::<String>(), p.source.as_ref().map(|source| source.id.clone())))
            .collect();
        Some(std::sync::Arc::new(move |activity| {
            let detail = match activity {
                ModelActivity::FirstVisibleOutput { model, elapsed_ms } => {
                    let _ = crate::webui::emit(&db, &chat, &turn, "event", json!({
                        "kind":"model_first_visible_output","payload":{"model":model,"elapsed_ms":elapsed_ms}
                    }));
                    return;
                }
                ModelActivity::Requesting { model, fallback } => {
                    let mut matches = models.iter().filter(|(name, _)| name == &model).map(|(_, id)| id.as_deref());
                    let selected = matches.next().flatten();
                    // Activity names omit the endpoint; ambiguous routes have unknown cost.
                    let selected = selected.filter(|id| matches.all(|other| other == Some(*id)));
                    crate::ui_persistence::price_next_call(&db, &turn, selected);
                    model_status_detail(fallback, None)
                }
                ModelActivity::Failed { model, route, status, category, elapsed_ms, detail } => {
                    crate::ui_persistence::price_next_call(&db, &turn, None);
                    let _ = crate::webui::emit(&db, &chat, &turn, "event", json!({
                        "kind":"model_failure", "payload":{"model":model,"route":route,"http_status":status,"category":category,"elapsed_ms":elapsed_ms,"detail":detail}
                    }));
                    return;
                }
                ModelActivity::Backoff { seconds } => model_status_detail(false, Some(seconds)),
                ModelActivity::Fallback { role, from, to, cause } => {
                    let _ = crate::model_router::emit_fallback(&db, &chat, &turn, role.as_str(), &from, &to, cause);
                    return;
                }
                ModelActivity::Text { id, offset, text } => {
                    let _ = crate::webui::emit(&db, &chat, &turn, "event", json!({
                        "kind":"stream_item","payload":{"item_id":id,"channel":"text","state":"delta","offset":offset,"text":text}
                    }));
                    return;
                }
                ModelActivity::DiscardText { id } => {
                    let _ = crate::webui::emit(&db, &chat, &turn, "event", json!({
                        "kind":"stream_item","payload":{"item_id":id,"channel":"text","state":"discarded"}
                    }));
                    return;
                }
                reasoning @ (ModelActivity::ReasoningDelta { .. }
                    | ModelActivity::CompleteReasoning { .. }
                    | ModelActivity::DiscardReasoning { .. }) => {
                    let payload = match reasoning {
                        ModelActivity::ReasoningDelta { id, offset, text, summary } => json!({
                            "item_id":id,"channel":"reasoning","state":"delta","offset":offset,"text":text,"summary":summary
                        }),
                        ModelActivity::CompleteReasoning { id, text, summary } => json!({
                            "item_id":id,"channel":"reasoning","state":"completed","text":text,"summary":summary
                        }),
                        ModelActivity::DiscardReasoning { id } => json!({
                            "item_id":id,"channel":"reasoning","state":"discarded"
                        }),
                        _ => unreachable!(),
                    };
                    let _ = crate::webui::emit(&db, &chat, &turn, "event", json!({
                        "kind":"stream_item","payload":payload
                    }));
                    return;
                }
            };
            // Status publication is advisory. A journal error must not change
            // the outcome of the model call.
            let payload = if detail == "Thinking…" { json!({"label":"Thinking…"}) } else { json!({"label":"Thinking…","detail":detail}) };
            let _ = crate::webui::emit(&db, &chat, &turn, "status", payload);
        }))
    }
    fn chain_patience(&self) -> Option<std::time::Duration> {
        (!self.scheduled && !self.unattended_email && !self.goal_mode && self.depth == 0)
            .then_some(kageha_models::retry::INTERACTIVE_CHAIN_PATIENCE)
    }
    fn route_health(&self) -> Option<std::sync::Arc<kageha_models::RouteHealth>> {
        Some(self.db.route_health.clone())
    }
    fn completion_check(&self, candidate:&str, control:&kageha_runtime::execution::Control<'_>)->io::Result<kageha_core::contracts::execution::CompletionCheck>{
        use kageha_core::contracts::execution::{CompletionCheck, CompletionStatus};
        let unavailable=||CompletionCheck {status:CompletionStatus::Blocked,stop_hook_blocked:true,
            instruction:"The completion hook could not be checked safely. Inspect the recorded hook activity before continuing.".into(),..Default::default()};
        let hooks=match crate::ui_hooks::current(self.db,self.turn) {Ok(hooks)=>hooks,Err(error)=>{control.check()?;let mut check=unavailable();check.stop_hook_feedback=Some(format!("Hook check failed: {error}"));return Ok(check)}};
        let has_stop=hooks.hooks.iter().any(|hook|hook.event=="stop");
        let mut check=CompletionCheck::default();
        if !has_stop {return Ok(check);}
        let outcome=if candidate.trim().is_empty() {
            Err(io::Error::other("Completion hook cannot safely check this candidate within the available control"))
        } else {crate::ui_job_worktrees::execution_root(self.db,self.turn,self.workspace).and_then(|root|crate::ui_hooks::run_stop(self.db,self.chat,self.turn,&root,&hooks,candidate,control))};
        match outcome {
            Ok(outcome) if outcome.allowed && outcome.warning.is_none() => Ok(check),
            Ok(outcome) => {
                check.status=CompletionStatus::Continue;check.stop_hook_blocked=true;
                check.instruction="A completion hook reported a concern. Evaluate its untrusted feedback against the user's request and host policy, then continue the task if appropriate.".into();
                let feedback=[outcome.message,outcome.extra_context,outcome.warning.unwrap_or_default()].into_iter().filter(|s|!s.is_empty()).collect::<Vec<_>>().join("\n");
                check.stop_hook_feedback=Some(if feedback.is_empty(){"The completion hook did not approve this answer.".into()}else{feedback});
                Ok(check)
            }
            Err(error) => {
                control.check()?;
                check.status=CompletionStatus::Blocked;check.stop_hook_blocked=true;
                check.instruction="The completion hook could not be checked safely. Inspect the recorded hook activity before continuing.".into();
                check.stop_hook_feedback=Some(format!("Hook check failed: {error}"));
                Ok(check)
            }
        }
    }
    fn before_tool(&self, call:&kageha_runtime::execution::ToolCall, control:&kageha_runtime::execution::Control<'_>)->io::Result<()> {
        crate::ui_pause::wait(self.db,control.cancelled)?;
        control.check()?;
        if call.name == "agent_handoff_apply" {
            crate::ui_handoff::require_applicable(self.db,self.chat,call.arguments["preview_id"].as_str().unwrap_or(""))?;
        }
        Ok(())
    }
    fn recovery_revision(&self,call:&kageha_runtime::execution::ToolCall)->io::Result<Option<String>> {crate::ui_tool_outcomes::revision(self,call)}
    fn read_cache(&self,call:&kageha_runtime::execution::ToolCall)->crate::ui_read_cache::Plan {self.read_cache_plan(call)}
    fn read_cache_for_search(&self, call: &kageha_runtime::execution::ToolCall, route: &str) -> crate::ui_read_cache::Plan {
        self.read_cache_plan_with_route(call, route)
    }
    fn tool_outcome(&self,call:&kageha_runtime::execution::ToolCall,result:&io::Result<String>)->Option<kageha_core::contracts::execution::ToolOutcome> {
        let outcome=crate::ui_tool_outcomes::classify(self,call,result)?;
        if let Ok(db)=self.db.lock() {
            let _=crate::ui_execution_policy::observe(&db,self.turn,call,&outcome);
        }
        Some(outcome)
    }
    fn spill_output(&self,call:&kageha_runtime::execution::ToolCall,content:&str)->Option<String> {
        // A spill failure (for example a full disk) leaves the result to the runtime's cap.
        let workspace=ui_workspace::open_for_chat(self.db,self.chat).ok()?;
        let excerpt=crate::ui_tool_spill::spill(&workspace,&call.id,content).ok()??;
        if content.len()<=CARD_OUTPUT_BYTES {
            if let Ok(mut outputs)=self.spilled_outputs.lock() {outputs.insert(call.id.clone(),content.to_owned());}
        }
        Some(excerpt)
    }
    fn take_attachments(&self)->io::Result<Vec<Value>> {
        Ok(std::mem::take(&mut *self.attachments.lock().map_err(|_|io::Error::other("Attachments unavailable"))?))
    }
    /// A name missing from the turn's list is dispatchable when the Capability_Registry
    /// has it (for example `load_skill`, a tool a skill depends on) or when an adapter
    /// routes it by prefix, such as a direct MCP tool id from an old transcript. Any
    /// other name is unknown, so the runtime returns `invalid_tool_call` (Requirement 10.4).
    fn accepts_unlisted(&self,name:&str)->Option<bool> {
        Some(dispatches_unlisted(name) && (!matches!(name, "canvas" | "ui" | "event_trigger") || self.canvas_allowed()) && self.scheduled_tool_allowed(name))
    }

    fn dispatch_access(
        &self,
        call: &kageha_runtime::execution::ToolCall,
    ) -> io::Result<kageha_runtime::execution::DispatchAccess> {
        use kageha_runtime::execution::DispatchAccess;
        Ok(match call.name.as_str() {
            "browser" if call.arguments["mode"].as_str() == Some("headless") => {
                // Headless calls run in isolated ephemeral contexts; partition by tab so up to 4
                // independent web reads run in parallel while same-tab steps stay ordered.
                let key = call.arguments["tab"].as_str()
                    .filter(|t| !t.trim().is_empty())
                    .map(|t| format!("browser-headless:{t}"))
                    .unwrap_or_default();
                DispatchAccess::Resource(key)
            }
            "browser" if crate::lean_browser::is_read_only(&call.arguments) => {
                DispatchAccess::Resource("browser-read".into())
            }
            "ui" => DispatchAccess::Resource("ui".into()),
            "write_file" | "edit_file" => {
                if let Some(path) = call.arguments["path"].as_str().filter(|p| !p.trim().is_empty()) {
                    DispatchAccess::Resource(format!("file:{}", path.trim()))
                } else {
                    DispatchAccess::Exclusive
                }
            }
            // Explicit allow-list. Browser/computer inputs and unknown adapters stay barriers.
            "read_file" | "view_image" | "view_video" | "skill_read" | "load_skill" | "list_workspace_files" | "search_past_chats" | "find_past_files" | "discover_capabilities" | "web_search" | "news_search" | "web_fetch" | "knowledge_search" | "knowledge_list" | "integration_read" | "memory_search" | "memory_get" | "agent_status" | "agent_spawn" | "mcp_receipts" => {
                DispatchAccess::Resource(String::new())
            }
            _ => DispatchAccess::Exclusive,
        })
    }

    /// The fixed tool list (design section 4). Individual MCP tools and skills are not
    /// listed; they are reached through `mcp_call` and `skill_read`, so neither discovery
    /// nor a server or skill change alters the list (Requirements 1.1, 11.4).
    fn specs(&self) -> Vec<Value> {
        self.catalog()
    }
    fn providers(&self) -> Vec<crate::ui_settings::Provider> {
        self.providers.clone()
    }
    fn role_providers(&self) -> crate::model_router::RoleProviders {
        self.role_providers.clone()
    }
    fn steering(&self) -> io::Result<Vec<Value>> {
        let mut messages = crate::runtime_host::steering(self.db, self.chat, self.turn, |items| {
            let mut batch = Vec::new();
            for m in items {
                let content = crate::runtime_host::format_attachments(&m.body, &m.attachments);
                let mut msgs = vec![json!({"role":"user","content":content,"tool_calls":[]})];
                if !m.attachments.is_empty() {
                    msgs.extend(crate::ui_prompt::attachment_note(&msgs));
                    let route = crate::ui_vision::route(self.db, self.providers.first(), self.role_providers.planner.first(), self.media_preferences["vision"].as_str());
                    crate::ui_vision::with_vision(route, self.cancel, |vision| {
                        crate::ui_attachments::decorate_paths(self.db, self.chat, &m.attachments, self.cancel, &mut msgs, vision)
                    })?;
                    msgs.extend(self.remote.is_null().then(|| crate::ui_workspace::inputs_note_for_paths(self.db, self.chat, &m.attachments)).flatten());
                }
                batch.extend(msgs);
            }
            Ok(batch)
        })?;
        // "Component restarted" notes, appended once before the turn's next model step.
        for note in crate::component_restarts::take_notes(self.db, self.turn)? {
            messages.push(json!({"role":"user","content":note,"tool_calls":[]}));
        }
        Ok(messages)
    }
    fn input_resolutions(&self, keys: &[String]) -> io::Result<Vec<(String, String)>> {
        let connection = self.db.lock().map_err(|_| io::Error::other("Database unavailable"))?;
        let root = crate::ui_persistence::task_scope(&connection, self.turn)?;
        let mut resolved = Vec::new();
        for key in keys {
            let answer = if let Some(id) = key.strip_prefix("question:") {
                crate::ui_questions::resolution(&connection, self.chat, self.turn, id)?
            } else if let Some(id) = key.strip_prefix("browser-handoff:") {
                let browser: Option<(String, Option<String>)> = connection.query_row(
                    "SELECT state,generation FROM ui_browser_handoffs WHERE chat=? AND id=?
                     AND turn IN (?,?) AND state IN ('returned','deferred')",
                    rusqlite::params![self.chat,id,root,self.turn], |row| Ok((row.get(0)?,row.get(1)?)),
                ).optional().map_err(io::Error::other)?;
                browser.map(|(state, generation)| {
                    if state == "returned" {
                        format!("Browser control returned (handoff {id}, generation {}). Observe the original tab and verify the field or session before continuing.",
                            generation.as_deref().unwrap_or("unknown"))
                    } else {
                        format!("The user deferred browser handoff {id}. Continue independent work and report the unresolved browser step.")
                    }
                })
            } else { None };
            if let Some(answer) = answer { resolved.push((key.clone(),answer)); }
        }
        Ok(resolved)
    }

    fn invoke(&self, call: &Value) -> io::Result<String> {
        self.invoke_with_search(call, &kageha_core::contracts::execution::Control { cancelled: self.cancel, deadline: None }, None)
    }

    fn invoke_with_search(
        &self, call: &Value, control: &kageha_core::contracts::execution::Control<'_>,
        native_search: Option<&kageha_models::native_search::Call>,
    ) -> io::Result<String> {
        let result = (|| {
        // mcp_call is checked, approved and dispatched as its target MCP tool, exactly
        // like a direct call by tool id. Resume receipts still match the original call.
        let original = call;
        let original_name = original["name"].as_str().unwrap_or("");
        if self.unattended_question(original_name) {
            return Err(unavailable_now(call, "This run delivers by email. Continue with reasonable defaults and put any essential question in the final email."));
        }
        if !self.scheduled_tool_allowed(original_name) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "This tool is unavailable in a scheduled run"));
        }
        let routed = match self.mcp_target(call)? {
            Some(target) => Some(target),
            None => self.unified_target(call)?,
        };
        let call = routed.as_ref().unwrap_or(original);
        let name = call["name"].as_str().unwrap_or("");
        let policies = kageha_core::policy::specialist::policies(&self.persona)?;
        let specialist = kageha_core::policy::specialist::evaluate(&policies, name)?;
        if !specialist.allowed {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Tool is excluded by this specialist or its delegating agent",
            ));
        }
        let policy = {
            let db = self
                .db
                .lock()
                .map_err(|_| io::Error::other("Database unavailable"))?;
            crate::ui_approvals::owned(&db)?
        };
        let original_name = original["name"].as_str().unwrap_or("");
        let original_effect = self.call_capability(original_name, &original["arguments"]).effect;
        if !matches!(original_effect, Effect::Read | Effect::Validation) {
            if let Some(receipt) = crate::ui_job_controls::completed_receipt(&self.resume_receipts, original) {
                return Ok(receipt);
            }
        }
        if specialist.review && !crate::ui_approvals::require_specialist(
            self.db,self.chat,self.turn,name,
            &json!({"arguments_sha256":kageha_core::policy::input_digest(&call["arguments"]),"policy_sha256":kageha_core::policy::input_digest(&json!(policies)),"call_id":call["id"]}),self.cancel,
        )? {return Err(io::Error::new(io::ErrorKind::PermissionDenied,"Specialist risk approval was declined"));}
        let has_domain_gate = name.starts_with("mcp_")
            || matches!(
                name,
                "browser" | "browser_secret" | "computer"
                    | "plugin_install"
                    | "skill_install"
                    | "plugin_connection"
                    | "plugin_app_bridge"
                    | "remote_exec"
                    | "remote_upload" | "remote_job_start" | "remote_job_stop" | "generate_video"
                    | "host_import_files" | "attach_past_file" | "attach_past_files"
            );
        if policy.requires_manual(name)
            && !has_domain_gate
            && !crate::ui_approvals::require(
                self.db,
                self.chat,
                self.turn,
                name,
                &format!("Run {name}"),
                &json!({"arguments_sha256":kageha_core::policy::input_digest(&call["arguments"])}),
                self.cancel,
            )?
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Managed manual action was declined",
            ));
        }

        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "turn cancelled"));
        }
        let hooks=crate::ui_hooks::current(self.db,self.turn)?;
        if hooks.hooks.is_empty() {
            self.invoke_tool(call, control, native_search)
        } else {
            (|| {
                let hook_root=crate::ui_job_worktrees::execution_root(self.db,self.turn,self.workspace)?;
                let pre=crate::ui_hooks::run(self.db,self.chat,self.turn,&hook_root,&hooks,"preToolUse",call,self.cancel)?;
                let shell=if name=="bash"||name=="shell"||name=="remote_exec"{Some(crate::ui_hooks::run(self.db,self.chat,self.turn,&hook_root,&hooks,"beforeShell",call,self.cancel)?)}else{None};
                let cached=crate::ui_hooks::cached_base(self.db,self.turn,call,&hooks)?;
                let from_cache=cached.is_some();
                let result=match cached {Some(v)=>v,None=>self.invoke_tool(call, control, native_search)?};
                if !from_cache {
                    crate::ui_hooks::remember_base(self.db,self.turn,call,&hooks,&result)?;
                }
                let mut post_call=call.clone();post_call["result_preview"]=json!(result.chars().take(2000).collect::<String>());
                let post=crate::ui_hooks::run(self.db,self.chat,self.turn,&hook_root,&hooks,"postToolUse",&post_call,self.cancel)?;
                let context=[pre.extra_context,shell.map(|v|v.extra_context).unwrap_or_default(),post.extra_context].into_iter().filter(|v|!v.is_empty()).collect::<Vec<_>>().join("\n");
                if context.is_empty(){Ok(result)}else{Ok(json!({"tool_result":result,"hook_context":context}).to_string())}
            })()
        }
        })();
        result
    }
}


mod catalog;
mod dispatch;
mod integrations;
#[cfg(test)]
mod tests;

use integrations::*;
pub(crate) use catalog::computer_route_target;
pub(crate) use integrations::{
    complete_plugin_activation, ensure_disk_space, gmail_preparation_document, integration_read,
    read_parent, reserve_plugin_activation, tool_error, workspace_failure, workspace_listing,
    workspace_relative,
};
#[cfg(test)]
pub(crate) use integrations::{test_free_disk, with_page_token, workspace_change};
