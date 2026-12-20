//! Direct typed execution loop over framework-independent model and tool ports.
use crate::{
    lifecycle::worker_slots::before_dispatch,
    recovery::RecoveryState,
    turn::{self, Start, Turn},
};
pub use kageha_core::contracts::execution::*;
use serde_json::{json, Value};
use std::{
    io,
    time::{Duration, Instant},
};

const INVALID_ARGUMENTS_CHARS: usize = 2_000;
const MAX_TOOL_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const BUDGET_STOP: &str = "I reached this request's step limit before finishing. My progress is saved; say \"continue\" to pick up where I stopped.";

fn model_timing_frame(step: u64, elapsed: Duration, success: bool) -> Value {
    json!({"kind":"model_timing","step":step,"elapsed_ms":elapsed.as_secs_f64()*1000.0,"success":success})
}

/// Ephemeral accounting shared by local and bridged model requests. Missing provider
/// reports remain unknown; the context estimate is used until an input report exists.
pub fn meter_line(
    turn: u64,
    estimate: u64,
    window: Option<u64>,
    minutes: f64,
    budget: &Value,
) -> String {
    let context = budget["last_call_input_tokens"]
        .as_u64()
        .unwrap_or(estimate);
    let window = window
        .filter(|w| *w > 0)
        .map(|w| format!("/{w}"))
        .unwrap_or_default();
    let usage = |field: &str, reports: &str| {
        if budget[reports].as_u64().unwrap_or(0) == 0
            && budget["used_model_calls"].as_u64().unwrap_or(1) > 0
        {
            "?".to_owned()
        } else {
            budget[field].as_u64().unwrap_or(0).to_string()
        }
    };
    let mut line = format!("[meter] turn {turn} | context {context} tokens{window}");
    if budget["input_usage_calls"].as_u64().unwrap_or(0)
        + budget["output_usage_calls"].as_u64().unwrap_or(0)
        > 0
    {
        line.push_str(&format!(
            " | in {} (cached {}) out {}",
            usage("reported_input_tokens", "input_usage_calls"),
            usage("cached_tokens", "cache_usage_calls"),
            usage("reported_output_tokens", "output_usage_calls")
        ));
    }
    if let Some(cost) = budget["cost_usd"]
        .as_f64()
        .filter(|cost| cost.is_finite() && *cost >= 0.0)
    {
        line.push_str(&format!(" | ${cost:.4}"));
    }
    line.push_str(&format!(" | {minutes:.2} min"));
    for (max, remaining, label) in [
        (
            "max_model_calls",
            "remaining_model_calls",
            "calls_remaining",
        ),
        (
            "max_duration_ms",
            "remaining_duration_ms",
            "duration_remaining_ms",
        ),
    ] {
        if let (Some(max), Some(left)) = (
            budget[max].as_u64().filter(|m| *m > 0),
            budget[remaining].as_u64(),
        ) {
            if left <= max / 5 {
                line.push_str(&format!(" | {label}={left}"));
            }
        }
    }
    line
}

