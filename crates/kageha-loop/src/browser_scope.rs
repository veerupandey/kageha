//! Caller-pinned browser task limits. These are not editable by model tools.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use crate::browser_client::{self, Client};
use kageha_contracts::execution::Control;

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Scope {
    read_only_tabs: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    read_script_tabs: Vec<String>,
    blocked_control_names: Vec<String>,
}
impl Scope {
    pub(crate) fn parse(value: &Value) -> io::Result<Self> {
        let scope: Self = if value.is_null() {
            Self::default()
        } else {
            serde_json::from_value(value.clone())
                .map_err(|_| io::Error::other("Invalid pinned browser scope"))?
        };
        for (values, max) in [
            (&scope.read_only_tabs, 128),
            (&scope.read_script_tabs, 128),
            (&scope.blocked_control_names, 180),
        ] {
            if values.len() > 32
                || values
                    .iter()
                    .any(|v| v.is_empty() || v.len() > max || v.chars().any(char::is_control))
            {
                return Err(io::Error::other("Invalid pinned browser scope"));
            }
        }
        Ok(scope)
    }

    pub(crate) fn has_read_script_tabs(&self) -> bool {
        !self.read_script_tabs.is_empty()
    }

    pub(crate) fn enforce(
        &self,
        tool: &str,
        target_id: &str,
        control_name: Option<&str>,
    ) -> io::Result<()> {
        let input = matches!(
            tool,
            "browser_click"
                | "browser_fill"
                | "browser_press"
                | "browser_reload"
                | "browser_navigate"
                | "browser_close"
                | "browser_select"
                | "browser_check"
                | "browser_upload"
                | "browser_script"
                | "browser_fill_credential"
                | "browser_fill_email_code"
        );
        if input
            && self
                .read_only_tabs
                .iter()
                .chain(&self.read_script_tabs)
                .any(|id| id == target_id)
        {
            return Err(io::Error::other("browser_task_scope_read_only: preserve this tab; open a separate managed tab for recovery"));
        }
        if matches!(tool, "browser_click" | "browser_press")
            && !self.blocked_control_names.is_empty()
            && control_name.is_none()
        {
            return Err(read_script_error(
                "browser_task_control_identity_required",
                "Use the exact observed control reference so the caller's excluded controls can be checked. For a checkbox label, inspect the associated input and use browser_check with its ref and observation_id.",
            ));
        }
        if matches!(tool, "browser_click" | "browser_press")
            && control_name.is_some_and(|name| {
                self.blocked_control_names
                    .iter()
                    .any(|blocked| blocked.eq_ignore_ascii_case(name.trim()))
            })
        {
            return Err(io::Error::other(
                "browser_task_control_blocked: this control is excluded by the caller's task scope",
            ));
        }
        Ok(())
    }
}
pub(crate) fn validate(value: &Value) -> io::Result<Value> {
    serde_json::to_value(Scope::parse(value)?).map_err(io::Error::other)
}

