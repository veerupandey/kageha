use super::{
    begin, continuation_context, settle, state, CONTINUATION_NOTE, MAX_CONTINUATION_TOKENS,
};
use crate::{runtime_host, ui_job_controls, ui_persistence, ui_task_completion, webui};
use kageha_runtime::lifecycle::{Completion, RunRecord, RunSpec, RunState};
use kageha_workflow::completion::Contract;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::Path;

#[test]
fn goal_progress_prepares_another_read_only_turn_for_the_original_objective() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);",
    ).unwrap();
    webui::initialize(&db).unwrap();

    let chat = "ads-review";
    let request = "first-read";
    let turn = webui::turn_id(chat, request);
    let objective = "Verify spending and search terms for both campaigns, read-only.";
    begin(&db, chat, &turn, objective).unwrap();
    let observation = json!({"matches":[{"text":"Target A CA$10.00"}]}).to_string();
    let read = json!({"id":"read-targets","name":"browser_inspect","arguments":{"selector":"tr"}});
    let write = json!({"id":"save-evidence","name":"write_file","arguments":{"path":"outputs/targets.md","content":"Target A CA$10.00"}});
    let checkpoint = json!([
        {"role":"system","content":"Keep the browser read-only."},
        {"role":"user","content":objective},
        {"role":"assistant","tool_calls":[read]},
        {"role":"tool","tool_call_id":"read-targets","content":observation},
        {"role":"assistant","tool_calls":[write]},
        {"role":"tool","tool_call_id":"save-evidence","content":"Saved the evidence file"}
    ]);
    db.execute(
        "INSERT INTO ui_turn_checkpoints(turn_id,messages,calls,phase,updated,step,state)
         VALUES (?1,?2,'[]','ready',0,'gate','{}')",
        params![turn, checkpoint.to_string()],
    )
    .unwrap();
    webui::insert_event(
        &db,
        chat,
        &turn,
        "tool_card",
        json!({
            "id":"read-targets", "name":"browser_inspect", "status":"done",
            "result_preview":observation
        }),
    )
    .unwrap();

    let mut configuration = json!({
        "agent_mode":"goal",
        "browser_constraints":{"read_script_tabs":["ads-tab"]}
    });
    ui_persistence::admit(&db, &turn, &mut configuration).unwrap();
    let spec = runtime_host::spec(
        Path::new("."),
        chat,
        request,
        &turn,
        "read-ads",
        objective,
        0,
        None,
        None,
        vec![json!({"role":"user","content":objective})],
        configuration.clone(),
        8,
    );
    let db = crate::agent_host::DatabaseState::open(db).unwrap();
    let update = super::update(
        &db,
        chat,
        &turn,
        &json!({
            "status":"progress", "evidence":["The display shows one verified target", "read-targets"],
            "reason":"The first target is verified. Read both search term reports next."
        }),
    )
    .unwrap();
    assert_eq!(update["evidence"], json!(["read-targets"]));
    let run = RunRecord {
        spec,
        state: RunState::Failed,
        revision: 1,
        lease: None,
        cancel_requested: false,
        completion: Some(Completion {
            state: RunState::Failed,
            result: json!({
                "native_status":"unverified", "task_completion_status":"goal_progress",
                "message":"Verified the first target. Reading the search term reports next."
            }),
        }),
    };

    let db = db.lock().unwrap();
    settle(&db, &run).unwrap();
    let goal = state(&db, chat).unwrap().unwrap();
    assert_eq!(goal["state"], "active");
    assert_eq!(goal["turns"], 2);
    let next_turn = goal["turn"].as_str().unwrap();
    assert_ne!(next_turn, turn);
    let raw: String = db
        .query_row(
            "SELECT spec FROM ui_runtime_runs WHERE id=?1 AND state='prepared'",
            params![next_turn],
            |row| row.get(0),
        )
        .unwrap();
    let next: RunSpec = serde_json::from_str(&raw).unwrap();
    assert_eq!(next.objective, objective);
    assert_eq!(
        ui_task_completion::task_scope(&db, next_turn).unwrap(),
        turn
    );
    configuration["goal_continuation"] = json!(true);
    configuration["resume_checkpoint"] = json!(true);
    configuration["resumed_from_turn"] = json!(turn);
    configuration["resume_receipts"] = json!([{"call":write,"content":"Saved the evidence file"}]);
    assert_eq!(next.input["configuration"], configuration);
    let messages = next.input["messages"].as_array().unwrap();
    assert!(messages.starts_with(checkpoint.as_array().unwrap()));
    assert_eq!(messages.last().unwrap()["content"], CONTINUATION_NOTE);
    let receipts = configuration["resume_receipts"].as_array().unwrap();
    assert!(ui_job_controls::completed_receipt(receipts, &write).is_some());
    assert!(ui_job_controls::completed_receipt(receipts, &read).is_none());
}

