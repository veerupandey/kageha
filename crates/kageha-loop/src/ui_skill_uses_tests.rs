use super::*;
use crate::audited_session_tests::{main_persona, Fixture, CHAT};
use crate::ui_learning::{finish_turn, install, store, turn_status};
use kageha_learning::skill_uses::skill_used_body;
use kageha_learning::{JournalKind, OutcomeStatus};
use kageha_runtime::test_support::{text_reply, tool_call, tool_calls_reply, ScriptedModel};
use kageha_contracts::execution::AssistantMessage;
use kageha_skills::Package;
use serde_json::Value;
use std::{collections::BTreeMap as Map, sync::Arc, time::{SystemTime, UNIX_EPOCH}};

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

fn installed(fixture: &Fixture) -> (tempfile::TempDir, Arc<SqliteLearning>) {
    let directory = tempfile::tempdir().unwrap();
    install(&fixture.db, &directory.path().join("learning.sqlite")).unwrap();
    (directory, store(&fixture.db).unwrap())
}

fn install_skill(fixture: &Fixture, body: &str) -> Record {
    let package = Package::plain("digest", &format!("---\nname: digest\ndescription: Summarize the inbox into a digest file.\n---\n{body}")).unwrap();
    ui_skills::owned(&fixture.db).unwrap().install(&package, "learned", None).unwrap()
}

fn summary(status: &str, outcomes: Vec<OutcomeStatus>) -> RequestSummary {
    RequestSummary { agent: "main".into(), chat_id: CHAT.into(), task_type: None, status: status.into(), model_calls: 1,
        cost_usd: 0.0, cached_tokens: 0, outcomes, started: 1, ended: 2 }
}

fn task_status(frames: &[Value]) -> Option<String> {
    frames.iter().rev().find(|frame| frame["kind"] == "task_completion")
        .and_then(|frame| frame["status"].as_str().map(str::to_owned))
}

fn outcomes() -> Value {
    json!({"outcomes":[{"id":"digest","description":"Inbox digest file","kind":"artifact","verify":"outputs/digest.md exists"}]})
}

/// Runs the scripted turn and closes its request. Returns the request id.
fn run_and_close(fixture: &Fixture, replies: Vec<AssistantMessage>) -> String {
    let host = fixture.tools(main_persona(Value::Null));
    let model = ScriptedModel::new(replies);
    let (_, frames) = fixture.run(&model, &host);
    let status = turn_status(false, "completed", task_status(&frames).as_deref());
    finish_turn(&fixture.db, CHAT, &fixture.turn, 0, "main", status, now_ms());
    ui_task_completion::scope(&fixture.db, &fixture.turn).unwrap()
}

#[test]
fn a_skill_read_is_a_use_that_succeeds_when_later_evidence_is_verified() {
    let fixture = Fixture::new();
    let (_directory, store) = installed(&fixture);
    let record = install_skill(&fixture, "Write outputs/digest.md.");
    let request = run_and_close(&fixture, vec![
        tool_calls_reply([tool_call("record-1", "record_required_outcomes", outcomes())]),
        tool_calls_reply([tool_call("skill-1", "skill_read", json!({"name":"digest"}))]),
        tool_calls_reply([tool_call("write-1", "write_file", json!({"path":"outputs/digest.md","content":"# Digest\n"}))]),
        tool_calls_reply([tool_call("evidence-1", "record_outcome_evidence",
            json!({"outcome_id":"digest","reference":"workspace/outputs/digest.md"}))]),
        text_reply("Saved the digest as outputs/digest.md."),
    ]);
    let used = store.skill_use("digest", &request).unwrap().expect("the read is a use");
    assert_eq!((used.revision, used.success), (record.revision, Some(true)));
    let events = store.events(&request, 0, 100).unwrap();
    let entry = events.iter().find(|event| event.kind == JournalKind::SkillUsed).expect("skill_used is journaled");
    assert_eq!(entry.body, skill_used_body("digest", record.revision, "skill-1", "skill_read"));
    let write = events.iter().find(|event| event.body["call_id"] == "write-1" && event.kind == JournalKind::Tool).unwrap();
    assert_eq!(write.body["produced"], json!(["workspace/outputs/digest.md"]));
    assert!(entry.seq < write.seq);
}

#[test]
fn evidence_produced_before_the_read_does_not_make_the_use_a_success() {
    let fixture = Fixture::new();
    let (_directory, store) = installed(&fixture);
    install_skill(&fixture, "Write outputs/digest.md.");
    let request = run_and_close(&fixture, vec![
        tool_calls_reply([tool_call("record-1", "record_required_outcomes", outcomes())]),
        tool_calls_reply([tool_call("write-1", "write_file", json!({"path":"outputs/digest.md","content":"# Digest\n"}))]),
        tool_calls_reply([tool_call("evidence-1", "record_outcome_evidence",
            json!({"outcome_id":"digest","reference":"workspace/outputs/digest.md"}))]),
        // The old alias is a read too.
        tool_calls_reply([tool_call("skill-1", "load_skill", json!({"name":"digest"}))]),
        text_reply("Saved the digest as outputs/digest.md."),
    ]);
    assert_eq!(store.run(&request).unwrap().unwrap().status, "verified");
    assert_eq!(store.skill_use("digest", &request).unwrap().unwrap().success, Some(false));
}