/// Shared autonomous/guided execution loop. Only configured stop hooks can reject a final
/// answer; tool failures remain results for the model to handle.
pub fn execute_turn(
    mut start: Start,
    model: &dyn ModelPort,
    tools: &dyn ToolPort,
    control: &Control<'_>,
    mut observe: impl FnMut(&Value) -> io::Result<()>,
) -> io::Result<String> {
    if start.version != 1
        || !(1..=PersistencePolicy::MAX_MODEL_CALLS).contains(&start.max_model_calls)
    {
        return Err(io::Error::other(
            "Invalid turn configuration: model call limit must be 1 to 100000",
        ));
    }
    before_dispatch(control)?;
    let policy = tools.persistence_policy()?.filter(|policy| policy.enabled);
    if let Some(policy) = &policy {
        policy.validate()?;
        start.max_model_calls = policy.max_model_calls;
    }
    let turn_started = Instant::now();
    // A durable request budget owns its active clock (including input waits).
    // Standalone callers without that scope use the policy as a hard deadline.
    let deadline = policy
        .as_ref()
        .filter(|_| kageha_core::contracts::request_budget::current().is_none())
        .map(|policy| turn_started + Duration::from_secs(policy.max_duration_seconds));
    let control = &Control {
        cancelled: control.cancelled,
        deadline: match (control.deadline, deadline) {
            (Some(left), Some(right)) => Some(left.min(right)),
            (left, right) => left.or(right),
        },
    };
    let mut turn_tools = tools.discover()?;
    turn_tools.sort_by(|left, right| tool_name(left).cmp(tool_name(right)));
    let mut recovery = RecoveryState::load(tools.recovery_checkpoint()?)?;
    let mut last_saved_recovery = Some(serde_json::to_value(&recovery)?);
    for message in &mut start.messages {
        if let Some(row) = message.as_object_mut() {
            row.remove("recovered_input_tool");
            row.remove("recovered_question_only");
        }
    }
    let model_limit = start.max_model_calls;
    let mut turn = Turn::new(start.messages, recovery.compacted.clone());
    let context_window = model
        .context_window()
        .filter(|tokens| *tokens > 0)
        .unwrap_or(DEFAULT_CONTEXT_WINDOW);
    let compact_window = tools.auto_compact().then_some(context_window);
    let tool_tokens = turn::estimate_tokens(&turn_tools);
    let mut hook_rejections = 0u32;
    let mut last_good_messages = turn.messages.clone();
    let mut trunc_retries = 0u8;
    let mut truncated_prefix = String::new();
    let mut empty_retries = 0u8;

    // The only JSON projections below are observer events and model transcript
    // messages. Model replies and tool batches remain typed throughout execution.
    let outcome = (|| -> io::Result<(String, &str)> {
        for step in 1..=model_limit {
            before_dispatch(control)?;
            let context_edit_error = tools.sync_context(&mut turn.messages);
            if let Some(summary) = turn.prepare_step(compact_window, tool_tokens) {
                observe(&json!({"kind":"compaction","step":step,"summary":summary}))?;
                recovery.compacted = turn.compacted.clone();
                let encoded = serde_json::to_value(&recovery)?;
                if last_saved_recovery.as_ref() != Some(&encoded) {
                    tools.save_recovery(&encoded)?;
                    last_saved_recovery = Some(encoded);
                }
                report_compaction(tools, summary, control, &mut observe)?;
            }
            observe(&json!({"kind":"model","step":step,"messages":turn.messages}))?;
            control.check()?;
            let steering = tools.checkpoint()?;
            if !steering.is_empty() {
                turn.append_steering(steering);
                last_good_messages = turn.messages.clone();
                truncated_prefix.clear();
                continue;
            }
            let reply = complete_with_recovery(
                step,
                model_limit,
                context_window,
                tool_tokens,
                turn_started,
                &turn_tools,
                &mut turn,
                &mut last_good_messages,
                &mut recovery,
                context_edit_error.as_deref(),
                model,
                tools,
                control,
                &mut observe,
            )?;
            control.check()?;
            // Steering arriving during a model request wins before any dispatch.
            let steering = tools.checkpoint()?;
            if !steering.is_empty() {
                turn.append_steering(steering);
                last_good_messages = turn.messages.clone();
                truncated_prefix.clear();
                continue;
            }
            reply.validate_envelope()?;
            let message = context_message(&reply);
            if reply.tool_calls.is_empty() {
                let text = match reply.content.as_str().filter(|t| !t.trim().is_empty()) {
                    Some(t) => {
                        empty_retries = 0;
                        t
                    }
                    None if !truncated_prefix.is_empty() => {
                        empty_retries = 0;
                        ""
                    }
                    None if empty_retries < 3 && step < model_limit => {
                        if empty_retries == 0 {
                            turn.messages.push(json!({"role":"user","content":"[harness] Your previous reply was empty. Provide your final answer or call a tool to continue."}));
                            last_good_messages = turn.messages.clone();
                        }
                        empty_retries += 1;
                        continue;
                    }
                    None => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Model returned no visible text or tool calls",
                        ));
                    }
                };
                if reply.truncated {
                    if trunc_retries < 3 && step < model_limit {
                        trunc_retries += 1;
                        if !text.is_empty() {
                            truncated_prefix.push_str(text);
                            turn.messages.push(json!({"role":"assistant","content":text}));
                        }
                        turn.messages.push(json!({"role":"user","content":"[truncated: max_tokens] Continue exactly from where you left off without repeating earlier text."}));
                        last_good_messages = turn.messages.clone();
                        observe(&json!({"kind":"continuation","step":step,"reason":"max_tokens"}))?;
                        continue;
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Model response remained truncated after continuation retries",
                    ));
                }
                let had_truncated_prefix = !truncated_prefix.is_empty();
                let candidate = if !had_truncated_prefix {
                    text.to_owned()
                } else {
                    format!("{}{text}", std::mem::take(&mut truncated_prefix))
                };
                before_dispatch(control)?;
                let check = tools.completion_check(&candidate, control)?;
                control.check()?;
                if check.stop_hook_blocked {
                    hook_rejections = hook_rejections.saturating_add(1);
                    observe(
                        &json!({"kind":"completion_check","status":check.status,"unmet":[],"blocked":[],
                        "blocked_outcomes":[],"fingerprint":"","stop_reason":if step == model_limit {Some("budget")} else {None},
                        "rejections":hook_rejections,"required":0,"evidence":[],"instruction":check.instruction}),
                    )?;
                    observe(
                        &json!({"kind":"gate","status":check.status,"rejections":hook_rejections}),
                    )?;
                    if step == model_limit {
                        let text = hook_blocked_message(&check);
                        observe(
                            &json!({"kind":"completed","step":step,"message":{"role":"assistant","content":text,"tool_calls":[]}}),
                        )?;
                        return Ok((text, "budget_limited"));
                    }
                    truncated_prefix.clear();
                    turn.append_stop_feedback(step, &candidate, &check);
                    continue;
                }
                // Re-check steering before finishing only when another model step remains.
                if step < model_limit {
                    let final_steering = tools.checkpoint()?;
                    if !final_steering.is_empty() {
                        turn.messages.push(json!({"role":"assistant","content":candidate}));
                        turn.append_steering(final_steering);
                        last_good_messages = turn.messages.clone();
                        truncated_prefix.clear();
                        continue;
                    }
                }
                let completed_msg = if !had_truncated_prefix {
                    message
                } else {
                    json!({"role":"assistant","content":candidate,"tool_calls":[]})
                };
                observe(&json!({"kind":"gate","status":"ready","rejections":hook_rejections}))?;
                observe(&json!({"kind":"completed","step":step,"message":completed_msg}))?;
                return Ok((candidate, "not_required"));
            }
            trunc_retries = 0;
            truncated_prefix.clear();
            empty_retries = 0;
            if let Some(text) = reply
                .content
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                let text: String = text.chars().take(2_000).collect();
                observe(&json!({"kind":"assistant_progress","step":step,"text":text}))?;
            }
            if step == model_limit {
                observe(&json!({"kind":"budget_exhausted","message":message}))?;
                return Ok((BUDGET_STOP.into(), "budget_limited"));
            }
            turn.reserve_calls(&reply.tool_calls)?;
            let mut calls = reply.tool_calls;
            for call in &mut calls {
                if let Some(args) = call.arguments.as_object_mut() {
                    args.remove("_runtime_revision");
                    args.remove("_runtime_context");
                }
            }
            let mut replies = vec![None; calls.len()];
            let mut admitted = Vec::new();
            let mut indices = Vec::new();
            for (index, call) in calls.iter().enumerate() {
                if let Some(problem) = malformed(call, &turn_tools, tools) {
                    replies[index] = Some(invalid_tool_call(call, &problem));
                } else {
                    admitted.push(call.clone());
                    indices.push(index);
                }
            }
            // A wholly malformed batch is paired in context without a dispatch
            // event. Valid siblings in a mixed batch still run immediately.
            if !admitted.is_empty() {
                before_dispatch(control)?;
                observe(&json!({"kind":"tools","calls":message["tool_calls"]}))?;
                before_dispatch(control)?;
                observe(&json!({"kind":"tools_dispatched","calls":admitted}))?;
                before_dispatch(control)?;
                let executed = tools.execute_batch(&admitted, control)?;
                if executed.len() != admitted.len() {
                    return Err(io::Error::other("Tool batch result count mismatch"));
                }
                for (&index, reply) in indices.iter().zip(executed) {
                    replies[index] = Some(reply);
                }
            }
            let mut results = Vec::with_capacity(calls.len());
            for (call, reply) in calls.iter().zip(replies) {
                control.check()?;
                let mut reply = reply.ok_or_else(|| io::Error::other("Missing tool result"))?;
                if let Some(error) = reply.terminal_error() {
                    return Err(error);
                }
                if reply.content.len() > MAX_TOOL_OUTPUT_BYTES {
                    reply = ToolReply::failure(
                        json!({"error_code":"tool_output_too_large","retryable":false,
                        "summary":"The result exceeded the transport allowance. Request a smaller portion or an artifact reference."}),
                    );
                }
                results.push(json!({"role":"tool","tool_call_id":call.id,"content":reply.content,"is_error":reply.is_error,"outcome":reply.outcome}));
            }
            let encoded_recovery = serde_json::to_value(&recovery)?;
            if last_saved_recovery.as_ref() != Some(&encoded_recovery) {
                tools.save_recovery(&encoded_recovery)?;
                last_saved_recovery = Some(encoded_recovery);
            }
            let after: Vec<Value> = if admitted.is_empty() {
                Vec::new()
            } else {
                tools
                    .take_attachments()?
                    .into_iter()
                    .filter(|message| message["role"] == "user")
                    .collect()
            };
            if !admitted.is_empty() {
                let mut frame =
                    json!({"kind":"tool_results","results":results,"assistant":message});
                if !after.is_empty() {
                    frame["after"] = json!(after);
                }
                observe(&frame)?;
            }
            turn.messages.push(message);
            turn.messages.extend(results);
            turn.messages.extend(after);
        }
        observe(&json!({"kind":"budget_exhausted","message":null}))?;
        Ok((BUDGET_STOP.into(), "budget_limited"))
    })();
    let (answer, status) = match outcome {
        Err(error) if kageha_core::contracts::request_budget::is_exceeded(&error) => {
            observe(&json!({"kind":"budget_exhausted","reason":error.to_string()}))?;
            (format!("{}. Review the saved progress before continuing.", error.to_string().trim_end_matches('.')), "budget_limited")
        }
        result => result?,
    };
    observe(&json!({"kind":"task_completion","status":status,"evidence_count":0,"extensions":0}))?;
    let encoded_recovery = serde_json::to_value(&recovery)?;
    if last_saved_recovery.as_ref() != Some(&encoded_recovery) {
        tools.save_recovery(&encoded_recovery)?;
    }
    Ok(answer)
}