#[test]
fn goal_progress_falls_back_to_new_host_recorded_evidence() {
    let chat = "ads-progress-fallback";
    let objective = "Verify both campaigns";
    let fixture = crate::audited_session_tests::Fixture::for_chat(chat);
    let db = &fixture.db;
    let turn = &fixture.turn;
    let record = |turn: &str, id: &str, name: &str, result: Value| {
        webui::insert_event(
            &db.lock().unwrap(),
            chat,
            turn,
            "tool_card",
            json!({
                "id":id,"name":name,"status":"done","result_preview":result.to_string()
            }),
        )
        .unwrap();
    };
    begin(&db.lock().unwrap(), chat, turn, objective).unwrap();
    let progress_with_prose = json!({"status":"progress","reason":"Continue verifying the reports.",
        "evidence":["The first report was verified."]});
    record(
        turn,
        "empty-page",
        "browser_read_script",
        json!({"results":[
            {"operation":"query","items":[],"next_offset":12},
            {"operation":"observe","text":["  "],"controls":[{"name":"Report"}]}
        ]}),
    );
    record(
        turn,
        "planning",
        "task_plan_update",
        json!({"status":"done"}),
    );
    assert_eq!(
        super::update(db, chat, turn, &progress_with_prose)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidInput
    );

    let artifact = json!({"status":"verified","outcome_id":"spend","path":"outputs/spend.md"});
    record(
        turn,
        "saved-artifact",
        "record_outcome_evidence",
        artifact.clone(),
    );
    let result = super::update(db, chat, turn, &progress_with_prose).unwrap();
    assert_eq!(result["evidence"], json!(["saved-artifact"]));

    let next = "next-report";
    begin(&db.lock().unwrap(), chat, next, objective).unwrap();
    record(
        next,
        "repeated-artifact",
        "record_outcome_evidence",
        artifact,
    );
    let progress_without_citation =
        json!({"status":"progress","reason":"Continue verifying the reports."});
    assert_eq!(
        super::update(db, chat, next, &progress_without_citation)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidInput
    );
    record(
        next,
        "new-report",
        "browser_read_script",
        json!({"results":[
            {"operation":"query","items":[{"text":"Target A CA$10.00"}]}
        ]}),
    );
    let result = super::update(db, chat, next, &progress_without_citation).unwrap();
    assert_eq!(result["evidence"], json!(["new-report"]));
}