#[test]
fn blocked_work_keeps_verified_artifact_credit_without_workflow_success() {
    let fixture = Fixture::new();
    let (_directory, store) = installed(&fixture);
    install_skill(&fixture, "Write outputs/digest.md.");
    let mut contract = outcomes();
    contract["outcomes"].as_array_mut().unwrap().push(json!({
        "id":"submit","description":"Submit the finished form","kind":"action","verify":"site confirmation"
    }));
    let request = run_and_close(&fixture, vec![
        tool_calls_reply([tool_call("record-1", "record_required_outcomes", contract)]),
        tool_calls_reply([tool_call("skill-1", "skill_read", json!({"name":"digest"}))]),
        tool_calls_reply([tool_call("write-1", "write_file", json!({"path":"outputs/digest.md","content":"# Digest\n"}))]),
        tool_calls_reply([tool_call("evidence-1", "record_outcome_evidence",
            json!({"outcome_id":"digest","reference":"workspace/outputs/digest.md"}))]),
        text_reply("The file is ready. The submission remains open."),
        text_reply("The file is ready. The submission remains open."),
        text_reply("The file is ready. The submission remains open."),
    ]);
    let summary = summary("blocked", vec![
        OutcomeStatus { id: "digest".into(), status: "verified".into() },
        OutcomeStatus { id: "submit".into(), status: "blocked".into() },
    ]);
    decide(&fixture.db, &store, &request, &summary).unwrap();
    assert_eq!(store.skill_use("digest", &request).unwrap().unwrap().success, None);
    let events = journal(&store, &request).unwrap();
    let outcomes = outcome_evidence(&fixture.db, &request, &summary).unwrap();
    let verified = verified_after_read(&outcomes, &evidence_positions(&events),
        skill_read_positions(&events).get("digest").copied());
    assert_eq!(verified.keys().map(String::as_str).collect::<Vec<_>>(), ["digest"]);
}

#[test]
fn legacy_and_inconclusive_scores_do_not_degrade_a_skill() {
    let fixture = Fixture::new();
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteLearning::open(&directory.path().join("learning.sqlite")).unwrap();
    let record = install_skill(&fixture, "Version one.");
    for n in 0..10 {
        let request = format!("legacy-{n}");
        store.record_skill_use("digest", record.revision, &request, n).unwrap();
        store.decide_skill_use("digest", &request, false).unwrap();
    }
    store.record_skill_use("digest", record.revision, "blocked", now_ms()).unwrap();
    decide(&fixture.db, &store, "blocked", &summary("blocked", vec![])).unwrap();
    assert_eq!(store.skill_use("digest", "blocked").unwrap().unwrap().success, None);
    assert!(!ui_skills::owned(&fixture.db).unwrap().get("digest").unwrap().unwrap().degraded);
    assert_eq!(store.recent_skill_results("digest", record.revision, 10).unwrap().len(), 10);
    assert!(store.recent_assessed_skill_results("digest", record.revision, 10).unwrap().is_empty());
}

#[test]
fn a_learned_python_skill_is_offered_when_the_turn_has_shell() {
    let fixture = Fixture::new();
    let files = Map::from([
        ("SKILL.md".to_owned(), b"---\nname: report\ndescription: Build the weekly report.\nmetadata:\n  required_resources: [scripts/report.py]\n---\nRun `python3 scripts/report.py`.".to_vec()),
        ("scripts/report.py".to_owned(), b"print('report')\n".to_vec()),
    ]);
    let package = Package::from_files("report", files).unwrap();
    let record = ui_skills::owned(&fixture.db).unwrap().install(&package, "learned", None).unwrap();
    assert!(record.required_runtimes.contains("python"));
    let persona = main_persona(Value::Null);
    let names = |shell| ui_skills::model_catalog_for(&fixture.db, &persona, shell).unwrap()
        .into_iter().map(|(name, _)| name).collect::<Vec<_>>();
    assert!(names(false).is_empty());
    assert_eq!(names(true), ["report"]);
    assert!(ui_skills::load_for_model(&fixture.db, &persona, "report", false).is_err());
    let loaded = ui_skills::load_for_model(&fixture.db, &persona, "report", true).unwrap();
    assert!(loaded.text.contains("skills/report/scripts/report.py"), "{}", loaded.text);
    assert_eq!(loaded.revision, record.revision);
    assert_eq!(ui_skills::resource(&fixture.db, &persona, "skills/report/scripts/report.py", true).unwrap(), "print('report')\n");
    assert!(ui_skills::resource(&fixture.db, &persona, "skills/report/scripts/report.py", false).is_err());
    assert!(ui_skills::context(&fixture.db, &persona, true).unwrap().contains("\"report\""));
    assert!(!ui_skills::context(&fixture.db, &persona, false).unwrap().contains("\"report\""));
    // A runtime the shell cannot provide stays filtered.
    let mut other = record.clone();
    other.required_runtimes.insert("ruby".into());
    assert!(!ui_skills::runtimes_available(&other, true));
    assert!(ui_skills::runtimes_available(&record, true) && !ui_skills::runtimes_available(&record, false));
}
