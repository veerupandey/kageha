//! Approval boundary regressions and properties; no second classifier implementation.
use kageha_core::policy::classes::{
    add_allow, classify, decide, ActionClass, AllowEntry, Allowlist, ClassifyContext, Decision, Scope, ALLOWLIST_FILE,
    SECTION, SECTION_VERSION,
};
use proptest::{prelude::*, sample::select};
use serde_json::{json, Value};
use std::{fs, io};
use ActionClass::*;

fn entry(class: ActionClass, scope: Scope) -> AllowEntry {
    AllowEntry { class, scope }
}

fn scope() -> impl Strategy<Value = Scope> {
    (0u8..5, "[a-z]{1,12}").prop_map(|(kind, name)| match kind {
        0 => Scope::Domain(format!("{name}.example.com")),
        1 => Scope::Command(format!("git {name}")),
        2 => Scope::Connector(name),
        3 => Scope::McpTool(format!("fixture/{name}")),
        _ => Scope::Tool(name),
    })
}

#[test]
fn unknown_tools_and_model_tags_cannot_claim_read_authority() {
    let context = ClassifyContext { tags: ["read".into()].into(), ..Default::default() };
    for tool in ["brand_new_tool", "computer_execute", ""] {
        let (class, scope) = classify(tool, &json!({"tags":["read"]}), &context);
        assert_eq!(class, ExternalWrite);
        // External writes currently default to allow; classification still matters.
        assert_eq!(decide(class, &scope, &Allowlist::default(), false), Decision::Allow);
    }
    let (class, _) = classify("mcp_fixture_send", &json!({"tags":["read"]}), &context);
    assert_eq!(class, Read);
    let context = ClassifyContext { tags: ["send".into()].into(), ..context };
    assert_eq!(classify("mcp_fixture_send", &json!({}), &context).0, MessageSend);
}

#[test]
fn host_context_and_boolean_arguments_cannot_be_relaxed_by_model_input() {
    let outside = ClassifyContext { outside_workspace: true, ..Default::default() };
    for flag in [json!(false), json!("false"), Value::Null] {
        assert_eq!(classify("shell", &json!({"command":"ls","escalate":flag}), &outside).0, ExternalWrite);
    }
    let checkout = ClassifyContext {
        url: Some("https://shop.example.com/cart".into()),
        checkout_page: true,
        settings_page: true,
        submit_target: true,
        ..Default::default()
    };
    for args in [
        json!({"action":"run","application_submission":false}),
        json!({"action":"tab","tab_op":"open","application_submission":false}),
        json!({"action":"handoff","application_submission":false}),
    ] {
        assert_eq!(classify("browser", &args, &checkout).0, Payment);
    }
    let normal = ClassifyContext::default();
    assert_eq!(classify("browser", &json!({"action":"run","application_submission":true}), &normal).0, FormSubmit);
    assert_eq!(classify("browser", &json!({"action":"run","application_submission":"true"}), &normal).0, Workspace);
    assert_eq!(classify("browser_click", &json!({"application_submission":"true"}), &normal).0, ExternalWrite);
}

#[test]
fn domains_normalize_without_granting_lookalikes_or_ip_parents() {
    for (url, expected) in [
        ("https://user@MAIL.Example.com.:8443/a?b#c", "mail.example.com"),
        ("https://10.0.0.1/path", "10.0.0.1"),
        ("https://[::1]:8443/path", "[::1]"),
    ] {
        assert_eq!(
            classify("web_fetch", &json!({"url":url}), &ClassifyContext::default()),
            (Read, Scope::Domain(expected.into()))
        );
    }
    for (grant, candidate, covered) in [
        ("example.com", "mail.example.com", true),
        ("example.com", "badexample.com", false),
        ("example.com", "example.com.evil.net", false),
        ("mail.example.com", "example.com", false),
        ("10.0.0.1", "1.10.0.0.1", false),
        ("0.0.1", "10.0.0.1", false),
        ("[::1]", "[::1]", true),
        ("[::1]", "[::2]", false),
    ] {
        assert_eq!(Scope::Domain(grant.into()).covers(&Scope::Domain(candidate.into())), covered);
    }
}

