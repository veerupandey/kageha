//! Completes an owner-confirmed, single-photo request through the normal tool and completion gates.
use crate::{ui_task_completion, ui_tools::Tools, webui};
use kageha_contracts::execution::{AssistantMessage, Control, ModelRequest, Role, ToolCall};
use kageha_integrations::public_https_url;
use kageha_workflow::completion::{Origin, OutcomeKind, RequiredOutcome};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{io, sync::Mutex};

const PHOTO: &str = "official-photo";
const SOURCE: &str = "official-source";
const TASK_TYPE: &str = "official-storefront-photo";
const RECORD_TOOL: &str = "record_required_outcomes";
const RETRIEVE_TOOL: &str = "retrieve_storefront_image";
const ATTACH_TOOL: &str = "record_outcome_evidence";

pub(crate) struct Lookup {
    arguments: Value,
    owner_message: Value,
    stage: Mutex<Stage>,
}

enum Stage {
    Start,
    Recorded,
    Retrieved,
    Attached(VerifiedPhoto),
    Finished,
}

struct VerifiedPhoto {
    path: String,
    source_page: String,
    sha256: String,
}

impl Lookup {
    pub(crate) fn from_configuration(spec: &Value, messages: &[Value]) -> Option<Self> {
        let arguments = spec.get(webui::PERSONAL_STOREFRONT_LOOKUP)?;
        let owner_message = messages.iter().rfind(|message| message["role"] == "user")?;
        (arguments.is_object()
            && spec["agent_id"] == "main"
            && spec["agent_mode"] == "normal"
            && spec["interactive"] == true
            && spec["depth"] == 0
            && spec["resume_checkpoint"] != true
            && ["remote", "machine", "workflow", "team"]
                .iter()
                .all(|key| spec[*key].is_null())
            && owner_message["content"].is_string())
        .then(|| Self {
            arguments: arguments.clone(),
            owner_message: owner_message.clone(),
            stage: Mutex::new(Stage::Start),
        })
    }

    pub(crate) fn propose(
        &self,
        host: &Tools<'_>,
        request: &ModelRequest,
        control: &Control<'_>,
    ) -> io::Result<Option<AssistantMessage>> {
        if request.role != Role::Executor {
            return Ok(None);
        }
        let mut next = self
            .stage
            .lock()
            .map_err(|_| io::Error::other("Storefront lookup state unavailable"))?;
        let stage = std::mem::replace(&mut *next, Stage::Finished);
        if matches!(stage, Stage::Finished) {
            return Ok(None);
        }
        control.check()?;
        if request
            .messages
            .iter()
            .rfind(|message| message["role"] == "user")
            != Some(&self.owner_message)
        {
            return Ok(None);
        }
        let expected = requirements();
        if !eligible(host, &expected, matches!(stage, Stage::Start))? {
            return Ok(None);
        }

        let (reply, marker, stage) = match stage {
            Stage::Start => {
                if ![RECORD_TOOL, RETRIEVE_TOOL, ATTACH_TOOL]
                    .iter()
                    .all(|name| has_tool(request, name))
                {
                    return Ok(None);
                }
                (
                    tool(
                        host.turn,
                        RECORD_TOOL,
                        json!({"task_type":TASK_TYPE,"outcomes":expected}),
                    ),
                    "recording",
                    Stage::Recorded,
                )
            }
            Stage::Recorded => {
                if !has_tool(request, RETRIEVE_TOOL) || tool_receipt(host, RECORD_TOOL)?.is_none() {
                    return Ok(None);
                }
                (
                    tool(host.turn, RETRIEVE_TOOL, self.arguments.clone()),
                    "retrieving",
                    Stage::Retrieved,
                )
            }
            Stage::Retrieved => {
                if !has_tool(request, ATTACH_TOOL) {
                    return Ok(None);
                }
                let Some(photo) = tool_receipt(host, RETRIEVE_TOOL)?
                    .as_ref()
                    .and_then(|result| verified_photo(&self.arguments, result))
                else {
                    return Ok(None);
                };
                if !current_photo(host, &photo)? {
                    return Ok(None);
                }
                (
                    tool(
                        host.turn,
                        ATTACH_TOOL,
                        json!({"outcome_id":PHOTO,"reference":photo.path}),
                    ),
                    "attaching",
                    Stage::Attached(photo),
                )
            }
            Stage::Attached(photo) => {
                let Some(receipt) = tool_receipt(host, ATTACH_TOOL)? else {
                    return Ok(None);
                };
                if receipt["outcome_id"] != PHOTO || receipt["verified_reference"] != photo.path {
                    return Ok(None);
                }
                // The ordinary completion gate still validates the pinned artifact before publishing.
                let text = format!(
                    "[Official photo]({})\n\nOfficial source\n<{}>",
                    photo.path, photo.source_page
                );
                (
                    AssistantMessage {
                        content: json!(text),
                        tool_calls: vec![],
                        continuation: None,
                    },
                    "verified_candidate",
                    Stage::Finished,
                )
            }
            Stage::Finished => return Ok(None),
        };
        control.check()?;
        *next = stage;
        let _ = webui::emit(
            host.db,
            host.chat,
            host.turn,
            "event",
            json!({
                "kind":"personal_storefront_lookup","payload":{"stage":marker}
            }),
        );
        Ok(Some(reply))
    }
}

