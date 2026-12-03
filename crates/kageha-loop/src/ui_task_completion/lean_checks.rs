use super::*;
use crate::audited_session_tests::{main_persona, Fixture, CHAT};
use kageha_runtime::test_support::ScriptedModel;
use std::sync::{Arc, atomic::AtomicBool};

#[test]
fn declared_answer_and_evidenced_blocker_require_no_role_model_calls() {
    let fixture = Fixture::new();
    let mut tools = fixture.tools(main_persona(json!({})));
    let model = Arc::new(ScriptedModel::new([]));
    tools.role_providers.fakes.planner = Some(model.clone());
    tools.role_providers.fakes.reviewer = Some(model.clone());
    record(&fixture.db, CHAT, &fixture.turn,
        &json!({"outcomes":[{"id":"fetch","description":"Read the dataset","kind":"answer"}]}),
        &provable_kinds([])).unwrap();
    let control = Control { cancelled: &AtomicBool::new(false), deadline: None };
    assert_eq!(tools.task_completion_check("Dataset summary", &control).unwrap().status, CompletionStatus::Ready);
    crate::webui::insert_event(&fixture.db.lock().unwrap(), CHAT, &fixture.turn, "tool_card",
        json!({"id":"call-401","name":"web_fetch","status":"failed","result_preview":"401 Unauthorized"})).unwrap();
    let result = tools.task_report_blocker(&json!({"outcome_id":"fetch","category":"missing_access",
        "reason":"The dataset requires a login.","references":["call-401"]})).unwrap();
    assert_eq!(result["blocked"], true);
    assert!(model.requests().is_empty());
}

#[test]
fn unresolved_original_submission_overrides_an_affirmative_answer() {
    let fixture = Fixture::new();
    let host = fixture.tools(main_persona(json!({})));
    let root = scope(&fixture.db, &fixture.turn).unwrap();
    let key = format!("{CHAT}/submission-1");
    let mut record = json!({"chat":CHAT, "turn":fixture.turn, "scope":root,
        "request_id":"submission-1", "verified":false});
    let store = |value| ui_store::put(&fixture.db.lock().unwrap(), "application-submission", &key, value).unwrap();
    store(record.clone());
    let model = ScriptedModel::new([kageha_runtime::test_support::text_reply("Successfully submitted the application.")]);
    let (answer, _) = fixture.run(&model, &host);
    assert!(!answer.contains("Successfully submitted"));
    assert!(answer.contains("original receipt"));
    record["verified"] = json!(true);
    store(record);
    let check = host.task_completion_check("Confirmed", &Control { cancelled: &AtomicBool::new(false), deadline: None }).unwrap();
    assert_eq!(check.status, CompletionStatus::Ready);
    assert!(!check.uncertain_effect);
}

#[test]
fn saved_field_reply_after_budget_requires_current_readback_and_all_outcomes() {
    let fixture = Fixture::new();
    let host = fixture.tools(main_persona(json!({})));
    let turn = &fixture.turn;
    let db = &fixture.db;
    let url = "https://example.test/preferences";
    let assertion = json!({"selector":"#weekly","property":"checked","expected":true});
    let provable = provable_kinds(["browser_validate"]);
    record(db, CHAT, turn, &json!({"outcomes":[{
        "id":"saved","description":"Verify weekly notifications after reload","kind":"validation",
        "proof":{"type":"browser_fields","target_id":"tab","document_id":"before","assertions":[assertion]}
    }]}), &provable).unwrap();
    crate::ui_job_controls::record(db, CHAT, turn,
        &json!({"kind":"model","messages":[]}), &Value::Null).unwrap();
    assert!(host.saved_fields_after_budget().unwrap().is_none());

    remember_tool(db, CHAT, turn, &json!({"id":"reload","name":"browser_reload"}),
        &json!({"reload":{"browser_id":"browser","target_id":"tab","url":url,
            "source_document_id":"before","document_id":"after"}}).to_string()).unwrap();
    let call = json!({"id":"validated","name":"browser_validate"});
    let result = json!({"tool_call_id":"validated",
        "page":{"browser_id":"browser","target_id":"tab","url":url,"document_id":"after","profile":"private"},
        "persistence":{"verified":true,"after_reload":"reload","source_document_id":"before"},
        "validation":{"passed":true,"checks":[{
            "selector":"#weekly","property":"checked","expected":true,"passed":true
        }]}});
    remember_tool(db, CHAT, turn, &call, &result.to_string()).unwrap();
    assert!(host.saved_fields_after_budget().unwrap().is_none());
    assert!(attach_observed_result(db, CHAT, turn, &call, &result).unwrap().is_none());
    let amended = amend(db, CHAT, turn, &json!({
        "id":"saved","reason":"Use the verified reload to prove persistence.",
        "proof":{"type":"browser_saved_fields","target_id":"tab","source_url":url,"assertions":[assertion]},
        "saved_validation_ref":"tool:validated"
    }), &provable).unwrap();
    assert_eq!(amended["weakened"], false);
    assert!(host.saved_fields_after_budget().unwrap().is_none());
    attach_late_saved_fields(db, CHAT, turn, &["saved"], "tool:validated", |page, assertions| {
        assert_eq!(page["document_id"], "after");
        assert_eq!(*assertions, json!([assertion]));
        Ok(true)
    }).unwrap().unwrap();
    use kageha_contracts::request_budget::{scoped, BudgetExceeded, BudgetPort};
    struct ExpiredBudget;
    impl BudgetPort for ExpiredBudget {
        fn before_model_invocation(&self) -> io::Result<()> { self.check() }
        fn check(&self) -> io::Result<()> { Err(io::Error::other(BudgetExceeded::new("Expired"))) }
    }
    let check = scoped(Arc::new(ExpiredBudget), || host.saved_fields_after_budget()).unwrap().unwrap();
    assert_eq!(check.evidence, ["tool:validated"]);

    let hold = json!({"kind":"form","identity":{"profile":"browser","tab":"tab"}});
    db.lock().unwrap().execute("INSERT INTO ui_browser_handoffs (chat,turn,call_id,id,target,state)
        VALUES (?1,?2,'another-field','handoff',?3,'waiting')", params![CHAT, turn, hold.to_string()]).unwrap();
    assert!(host.saved_fields_after_budget().unwrap().is_none());
    db.lock().unwrap().execute("UPDATE ui_browser_handoffs SET state='returned' WHERE id='handoff'", []).unwrap();
    record(db, CHAT, turn,
        &json!({"outcomes":[{"id":"reply","description":"Explain the change","kind":"answer"}]}),
        &provable).unwrap();
    assert!(host.saved_fields_after_budget().unwrap().is_none());
}