const MAX_STEPS: usize = 8;
const MAX_RESULT_BYTES: usize = 24 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadScript {
    tab_handle: String,
    steps: Vec<ReadStep>,
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum ReadStep {
    Observe {},
    Query {
        selector: String,
        text: Option<String>,
        #[serde(default)]
        offset: usize,
        limit: Option<usize>,
        frame_id: Option<String>,
    },
}

fn read_script_error(code: &str, summary: &str) -> io::Error {
    io::Error::other(
        json!({"error_code":code,"summary":summary,"input_dispatched":false}).to_string(),
    )
}

impl ReadScript {
    fn parse(scope: &Scope, args: &Value) -> io::Result<Self> {
        let invalid = || {
            read_script_error("browser_read_script_invalid", "Use one to eight observe or query steps with bounded CSS selectors and query options.")
        };
        let script: Self = serde_json::from_value(args.clone()).map_err(|_| invalid())?;
        if !scope.read_script_tabs.contains(&script.tab_handle) {
            return Err(read_script_error(
                "browser_task_scope_read_tab_denied",
                "Use a managed tab explicitly authorized for this read script by the caller.",
            ));
        }
        if script.steps.is_empty()
            || script.steps.len() > MAX_STEPS
            || script.steps.iter().any(|step| match step {
                ReadStep::Observe {} => false,
                ReadStep::Query {
                    selector,
                    text,
                    offset,
                    limit,
                    frame_id,
                } => {
                    selector.trim().is_empty()
                        || selector.len() > 512
                        || *offset > 100_000
                        || limit.is_some_and(|n| !(1..=12).contains(&n))
                        || text.as_ref().is_some_and(|text| text.len() > 512)
                        || frame_id.as_ref().is_some_and(|id| {
                            id.is_empty() || id.len() > 128 || id.chars().any(char::is_control)
                        })
                }
            })
        {
            return Err(invalid());
        }
        Ok(script)
    }

    fn execute(self, mut call: impl FnMut(&str, Value) -> io::Result<Value>) -> io::Result<Value> {
        let selection = call("browser_selection", json!({}))?;
        let report = selection["tabs"]
            .as_array()
            .and_then(|tabs| tabs.iter().find(|tab| tab["target_id"] == self.tab_handle));
        let Some(report) = report else {
            return Err(read_script_error("browser_binding_changed", "The authorized tab is unavailable in the active browser profile. Reopen the report view in that profile before continuing."));
        };
        let mut target = browser_client::target(&selection);
        target["target_id"] = json!(self.tab_handle);
        let mut results = Vec::new();
        let mut page = None;
        let mut size = 0;
        for step in self.steps {
            let (current_url, current_document, result) = step.execute(&target, &mut call)?;
            let current_page = (current_document, current_url);
            if page.as_ref().is_some_and(|prior| prior != &current_page) {
                return Err(read_script_error("browser_binding_changed", "The report document changed between reads. Start the script again on the current view."));
            }
            page = Some(current_page);
            size += result.to_string().len();
            if size > MAX_RESULT_BYTES {
                return Err(read_script_error(
                    "browser_read_script_result_too_large",
                    "Use shorter selectors, fewer steps, or smaller query pages.",
                ));
            }
            results.push(result);
        }
        Ok(
            json!({"tab_handle":self.tab_handle,"title":report["title"],"url":page.map(|(_,url)|url),"input_dispatched":false,"results":results}),
        )
    }
}

impl ReadStep {
    fn execute(
        self,
        target: &Value,
        call: &mut impl FnMut(&str, Value) -> io::Result<Value>,
    ) -> io::Result<(Value, String, Value)> {
        let (snapshot, current_document, mut result) = match self {
            ReadStep::Observe {} => {
                let snapshot = call(
                    "observe_tab",
                    json!({"browser_id":target["browser_id"],"target_id":target["target_id"],"compact":false}),
                )?;
                let document = snapshot["document_id"].clone();
                let controls: Vec<_> = snapshot["controls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(20)
                    .map(|control| {
                        project(
                            control,
                            &["role", "name", "disabled", "selected", "expanded", "href"],
                        )
                    })
                    .collect();
                let frame_ids: Vec<_> = snapshot["frames"]
                    .as_object()
                    .into_iter()
                    .flat_map(|frames| frames.keys())
                    .collect();
                let result = json!({"operation":"observe","text":snapshot["text"],"truncated":snapshot["truncated"],"controls":controls,"frame_ids":frame_ids});
                (snapshot, document, result)
            }
            ReadStep::Query {
                selector,
                text,
                offset,
                limit,
                frame_id,
            } => {
                let result = call(
                    "query_tab",
                    json!({"selection":target,"selector":selector,"text":text,"offset":offset,"limit":limit,"frame_id":frame_id}),
                )?;
                let matches = &result["matches"];
                let items = matches["items"].as_array().ok_or_else(|| {
                    read_script_error("browser_read_script_invalid_reply", "The browser returned no DOM query result. Refresh the page observation and try again.")
                })?;
                // Project report data so a read script does not expose observed input
                // values or internal form state through the lower-level inspector.
                let items: Vec<_> = items
                    .iter()
                    .map(|item| {
                        project(
                            item,
                            &[
                                "tag",
                                "text",
                                "text_offset",
                                "text_truncated",
                                "visible",
                                "role",
                                "label",
                                "id",
                                "href",
                            ],
                        )
                    })
                    .collect();
                let snapshot = result["observation"].clone();
                let document = snapshot["tab_document_id"].clone();
                let result = json!({"operation":"query","selector":selector,"offset":offset,"count":matches["count"],"next_offset":matches["next_offset"],"items":items});
                (snapshot, document, result)
            }
        };
        let document = current_document.as_str().filter(|id| !id.is_empty());
        let Some(document) = document.filter(|_| {
            snapshot["target_id"] == target["target_id"]
                && snapshot["browser_id"] == target["browser_id"]
                && snapshot["url"].is_string()
                && snapshot["observation_id"].is_string()
        }) else {
            return Err(read_script_error("browser_binding_changed", "The browser read could not confirm the authorized report document. Observe the managed tab again."));
        };
        result["observation_id"] = snapshot["observation_id"].clone();
        Ok((snapshot["url"].clone(), document.into(), result))
    }
}

fn project(source: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|key| {
                source
                    .get(key)
                    .filter(|value| !value.is_null())
                    .map(|value| ((*key).to_owned(), value.clone()))
            })
            .collect(),
    )
}