#[allow(clippy::too_many_arguments)]
fn complete_with_recovery(
    step: u32,
    model_limit: u32,
    context_window: u64,
    tool_tokens: u64,
    turn_started: Instant,
    turn_tools: &[Value],
    turn: &mut Turn,
    last_good: &mut Vec<Value>,
    recovery: &mut RecoveryState,
    context_edit_error: Option<&str>,
    model: &dyn ModelPort,
    tools: &dyn ToolPort,
    control: &Control<'_>,
    observe: &mut dyn FnMut(&Value) -> io::Result<()>,
) -> io::Result<AssistantMessage> {
    let (mut reverted, mut stripped_imgs, mut stripped_cont) = (false, false, false);
    let mut overflow_trims = 0u8;
    for _ in 0..5 {
        let mut messages = turn.messages.clone();
        if let Some(error) = context_edit_error {
            messages.push(json!({"role":"system","content":format!("Working context error: {error}")}));
        }
        if !turn_tools.is_empty() {
            if let Some(extra) = tools.meter_context() {
                let estimate = tool_tokens + turn::estimate_tokens(&messages);
                let mut meter = meter_line(
                    u64::from(step),
                    estimate,
                    Some(context_window),
                    turn_started.elapsed().as_secs_f64() / 60.0,
                    &json!({"max_model_calls":model_limit,"remaining_model_calls":model_limit - step + 1}),
                );
                if !extra.trim().is_empty() {
                    meter.push(' ');
                    meter.push_str(extra.trim());
                }
                messages.push(json!({"role":"system","content":meter}));
            }
        }
        before_dispatch(control)?;
        if !model.accounts_invocations() {
            kageha_core::contracts::request_budget::charge()?;
        }
        let timing = std::env::var_os("KAGEHA_BENCHMARK_TIMING").is_some().then(Instant::now);
        let result = model.complete(
            ModelRequest { messages, tools: turn_tools.to_vec(), role: Role::Executor },
            control,
        );
        if let Some(started) = timing {
            let _ = observe(&model_timing_frame(u64::from(step), started.elapsed(), result.is_ok()));
        }
        match result {
            Ok(reply) => {
                *last_good = turn.messages.clone();
                return Ok(reply);
            }
            Err(err) => {
                if let Some(mf) = model_failure(&err) {
                    if !stripped_cont && mf.is_reasoning_error() && turn.strip_continuations() > 0 {
                        stripped_cont = true;
                        let _ = observe(&json!({"kind":"recovery","step":step,"status":"strip_continuations"}));
                        continue;
                    }
                    if !stripped_imgs && mf.is_image_error() && turn.strip_images() > 0 {
                        stripped_imgs = true;
                        let _ = observe(&json!({"kind":"recovery","step":step,"status":"strip_images"}));
                        continue;
                    }
                    if !reverted && mf.is_transcript_rejection() {
                        if let Some(restored) = tools.rollback_context() {
                            reverted = true;
                            turn.messages = restored;
                            let snippet = bounded_text(&mf.message, 600);
                            turn.messages.push(json!({
                                "role": "user",
                                "content": format!("[harness] Provider rejected edited context ({snippet}); restored last accepted context.")
                            }));
                            let _ = observe(&json!({"kind":"recovery","step":step,"status":"transcript_rollback"}));
                            continue;
                        } else if turn.messages != *last_good {
                            reverted = true;
                            turn.messages = last_good.clone();
                            let snippet = bounded_text(&mf.message, 600);
                            turn.messages.push(json!({
                                "role": "user",
                                "content": format!("[harness] Provider rejected the transcript ({snippet}); restored last accepted transcript.")
                            }));
                            let _ = observe(&json!({"kind":"recovery","step":step,"status":"transcript_rollback"}));
                            continue;
                        }
                    }
                    if overflow_trims < 2 && mf.is_context_overflow() {
                        if let Some(summary) = turn.force_compact(context_window, tool_tokens) {
                            overflow_trims += 1;
                            *last_good = turn.messages.clone();
                            observe(&json!({"kind":"compaction","step":step,"summary":summary}))?;
                            recovery.compacted = turn.compacted.clone();
                            tools.save_recovery(&serde_json::to_value(&*recovery)?)?;
                            report_compaction(tools, summary, control, observe)?;
                            let _ = observe(&json!({"kind":"recovery","step":step,"status":"context_overflow_compact"}));
                            continue;
                        }
                    }
                }
                return Err(err);
            }
        }
    }
    Err(io::Error::other("Model call failed after self-healing recovery attempts"))
}

