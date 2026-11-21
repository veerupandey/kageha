use kageha_core::contracts::policy::PermissionProfile;
use kageha_core::policy::requirements::Requirements;

#[test]
fn duplicate_profiles_and_loosened_denial_limits_are_rejected() {
    let mut rules = Requirements {
        allowed_profiles: vec![PermissionProfile::Ask, PermissionProfile::Ask, PermissionProfile::Ask],
        ..Default::default()
    };
    assert!(rules.validate().is_err());
    rules.allowed_profiles = vec![PermissionProfile::Ask];
    rules.consecutive_denials = 4;
    assert!(rules.validate().is_err());
}
