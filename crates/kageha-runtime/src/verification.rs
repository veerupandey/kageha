//! Explicit obligations checked against host-owned evidence, not final-answer prose.
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    Command { command: String },
    /// Read-only assertions against the complete AX tree of a single native window.
    ComputerState { pid: u32, window_id: u32, assertions: Vec<AxCheck> },
}
impl Verification {
    pub fn valid(&self) -> bool {
        let text = |s: &str, max| !s.trim().is_empty() && s.len() <= max && !s.contains('\0');
        match self {
            Self::Command { command } => text(command,16384),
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
        }
    }
}