fn requirements() -> [RequiredOutcome; 2] {
    [RequiredOutcome {
        id: PHOTO.into(), kind: OutcomeKind::Artifact, origin: Origin::User, proof: None,
        description: "Attach one unedited official photo of the requested product and item.".into(),
        verify: "Use the native storefront receipt and its exact artifact path and original file hash.".into(),
    }, RequiredOutcome {
        id: SOURCE.into(), kind: OutcomeKind::Answer, origin: Origin::User, proof: None,
        description: "Include the official source link for the attached photo.".into(),
        verify: "Cite the product page in the native receipt.".into(),
    }]
}

fn eligible(host: &Tools<'_>, expected: &[RequiredOutcome], starting: bool) -> io::Result<bool> {
    if host.depth != 0
        || host.machine.is_some()
        || !host.remote.is_null()
        || !host.workflow.is_null()
        || host.personal_research
        || host.personal_connector_recovery().is_some()
        || !host.role_providers.reviewer.is_empty()
        || crate::ui_hooks::current(host.db, host.turn)?
            .hooks
            .iter()
            .any(|hook| hook.event == "stop")
        || crate::web_browser::pending_handoff(host.db, host.chat)?.is_some()
        || ui_task_completion::scope(host.db, host.turn)? != host.turn
    {
        return Ok(false);
    }
    let connection = host
        .db
        .lock()
        .map_err(|_| io::Error::other("Completion state unavailable"))?;
    if crate::ui_approvals::pending(&connection, host.chat)
        .map_err(io::Error::other)?
        .is_some()
        || crate::ui_questions::pending(&connection, host.chat)
            .map_err(io::Error::other)?
            .is_some()
        || crate::ui_goals::state(&connection, host.chat)
            .map_err(io::Error::other)?
            .is_some_and(|goal| goal["turn"] == host.turn && goal["state"] == "active")
    {
        return Ok(false);
    }
    let contract = ui_task_completion::load(&connection, host.chat, host.turn)?;
    Ok(contract.history.is_empty()
        && contract.blockers.is_empty()
        && if starting {
            contract.outcomes.is_empty() && contract.evidence.is_empty()
        } else {
            contract.outcomes.as_slice() == expected
                && contract.task_type.as_deref() == Some(TASK_TYPE)
        })
}

fn has_tool(request: &ModelRequest, name: &str) -> bool {
    request
        .tools
        .iter()
        .any(|entry| entry["function"]["name"] == name)
}

fn tool_id(turn: &str, name: &str) -> String {
    format!("personal-photo-{turn}-{name}")
}

fn tool(turn: &str, name: &str, arguments: Value) -> AssistantMessage {
    AssistantMessage {
        content: Value::Null,
        tool_calls: vec![ToolCall {
            id: tool_id(turn, name),
            name: name.into(),
            arguments,
        }],
        continuation: None,
    }
}

fn tool_receipt(host: &Tools<'_>, name: &str) -> io::Result<Option<Value>> {
    let connection = host
        .db
        .lock()
        .map_err(|_| io::Error::other("Storefront receipt unavailable"))?;
    let result: Option<String> = connection
        .query_row(
            "SELECT json_extract(payload,'$.result_preview') FROM ui_events
         WHERE chat_id=? AND turn_id=? AND event='tool_card' AND json_extract(payload,'$.id')=?
         AND json_extract(payload,'$.name')=? AND json_extract(payload,'$.status')='done'
         AND json_type(payload,'$.result_preview')='text' ORDER BY sequence DESC LIMIT 1",
            params![host.chat, host.turn, tool_id(host.turn, name), name],
            |row| row.get(0),
        )
        .optional()
        .map_err(io::Error::other)?;
    Ok(result.and_then(|text| serde_json::from_str(&text).ok()))
}

