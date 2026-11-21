//! Trusted adapter outcome classification for lean tools.
use crate::ui_tools::Tools;
use kageha_core::contracts::execution::{RecoveryAction, ToolCall, ToolOutcome, ToolOutcomeKind};
use serde_json::{json, Value};
use std::io;

pub(crate) fn revision(tools: &Tools<'_>, call: &ToolCall) -> io::Result<Option<String>> {
    if call.name == "integration_read"
        && (call.arguments["integration"] == "gmail"
            || crate::native_auth::drive_content::requested(&call.arguments))
    {
        let agent = tools.persona["id"].as_str().unwrap_or("main");
        return crate::ui_read_cache::connector_revision(tools.db, agent, &call.arguments).map(Some);
    }
    Ok(None)
}

fn known_read(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "list_workspace_files"
            | "web_search"
            | "web_fetch"
            | "knowledge_search"
            | "knowledge_list"
            | "integration_read"
            | "mcp_receipts"
            | "remote_receipts"
    )
}

pub(crate) fn classify(tools: &Tools<'_>, call: &ToolCall, result: &io::Result<String>) -> Option<ToolOutcome> {
    let body = match result {
        Ok(content) => content.clone(),
        Err(error) => error.to_string(),
    };
    let value = serde_json::from_str::<Value>(&body).unwrap_or(Value::Null);
    let value = value["tool_result"]
        .as_str()
        .and_then(|inner| serde_json::from_str::<Value>(inner).ok())
        .unwrap_or(value);
    let connector = &value["connector_outcome"];
    let resource = if connector["connector"].is_string() {
        format!("connector:{}", connector["connector"].as_str().unwrap())
    } else {
        ["url", "path", "integration", "target_id", "request_id"]
            .into_iter()
            .find_map(|key| call.arguments[key].as_str().map(|v| format!("{key}:{v}")))
            .unwrap_or_else(|| call.name.clone())
    };
    let fallback_revision = || {
        revision(tools, call).ok().flatten().unwrap_or_else(|| {
            json!([connector["revision"], connector["agents"], value["document_id"], value["revision"]]).to_string()
        })
    };

    let (kind, code, recovery) = if matches!(
        connector["state"].as_str(),
        Some("disconnected" | "needs_verification" | "agent_not_assigned")
    ) {
        (ToolOutcomeKind::Blocked, connector["state"].as_str().unwrap().to_owned(), Some(RecoveryAction::RequestInput))
    } else if result.is_ok() && call.name == "ask_human" && value["status"] == "waiting_for_input" && value["question_id"].is_string() {
        (ToolOutcomeKind::Blocked, "question_pending".into(), Some(RecoveryAction::RequestInput))
    } else if call.name == "browser"
        && (result.is_err() || call.arguments["action"].as_str() != Some("handoff"))
        && ((value["manual_handoff"]["id"].is_string()
            && matches!(value["manual_handoff"]["state"].as_str(), Some("waiting" | "taken")))
            || (value["handoff"]["id"].is_string()
                && matches!(value["handoff"]["state"].as_str(), Some("waiting" | "taken"))))
    {
        (ToolOutcomeKind::Blocked, "browser_handoff_pending".into(), Some(RecoveryAction::RequestInput))
    } else if result.is_ok()
        && matches!(call.name.as_str(), "shell" | "remote_exec" | "shell_job")
        && value["exit_code"].as_i64().is_some_and(|code| code != 0)
    {
        (ToolOutcomeKind::Recoverable, "command_failed".into(), Some(RecoveryAction::ChangeStrategy))
    } else if result.is_ok() {
        return Some(ToolOutcome {
            kind: ToolOutcomeKind::Success,
            code: "ok".into(),
            resource,
            revision: fallback_revision(),
            recovery: None,
            evidence: Vec::new(),
        });
    } else {
        let code = value["error_code"]
            .as_str()
            .or_else(|| value["error"]["code"].as_str())
            .or_else(|| value["detail"]["code"].as_str())?;
        if matches!(
            code,
            "browser_profile_disconnected"
                | "browser_user_control"
                | "browser_sign_in_pending"
                | "browser_handoff_pending"
                | "browser_verification_requires_user"
                | "disk_low"
                | "host_file_permission_required"
        ) {
            (ToolOutcomeKind::Blocked, code.into(), Some(RecoveryAction::RequestInput))
        } else if matches!(code, "policy_denied" | "approval_denied" | "sandbox_unavailable") {
            (ToolOutcomeKind::Blocked, code.into(), Some(RecoveryAction::ChangeStrategy))
        } else if known_read(&call.name)
            && value["retryable"] == true
            && matches!(code, "network_error" | "transport_error" | "temporarily_unavailable")
        {
            (ToolOutcomeKind::Recoverable, code.into(), Some(RecoveryAction::RetryRead))
        } else {
            (ToolOutcomeKind::Recoverable, code.into(), Some(RecoveryAction::ChangeStrategy))
        }
    };
    Some(ToolOutcome {
        kind,
        code,
        resource,
        revision: fallback_revision(),
        recovery,
        evidence: vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_browser_handoff_is_blocked() {
        let fixture = crate::audited_session_tests::Fixture::new();
        let tools = fixture.tools(json!({"id":"main"}));
        let open_handoff = ToolCall { id: "handoff".into(), name: "browser".into(), arguments: json!({"action":"handoff"}) };
        let opened = classify(&tools, &open_handoff, &Ok(json!({"handoff":{"id":"pending","state":"waiting"}}).to_string())).unwrap();
        assert_eq!(opened.kind, ToolOutcomeKind::Success);
        let blocked_observe = ToolCall { id: "observe".into(), name: "browser".into(), arguments: json!({"action":"observe"}) };
        let outcome = classify(&tools, &blocked_observe, &Ok(json!({"manual_handoff":{"id":"pending","state":"waiting"}}).to_string())).unwrap();
        assert_eq!(outcome.kind, ToolOutcomeKind::Blocked);
        assert_eq!(outcome.recovery, Some(RecoveryAction::RequestInput));
    }
}