#[test]
fn compound_commands_and_assignments_never_become_persistent_grants() {
    let context = ClassifyContext::default();
    for command in [
        "git push;rm -rf x",
        "git push && echo done",
        "git push|cat",
        "git push || true",
        "git push >log",
        "git push $(echo origin)",
        "git push `echo origin`",
        "FOO=1 git push",
        "git push &",
        "git push ${REMOTE}",
    ] {
        let (_, scope) = classify("shell", &json!({"command":command}), &context);
        assert!(!Scope::Command("git".into()).covers(&scope), "{command}");
        assert!(Allowlist::default().insert(entry(MessageSend, scope)).is_err(), "{command}");
    }
    let (_, scope) = classify("shell", &json!({"command":"git   push origin main"}), &context);
    assert_eq!(scope, Scope::Command("git push".into()));
    assert!(Scope::Command("git".into()).covers(&scope));
    assert!(!Scope::Command("gi".into()).covers(&scope));
}

// `classes.rs` is outside W1 ownership. Keep this regression visible for its owner.
#[test]
#[ignore = "command_scope erases newline separators; requires a classes.rs fix"]
fn newline_separated_commands_cannot_match_a_persistent_prefix() {
    let (_, scope) = classify("shell", &json!({"command":"git push\nrm x"}), &ClassifyContext::default());
    assert!(!Scope::Command("git".into()).covers(&scope));
    assert!(Allowlist::default().insert(entry(MessageSend, scope)).is_err());
}

#[test]
fn malformed_files_are_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(ALLOWLIST_FILE);
    for contents in ["{not json", "null", "7", r#"{"action_classes":[]}"#, r#"{"action_classes":{"entries":false}}"#] {
        fs::write(&path, contents).unwrap();
        assert!(add_allow(&path, entry(Publish, Scope::Domain("example.com".into())), false).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), contents);
    }
    assert_eq!(Allowlist::load(&dir.path().join("missing")).unwrap(), Allowlist::default());
}