fn verified_photo(arguments: &Value, result: &Value) -> Option<VerifiedPhoto> {
    let sha256 = result["sha256"].as_str()?;
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return None;
    }
    let proof = &result["provenance"];
    if !proof.is_object()
        || proof["sha256"] != sha256
        || proof["image_subject"] != arguments["expected_image_subject"]
        || proof["product_name"] != arguments["expected_product"]
        || proof["sku"] != arguments["expected_sku"]
        || proof["observed_image_label"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        return None;
    }
    let path = result["artifact_path"].as_str()?;
    if !matches!(
        path.strip_prefix("workspace/outputs/official-product-")?
            .strip_prefix(sha256),
        Some(".jpg" | ".png" | ".webp")
    ) {
        return None;
    }
    let requested = public_https_url(arguments["product_url"].as_str()?).ok()?;
    let source = public_https_url(proof["product_page"].as_str()?).ok()?;
    let storefront = |url: &reqwest::Url| {
        url.domain()
            .map(|domain| domain.trim_start_matches("www.").to_owned())
    };
    if storefront(&source) != storefront(&requested) {
        return None;
    }
    Some(VerifiedPhoto {
        path: path.into(),
        source_page: source.to_string(),
        sha256: sha256.into(),
    })
}

fn current_photo(host: &Tools<'_>, photo: &VerifiedPhoto) -> io::Result<bool> {
    let artifacts = {
        let connection = host
            .db
            .lock()
            .map_err(|_| io::Error::other("Storefront artifact unavailable"))?;
        crate::native_media::turn_artifacts(&connection, host.chat, host.turn)
            .map_err(io::Error::other)?
    };
    Ok(artifacts == json!([photo.path])
        && crate::ui_uploads::pinned(host.db, host.chat, &photo.path)
            .is_ok_and(|(_, file)| file["sha256"] == photo.sha256))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn lookup_candidate_keeps_only_the_bound_subject_product_source_and_hash() {
        let hash = "a".repeat(64);
        let path = format!("workspace/outputs/official-product-{hash}.jpg");
        let arguments = json!({"product_url":"https://shop.example.com/","expected_product":"Ceremonial",
            "expected_sku":"T-1","expected_image_subject":"tin"});
        let photo = json!({"artifact_path":path,"sha256":hash,"provenance":{
            "product_page":"https://www.shop.example.com/products/ceremonial","product_name":"Ceremonial",
            "image_subject":"tin","sku":"T-1","observed_image_label":"Ceremonial tea tin","sha256":hash}});
        assert_eq!(verified_photo(&arguments, &photo).unwrap().path, path);
        for (field, value) in [
            ("image_subject", json!("whisk")),
            ("product_name", json!("Classic")),
            ("sku", json!("T-2")),
            (
                "product_page",
                json!("https://retailer.example.com/products/ceremonial"),
            ),
            ("sha256", json!("b".repeat(64))),
            ("observed_image_label", Value::Null),
        ] {
            let mut conflicting = photo.clone();
            conflicting["provenance"][field] = value;
            assert!(
                verified_photo(&arguments, &conflicting).is_none(),
                "{field}"
            );
        }
        let mut unrelated = photo;
        unrelated["artifact_path"] = json!("workspace/outputs/earlier-preview.jpg");
        assert!(verified_photo(&arguments, &unrelated).is_none());
    }

    #[test]
    fn steering_before_first_tool_disables_the_old_lookup() {
        let fixture = crate::audited_session_tests::Fixture::new();
        let host = fixture.tools(json!({"id":"main","tool_policy":{}}));
        let owner = json!({"role":"user","content":"Go ahead with the confirmed plan."});
        let spec = json!({"agent_id":"main","agent_mode":"normal","interactive":true,"depth":0,
            (webui::PERSONAL_STOREFRONT_LOOKUP):{"product_url":"https://shop.example.com/", "expected_product":"Ceremonial","expected_image_subject":"tin"}});
        let lookup = Lookup::from_configuration(&spec, &[owner.clone()]).unwrap();
        let cancelled = AtomicBool::new(false);
        let control = Control {
            cancelled: &cancelled,
            deadline: None,
        };
        for messages in [
            vec![
                owner.clone(),
                json!({"role":"user","content":"Actually, find the whisk."}),
            ],
            vec![owner],
        ] {
            let request = ModelRequest {
                messages,
                tools: vec![],
                role: Role::Executor,
            };
            assert!(lookup.propose(&host, &request, &control).unwrap().is_none());
        }
        assert!(matches!(*lookup.stage.lock().unwrap(), Stage::Finished));
    }
}
