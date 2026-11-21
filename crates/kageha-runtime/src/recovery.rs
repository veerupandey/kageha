//! Persisted context compaction IDs. Behavioral retry and completion policies
//! belong to adapters or explicitly configured hooks, not the checkpoint.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

/// Versions 1–3 load cleanly; obsolete policy fields are ignored.
pub const RECOVERY_VERSION: u32 = 3;
pub const MAX_COMPACTED: usize = 100_000;
/// Prefix used by the host to label cached read results.
pub const CACHED_NOTE_PREFIX: &str = "[cached result ";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RecoveryState {
    pub version: u32,
    pub compacted: BTreeSet<String>,
}

impl RecoveryState {
    pub fn load(value: Value) -> std::io::Result<Self> {
        if value.is_null() {
            return Ok(Self {
                version: RECOVERY_VERSION,
                ..Self::default()
            });
        }
        let mut state: Self = serde_json::from_value(value)?;
        if !matches!(state.version, 1 | 2 | RECOVERY_VERSION)
            || state.compacted.len() > MAX_COMPACTED
        {
            return Err(std::io::Error::other("Invalid recovery checkpoint"));
        }
        state.version = RECOVERY_VERSION;
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_policy_fields_are_ignored_and_compaction_ids_survive() {
        for version in 1..=RECOVERY_VERSION {
            let state = RecoveryState::load(json!({"version":version,"ladder":"change_method",
                "consecutive_rejections":9,"input_blockers":{"question:q1":"Need reply"},
                "best_candidate":"old answer","evidence":["read:abc"],"compacted":["c1"]}))
            .unwrap();
            assert_eq!(
                serde_json::to_value(state).unwrap(),
                json!({"version":RECOVERY_VERSION,"compacted":["c1"]})
            );
        }
        assert!(RecoveryState::load(json!({"version":4})).is_err());
        assert_eq!(
            RecoveryState::load(Value::Null).unwrap().version,
            RECOVERY_VERSION
        );
    }
}
