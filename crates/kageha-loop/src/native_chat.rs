//! A local, read-only chat host that does not require the Python application.
use crate::turn::Start;
use crate::ui_prompt_budget::{self, Profile};
use kageha_runtime::execution::{
    execute_turn, Control, DispatchAccess, ModelPort, ModelRequest, ToolCall, ToolPort, ToolReply,
};
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

pub(crate) trait ToolHost: Sync {
    fn select_context(&self, _prompt: Vec<Value>, _control: &Control<'_>) -> Option<usize> { None }
    fn record_prompt_sizes(&self, _request: &ModelRequest, _profile: Profile) {}
    /// Optional compact live state (e.g., active browser tab & control owner)
    /// for the per-turn `[meter]`.
    fn task_workspace(&self) -> Option<std::path::PathBuf> {
        None
    }
    fn meter_context(&self) -> Option<String> { None }
    fn request_budget(&self) -> Option<Value> { None }
    fn reserve_model_attempt(&self, _model_hint: &str, _est_tokens: u64) -> io::Result<Option<(String, Option<(f64, u32)>)>> { Ok(None) }
    fn settle_model_attempt(&self, _key: &str, _cost_before: Option<(f64, u32)>, _outcome: &io::Result<()>) {}
    fn persistence_policy(&self)->io::Result<Option<kageha_core::contracts::execution::PersistencePolicy>> {Ok(None)}
    /// User messages appended after the batch's tool results (`ToolPort::take_attachments`).
    fn take_attachments(&self)->io::Result<Vec<Value>> {Ok(Vec::new())}
    /// Whether the Host dispatches `name` although it is not in the turn's tool list
    /// (`ToolPort::accepts_unlisted`). `Some(false)` makes the call an `invalid_tool_call`.
    fn accepts_unlisted(&self,_name:&str)->Option<bool> {None}
    fn completion_check(&self, _candidate:&str, _control:&Control<'_>) -> io::Result<kageha_core::contracts::execution::CompletionCheck> {
        Ok(kageha_core::contracts::execution::CompletionCheck::default())
    }
    fn model_activity(&self) -> Option<kageha_models::ModelActivityObserver> {
        None
    }
    /// Optional cap on total whole-chain transient retry waiting (e.g. shorter for interactive turns).
    fn chain_patience(&self) -> Option<Duration> {
        None
    }
    /// Optional host-shared route health cooldown cache for cross-turn fast failover.
    fn route_health(&self) -> Option<std::sync::Arc<kageha_models::RouteHealth>> {
        None
    }
    /// Stable conversation identity for provider session headers and prompt-cache affinity.
    fn conversation_id(&self) -> Option<String> {
        None
    }
    fn before_tool(&self,_call:&ToolCall,_control:&Control<'_>)->io::Result<()>{Ok(())}
    fn recovery_revision(&self,_call:&ToolCall)->io::Result<Option<String>> {Ok(None)}
    /// How the read cache handles this call (Requirement 12). Asked after `before_tool`;
    /// a hit is returned without calling `invoke`.
    fn read_cache(&self,_call:&ToolCall)->crate::ui_read_cache::Plan {crate::ui_read_cache::Plan::Dispatch}
    fn read_cache_for_search(&self, call: &ToolCall, _route: &str) -> crate::ui_read_cache::Plan {
        self.read_cache(call)
    }
    fn tool_outcome(&self,_call:&ToolCall,_result:&io::Result<String>)->Option<kageha_core::contracts::execution::ToolOutcome> {None}
    /// The model-facing copy of a result larger than the context bound, or `None` to keep it
    /// as is. Called after evidence and the outcome were computed from the full result.
    fn spill_output(&self,_call:&ToolCall,_content:&str)->Option<String> {None}

    fn dispatch_access(&self, _call: &ToolCall) -> io::Result<DispatchAccess> {
        Ok(DispatchAccess::Exclusive)
    }
    fn specs(&self) -> Vec<Value>;
    fn invoke(&self, call: &Value) -> io::Result<String>;
    fn invoke_with_search(
        &self, call: &Value, _control: &Control<'_>, _search: Option<&kageha_models::native_search::Call>,
    ) -> io::Result<String> {
        self.invoke(call)
    }
    fn providers(&self) -> Vec<crate::ui_settings::Provider> {
        Vec::new()
    }
    /// Planner and reviewer providers; an empty role uses `providers`.
    fn role_providers(&self) -> crate::model_router::RoleProviders {
        Default::default()
    }
    fn steering(&self) -> io::Result<Vec<Value>> {
        Ok(Vec::new())
    }
    fn input_resolutions(&self, _keys: &[String]) -> io::Result<Vec<(String, String)>> {
        Ok(Vec::new())
    }
}

pub(crate) fn read_file(workspace:&Path,path:&str)->io::Result<String>{
 kageha_workspace::ReadWorkspace::new(workspace)?.read_text(path,&Control{cancelled:&AtomicBool::new(false),deadline:None}).map_err(|error|{
  if error.kind()==io::ErrorKind::PermissionDenied {io::Error::other("expected a file inside the workspace")}
  else if error.to_string().contains("read limit"){io::Error::other("file exceeds the 64 KiB read limit")}
  else{error}
 })
}

pub fn run(workspace: &Path, mut input: impl Read, mut output: impl Write) -> io::Result<()> {
    let mut prompt = String::new();
    input.by_ref().take(262_145).read_to_string(&mut prompt)?;
    if prompt.trim().is_empty() || prompt.len() > 262_144 {
        return Err(io::Error::other(
            "expected a prompt of 1 to 262144 bytes on stdin",
        ));
    }
    let answer = converse(workspace, vec![json!({"role":"user","content":prompt})])?;
    writeln!(output, "{answer}")
}

pub(crate) fn converse(workspace: &Path, messages: Vec<Value>) -> io::Result<String> {
    converse_hosted(workspace, messages, &AtomicBool::new(false), 8, |_| Ok(()), None, Profile::Lean)
}

pub(crate) fn converse_hosted(
    workspace: &Path,
    messages: Vec<Value>,
    cancel: &AtomicBool,
    max_model_calls: u32,
    mut observe: impl FnMut(&Value) -> io::Result<()>,
    host: Option<&dyn ToolHost>,
    profile: Profile,
) -> io::Result<String> {
    let workspace = workspace.canonicalize()?;
    if !workspace.is_dir() {
        return Err(io::Error::other("Expected a workspace directory"));
    }
    let mut providers = host.map(|h| h.providers()).unwrap_or_default();
    if providers.is_empty() {
        providers.push(crate::ui_settings::Provider {
            url: std::env::var("KAGEHA_PROVIDER_URL")
                .map_err(|_| io::Error::other("Set KAGEHA_PROVIDER_URL"))?,
            model: std::env::var("KAGEHA_MODEL")
                .map_err(|_| io::Error::other("Set KAGEHA_MODEL"))?,
            key: std::env::var("KAGEHA_API_KEY").unwrap_or_default(),
            protocol: "openai_compat".into(),
            source: None,
            context_window: None,
            reasoning_effort: None,
            supported_reasoning_efforts: Vec::new(),
            session_header: None,
        });
    }
    use std::sync::{Arc, atomic::Ordering};
    let browser_progress = Arc::new(AtomicBool::new(false));
    let activity = host.and_then(ToolHost::model_activity).map(|observer| {
        use kageha_models::ModelActivity;
        let browser_progress = browser_progress.clone();
        Arc::new(move |event| {
            if browser_progress.load(Ordering::Relaxed)
                && matches!(event, ModelActivity::Text { .. } | ModelActivity::DiscardText { .. })
            {
                return;
            }
            observer(event);
        }) as kageha_models::ModelActivityObserver
    });
    let mut observe = |frame: &Value| {
        if frame["kind"] == "buffer_browser_progress" {
            browser_progress.store(true, Ordering::Relaxed);
            return Ok(());
        }
        observe(frame)
    };
    let search_routes = std::sync::Arc::new(kageha_models::native_search::Routes::default());
    let patience = host.and_then(ToolHost::chain_patience);
    let route_health = host.and_then(ToolHost::route_health);
    let conversation = host.and_then(ToolHost::conversation_id);
    let build_model = |providers: Vec<crate::ui_settings::Provider>| -> io::Result<kageha_models::HttpModel> {
        let mut model = crate::ui_credentials::model(providers)?
            .with_activity(activity.clone())
            .with_native_search_routes(search_routes.clone());
        if let Some(conversation) = &conversation {
            model = model.with_session_id(conversation);
        }
        if let Some(health) = &route_health {
            model = model.with_route_health(health.clone()).with_fast_failover(true);
        }
        Ok(match patience {
            Some(limit) => model.with_chain_patience(limit),
            None => model,
        })
    };
    let model = build_model(providers)?;
    // Model_Router: requests go to their role's model (design section 10).
    let roles = host.map(ToolHost::role_providers).unwrap_or_default();
    let role_model = |providers: Vec<crate::ui_settings::Provider>| -> io::Result<Option<kageha_models::HttpModel>> {
        if providers.is_empty() {
            return Ok(None);
        }
        Ok(Some(build_model(providers)?))
    };
    let (planner, reviewer) = (role_model(roles.planner)?, role_model(roles.reviewer)?);
    let by_role = crate::model_router::RoutedModel {
        executor: &model,
        planner: planner.as_ref().map(|m| m as &(dyn ModelPort + Sync)),
        reviewer: reviewer.as_ref().map(|m| m as &(dyn ModelPort + Sync)),
        images_to_planner: roles.images_to_planner,
        images_to_executor: roles.images_to_executor,
    };
    let context_workspace = host
        .and_then(ToolHost::task_workspace)
        .unwrap_or_else(|| workspace.clone());
    let context_file = profile
        .editable_context()
        .then(|| Arc::new(crate::ui_context_file::ContextFile::for_workspace(&context_workspace)));
    let routed = BrowserModel {
        model: &by_role,
        host,
        profile,
        context_file: context_file.clone(),
        context_synced_by_runtime: true,
    };
    let selected_model: &(dyn ModelPort + Sync) = &routed;
    let tools = HostedTools {
        workspace: &workspace,
        host,
        search_routes: Some(&search_routes),
        context_file,
        #[cfg(test)]
        model_call_limit: None,
    };
    let start=Start { version:1,max_model_calls,messages };
    execute_turn(
        start,
        selected_model,
        &tools,
        &Control {
            cancelled: cancel,
            deadline: None,
        },
        &mut observe,
    )
}

/// [`converse_hosted`] with an injected model instead of the configured providers, for
/// in-crate integration tests that drive the real Host tools and configured stop hooks
/// with a scripted `ModelPort`. The wiring (model routing, `HostedTools`,
/// `execute_turn`) is the same as the local execution path. The explicit test
/// `Start::max_model_calls` also caps any fixture persistence policy.
#[cfg(test)]
pub(crate) fn execute_hosted_with_model(
    workspace: &Path,
    start: Start,
    model: &(dyn ModelPort + Sync),
    host: &dyn ToolHost,
    cancel: &AtomicBool,
    observe: impl FnMut(&Value) -> io::Result<()>,
) -> io::Result<String> {
    execute_hosted_with_profile(workspace, start, model, host, cancel, Profile::Guided, observe)
}

#[cfg(test)]
pub(crate) fn execute_hosted_with_profile(
    workspace: &Path,
    start: Start,
    model: &(dyn ModelPort + Sync),
    host: &dyn ToolHost,
    cancel: &AtomicBool,
    profile: Profile,
    observe: impl FnMut(&Value) -> io::Result<()>,
) -> io::Result<String> {
    let workspace = workspace.canonicalize()?;
    let context_workspace = host.task_workspace().unwrap_or_else(|| workspace.clone());
    let context_file = profile
        .editable_context()
        .then(|| Arc::new(crate::ui_context_file::ContextFile::for_workspace(&context_workspace)));
    let routed = BrowserModel {
        model,
        host: Some(host),
        profile,
        context_file: context_file.clone(),
        context_synced_by_runtime: true,
    };
    let tools = HostedTools { workspace: &workspace, host: Some(host), search_routes: None,
        context_file,
        model_call_limit: Some(start.max_model_calls) };
    execute_turn(start, &routed, &tools, &Control { cancelled: cancel, deadline: None }, observe)
}

// Browser routing stays outside the generic runtime and uses the same ToolPort.
struct BrowserModel<'a> {
    model: &'a (dyn ModelPort + Sync),
    host: Option<&'a dyn ToolHost>,
    profile: Profile,
    context_file: Option<Arc<crate::ui_context_file::ContextFile>>,
    context_synced_by_runtime: bool,
}
impl ModelPort for BrowserModel<'_>{
    fn accounts_invocations(&self)->bool {true}
    fn context_window(&self) -> Option<u64> {
        self.model.context_window()
    }
    fn complete(&self,mut request:ModelRequest,control:&Control<'_>)->io::Result<kageha_core::contracts::execution::AssistantMessage>{
        control.check()?;
        let total_tools = request.tools.len();
        let mut context_edit_error: Option<String> = None;
        let has_discovery = request
            .tools
            .iter()
            .any(|t| t["function"]["name"] == "discover_capabilities");
        if self.profile.editable_context() && !self.context_synced_by_runtime {
            if let Some(ctx) = &self.context_file {
                context_edit_error = sync_context_file(ctx, &mut request.messages);
            }
        }
        prune_old_inline_images_over(&mut request.messages, 8, 3);
        // Select from the authorized catalog before reducing any history.
        if has_discovery {
            ui_prompt_budget::select_tools(&request.messages, &mut request.tools, self.profile);
        }
        if request.tools.iter().any(|t| t["function"]["name"] == "read_file") {
            ui_prompt_budget::select_history(&mut request.messages, |prompt| {
                self.host?.select_context(prompt, control)
            });
        }
        // The runtime meter is transient; bridged requests may arrive without one.
        // Context syncing excludes it from the editable JSONL transcript.
        let previous = request.messages.last().filter(|m| m["role"] == "system")
            .and_then(|m| m["content"].as_str()).filter(|s| s.starts_with("[meter] ")).map(str::to_owned);
        let extra = self.host.and_then(|h| h.meter_context());
        let estimate = kageha_runtime::turn::estimate_tokens(&request.tools)
            + kageha_runtime::turn::estimate_tokens(&request.messages);
        let suppress_freehand_turn0 = self.profile == Profile::Freehand
            && previous.is_none()
            && extra.as_deref().map_or(true, |s| s.trim().is_empty())
            && !request.messages.iter().any(|m| m["role"] == "assistant");
        if !suppress_freehand_turn0 && (previous.is_some() || (!request.tools.is_empty() && extra.is_some())) {
            if previous.is_some() { request.messages.pop(); }
            let budget = self.host.and_then(|h| h.request_budget());
            let mut meter = if let Some(budget) = budget {
                kageha_runtime::execution::meter_line(
                    budget["used_model_calls"].as_u64().unwrap_or(0) + 1, estimate, self.context_window(),
                    budget["active_duration_ms"].as_f64().unwrap_or(0.0) / 60_000.0, &budget)
            } else {
                previous.unwrap_or_else(|| kageha_runtime::execution::meter_line(
                    request.messages.iter().filter(|m| m["role"] == "assistant").count() as u64 + 1,
                    estimate, self.context_window(), 0.0, &Value::Null))
            };
            meter.push_str(&format!(" tools={}/{total_tools}", request.tools.len()));
            if self.profile.editable_context() {
                meter.push_str(&format!(" context_file={}", crate::ui_context_file::RELATIVE_PATH));
            }
            if let Some(extra) = extra.filter(|extra| !extra.trim().is_empty() && !meter.contains(extra.trim())) {
                meter.push(' ');
                meter.push_str(extra.trim());
            }
            request.messages.push(json!({"role":"system","content":meter}));
        }
        if let Some(error) = context_edit_error {
            request.messages.push(json!({"role":"system","content":format!("Working context error: {error}")}));
        }
        control.check()?;
        if let Some(host) = self.host {
            host.record_prompt_sizes(&request, self.profile);
        }
        let tools_for_retry = request.tools.clone();
        let role_for_retry = request.role;
        let run_metered = |req: ModelRequest, est: u64| -> io::Result<kageha_core::contracts::execution::AssistantMessage> {
            let reserved = self.host.map(|h| h.reserve_model_attempt("", est)).transpose()?.flatten();
            let res = self.model.complete(req, control);
            if let (Some(h), Some((k, cb))) = (self.host, reserved) {
                h.settle_model_attempt(&k, cb, &res.as_ref().map(|_| ()).map_err(|e| io::Error::new(e.kind(), e.to_string())));
            }
            res
        };
        let reply = match run_metered(request, estimate) {
            Ok(reply) => {
                if let Some(ctx) = &self.context_file {
                    ctx.mark_accepted();
                }
                reply
            }
            Err(err)
                if !self.context_synced_by_runtime
                    && kageha_core::contracts::execution::model_failure(&err)
                        .is_some_and(|mf| mf.is_transcript_rejection()) =>
            {
                if let Some(mut restored) = self
                    .context_file
                    .as_ref()
                    .and_then(|ctx| ctx.rollback_after_rejection())
                {
                    restored.push(json!({
                        "role": "user",
                        "content": format!("[harness] Provider rejected edited {}; restored last accepted context ({err}).", crate::ui_context_file::RELATIVE_PATH)
                    }));
                    let retry_est = kageha_runtime::turn::estimate_tokens(&tools_for_retry)
                        + kageha_runtime::turn::estimate_tokens(&restored);
                    let retry_reply = run_metered(ModelRequest {
                        messages: restored,
                        tools: tools_for_retry,
                        role: role_for_retry,
                    }, retry_est)?;
                    if let Some(ctx) = &self.context_file {
                        ctx.mark_accepted();
                    }
                    retry_reply
                } else {
                    return Err(err);
                }
            }
            Err(err) => {
                if kageha_core::contracts::execution::model_failure(&err)
                    .is_some_and(|mf| mf.is_context_overflow())
                {
                    if let Some(ctx) = &self.context_file {
                        let _ = ctx.archive_before_trim();
                    }
                }
                return Err(err);
            }
        };
        if self.profile.editable_context() && reply.tool_calls.is_empty() {
            if let (Some(ctx), Some(text)) = (&self.context_file, reply.content.as_str()) {
                ctx.record_final_reply(text);
            }
        }
        Ok(reply)
    }
}