pub(crate) fn read_script(
    chat: &str,
    scope: &Value,
    args: &Value,
    cancel: &AtomicBool,
) -> io::Result<Value> {
    let script = ReadScript::parse(&Scope::parse(scope)?, args)?;
    let control = Control {
        cancelled: cancel,
        deadline: Some(Instant::now() + Duration::from_secs(20)),
    };
    control.check()?;
    let root = std::env::var_os("KAGEHA_BROWSER_STATE_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("Rust browser is not configured"))?;
    let mut client = Client::connect_readonly(&root, chat)?;
    script.execute(|method, args| {
        client.call_controlled(method, args, None, &browser_client::unique_id(), &control)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn read_only_draft_and_final_submit_are_fenced_before_input() {
        let scope=Scope::parse(&json!({"read_only_tabs":["original"],"blocked_control_names":["Submit","Submit Application","Withdraw"]})).unwrap();
        assert!(scope
            .enforce("browser_click", "original", Some("Candidate Home"))
            .is_err());
        for tool in ["browser_navigate", "browser_close"] {
            assert!(scope.enforce(tool, "original", None).is_err());
            assert!(scope.enforce(tool, "recovery", None).is_ok());
        }
        assert!(scope
            .enforce("browser_fill", "original", Some("First Name"))
            .is_err());
        assert!(scope
            .enforce(
                "browser_fill_email_code",
                "original",
                Some("Verification Code")
            )
            .is_err());
        assert!(scope
            .enforce(
                "browser_fill_email_code",
                "recovery",
                Some("Verification Code")
            )
            .is_ok());
        assert!(scope.enforce("browser_snapshot", "original", None).is_ok());
        assert!(scope.enforce("browser_open", "original", None).is_ok());
        assert!(scope.enforce("browser_tabs", "original", None).is_ok());
        assert!(scope
            .enforce("browser_click", "recovery", Some("Submit"))
            .is_err());
        assert!(scope
            .enforce("browser_click", "recovery", Some("Save and Continue"))
            .is_ok());
        assert!(scope
            .enforce("browser_click", "recovery", Some("Candidate Home"))
            .is_ok());
    }
    #[test]
    fn unnamed_targets_cannot_bypass_excluded_controls() {
        let scope = Scope::parse(&json!({"blocked_control_names":["Submit"]})).unwrap();
        assert!(scope.enforce("browser_click", "draft", None).is_err());
        assert!(scope.enforce("browser_press", "draft", None).is_err());
        assert!(scope
            .enforce("browser_click", "draft", Some("Save and Continue"))
            .is_ok());
        assert!(Scope::default()
            .enforce("browser_click", "draft", None)
            .is_ok());
    }
    #[test]
    fn malformed_scopes_fail_closed() {
        for value in [
            json!({"read_only_tabs":"original"}),
            json!({"read_script_tabs":"original"}),
            json!({"ignored":true}),
            json!({"read_only_tabs":[""]}),
            json!({"read_script_tabs":[""]}),
        ] {
            assert!(Scope::parse(&value).is_err());
        }
    }

    #[test]
    fn read_script_requires_a_pinned_target_and_rejects_non_read_operations() {
        let scope = Scope::parse(&json!({"read_script_tabs":["report"]})).unwrap();
        assert!(scope.has_read_script_tabs());
        assert!(scope.enforce("browser_script", "report", None).is_err());
        assert!(scope
            .enforce("browser_click", "report", Some("Save"))
            .is_err());
        let valid = json!({"tab_handle":"report","steps":[{"operation":"observe"}]});
        assert!(ReadScript::parse(&scope, &valid).is_ok());
        assert!(ReadScript::parse(&Scope::default(), &valid).is_err());
        assert!(ReadScript::parse(
            &scope,
            &json!({"tab_handle":"other","steps":valid["steps"]})
        )
        .is_err());
        for step in [
            json!({"operation":"evaluate","expression":"document.body.click()"}),
            json!({"operation":"navigate","url":"https://example.com/"}),
            json!({"operation":"observe","target_id":"other"}),
            json!({"operation":"query","selector":"body","console":true}),
            json!({"operation":"query","selector":"body","limit":13}),
            json!({"operation":"query","selector":"body","offset":100_001}),
        ] {
            assert!(
                ReadScript::parse(&scope, &json!({"tab_handle":"report","steps":[step]})).is_err()
            );
        }
        assert!(ReadScript::parse(
            &scope,
            &json!({"tab_handle":"report","steps":vec![valid["steps"][0].clone(); MAX_STEPS + 1]})
        )
        .is_err());
    }

    #[test]
    fn read_script_uses_only_read_rpcs_for_the_pinned_tab_and_projects_report_text() {
        let scope = Scope::parse(&json!({"read_script_tabs":["report"]})).unwrap();
        let script = ReadScript::parse(&scope,&json!({"tab_handle":"report","steps":[
            {"operation":"observe"}, {"operation":"query","selector":"[role=row]","offset":12,"limit":4}
        ]})).unwrap();
        let mut methods = Vec::new();
        let observation = json!({"browser_id":"browser","target_id":"report","document_id":"document",
            "tab_document_id":"document","observation_id":"proof","url":"https://example.com/report","text":["Search terms"]});
        let result = script.execute(|method, args| {
            methods.push(method.to_owned());
            match method {
                "browser_selection" => {
                    assert_eq!(args, json!({}));
                    Ok(json!({"browser_id":"browser","binding_id":"binding","target_id":"other","tabs":[{"target_id":"other"},{"target_id":"report"}]}))
                }
                "observe_tab" => {
                    assert_eq!(args["target_id"], "report");
                    Ok(observation.clone())
                }
                "query_tab" => {
                    assert_eq!(args["selection"], json!({"browser_id":"browser","binding_id":"binding","target_id":"report"}));
                    assert_eq!(args["offset"], 12);
                    assert_eq!(args["limit"], 4);
                    Ok(json!({"observation":observation,"matches":{"count":20,"next_offset":16,"items":[
                        {"tag":"div","text":"Signature term CA$2.61","visible":true,"value":"unrelated input value"}
                    ]}}))
                }
                other => panic!("unexpected RPC {other}"),
            }
        }).unwrap();
        assert_eq!(methods, ["browser_selection", "observe_tab", "query_tab"]);
        assert_eq!(
            result["results"][1]["items"],
            json!([{"tag":"div","text":"Signature term CA$2.61","visible":true}])
        );
        assert_eq!(result["results"][1]["next_offset"], 16);
        assert_eq!(result["input_dispatched"], false);
    }

    #[test]
    fn read_script_refuses_missing_tabs_and_mixed_report_views() {
        let scope = Scope::parse(&json!({"read_script_tabs":["report"]})).unwrap();
        let args = json!({"tab_handle":"report","steps":[{"operation":"observe"},{"operation":"observe"}]});
        let missing = ReadScript::parse(&scope,&args).unwrap().execute(|method, _| {
            assert_eq!(method,"browser_selection");
            Ok(json!({"browser_id":"browser","binding_id":"binding","tabs":[{"target_id":"other"}]}))
        }).unwrap_err();
        assert!(missing.to_string().contains("browser_binding_changed"));
        let mut calls = 0;
        let changed = ReadScript::parse(&scope,&args).unwrap().execute(|method, _| {
            if method == "browser_selection" {
                return Ok(json!({"browser_id":"browser","binding_id":"binding","tabs":[{"target_id":"report"}]}));
            }
            calls += 1;
            Ok(json!({"browser_id":"browser","target_id":"report","document_id":"same-document",
                "observation_id":"proof","url":format!("https://example.com/report/{calls}")}))
        }).unwrap_err();
        assert_eq!(calls, 2);
        assert!(changed.to_string().contains("browser_binding_changed"));
    }
}
