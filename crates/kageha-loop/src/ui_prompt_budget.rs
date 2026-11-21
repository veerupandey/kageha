use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Profile {
    #[default]
    Lean,
    Guided,
}

impl Profile {
    /// Profiles differ only in their initial schemas and static prompt guidance.
    pub(crate) fn core_tool(self, tool: &Value) -> bool {
        match self {
            Self::Lean => core_tool(tool),
            Self::Guided => guided_core_tool(tool),
        }
    }

    pub(crate) fn select_for_model(
        _workspace: &Path,
        spec: &Value,
        _persona: &Value,
        _messages: &[Value],
        model_default_harness: Option<&str>,
    ) -> Self {
        match spec["harness_mode"].as_str() {
            Some("lean") => return Self::Lean,
            Some("guided") => return Self::Guided,
            _ => {}
        }
        match model_default_harness {
            Some("guided") => Self::Guided,
            _ => Self::Lean,
        }
    }
}

pub(crate) fn has_browser_constraints(value: &Value) -> bool {
    ["blocked_control_names", "read_only_tabs", "read_script_tabs"]
        .iter()
        .any(|key| {
            value[*key]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        })
}

pub(crate) fn core_tool(tool: &Value) -> bool {
    matches!(
        tool["function"]["name"].as_str(),
        Some(
            // Workspace & Shell
            "shell"
                | "read_file"
                | "write_file"
                | "edit_file"
                // Browser & Desktop (unified primitives)
                | "browser"
                | "browser_secret"
                | "computer"
                // Web, Integrations, MCP & Memory
                | "web_search"
                | "web_fetch"
                | "integration_read"
                | "mcp_call"
                | "memory_search"
                | "memory_put"
                | "scheduled_jobs"
                // Subagents
                | "agent_spawn"
                | "agent_wait"
                | "agent_cancel"
                // UI, Media, Skills & Discovery
                | "canvas"
                | "ui"
                | "ask_human"
                | "task_plan"
                | "discover_capabilities"
                | "skill_read"
                | "view_image"
        )
    )
}

/// Curated compact default tool subset for smaller/open-source models (`Profile::Guided`).
/// Additional authorized tools load on demand through `discover_capabilities`.
pub(crate) fn guided_core_tool(tool: &Value) -> bool {
    matches!(
        tool["function"]["name"].as_str(),
        Some(
            "shell"
                | "read_file"
                | "write_file"
                | "edit_file"
                | "browser"
                | "browser_secret"
                | "web_search"
                | "web_fetch"
                | "memory_search"
                | "canvas"
                | "ui"
                | "ask_human"
                | "task_plan"
                | "discover_capabilities"
                | "skill_read"
                | "view_image"
        )
    )
}

/// Only actual discovery receipts can add schemas. The caller intersects these
/// names with the authorized turn catalog.
pub(crate) fn discovered_tools(messages: &[Value]) -> BTreeSet<String> {
    let ids: BTreeSet<_> = messages
        .iter()
        .filter(|message| message["role"] == "assistant")
        .flat_map(|message| message["tool_calls"].as_array().into_iter().flatten())
        .filter(|call| call["name"] == "discover_capabilities")
        .filter_map(|call| call["id"].as_str())
        .collect();
    let mut names = BTreeSet::new();
    for message in messages.iter().filter(|message| {
        message["role"] == "tool"
            && message["tool_call_id"]
                .as_str()
                .is_some_and(|id| ids.contains(id))
    }) {
        let Some(result) = message["content"]
            .as_str()
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
        else {
            continue;
        };
        for entry in result["results"].as_array().into_iter().flatten() {
            match entry["kind"].as_str() {
                Some("tool") if entry["server"].is_null() => {
                    names.extend(entry["id"].as_str().map(str::to_owned));
                }
                Some("integration")
                    if entry["status"] == "ready" && entry["provider"] == "native" =>
                {
                    names.insert("integration_read".into());
                }
                Some("plugin")
                    if entry["call"]
                        .as_str()
                        .is_some_and(|call| call.starts_with("Inspect this package")) =>
                {
                    names.insert("plugin_preview".into());
                }
                _ => {}
            }
        }
    }
    names
}

/// Active non-core tools for `Profile::Lean`: tools returned by `discover_capabilities`
/// (with related family co-activation) plus any tools already invoked earlier in the chat.
const TOOL_FAMILIES: &[(&str, &[&str])] = &[
    ("computer_", &["computer_apps", "computer_windows", "computer_observe", "computer_execute", "computer_request_control", "computer_launch_app"]),
    ("agent_", &["agent_spawn", "agent_status", "agent_wait_any", "agent_wait_all", "agent_cancel", "agent_handoff_preview", "agent_handoff_apply"]),
    ("gmail_", &["gmail_prepare_send", "gmail_download_attachment"]),
    ("integration_read", &["gmail_download_attachment"]),
    ("web_search", &["news_search"]),
    ("memory_", &["memory_put", "memory_get", "memory_delete"]),
    ("plugin_", &["plugin_preview", "plugin_install", "plugin_status", "plugin_connection", "plugin_app_bridge"]),
    ("mcp_", &["mcp_call", "mcp_receipts"]),
];