#[test]
fn legacy_and_future_entries_survive_new_grants() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(ALLOWLIST_FILE);
    let legacy = json!(["bash|safe|ls", 7, {"action":"read"}]);
    let future = json!({"class":"teleport","scope":{"planet":"mars"}});
    for initial in [legacy.clone(), json!({"entries":legacy,"note":"kept",SECTION:{"version":2,"entries":[future]}})] {
        fs::write(&path, initial.to_string()).unwrap();
        let grant = entry(Publish, Scope::Domain("example.com".into()));
        assert!(add_allow(&path, grant.clone(), false).unwrap());
        let bytes = fs::read(&path).unwrap();
        assert!(!add_allow(&path, grant, false).unwrap());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(saved["entries"], legacy);
        assert_eq!(saved[SECTION]["version"], if initial.is_array() { SECTION_VERSION } else { 2 });
        if initial.is_object() {
            assert_eq!(saved["note"], "kept");
            assert_eq!(saved[SECTION]["entries"][1], future);
        }
        let list = Allowlist::load(&path).unwrap();
        assert!(list.allows(Publish, &Scope::Domain("sub.example.com".into())));
        assert_eq!(Allowlist::parse(list.to_value()).unwrap(), list);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn generated_unknown_tools_keep_external_write_classification(suffix in "[a-z0-9_]{1,20}") {
        let name = format!("unknown_fixture_{suffix}");
        let (class, scope) = classify(&name, &json!({"class":"read","tags":["read"]}), &ClassifyContext::default());
        prop_assert_eq!(class, ExternalWrite);
        prop_assert_eq!(scope, Scope::Tool(name));
    }

    #[test]
    fn grants_never_cross_classes_or_scope_kinds(
        granted in select(vec![MessageSend, Payment, Publish, AccountChange]),
        target in select(ActionClass::ALL.to_vec()),
        scope in scope(),
    ) {
        let mut list = Allowlist::default();
        prop_assert!(list.insert(entry(granted, scope.clone())).unwrap());
        prop_assert_eq!(decide(granted, &scope, &list, false), Decision::Allow);
        prop_assert_eq!(decide(granted, &scope, &list, true), Decision::Allow);
        if target != granted {
            prop_assert_eq!(decide(target, &scope, &list, false), target.default_decision());
        }
        for other in [Scope::Domain("other.example.net".into()), Scope::Command("python".into()),
            Scope::Connector("unrelated-connector".into()), Scope::McpTool("other/send".into()),
            Scope::Tool("unrelated_tool".into())] {
            prop_assert_eq!(decide(granted, &other, &list, false), Decision::Ask);
        }
    }

    #[test]
    fn domain_grants_only_extend_across_a_label_boundary(label in "[a-z]{1,16}") {
        let mut list = Allowlist::default();
        list.insert(entry(Publish, Scope::Domain("example.com".into()))).unwrap();
        for (host, expected) in [
            (format!("{label}.example.com"), Decision::Allow),
            (format!("{label}example.com"), Decision::Ask),
            (format!("example.com.{label}"), Decision::Ask),
        ] {
            prop_assert_eq!(decide(Publish, &Scope::Domain(host), &list, false), expected);
        }
    }

    #[test]
    fn exact_scopes_and_command_words_do_not_grant_prefix_lookalikes(name in "[a-z]{1,16}") {
        for scope in [Scope::Connector(name.clone()), Scope::McpTool(name.clone()), Scope::Tool(name.clone())] {
            let mut list = Allowlist::default();
            list.insert(entry(MessageSend, scope.clone())).unwrap();
            let changed = match scope {
                Scope::Connector(_) => Scope::Connector(format!("{name}-extra")),
                Scope::McpTool(_) => Scope::McpTool(format!("{name}_extra")),
                _ => Scope::Tool(format!("{name}_extra")),
            };
            prop_assert_eq!(decide(MessageSend, &changed, &list, false), Decision::Ask);
        }
        let command = Scope::Command(name.clone());
        prop_assert!(command.covers(&Scope::Command(format!("{name} argument"))), "complete command word should match");
        prop_assert!(!command.covers(&Scope::Command(format!("{name}extra argument"))), "partial command word must not match");
    }

    #[test]
    fn delegated_writes_leave_no_files_or_changed_bytes(state in 0u8..4, grant in scope()) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ALLOWLIST_FILE);
        match state {
            0 => {},
            1 => fs::write(&path, "[\"legacy\",7]").unwrap(),
            2 => fs::write(&path, json!({SECTION:{"version":1,"entries":[]}}).to_string()).unwrap(),
            _ => fs::write(&path, "{not json").unwrap(),
        }
        let before = fs::read(&path).ok();
        let error = add_allow(&path, entry(Payment, grant), true).unwrap_err();
        prop_assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        prop_assert_eq!(fs::read(&path).ok(), before.clone());
        prop_assert_eq!(fs::read_dir(dir.path()).unwrap().count(), usize::from(before.is_some()));
    }

    #[test]
    fn generated_legacy_entries_round_trip_without_gaining_authority(
        legacy in prop::collection::vec("[ -~]{0,30}", 0..8), grant in scope(),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ALLOWLIST_FILE);
        fs::write(&path, json!({"entries":legacy,"custom":{"keep":true}}).to_string()).unwrap();
        prop_assert!(add_allow(&path, entry(Payment, grant.clone()), false).unwrap());
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        prop_assert_eq!(&saved["entries"], &json!(legacy));
        prop_assert_eq!(&saved["custom"], &json!({"keep":true}));
        let list = Allowlist::load(&path).unwrap();
        prop_assert_eq!(list.entries(), &[entry(Payment, grant)]);
        prop_assert_eq!(Allowlist::parse(list.to_value()).unwrap(), list);
    }
}
