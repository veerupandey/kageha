//! Explicit obligations checked against host-owned evidence, not final-answer prose.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FieldCheck {
    pub selector: String,
    pub property: String,
    pub expected: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AxSelector {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AxRegion {
    Application,
    WebContent,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AxCheck {
    pub element: AxSelector,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<AxSelector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<AxRegion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Verification {
    /// The submit is fenced until a separately observed, identity-bound site
    /// confirmation is recorded. Delivery alone never satisfies this proof.
    BrowserSubmission { target_id: String, document_id: String, source_url: String },
    BrowserPostcondition { target_id: String, document_id: String, selector: String, text: String },
    BrowserFields { target_id: String, document_id: String, assertions: Vec<FieldCheck> },
    BrowserSavedFields { target_id: String, source_url: String, assertions: Vec<FieldCheck> },
    /// A completed local credential rotation, not a site reset confirmation.
    CredentialRotation { origin: String, account: String, candidate: String },
    Command { command: String },
    RemoteFile { host_id: String, path: String, sha256: String },
    /// Exact computer input, where no browser postcondition is available.
    ComputerAction { arguments: Value },
    /// Read-only assertions against the complete AX tree of a single native window.
    ComputerState { pid: u32, window_id: u32, assertions: Vec<AxCheck> },
    /// Decode previously saved contracts and evidence. New checks use ComputerState.
    LinkedinDraft { pid: u32, window_id: u32, job_id: String, employer: String, resume_filename: String },
}
impl Verification {
    /// Adding field assertions strengthens a proof; changing its target or
    /// dropping assertions changes what it establishes and must be disclosed.
    pub fn covers(&self, prior:&Self)->bool {
        match (self,prior) {
            (Self::BrowserFields{target_id,document_id,assertions},Self::BrowserFields{target_id:old_target,document_id:old_document,assertions:old}) =>
                target_id==old_target && document_id==old_document && old.iter().all(|a|assertions.contains(a)),
            (Self::BrowserSavedFields{target_id,source_url,assertions},Self::BrowserSavedFields{target_id:old_target,source_url:old_url,assertions:old}) =>
                target_id==old_target && source_url==old_url && old.iter().all(|a|assertions.contains(a)),
            (Self::ComputerState { pid, window_id, assertions }, Self::ComputerState { pid: old_pid, window_id: old_window, assertions: old }) =>
                pid == old_pid && window_id == old_window && old.iter().all(|check| assertions.contains(check)),
            _=>self==prior,
        }
    }
    pub fn valid(&self) -> bool {
        let text = |s: &str, max| !s.trim().is_empty() && s.len() <= max && !s.contains('\0');
        let valid_fields = |assertions: &[FieldCheck]| !assertions.is_empty() && assertions.len() <= 32
                && assertions.iter().all(|a| text(&a.selector,512)
                    && matches!(a.property.as_str(),"value"|"checked"|"text"|"selected_text"|"selected_label"|"validity.valid")
                    && !a.expected.is_null() && a.expected.to_string().len() <= 4096)
                && assertions.iter().enumerate().all(|(i,a)| !assertions[..i].contains(a));
        match self {
            Self::BrowserSubmission { target_id, document_id, source_url } =>
                text(target_id,256) && text(document_id,256) && text(source_url,2048)
                    && source_url.starts_with("https://"),
            Self::BrowserPostcondition { target_id, document_id, selector, text: expected } =>
                text(target_id,256) && text(document_id,256) && text(selector,512) && text(expected,512),
            Self::BrowserFields { target_id, document_id, assertions } => text(target_id,256) && text(document_id,256)
                && valid_fields(assertions),
            Self::BrowserSavedFields { target_id, source_url, assertions } => text(target_id,256)
                && text(source_url,2048) && (source_url.starts_with("https://") || source_url.starts_with("http://"))
                && valid_fields(assertions),
            Self::Command { command } => text(command,16384),
            Self::RemoteFile { host_id, path, sha256 } => text(host_id,128) && text(path,4096)
                && !path.chars().any(char::is_control)
                && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
                && sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            Self::CredentialRotation { origin, account, candidate } =>
                text(origin,2048) && text(account,320) && text(candidate,128),
            Self::ComputerAction { arguments } => arguments.is_object() && arguments.to_string().len() <= 16384,
            Self::ComputerState { pid, window_id, assertions } => {
                let valid_selector = |selector: &AxSelector| text(&selector.role, 64)
                    && selector.label.as_deref().is_none_or(|label| text(label, 512));
                *pid > 0 && *window_id > 0 && (1..=16).contains(&assertions.len())
                    && assertions.iter().enumerate().all(|(i, check)| valid_selector(&check.element)
                        && check.within.as_ref().is_none_or(valid_selector)
                        && check.value.as_ref().is_none_or(|value| match value {
                            Value::String(value) => value.len() <= 4096 && !value.contains('\0'),
                            Value::Number(_) | Value::Bool(_) => true,
                            _ => false,
                        })
                        && !assertions[..i].contains(check))
            }
            Self::LinkedinDraft { pid, window_id, job_id, employer, resume_filename } =>
                *pid > 0 && *window_id > 0 && text(job_id, 24) && job_id.bytes().all(|byte| byte.is_ascii_digit())
                    && text(employer, 256) && text(resume_filename, 255)
                    && !resume_filename.chars().any(|ch| ch.is_control() || matches!(ch, '/' | '\\')),
        }
    }
}