pub(crate) fn active_tools(messages: &[Value]) -> BTreeSet<String> {
    let mut names = discovered_tools(messages);
    for message in messages.iter().filter(|m| m["role"] == "assistant") {
        for call in message["tool_calls"].as_array().into_iter().flatten() {
            if let Some(name) = call["name"].as_str().filter(|n| *n != "discover_capabilities") {
                names.insert(name.to_owned());
            }
        }
    }
    let snapshot: Vec<String> = names.iter().cloned().collect();
    for name in &snapshot {
        for (prefix, family) in TOOL_FAMILIES {
            if name.starts_with(prefix) {
                names.extend(family.iter().map(|tool| (*tool).to_owned()));
            }
        }
    }
    names
}

pub(crate) fn context_sizes(messages: &[Value], tools: &[Value]) -> Value {
    let bytes = |role: &str| {
        messages
            .iter()
            .filter(|message| message["role"] == role)
            .map(|message| message.to_string().len())
            .sum::<usize>()
    };
    json!({
        "system_bytes": bytes("system"),
        "user_bytes": bytes("user"),
        "assistant_bytes": bytes("assistant"),
        "tool_result_bytes": bytes("tool"),
        "tool_schema_bytes": tools.iter().map(|tool| tool.to_string().len()).sum::<usize>(),
        "tool_count": tools.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_expansion_uses_only_discovery_receipts() {
        let result = |id: &str, name: &str| {
            json!({"role":"tool","tool_call_id":id,
            "content":json!({"results":[{"kind":"tool","id":name}]}).to_string()})
        };
        assert_eq!(
            discovered_tools(&[
                json!({"role":"assistant","tool_calls":[{"id":"discover","name":"discover_capabilities"}]}),
                result("web-page", "shell"),
                result("discover", "write_file"),
            ]),
            BTreeSet::from(["write_file".into()])
        );
    }

    #[test]
    fn lean_profile_keeps_core_primitives_and_activates_discovered_and_used_families() {
        let core = json!({"function":{"name":"browser"}});
        let secret = json!({"function":{"name":"browser_secret"}});
        let legacy_click = json!({"function":{"name":"browser_click"}});
        let legacy_otp = json!({"function":{"name":"browser_fill_email_code"}});
        let specialized = json!({"function":{"name":"make_product_cutout_mask"}});
        assert!(core_tool(&core));
        assert!(core_tool(&secret));
        assert!(!core_tool(&legacy_click));
        assert!(!core_tool(&legacy_otp));
        assert!(!core_tool(&specialized));

        let active = active_tools(&[
            json!({"role":"assistant","tool_calls":[{"id":"c1","name":"discover_capabilities"},{"id":"c2","name":"render_carousel"},{"id":"c3","name":"integration_read"},{"id":"c4","name":"web_search"}]}),
            json!({"role":"tool","tool_call_id":"c1","content":json!({"results":[{"kind":"tool","id":"computer_apps"}]}).to_string()}),
        ]);
        assert!(active.contains("render_carousel"));
        assert!(active.contains("computer_apps"));
        assert!(active.contains("computer_observe"));
        assert!(active.contains("computer_execute"));
        assert!(active.contains("gmail_download_attachment"));
        assert!(active.contains("news_search"));
        assert!(!active.contains("discover_capabilities"));

        let spec_auto = json!({"depth":0,"workflow":null});
        let spec_guided = json!({"depth":0,"workflow":null,"harness_mode":"guided"});
        let spec_lean = json!({"depth":0,"workflow":null,"harness_mode":"lean"});
        let spec_worker = json!({"depth":1,"workflow":null,"harness_mode":"lean"});
        let persona = json!({"id":"main"});
        let root = Path::new(".");
        assert_eq!(
            Profile::select_for_model(root, &spec_auto, &persona, &[], Some("guided")),
            Profile::Guided
        );
        assert_eq!(
            Profile::select_for_model(root, &spec_auto, &persona, &[], Some("lean")),
            Profile::Lean
        );
        assert_eq!(
            Profile::select_for_model(root, &spec_guided, &persona, &[], Some("lean")),
            Profile::Guided
        );
        assert_eq!(
            Profile::select_for_model(root, &spec_lean, &persona, &[], Some("guided")),
            Profile::Lean
        );
        assert_eq!(
            Profile::select_for_model(root, &spec_worker, &persona, &[], Some("lean")),
            Profile::Lean
        );
        assert_eq!(
            Profile::select_for_model(root, &json!({"depth":1,"workflow":null}), &persona, &[], Some("guided")),
            Profile::Guided
        );
        assert!(guided_core_tool(&json!({"function":{"name":"shell"}})));
        assert!(guided_core_tool(&json!({"function":{"name":"browser"}})));
        assert!(guided_core_tool(&json!({"function":{"name":"canvas"}})));
        assert!(guided_core_tool(&json!({"function":{"name":"ui"}})));
        assert!(core_tool(&json!({"function":{"name":"ui"}})));
        assert!(!guided_core_tool(&json!({"function":{"name":"mcp_call"}})));
    }
}
