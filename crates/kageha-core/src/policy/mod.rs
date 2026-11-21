//! Shared policy classification and authority-binding helpers.
pub mod classes;
pub mod requirements;
pub mod specialist;
use crate::contracts::policy::{ActionClass, GrantScope};
use serde_json::Value;
use sha2::{Digest, Sha256};
pub fn input_digest(value: &Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}
pub fn resolved_scope(class: ActionClass, requested: GrantScope, approved: bool) -> GrantScope {
    if !approved || matches!(class, ActionClass::Plan | ActionClass::Restricted) {
        GrantScope::Once
    } else {
        requested
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::policy::Authority;

    #[test]
    fn authority_is_bound_to_session_turn_profile_generation_destination_and_input() {
        let original = Authority {
            session: "session".into(),
            turn: "turn".into(),
            binding: "browser.workspace".into(),
            generation: 1,
            resource: "profile/tab/destination".into(),
            input_digest: input_digest(&serde_json::json!({"file_hash":"exact"})),
        };
        for n in 0..6 {
            let mut changed = original.clone();
            match n {
                0 => changed.session = "other".into(),
                1 => changed.turn = "other".into(),
                2 => changed.binding = "other-profile".into(),
                3 => changed.generation += 1,
                4 => changed.resource = "other-destination".into(),
                _ => changed.input_digest = input_digest(&serde_json::json!({"file_hash":"different"})),
            };
            assert!(original.verify_current(&changed).is_err());
        }
        assert!(original.verify_current(&original).is_ok());
    }
    #[test]
    fn plan_and_denied_decisions_cannot_broaden_grants() {
        assert_eq!(resolved_scope(ActionClass::Plan, GrantScope::Full, true), GrantScope::Once);
        assert_eq!(resolved_scope(ActionClass::Mutation, GrantScope::Full, false), GrantScope::Once);
    }
}