#[test]
fn goal_checkpoints_compact_older_results_and_deduplicate_prior_receipts() {
    let current_read =
        json!({"role":"tool","tool_call_id":"current","content":"Exact target rows"});
    let write = json!({"id":"save","name":"write_file","arguments":{"path":"outputs/targets.md"}});
    let receipt = json!({"call":write,"content":"Saved the evidence file"});
    let mut checkpoint = vec![
        json!({"role":"system","content":"Keep the browser read-only."}),
        json!({"role":"system","content":"Keep the browser read-only."}),
        json!({"role":"user","content":"Verify both campaigns"}),
        json!({"role":"system","content":"Checkpoint summary for context. Old progress"}),
        json!({"role":"system","content":"Saved working plan for this Goal. Obsolete strategy"}),
        json!({"role":"user","content":CONTINUATION_NOTE}),
        json!({"role":"assistant","tool_calls":[write]}),
        json!({"role":"tool","tool_call_id":"save","content":"Saved the evidence file"}),
    ];
    for index in 0..7 {
        let id = format!("earlier-{index}");
        checkpoint.push(json!({"role":"assistant","tool_calls":[{
            "id":id,"name":"browser_inspect","arguments":{"offset":index}
        }]}));
        checkpoint.push(json!({"role":"tool","tool_call_id":id,"content":"a".repeat(32_768)}));
    }
    checkpoint.push(json!({"role":"assistant","tool_calls":[{
        "id":"current","name":"browser_inspect","arguments":{"offset":8}
    }]}));
    checkpoint.push(current_read.clone());
    let (messages, receipts) = continuation_context(
        &serde_json::to_string(&checkpoint).unwrap(),
        Some(std::slice::from_ref(&receipt)),
        "Verify both campaigns",
        &Contract::default(),
        "More target rows verified",
    )
    .unwrap();
    assert_eq!(receipts, vec![receipt]);
    assert!(messages.contains(&current_read));
    assert!(messages.iter().any(kageha_runtime::turn::is_compacted));
    assert!(!messages.iter().any(|message| message["content"] == "Saved working plan for this Goal. Obsolete strategy"));
    assert!(kageha_runtime::turn::estimate_tokens(&messages) <= MAX_CONTINUATION_TOKENS);
    assert_eq!(
        messages
            .iter()
            .filter(|message| message["content"] == CONTINUATION_NOTE)
            .count(),
        1
    );
    assert_eq!(
        messages
            .iter()
            .filter(|message| message["content"] == "Keep the browser read-only.")
            .count(),
        1
    );
}

#[test]
fn long_goal_rolls_over_complete_old_batches_and_never_loses_prior_receipts_or_current_strategy() {
    use kageha_runtime::turn::{estimate_tokens, plan_message};
    let objective = "Verify the full campaign history without sending browser input.";
    let write = json!({"id":"first-write","name":"write_file","arguments":{"path":"outputs/report.md"}});
    let write_content = "Verified first report";
    let recent_user = json!({"role":"user","content":"Use CAD throughout and keep the original date range."});
    let contract: Contract = serde_json::from_value(json!({
        "outcomes":[{"id":"report","description":"Verify the complete report","kind":"artifact"}],
        "evidence":[{"outcome_id":"report","reference":"outputs/report.md","turn":"original"}]
    })).unwrap();
    let mut messages = vec![
        json!({"role":"system","content":"Pinned read-only browser constraints."}),
        json!({"role":"user","content":"Old unrelated conversation".repeat(10_000)}),
        json!({"role":"user","content":objective}),
        recent_user.clone(),
        json!({"role":"assistant","tool_calls":[write.clone()]}),
        json!({"role":"tool","tool_call_id":"first-write","content":write_content}),
    ];
    let mut receipts = Vec::new();
    let long_argument = "query term".repeat(400);
    for turn in 0..16 {
        messages.push(plan_message(&format!("Plan revision {turn}")));
        let strategy = json!({"role":"assistant","content":format!("Current strategy {turn}: examine the remaining inputs.")});
        messages.push(strategy.clone());
        for row in 0..12 {
            let id = format!("read-{turn}-{row}");
            let second_id = format!("date-{turn}-{row}");
            messages.push(json!({"role":"assistant","tool_calls":[
                {"id":id,"name":"browser_inspect","arguments":{"text":long_argument}},
                {"id":second_id,"name":"browser_inspect","arguments":{"selector":".date"}}
            ]}));
            messages.push(json!({"role":"tool","tool_call_id":id,"content":format!("Exact verified row {row}")}));
            messages.push(json!({"role":"tool","tool_call_id":second_id,"content":"Nov 2026"}));
        }
        let (next, saved) = continuation_context(
            &serde_json::to_string(&messages).unwrap(), Some(&receipts), objective, &contract,
            &format!("Window {turn} verified. Continue with the next window."),
        ).unwrap();
        assert!(estimate_tokens(&next) <= MAX_CONTINUATION_TOKENS);
        assert!(next.iter().any(|message| message["content"] == objective));
        assert!(next.contains(&recent_user));
        assert!(next.contains(&strategy));
        assert!(next.contains(&plan_message(&format!("Plan revision {turn}"))));
        assert!(next.iter().any(|message| message["content"].as_str().is_some_and(|text| text.contains("outputs/report.md"))));
        assert!(next.iter().any(|message| message["tool_call_id"] == format!("read-{turn}-11") && message["content"] == "Exact verified row 11"));
        assert!(next.iter().any(|message| message["tool_call_id"] == format!("date-{turn}-11") && message["content"] == "Nov 2026"));
        assert_eq!(saved, [json!({"call":write,"content":write_content})]);
        for (index, message) in next.iter().enumerate() {
            if let Some(calls) = message["tool_calls"].as_array() {
                for (offset, call) in calls.iter().enumerate() {
                    assert_eq!(next[index + offset + 1]["tool_call_id"], call["id"]);
                }
            }
        }
        messages = next;
        receipts = saved;
    }
    assert!(!messages.iter().any(|message| message["tool_call_id"] == "first-write"));
    assert!(ui_job_controls::completed_receipt(&receipts, &write).is_some());
}