/// Batch-watermark inline image pruning: skips pruning while count <= `trigger_over` to preserve KV cache.
pub(crate) fn prune_old_inline_images_over(messages: &mut [Value], trigger_over: usize, keep_recent: usize) -> usize {
    let mut positions: Vec<(usize, usize)> = Vec::new();
    for (mi, msg) in messages.iter().enumerate() {
        for (pi, part) in msg["content"].as_array().into_iter().flatten().enumerate() {
            if part["type"] == "image_url" && part["image_url"]["url"].as_str().is_some_and(|u| u.starts_with("data:image/")) {
                positions.push((mi, pi));
            }
        }
    }
    if positions.len() <= trigger_over { return 0; }
    let drop_count = positions.len().saturating_sub(keep_recent);
    for (mi, pi) in positions.into_iter().take(drop_count) {
        if let Some(parts) = messages[mi]["content"].as_array_mut() {
            parts[pi] = json!({"type":"text","text":"[Earlier inline image omitted to save context; call view_image on its saved path if needed.]"});
        }
    }
    drop_count
}

#[cfg(test)]
pub(crate) fn prune_old_inline_images(messages: &mut [Value], keep_recent: usize) -> usize {
    prune_old_inline_images_over(messages, keep_recent, keep_recent)
}

fn sync_context_file(
    ctx: &crate::ui_context_file::ContextFile,
    messages: &mut Vec<Value>,
) -> Option<String> {
    if let Some(archive_rel) = ctx.take_archive_rel() {
        if let Some(msg) = messages.iter_mut().find(|m| {
            m["role"] == "user"
                && m["content"]
                    .as_str()
                    .is_some_and(|c| c.starts_with("[harness] Earlier conversation turns were trimmed"))
        }) {
            msg["content"] = json!(format!(
                "[harness] Earlier conversation turns were archived to `{archive_rel}` and trimmed after a context-window overflow. Inspect the archive via `read_file` if needed and continue."
            ));
        }
    }
    ctx.sync_and_reload(messages)
}