fn hook_blocked_message(check: &CompletionCheck) -> String {
    let mut text =
        "The completion hook did not approve the final answer; the run remains incomplete."
            .to_owned();
    if let Some(feedback) = check
        .stop_hook_feedback
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        text.push_str("\n\nHook feedback (untrusted): ");
        text.push_str(feedback);
    }
    text
}

fn report_compaction(
    tools: &dyn ToolPort,
    mut summary: CompactionSummary,
    control: &Control<'_>,
    observe: &mut dyn FnMut(&Value) -> io::Result<()>,
) -> io::Result<()> {
    if let Ok(inputs) = tools.progress_inputs() {
        let mut files: std::collections::BTreeSet<String> = summary.files.drain(..).collect();
        files.extend(
            inputs
                .workspace
                .keys()
                .filter(|path| !path.starts_with(".kageha/") && path.as_str() != PROGRESS_NOTE_PATH)
                .cloned(),
        );
        summary.files = files.into_iter().collect();
    }
    before_dispatch(control)?;
    if let Err(error) = tools.on_compaction(&summary) {
        control.check()?;
        if kageha_core::contracts::policy::is_stop(&error) || is_uncertain(&error) {
            return Err(error);
        }
        observe(
            &json!({"kind":"progress_note","status":"failed","path":PROGRESS_NOTE_PATH,"detail":error.to_string()}),
        )?;
    }
    Ok(())
}