#[test]
fn goal_does_not_restart_if_exact_action_receipts_do_not_fit() {
    let write = json!({"id":"write","name":"write_file","arguments":{"path":"outputs/report.md"}});
    let prior = vec![json!({"call":write,"content":"x".repeat(super::MAX_CONTINUATION_RECEIPT_BYTES)})];
    assert_eq!(continuation_context("[]", Some(&prior), "Write the report", &Contract::default(), "Checkpoint").unwrap_err(),
        "The goal reached the size limit for saved action receipts.");
}

#[test]
fn goal_recovers_from_two_fenced_restarts_and_resets_the_cap_after_progress() {
    let chat = "goal-restart-limit";
    let objective = "Verify unfinished results after the bridge returns.";
    let request = "first-attempt";
    let turn = webui::turn_id(chat, request);
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);").unwrap();
    webui::initialize(&db).unwrap();
    let mut configuration = json!({"agent_mode":"goal"});
    ui_persistence::admit(&db, &turn, &mut configuration).unwrap();
    begin(&db, chat, &turn, objective).unwrap();
    let mut spec = runtime_host::spec(Path::new("."), chat, request, &turn,
        "main", objective, 0, None, None, vec![json!({"role":"user","content":objective})], configuration, 8);
    for (index, interrupted) in [true, false, true, true, true].into_iter().enumerate() {
        let projected_state = if interrupted { RunState::Interrupted } else { RunState::Failed };
        let native = if interrupted { "interrupted" } else { "unverified" };
        db.execute("UPDATE native_chat_turns SET status=? WHERE chat_id=? AND request_id=?", params![native,chat,spec.request]).unwrap();
        db.execute("INSERT INTO ui_turn_checkpoints(turn_id,messages,calls,phase,updated,step,state)
            VALUES (?1,?2,'[]','ready',0,'model','{}')", params![spec.turn,spec.input["messages"].to_string()]).unwrap();
        if !interrupted {
            webui::insert_event(&db, chat, &spec.turn, "tool_card", json!({
                "id":"new-report","name":"read_file","status":"done","result_preview":"Fenced continuation verified the report."
            })).unwrap();
        }
        let result = if interrupted { json!({"goal_restart_checkpoint":true,"native_status":native}) }
            else { json!({"native_status":native,"task_completion_status":"budget_limited"}) };
        let run = RunRecord { spec, state: projected_state, revision: 1, lease: None, cancel_requested: false,
            completion: Some(Completion { state: projected_state, result }) };
        settle(&db, &run).unwrap();
        let goal = state(&db, chat).unwrap().unwrap();
        if index == 4 {
            assert_eq!(goal["state"], "paused");
            assert_eq!(goal["turn"], run.spec.turn);
            assert!(goal["reason"].as_str().unwrap().contains("runtime connection keeps failing"));
            break;
        }
        assert_eq!(goal["state"], "active");
        let next: String = db.query_row("SELECT spec FROM ui_runtime_runs WHERE id=? AND state='prepared'",
            [goal["turn"].as_str().unwrap()], |row| row.get(0)).unwrap();
        spec = serde_json::from_str(&next).unwrap();
        assert_eq!(spec.input["configuration"]["request_budget_id"], turn);
        assert_eq!(spec.input["configuration"]["goal_restart_attempts"], [json!(1), Value::Null, json!(1), json!(2)][index]);
        assert_eq!(spec.objective, objective);
    }
}