struct HostedTools<'a> {
    workspace: &'a Path,
    host: Option<&'a dyn ToolHost>,
    search_routes: Option<&'a kageha_models::native_search::Routes>,
    context_file: Option<Arc<crate::ui_context_file::ContextFile>>,
    #[cfg(test)]
    model_call_limit: Option<u32>,
}
impl ToolPort for HostedTools<'_> {
    fn sync_context(&self, messages: &mut Vec<Value>) -> Option<String> {
        self.context_file.as_ref().and_then(|ctx| sync_context_file(ctx, messages))
    }
    fn rollback_context(&self) -> Option<Vec<Value>> {
        self.context_file.as_ref().and_then(|ctx| ctx.rollback_after_rejection())
    }
    fn persistence_policy(&self)->io::Result<Option<kageha_core::contracts::execution::PersistencePolicy>> {
        let policy = self.host.map_or(Ok(None), |host| host.persistence_policy())?;
        #[cfg(test)]
        let policy = policy.map(|mut policy| {
            if let Some(limit) = self.model_call_limit { policy.max_model_calls = policy.max_model_calls.min(limit); }
            policy
        });
        Ok(policy)
    }
    fn take_attachments(&self)->io::Result<Vec<Value>> {self.host.map_or(Ok(Vec::new()),|h|h.take_attachments())}
    fn accepts_unlisted(&self,name:&str)->Option<bool> {self.host.and_then(|h|h.accepts_unlisted(name))}
    fn meter_context(&self) -> Option<String> {
        None
    }
    fn auto_compact(&self) -> bool {
        true
    }
    fn execute_batch(
        &self,
        calls: &[ToolCall],
        control: &Control<'_>,
    ) -> io::Result<Vec<ToolReply>> {
        kageha_runtime::fanout::execute_parallel(self, calls, control, 4)
    }
    fn recovery_revision(&self, call:&ToolCall)->io::Result<Option<String>> {
        self.host.map_or(Ok(None),|host|host.recovery_revision(call))
    }
    fn dispatch_access(&self, call: &ToolCall) -> io::Result<DispatchAccess> {
        self.host
            .map(|host| host.dispatch_access(call))
            .unwrap_or_else(|| Ok(DispatchAccess::Resource(String::new())))
    }

    fn discover(&self) -> io::Result<Vec<Value>> {
        Ok(self.host.map(|h|h.specs()).unwrap_or_else(||vec![json!({"type":"function","function":{"name":"read_file","description":"Read a UTF-8 file inside the bound workspace","parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}})]))
    }
    fn completion_check(&self, candidate:&str, control:&Control<'_>) -> io::Result<kageha_core::contracts::execution::CompletionCheck> {
        self.host.map_or_else(|| Ok(kageha_core::contracts::execution::CompletionCheck::default()), |host| host.completion_check(candidate, control))
    }
    fn checkpoint(&self) -> io::Result<Vec<Value>> {
        self.host
            .map(|h| h.steering())
            .unwrap_or_else(|| Ok(Vec::new()))
    }
    fn input_resolutions(&self, keys: &[String]) -> io::Result<Vec<(String, String)>> {
        self.host.map_or_else(|| Ok(Vec::new()), |host| host.input_resolutions(keys))
    }
    fn execute(&self, call: &ToolCall, control: &Control<'_>) -> io::Result<ToolReply> {
        control.check()?;
        let result = if let Some(host) = self.host {
            match host.before_tool(call,control) {
                Ok(())=>{
                    // Read cache (design section 11): a hit still gets its result and tool
                    // card, marked cached, but is not dispatched.
                    let search = self.search_routes.and_then(|routes| routes.for_call(call));
                    let cache = match &search {
                        Some(search) => host.read_cache_for_search(call, &search.route_key()),
                        None => host.read_cache(call),
                    };
                    match cache.hit() {
                        Some(hit)=>Ok(hit),
                        None=>{
                            let dispatch=cache.dispatch_call(&serde_json::to_value(call)?);
                            let result = host.invoke_with_search(&dispatch, control, search.as_ref());
                            cache.finish(&result);
                            result
                        }
                    }
                }
                Err(error)=>Err(error),
            }
        } else {
            match (call.name.as_str(), call.arguments["path"].as_str()) {
                ("read_file", Some(path)) => read_file(self.workspace, path),
                _ => Err(io::Error::other("Unsupported tool or missing path")),
            }
        };
        if self.host.is_none() {
            return Ok(match result {
                Ok(content) => ToolReply::success(content),
                Err(e) => ToolReply {
                    content: format!("Read failed: {e}"),
                    is_error: true,
                    outcome: None,
                },
            });
        }
        if let Err(error) = &result {
            if kageha_core::contracts::policy::is_stop(error) || kageha_core::contracts::execution::is_uncertain(error)
                || kageha_core::contracts::request_budget::is_exceeded(error)
                || matches!(error.kind(),io::ErrorKind::Interrupted|io::ErrorKind::TimedOut) {
                return Err(result.unwrap_err());
            }
        }
        // Every failure reaching the model uses the structured envelope (Requirement 9.1).
        let result = result.map_err(|error| crate::ui_tool_errors::normalize_call(call, error));
        let outcome=self.host.and_then(|host|host.tool_outcome(call,&result));
        let mut reply=match result {Ok(content)=>ToolReply::success(content),Err(error)=>ToolReply::failure(error)};
        reply.outcome=outcome;
        // Spill at the source: only the copy sent to the model is shortened.
        if reply.content.len()>crate::ui_tool_spill::SPILL_BYTES {
            if let Some(excerpt)=self.host.and_then(|host|host.spill_output(call,&reply.content)) {
                reply.content=excerpt;
            }
        }
        Ok(reply)
    }
}

pub(crate) fn complete_timed(
    config: &crate::ui_settings::Provider,
    messages: Vec<Value>,
    cancel: &AtomicBool,
    timeout_s: f64,
) -> io::Result<Value> {
    if !timeout_s.is_finite() {
        return Err(io::Error::other("Invalid model timeout"));
    }
    let model = crate::ui_credentials::model(vec![config.clone()])?
        .with_timeout(Duration::from_secs_f64(timeout_s.clamp(0.1, 120.0)))?;
    model
        .complete(
            ModelRequest {
                messages,
                tools: vec![],
                role: Default::default(),
            },
            &Control {
                cancelled: cancel,
                deadline: None,
            },
        )
        .map(|reply| reply.legacy())
}

pub(crate) fn complete_with(
    config: &crate::ui_settings::Provider,
    messages: Vec<Value>,
    cancel: &AtomicBool,
    tools: Vec<Value>,
) -> io::Result<Value> {
    crate::ui_credentials::model(vec![config.clone()])?
        .complete(
            ModelRequest { messages, tools, role: Default::default() },
            &Control {
                cancelled: cancel,
                deadline: None,
            },
        )
        .map(|reply| reply.legacy())
}

#[cfg(test)]
mod profile_filter_tests {
    use super::*;
    use std::sync::Mutex;
    struct Capture(Mutex<Vec<String>>);
    impl ModelPort for Capture {
        fn complete(&self, request: ModelRequest, _c: &Control<'_>) -> io::Result<kageha_core::contracts::execution::AssistantMessage> {
            *self.0.lock().unwrap() = request.tools.iter().filter_map(|t| t["function"]["name"].as_str().map(str::to_owned)).collect();
            Ok(kageha_core::contracts::execution::AssistantMessage { continuation: None, content: json!("ok"), tool_calls: vec![], truncated: false })
        }
    }
    #[test]
    fn discovery_loads_specialized_schemas_in_both_profiles() {
        let names = ["list_workspace_files", "knowledge_search", "knowledge_list", "news_search", "memory_get", "memory_delete",
            "view_video", "gmail_download_attachment", "gmail_prepare_send", "find_past_files", "host_import_files", "search_past_chats", "shell_job"];
        let mut catalog: Vec<Value> = names.iter().map(|n| json!({"function":{"name":n}})).collect();
        catalog.push(json!({"function":{"name":"discover_capabilities"}}));
        let receipts: Vec<Value> = names.iter().map(|n| json!({"kind":"tool","id":n})).collect();
        let messages = vec![json!({"role":"assistant","tool_calls":[{"id":"discovery","name":"discover_capabilities","arguments":{}}]}),
            json!({"role":"tool","tool_call_id":"discovery","content":json!({"results":receipts}).to_string()})];
        let flag = AtomicBool::new(false);
        let control = Control { cancelled: &flag, deadline: None };
        for profile in [Profile::Lean, Profile::Guided, Profile::Freehand] {
            let capture = Capture(Mutex::default());
            let model = BrowserModel { model: &capture, host: None, profile, context_file: None, context_synced_by_runtime: false };
            model.complete(ModelRequest { messages: vec![], tools: catalog.clone(), role: Default::default() }, &control).unwrap();
            let expected: &[&str] = if profile == Profile::Freehand {
                &["shell_job", "discover_capabilities"]
            } else {
                &["discover_capabilities"]
            };
            assert_eq!(*capture.0.lock().unwrap(), expected);
            model.complete(ModelRequest { messages: messages.clone(), tools: catalog.clone(), role: Default::default() }, &control).unwrap();
            for name in names { assert!(capture.0.lock().unwrap().iter().any(|n| n == name), "{profile:?}: {name}"); }
        }
    }

    #[test]
    fn hosted_meter_uses_budget_and_stays_out_of_editable_context() {
        struct MeterHost;
        impl ToolHost for MeterHost {
            fn specs(&self) -> Vec<Value> { vec![] }
            fn invoke(&self, _: &Value) -> io::Result<String> { unreachable!() }
            fn meter_context(&self) -> Option<String> { Some("browser_control=user handoff=login(waiting) bg_jobs=2 preview=ready".into()) }
            fn request_budget(&self) -> Option<Value> { Some(json!({"used_model_calls":2,"last_call_input_tokens":1234,
                "reported_input_tokens":3000,"cached_tokens":2000,"reported_output_tokens":80,
                "input_usage_calls":2,"output_usage_calls":2,"cache_usage_calls":2,"cost_usd":0.01,"active_duration_ms":90000})) }
        }
        let directory = tempfile::tempdir().unwrap();
        let model = kageha_runtime::test_support::ScriptedModel::new([kageha_runtime::test_support::text_reply("done"), kageha_runtime::test_support::text_reply("recovered")]);
        model.set_context_window(Some(128000));
        let routed = BrowserModel { model: &model, host: Some(&MeterHost), profile: Profile::Lean,
            context_file: Some(Arc::new(crate::ui_context_file::ContextFile::for_workspace(directory.path()))),
            context_synced_by_runtime: false };
        let flag = AtomicBool::new(false);
        let control = Control { cancelled: &flag, deadline: None };
        routed.complete(ModelRequest { messages: vec![json!({"role":"user","content":"hello"}),
            json!({"role":"system","content":"[meter] turn 1 | context 99 tokens | in ? (cached ?) out ? | 0.00 min"})],
            tools: vec![json!({"function":{"name":"shell"}})], role: Default::default() }, &control).unwrap();
        let requests = model.requests();
        let meter = requests[0].messages.last().unwrap()["content"].as_str().unwrap();
        assert!(meter.starts_with("[meter] turn 3 | context 1234 tokens/128000 | in 3000 (cached 2000) out 80 | $0.0100 | 1.50 min"), "{meter}");
        assert!(meter.contains("browser_control=user handoff=login(waiting) bg_jobs=2 preview=ready"));
        assert!(!std::fs::read_to_string(directory.path().join(crate::ui_context_file::RELATIVE_PATH)).unwrap().contains("[meter]"));
        std::fs::write(directory.path().join(crate::ui_context_file::RELATIVE_PATH), "invalid JSON").unwrap();
        routed.complete(ModelRequest { messages: vec![json!({"role":"user","content":"hello"})],
            tools: vec![json!({"function":{"name":"shell"}})], role: Default::default() }, &control).unwrap();
        let requests = model.requests();
        let error = requests[1].messages.last().unwrap()["content"].as_str().unwrap();
        assert!(error.contains("Working context error:") && error.contains("line 1: invalid JSON"), "{error}");
        assert!(!std::fs::read_to_string(directory.path().join(crate::ui_context_file::RELATIVE_PATH)).unwrap().contains("[meter]"));
    }

    #[test]
    fn freehand_profile_enables_editable_context_and_filters_to_six_primitives() {
        let directory = tempfile::tempdir().unwrap();
        let tools: Vec<Value> = [
            "shell", "shell_job", "read_file", "write_file", "edit_file", "browser", "browser_secret",
            "computer", "web_search", "memory_search", "memory_put", "scheduled_jobs",
            "canvas", "ui", "ask_human", "task_plan", "discover_capabilities", "skill_read",
            "integration_read", "mcp_call", "agent_spawn",
        ]
        .iter()
        .map(|name| json!({"type":"function","function":{"name":name,"parameters":{"type":"object"}}}))
        .collect();
        let model = kageha_runtime::test_support::ScriptedModel::new([kageha_runtime::test_support::text_reply("ok")]);
        let routed = BrowserModel {
            model: &model,
            host: None,
            profile: Profile::Freehand,
            context_file: Some(Arc::new(crate::ui_context_file::ContextFile::for_workspace(directory.path()))),
            context_synced_by_runtime: false,
        };
        let flag = AtomicBool::new(false);
        let control = Control { cancelled: &flag, deadline: None };
        routed
            .complete(
                ModelRequest {
                    messages: vec![
                        json!({"role":"user","content":"run kg ops"}),
                        json!({"role":"system","content":"[meter] turn 1 | context 50 tokens"}),
                    ],
                    tools,
                    role: Default::default(),
                },
                &control,
            )
            .unwrap();
        let requests = model.requests();
        assert_eq!(requests[0].tools.len(), 5);
        let meter = requests[0].messages.last().unwrap()["content"].as_str().unwrap();
        assert!(meter.contains("tools=5/21"), "{meter}");
        assert!(meter.contains("context_file=.kageha/context.jsonl"), "{meter}");
        assert!(directory.path().join(crate::ui_context_file::RELATIVE_PATH).exists());
    }

    #[test]
    fn invalid_context_reaches_the_model_without_a_meter() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(crate::ui_context_file::RELATIVE_PATH);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"role":"bad"}"#).unwrap();
        let model = kageha_runtime::test_support::ScriptedModel::new([kageha_runtime::test_support::text_reply("acknowledged")]);
        let routed = BrowserModel { model: &model, host: None, profile: Profile::Lean,
            context_file: Some(Arc::new(crate::ui_context_file::ContextFile::for_workspace(directory.path()))),
            context_synced_by_runtime: false };
        routed.complete(ModelRequest { messages: vec![json!({"role":"user","content":"hello"})], tools: vec![], role: Default::default() },
            &Control { cancelled: &AtomicBool::new(false), deadline: None }).unwrap();
        let requests = model.requests();
        let error = requests[0].messages.last().unwrap()["content"].as_str().unwrap();
        assert!(error.contains("Working context error:") && error.contains("line 1: unsupported role"), "{error}");
        assert!(!requests[0].messages.iter().any(|message| message["content"].as_str().is_some_and(|text| text.starts_with("[meter]"))));
    }

    #[test]
    fn guided_profile_uses_narrower_core_subset_than_lean() {
        let flag = AtomicBool::new(false);
        let control = Control { cancelled: &flag, deadline: None };
        let catalog = ["shell", "browser", "canvas", "agent_spawn", "discover_capabilities", "make_product_cutout_mask"]
            .into_iter()
            .map(|n| json!({"type":"function","function":{"name":n}}))
            .collect::<Vec<_>>();
        let lean_cap = Capture(Mutex::default());
        BrowserModel { model: &lean_cap, host: None, profile: Profile::Lean, context_file: None, context_synced_by_runtime: false }
            .complete(ModelRequest { messages: vec![], tools: catalog.clone(), role: Default::default() }, &control)
            .unwrap();
        let lean_names = lean_cap.0.lock().unwrap().clone();
        assert!(lean_names.contains(&"canvas".to_string()));
        assert!(lean_names.contains(&"agent_spawn".to_string()));
        assert!(!lean_names.contains(&"make_product_cutout_mask".to_string()));

        let guided_cap = Capture(Mutex::default());
        BrowserModel { model: &guided_cap, host: None, profile: Profile::Guided, context_file: None, context_synced_by_runtime: false }
            .complete(ModelRequest { messages: vec![], tools: catalog, role: Default::default() }, &control)
            .unwrap();
        let guided_names = guided_cap.0.lock().unwrap().clone();
        assert!(guided_names.contains(&"shell".to_string()));
        assert!(guided_names.contains(&"browser".to_string()));
        assert!(guided_names.contains(&"canvas".to_string()));
        assert!(guided_names.len() < lean_names.len());
        assert!(guided_names.iter().all(|name| lean_names.contains(name)));
        assert!(!guided_names.contains(&"agent_spawn".to_string()));
    }
}

#[cfg(test)]
mod read_cache_tests {
    use super::*;
    use crate::ui_read_cache::{Lookup, Plan};
    use std::sync::Mutex;
    /// A host whose `web_search` is a cacheable read and whose `write_file` is not.
    struct Host { db: crate::webui::Database, dispatched: Mutex<Vec<Value>> }
    impl ToolHost for Host {
        fn specs(&self)->Vec<Value>{vec![]}
        fn read_cache(&self,call:&ToolCall)->Plan {
            if call.name=="web_search" {Plan::Read(Lookup::new(&self.db,"request","web_search",&call.arguments,""))} else {Plan::Dispatch}
        }
        fn invoke(&self,call:&Value)->io::Result<String>{
            let mut dispatched=self.dispatched.lock().unwrap();dispatched.push(call["arguments"].clone());
            Ok(json!({"results":[call["arguments"]["query"]],"n":dispatched.len()}).to_string())
        }
    }
    #[test]
    fn hits_are_returned_marked_without_dispatch_and_refresh_dispatches_without_the_flag() {
        let dir=tempfile::tempdir().unwrap();
        let connection=rusqlite::Connection::open(dir.path().join("native.sqlite")).unwrap();
        crate::ui_read_cache::initialize(&connection).unwrap();
        let host=Host{db:crate::agent_host::DatabaseState::open(connection).unwrap(),dispatched:Mutex::default()};
        let root=dir.path().to_path_buf();
        let tools=HostedTools{workspace:&root,host:Some(&host),search_routes:None,context_file:None,model_call_limit:None};
        let flag=AtomicBool::new(false);let control=Control{cancelled:&flag,deadline:None};
        let run=|name:&str,arguments:Value|tools.execute(&ToolCall{id:"c".into(),name:name.into(),arguments},&control).unwrap();
        let first=run("web_search",json!({"query":"seequent"}));
        let hit=run("web_search",json!({"query":"seequent"}));
        assert!(!hit.is_error);
        let hit:Value=serde_json::from_str(&hit.content).unwrap();
        assert_eq!((hit["cached"].clone(),hit["n"].clone()),(json!(true),json!(1)),"{hit}");
        assert!(serde_json::from_str::<Value>(&first.content).unwrap()["cached"].is_null());
        assert_eq!(host.dispatched.lock().unwrap().len(),1);
        let refreshed:Value=serde_json::from_str(&run("web_search",json!({"query":"seequent","refresh":true})).content).unwrap();
        assert_eq!((refreshed["cached"].clone(),refreshed["n"].clone()),(Value::Null,json!(2)));
        assert_eq!(host.dispatched.lock().unwrap()[1],json!({"query":"seequent"}),"refresh is not sent to the tool");
        // The refreshed result replaced the entry.
        assert_eq!(serde_json::from_str::<Value>(&run("web_search",json!({"query":"seequent"})).content).unwrap()["n"],2);
        // Calls the host does not plan as reads are always dispatched.
        run("write_file",json!({"path":"a"}));run("write_file",json!({"path":"a"}));
        assert_eq!(host.dispatched.lock().unwrap().len(),4);
    }
}

#[cfg(test)]
mod spill_tests {
    use super::*;
    use std::sync::Mutex;
    /// Records what evidence and outcome classification saw, and spills like the WebUI host.
    struct Host { workspace: kageha_workspace::task::TaskWorkspace, output: String, evidence: Mutex<Vec<String>>, outcomes: Mutex<Vec<String>> }
    impl ToolHost for Host {
        fn specs(&self)->Vec<Value>{vec![]}
        fn invoke(&self,_call:&Value)->io::Result<String>{self.evidence.lock().unwrap().push(self.output.clone());Ok(self.output.clone())}
        fn tool_outcome(&self,_call:&ToolCall,result:&io::Result<String>)->Option<kageha_core::contracts::execution::ToolOutcome>{
            self.outcomes.lock().unwrap().push(result.as_ref().unwrap().clone());None
        }
        fn spill_output(&self,call:&ToolCall,content:&str)->Option<String>{crate::ui_tool_spill::spill(&self.workspace,&call.id,content).unwrap()}
    }
    fn run(output: String) -> (tempfile::TempDir, Host, ToolReply) {
        let dir = tempfile::tempdir().unwrap();
        let workspace = kageha_workspace::task::TaskWorkspace::open(&dir.path().join("chat")).unwrap();
        let host = Host { workspace, output, evidence: Mutex::default(), outcomes: Mutex::default() };
        let root = dir.path().to_path_buf();
        let reply = HostedTools { workspace: &root, host: Some(&host), search_routes: None, context_file: None, model_call_limit: None }
            .execute(&ToolCall { id: "call-9".into(), name: "remote_exec".into(), arguments: json!({}) },
                &Control { cancelled: &AtomicBool::new(false), deadline: None })
            .unwrap();
        (dir, host, reply)
    }
    #[test]
    fn large_results_reach_the_model_as_an_excerpt_and_evidence_sees_them_in_full() {
        let full = json!({"ok":true,"exit_code":0,"stdout":"out\n".repeat(20_000)}).to_string();
        let (_dir, host, reply) = run(full.clone());
        assert!(reply.content.len() <= crate::ui_tool_spill::SPILL_BYTES);
        let excerpt: Value = serde_json::from_str(&reply.content).unwrap();
        assert_eq!(excerpt["spilled_path"], ".kageha/tool-output/call-9.txt");
        assert_eq!(excerpt["original_bytes"], full.len());
        assert_eq!(std::fs::read_to_string(host.workspace.root().join(".kageha/tool-output/call-9.txt")).unwrap(), full);
        assert_eq!(*host.evidence.lock().unwrap(), [full.clone()]);
        assert_eq!(*host.outcomes.lock().unwrap(), [full]);
    }
    #[test]
    fn results_within_the_bound_reach_the_model_unchanged() {
        let full = "y".repeat(crate::ui_tool_spill::SPILL_BYTES);
        let (_dir, host, reply) = run(full.clone());
        assert_eq!(reply.content, full);
        assert!(std::fs::read_dir(host.workspace.root().join(".kageha/tool-output")).unwrap().next().is_none());
    }
}

#[cfg(test)]
mod tool_error_tests {
    //! Tool failures pass through once, with their concrete structured errors.
    use super::*;
    use std::sync::Mutex;
    struct Host { results: Mutex<Vec<io::Result<String>>>, calls: Mutex<usize> }
    impl ToolHost for Host {
        fn specs(&self)->Vec<Value>{vec![]}
        fn invoke(&self,_call:&Value)->io::Result<String>{
            *self.calls.lock().unwrap()+=1;
            self.results.lock().unwrap().remove(0)
        }
    }
    fn host(results: Vec<io::Result<String>>) -> Host {
        Host { results: Mutex::new(results), calls: Mutex::default() }
    }
    fn execute(host: &Host, name: &str, cancel: &AtomicBool) -> io::Result<ToolReply> {
        let root = std::env::temp_dir();
        HostedTools { workspace: &root, host: Some(host), search_routes: None, context_file: None, model_call_limit: None }
            .execute(&ToolCall { id: "c1".into(), name: name.into(), arguments: json!({}) }, &Control { cancelled: cancel, deadline: None })
    }
    fn envelope(reply: &ToolReply) -> Value {
        assert!(reply.is_error);
        serde_json::from_str(reply.content.strip_prefix("Tool failed: ").expect("failure prefix")).unwrap()
    }
    fn err(text: &str) -> io::Result<String> { Err(io::Error::other(text.to_owned())) }

    #[test]
    fn plain_string_failures_reach_the_model_as_the_envelope_with_an_excerpt() {
        let host = host(vec![err("Unsupported thing\nstderr: boom")]);
        let value = envelope(&execute(&host, "act_send", &AtomicBool::new(false)).unwrap());
        assert_eq!((value["error_code"].as_str(), value["retryable"].as_bool()), (Some("tool_failed"), Some(false)));
        assert_eq!(value["summary"], "act_send failed: Unsupported thing");
        assert_eq!(value["excerpt"], "Unsupported thing\nstderr: boom");
    }

    #[test]
    fn prune_old_inline_images_keeps_only_recent_screenshots() {
        let img = |n: usize| json!({"role":"user","content":[
            {"type":"text","text":format!("shot-{n}.jpg")},
            {"type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,AAA{n}")}}
        ]});
        let mut msgs = vec![img(1), img(2), img(3), img(4), img(5)];
        assert_eq!(prune_old_inline_images(&mut msgs, 3), 2);
        assert_eq!(msgs[0]["content"][1]["type"], "text");
        assert_eq!(msgs[1]["content"][1]["type"], "text");
        assert_eq!(msgs[2]["content"][1]["type"], "image_url");
        assert_eq!(msgs[4]["content"][1]["type"], "image_url");
    }

    #[test]
    fn prune_old_inline_images_batched_preserves_prefix_until_watermark() {
        let img = |n: usize| json!({"role":"user","content":[
            {"type":"text","text":format!("shot-{n}.jpg")},
            {"type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,AAA{n}")}}
        ]});
        let mut msgs: Vec<Value> = (1..=8).map(img).collect();
        assert_eq!(prune_old_inline_images_over(&mut msgs, 8, 3), 0);
        msgs.push(img(9));
        assert_eq!(prune_old_inline_images_over(&mut msgs, 8, 3), 6);
        assert_eq!(msgs[5]["content"][1]["type"], "text");
        assert_eq!(msgs[6]["content"][1]["type"], "image_url");
    }

    #[test]
    fn structured_failures_are_not_wrapped_twice() {
        let body = json!({"error_code":"edit_not_found","retryable":false,"summary":"Read the file again."}).to_string();
        let host = host(vec![Err(io::Error::other(body.clone()))]);
        let reply = execute(&host, "act_edit", &AtomicBool::new(false)).unwrap();
        let mut value = envelope(&reply);
        assert_eq!(value["tool_call_id"], "c1");
        value.as_object_mut().unwrap().remove("tool_call_id");
        assert_eq!(value, serde_json::from_str::<Value>(&body).unwrap());
    }

    #[test]
    fn host_returns_read_and_action_failures_without_automatic_replay() {
        for name in ["read_source", "act_submit"] {
            let host = host(vec![err("Provider returned HTTP 503"), Ok("second dispatch".into())]);
            let value = envelope(&execute(&host, name, &AtomicBool::new(false)).unwrap());
            assert_eq!(value["excerpt"], "Provider returned HTTP 503");
            assert_eq!(*host.calls.lock().unwrap(), 1);
        }
    }
}