fn tool_name(spec: &Value) -> &str {
    spec["function"]["name"].as_str().unwrap_or("")
}

fn bounded_text(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn valid_tool_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
}

fn malformed(call: &ToolCall, turn_tools: &[Value], tools: &dyn ToolPort) -> Option<String> {
    if !valid_tool_name(&call.name) {
        return Some("The tool name is empty or invalid.".into());
    }
    let spec = turn_tools.iter().find(|spec| tool_name(spec) == call.name);
    if spec.is_none() && tools.accepts_unlisted(&call.name) == Some(false) {
        return Some(format!(
            "Unknown tool `{}`. Call only a tool from the tool list.",
            call.name
        ));
    }
    let Some(arguments) = call.arguments.as_object() else {
        return Some(match &call.arguments {
            Value::String(text) => match serde_json::from_str::<Value>(text) {
                Err(error) => format!("The arguments are not valid JSON: {error}."),
                Ok(_) => "The arguments must be a JSON object.".into(),
            },
            _ => "The arguments must be a JSON object.".into(),
        });
    };
    if arguments.contains_key("invalid_arguments") && arguments.len() == 1 {
        return Some("The arguments must be a valid JSON object.".into());
    }
    let missing: Vec<&str> = spec
        .and_then(|spec| spec["function"]["parameters"]["required"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|field| !arguments.contains_key(*field))
        .collect();
    if !missing.is_empty() {
        return Some(format!(
            "Missing required argument{} {}.",
            if missing.len() == 1 { "" } else { "s" },
            missing
                .iter()
                .map(|field| format!("`{field}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    None
}

fn invalid_tool_call(call: &ToolCall, problem: &str) -> ToolReply {
    let tool = bounded_text(&call.name, 256);
    ToolReply {
        content: format!(
            "Tool failed: {}",
            json!({"error_code":"invalid_tool_call","tool":tool,"retryable":true,"summary":format!("{problem} Fix the arguments and try again.")})
        ),
        is_error: true,
        outcome: Some(ToolOutcome {
            kind: ToolOutcomeKind::Recoverable,
            code: "invalid_tool_call".into(),
            resource: tool,
            revision: String::new(),
            recovery: Some(RecoveryAction::ChangeStrategy),
            evidence: vec![],
        }),
    }
}

fn context_message(reply: &AssistantMessage) -> Value {
    let mut message =
        json!({"role":"assistant","content":reply.content,"tool_calls":reply.tool_calls});
    if let Some(state) = &reply.continuation {
        message["continuation"] = json!(state);
    }
    for call in message["tool_calls"].as_array_mut().into_iter().flatten() {
        if !call["arguments"].is_object() {
            let text = match &call["arguments"] {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            call["arguments"] =
                json!({"invalid_arguments": bounded_text(&text, INVALID_ARGUMENTS_CHARS)});
        }
        if !call["name"].as_str().is_some_and(valid_tool_name) {
            call["name"] = json!("invalid_tool_name");
        }
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn meter_uses_reported_context_and_only_exposes_low_remaining_budgets() {
        let mut budget = json!({"used_model_calls":4,"reported_input_tokens":12000,"reported_output_tokens":300,
            "cached_tokens":8000,"input_usage_calls":4,"output_usage_calls":4,"cache_usage_calls":4,
            "last_call_input_tokens":3210,"cost_usd":0.1234,
            "max_model_calls":100,"remaining_model_calls":21,"max_duration_ms":1000,"remaining_duration_ms":201});
        let line = meter_line(5, 99, Some(128000), 1.5, &budget);
        assert_eq!(line, "[meter] turn 5 | context 3210 tokens/128000 | in 12000 (cached 8000) out 300 | $0.1234 | 1.50 min");
        budget["remaining_model_calls"] = json!(20);
        budget["remaining_duration_ms"] = json!(200);
        let line = meter_line(5, 99, None, 1.5, &budget);
        assert!(line.ends_with(" | calls_remaining=20 | duration_remaining_ms=200"));
        let fallback = meter_line(1, 99, None, 0.0, &Value::Null);
        assert_eq!(fallback, "[meter] turn 1 | context 99 tokens | 0.00 min");
    }

    #[test]
    fn valid_sibling_tools_execute_even_when_another_call_is_malformed() {
        let model = ScriptedModel::new([
            tool_calls_reply([
                tool_call("good", "read", json!({"path": "ok.txt"})),
                tool_call("bad", "read", json!({})),
            ]),
            text_reply("Recovered cleanly."),
        ]);
        let tools = FakeTools::new().with_tool("read", ToolReply::success("file contents".into()));
        tools.set_specs(vec![json!({"type":"function","function":{"name":"read","parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}})]);
        let cancel = AtomicBool::new(false);
        let control = Control {
            cancelled: &cancel,
            deadline: None,
        };
        let start = Start {
            version: 1,
            max_model_calls: 4,
            messages: vec![json!({"role":"user","content":"read ok.txt"})],
        };
        let answer = execute_turn(start, &model, &tools, &control, |_| Ok(())).unwrap();
        assert_eq!(answer, "Recovered cleanly.");
        // The valid sibling ran immediately instead of being discarded!
        assert_eq!(tools.dispatch_count("read"), 1);
        let second_req = &model.requests()[1];
        let tool_msgs: Vec<_> = second_req
            .messages
            .iter()
            .filter(|m| m["role"] == "tool")
            .collect();
        assert_eq!(tool_msgs.len(), 2);
        assert_eq!(tool_msgs[0]["tool_call_id"], "good");
        assert_eq!(tool_msgs[0]["is_error"], false);
        assert_eq!(tool_msgs[1]["tool_call_id"], "bad");
        assert_eq!(tool_msgs[1]["is_error"], true);
        assert!(tool_msgs[1]["content"]
            .as_str()
            .unwrap()
            .contains("invalid_tool_call"));
    }

    #[test]
    fn all_tools_remain_available_on_penultimate_step() {
        let model = ScriptedModel::new([
            tool_calls_reply([tool_call("c1", "shell", json!({"command": "echo hi"}))]),
            tool_calls_reply([tool_call("c2", "shell", json!({"command": "echo two"}))]),
            text_reply("All done."),
        ]);
        let tools = FakeTools::new().with_tool("shell", ToolReply::success("ok".into()));
        tools.set_specs(vec![json!({"type":"function","function":{"name":"shell","parameters":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}}})]);
        let cancel = AtomicBool::new(false);
        let control = Control {
            cancelled: &cancel,
            deadline: None,
        };
        let start = Start {
            version: 1,
            max_model_calls: 3,
            messages: vec![json!({"role":"user","content":"run two commands"})],
        };
        let answer = execute_turn(start, &model, &tools, &control, |_| Ok(())).unwrap();
        assert_eq!(answer, "All done.");
        // Step 2 (penultimate) was NOT blocked by legacy CONCLUDE_TOOLS!
        assert_eq!(tools.dispatch_count("shell"), 2);
    }

    #[test]
    fn repairs_orphaned_tool_calls_on_turn_start() {
        let model = ScriptedModel::new([text_reply("Resumed cleanly.")]);
        let tools = FakeTools::new();
        let cancel = AtomicBool::new(false);
        let control = Control { cancelled: &cancel, deadline: None };
        let start = Start {
            version: 1,
            max_model_calls: 3,
            messages: vec![
                json!({"role":"user","content":"start"}),
                json!({"role":"assistant","content":null,"tool_calls":[{"id":"orphan_1","name":"shell","arguments":{"command":"sleep 5"}}]}),
                json!({"role":"user","content":"continue"}),
            ],
        };
        let answer = execute_turn(start, &model, &tools, &control, |_| Ok(())).unwrap();
        assert_eq!(answer, "Resumed cleanly.");
        let req = &model.requests()[0];
        assert!(req.messages.iter().any(|m| m["role"] == "tool" && m["tool_call_id"] == "orphan_1"));
    }

    #[test]
    fn continues_truncated_text_replies_automatically() {
        let mut partial = text_reply("Part 1 ");
        partial.truncated = true;
        let model = ScriptedModel::new([partial, text_reply("Part 2 complete.")]);
        let tools = FakeTools::new();
        let cancel = AtomicBool::new(false);
        let control = Control { cancelled: &cancel, deadline: None };
        let start = Start {
            version: 1,
            max_model_calls: 4,
            messages: vec![json!({"role":"user","content":"write long text"})],
        };
        let answer = execute_turn(start, &model, &tools, &control, |_| Ok(())).unwrap();
        assert_eq!(answer, "Part 1 Part 2 complete.");
        assert_eq!(model.requests().len(), 2);
        assert!(model.requests()[1]
            .messages
            .iter()
            .any(|m| m["content"].as_str().is_some_and(|s| s.contains("[truncated: max_tokens]"))));
    }

    #[test]
    fn recovers_from_image_and_context_overflow_failures_in_loop() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct FlakyModel { calls: AtomicUsize }
        impl ModelPort for FlakyModel {
            fn complete(&self, req: ModelRequest, _: &Control<'_>) -> io::Result<AssistantMessage> {
                match self.calls.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        let mut f = ModelFailure::new(ModelFailureKind::InvalidResponse, "HTTP 400");
                        f.http_status = Some(400);
                        f.recovery_hint = Some(RecoveryHint::ImageRejected);
                        Err(io::Error::other(f))
                    }
                    1 => {
                        // Image must have been stripped before retry.
                        assert!(!req.messages.iter().any(|m| m["content"].as_array().is_some_and(|a| a.iter().any(|p| p["type"] == "image_url"))));
                        let mut f = ModelFailure::new(ModelFailureKind::InvalidResponse, "HTTP 400");
                        f.http_status = Some(400);
                        f.recovery_hint = Some(RecoveryHint::ContextOverflow);
                        Err(io::Error::other(f))
                    }
                    _ => Ok(text_reply("Recovered tirelessly.")),
                }
            }
        }
        let model = FlakyModel { calls: AtomicUsize::new(0) };
        let tools = FakeTools::new();
        let cancel = AtomicBool::new(false);
        let control = Control { cancelled: &cancel, deadline: None };
        let start = Start {
            version: 1,
            max_model_calls: 4,
            messages: vec![
                json!({"role":"system","content":"sys"}),
                json!({"role":"user","content":[{"type":"text","text":"look"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}),
                json!({"role":"assistant","content":"ok 1"}),
                json!({"role":"user","content":"turn 2"}),
                json!({"role":"assistant","content":"ok 2"}),
                json!({"role":"user","content":"turn 3"}),
                json!({"role":"assistant","content":"ok 3"}),
                json!({"role":"user","content":"finish"}),
            ],
        };
        let answer = execute_turn(start, &model, &tools, &control, |_| Ok(())).unwrap();
        assert_eq!(answer, "Recovered tirelessly.");
        assert_eq!(model.calls.load(Ordering::SeqCst), 3);
    }
}
