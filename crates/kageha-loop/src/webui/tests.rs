use super::*;
    #[test]
    fn lean_autonomous_sends_no_coaching_and_never_downgrades_after_tool_error() {
        use crate::{audited_session_tests::{Fixture, main_persona}, native_chat::{self, ToolHost}, ui_prompt_budget::Profile};
        use kageha_runtime::test_support::{ScriptedModel, text_reply, tool_call, tool_calls_reply};
        let fixture = Fixture::for_turn("lean-autonomous", "Read missing.txt and report the result", 2);
        let host = fixture.tools(main_persona(Value::Null));
        let prompt = crate::ui_prompt::for_turn(&host, Profile::Lean).unwrap();
        let model = ScriptedModel::new([
            tool_calls_reply([tool_call("missing", "read_file", json!({"path":"missing.txt"}))]),
            text_reply("missing.txt does not exist."),
        ]);
        let mut completion = Value::Null;
        let mut failed_result = None;
        let result = native_chat::execute_hosted_with_profile(&fixture.project,
            crate::turn::Start { version:1, max_model_calls:2, messages:vec![
                json!({"role":"user","content":"Read missing.txt and report the result"}), prompt.clone()] },
            &model, &host, &fixture.cancel, Profile::Lean, |frame| {
                crate::ui_turn_checkpoints::observe(&fixture.db, &fixture.turn, &host, frame)?;
                if frame["kind"] == "task_completion" { completion = frame.clone(); }
                if frame["kind"] == "tool_results" {
                    failed_result = frame["results"].as_array().unwrap().first().cloned();
                }
                Ok(())
            });
        assert_eq!(result.as_ref().unwrap(), "missing.txt does not exist.");
        assert_eq!(failed_result.unwrap()["is_error"], true);
        let requests = model.requests();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            let systems: Vec<_> = request.messages.iter().filter(|message| message["role"] == "system").collect();
            assert!(systems.contains(&&prompt));
            for message in systems {
                let content = message["content"].as_str().unwrap();
                assert!(message == &prompt || content.starts_with("[meter] "), "injected coaching: {content}");
                for forbidden in [crate::ui_prompt::GUIDED_NOTE, "final model call", "Restated plan", "Wrap up", "verified result and any remaining work", "Take it, or finish"] {
                    assert!(!content.contains(forbidden), "unexpected coaching: {content}");
                }
            }
        }
        assert!(requests[1].messages.iter().any(|message| message["role"] == "tool"
            && message["tool_call_id"] == "missing" && message["is_error"] == true));
        let status = super::execute::result_status(&result, false, &completion);
        assert_eq!(status, "completed");
        // Failed cards remain visible beside the model's completed answer.
        let db = fixture.db.lock().unwrap();
        let card = json!({"id":"missing","name":"read_file","status":"failed","result_preview":"missing.txt does not exist"});
        super::insert_event(&db, &fixture.chat, &fixture.turn, "tool_card", card.clone()).unwrap();
        crate::runtime_host::publish_done(&db, &fixture.chat, &fixture.turn, status,
            &json!({"message":result.unwrap(),"task_completion_status":completion["status"]})).unwrap();
        assert_eq!(super::native_tool_card(1, &card)["status"], "failed");
        let done: String = db.query_row("SELECT payload FROM ui_events WHERE turn_id=? AND event='done'", [&fixture.turn], |row| row.get(0)).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&done).unwrap()["status"], "success");
        drop(db);
        assert!(host.specs().iter().any(|tool| tool["function"]["name"] == "read_file"));
    }

    #[test]
    fn guided_profile_runs_with_full_autonomy_and_concise_guidance() {
        use crate::{audited_session_tests::{Fixture, main_persona}, native_chat::{self, ToolHost}, ui_prompt_budget::{self, Profile}};
        use kageha_runtime::test_support::{ScriptedModel, text_reply, tool_call, tool_calls_reply};
        let fixture = Fixture::for_turn("guided-autonomy", "Discover tools and write a note", 4);
        let host = fixture.tools(main_persona(Value::Null));
        let prompt = crate::ui_prompt::for_turn(&host, Profile::Guided).unwrap();
        let model = ScriptedModel::new([
            tool_calls_reply([tool_call("discover", "discover_capabilities", json!({"query":"knowledge_list"}))]),
            tool_calls_reply([tool_call("write", "write_file", json!({"path":"outputs/note.md","content":"Authorized note"}))]),
            text_reply("Saved outputs/note.md."),
        ]);
        let result = native_chat::execute_hosted_with_profile(&fixture.project,
            crate::turn::Start { version:1, max_model_calls:4, messages:vec![
                json!({"role":"user","content":"Discover tools and write outputs/note.md with Authorized note"}), prompt.clone()] },
            &model, &host, &fixture.cancel, Profile::Guided, |_| Ok(())).unwrap();
        assert_eq!(result, "Saved outputs/note.md.");
        assert_eq!(std::fs::read_to_string(fixture.workspace_root().join("outputs/note.md")).unwrap(), "Authorized note");
        let requests = model.requests();
        assert_eq!(requests.len(), 3);
        let offered = &requests[0].tools;
        assert!(!offered.is_empty());
        assert!(offered.iter().all(ui_prompt_budget::guided_core_tool));
        let full = host.specs();
        assert!(offered.len() < full.iter().filter(|tool| ui_prompt_budget::core_tool(tool)).count());
        assert!(offered.len() < full.iter().filter(|tool| ui_prompt_budget::guided_core_tool(tool)).count());
        assert!(offered.iter().any(|tool| tool["function"]["name"] == "write_file"));
        assert!(!offered.iter().any(|tool| tool["function"]["name"] == "browser"));
        for request in &requests {
            let systems: Vec<_> = request.messages.iter().filter(|message| message["role"] == "system").collect();
            assert_eq!(systems.iter().filter(|message| message["content"].as_str().unwrap().contains(crate::ui_prompt::GUIDED_NOTE)).count(), 1);
            assert_eq!(prompt["content"].as_str().unwrap().matches(crate::ui_prompt::GUIDED_NOTE).count(), 1);
            assert!(systems.iter().all(|message| **message == prompt || message["content"].as_str().unwrap().starts_with("[meter] ")));
        }
        assert!(requests[1].messages.iter().any(|message| message["role"] == "tool" && message["tool_call_id"] == "discover"
            && message["is_error"] == false));
        let db = fixture.db.lock().unwrap();
        let approvals: i64 = db.query_row("SELECT count(*) FROM ui_approvals WHERE turn_id=?", [&fixture.turn], |row| row.get(0)).unwrap();
        assert_eq!(approvals, 0, "authorized calls must not invent approval gates");
        let prompts: i64 = db.query_row("SELECT count(*) FROM ui_events WHERE turn_id=? AND event='event' AND json_extract(payload,'$.kind')='approval_required'",
            [&fixture.turn], |row| row.get(0)).unwrap();
        assert_eq!(prompts, 0);
    }

    #[test]
    fn scheduled_cards_report_preparation_without_claiming_execution() {
        let call = serde_json::json!({"id":"read-1","name":"web_fetch","arguments":{"url":"https://example.test"}});
        let card = super::scheduled_tool_card(&call);
        assert_eq!(card["status"], "pending");
        assert_eq!(card["id"], "read-1");
        assert_eq!(super::scheduled_activity_label(&[call]), "Preparing to check sources…");
        let spawn = serde_json::json!({"id":"worker-1","name":"agent_spawn","arguments":{"title":"Review","objective":"Check sources"}});
        assert_eq!(super::scheduled_tool_card(&spawn)["subagent_graph"][0]["status"], "pending");
        assert_eq!(super::scheduled_activity_label(&[spawn]), "Preparing delegated work…");
        assert_eq!(super::scheduled_activity_label(&[serde_json::json!({"name":"browser_click"}), serde_json::json!({"name":"read_file"})]), "Preparing tool actions…");
        assert!(super::event_label("tools_dispatched").is_none());
    }

    #[test]
    fn browser_cards_preserve_dispatch_certainty_on_replay() {
        for (code, phase, expected) in [
            ("select_option_unavailable", "not_dispatched", "failed"),
            ("action_receipt_pending", "not_dispatched", "blocked"),
            ("form_refresh_required", "not_dispatched", "blocked"),
            ("browser_handoff_pending", "not_dispatched", "blocked"),
            ("browser_user_control", "not_dispatched", "blocked"),
            ("action_outcome_uncertain", "uncertain", "unconfirmed"),
        ] {
            let output = format!("Tool failed: {}", serde_json::json!({"error_code":code,"execution_phase":phase}));
            let old = serde_json::json!({"name":"browser_select","status":"failed","result_preview":output});
            let replay = super::native_tool_card(42, &old);
            assert_eq!(replay["status"], expected);
            assert_eq!(replay["result_preview"], output);
            assert_eq!(replay["attempt_id"], "native-42");
        }
        let clipped = r#"{"status": "error", "error_code": "browser_receipt_pending", "summary": "truncat"#;
        for (name, status, output, expected) in [
            ("browser_fill", "error", clipped.to_owned(), "blocked"),
            ("browser", "error", clipped.to_owned(), "blocked"),
            ("browser_secret", "error", r#"{"error_code":"action_outcome_uncertain"}"#.to_owned(), "unconfirmed"),
            ("browser_fill", "error", format!("Example: {clipped}"), "error"),
            ("browser_fill", "completed", clipped.to_owned(), "completed"),
            ("bash", "error", clipped.to_owned(), "error"),
            ("browser_fill", "error", r#"{"status":"error","error_code":"execution_failed"}"#.to_owned(), "error"),
        ] {
            let old = json!({"name":name,"status":status,"error_preview":output});
            assert_eq!(super::native_tool_card(42, &old)["status"], expected);
        }
        for (result, status) in [
            (json!({"error_code":"combobox_commit_evidence_unassociated","manual_handoff":{"state":"waiting"}}), "blocked"),
            (json!({"error_code":"combobox_commit_evidence_unassociated","manual_handoff":{"state":"deferred"}}), "failed"),
            (json!({"status":"blocked","error_code":"combobox_results_stale","selection_sent":false}), "blocked"),
            (json!({"error_code":"action_outcome_uncertain","manual_handoff":{"state":"waiting"}}), "unconfirmed"),
        ] {
            let card = json!({"name":"browser_select","status":"failed","result_preview":result.to_string()});
            assert_eq!(super::native_tool_card(42, &card)["status"], status);
        }
    }

    #[test]
    fn native_tool_output_replays_with_chat_scoped_details() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE ui_events(sequence INTEGER PRIMARY KEY, chat_id TEXT, event TEXT, payload TEXT)").unwrap();
        let card = serde_json::json!({"id":"search","name":"memory_search","status":"done","result_preview":"{\"value\":[]}"});
        db.execute("INSERT INTO ui_events VALUES (1, 'chat-one', 'tool_card', ?)", [card.to_string()]).unwrap();

        let frame = super::event_frame(1, "turn", "tool_card", &card);
        let id = frame["tool_card"]["attempt_id"].as_str().unwrap();
        assert_eq!(super::native_tool_details(&db, "chat-one", id).unwrap().unwrap()["result"], card["result_preview"]);
        assert!(super::native_tool_details(&db, "chat-two", id).unwrap().is_none());
        assert!(super::native_tool_card(2, &serde_json::json!({"status":"running"}))["attempt_id"].is_null());
        let recovery = serde_json::json!({"recovery":{"recovered":true,"reason":"research_response_too_large","attempted_backends":["http","chromium"]},"text":"x".repeat(9000)});
        let recovered = super::native_tool_card(3, &serde_json::json!({"name":"web_fetch","status":"done","result_preview":recovery.to_string()}));
        assert_eq!(recovered["researchRecovery"]["recovered"], true);
        assert_eq!(recovered["researchRecovery"]["attemptedBackends"], serde_json::json!(["http","chromium"]));

        // Unified `browser` and `browser_secret` cards include safe non-secret args_preview.
        let browser_call = serde_json::json!({
            "id": "b1",
            "name": "browser",
            "arguments": {
                "action": "run",
                "mode": "signed_in",
                "url": "https://www.linkedin.com/jobs/123?token=super-secret",
                "input": { "click": "Apply Now", "fill": { "selector": "#pw", "value": "top-secret-pw" } }
            }
        });
        let scheduled = super::scheduled_tool_card(&browser_call);
        let preview = scheduled["args_preview"].as_str().expect("browser args_preview");
        assert!(preview.contains("\"action\":\"run\""));
        assert!(preview.contains("\"mode\":\"signed_in\""));
        assert!(preview.contains("https://www.linkedin.com"));
        assert!(!preview.contains("super-secret"));
        assert!(!preview.contains("top-secret-pw"));

        let secret_call = serde_json::json!({
            "id": "s1",
            "name": "browser_secret",
            "arguments": { "operation": "fill_credential", "secret_handle": "h-123", "value": "never-leak" }
        });
        let secret_card = super::scheduled_tool_card(&secret_call);
        let secret_preview = secret_card["args_preview"].as_str().expect("browser_secret args_preview");
        assert_eq!(secret_preview, "{\"operation\":\"fill_credential\"}");
        assert_eq!(super::scheduled_activity_label(&[browser_call]), "Preparing browser action…");

        // Non-browser tools get safe bounded captions with secrets/query strings stripped.
        let fetch_card = super::scheduled_tool_card(&serde_json::json!({
            "id": "f1",
            "name": "web_fetch",
            "arguments": { "url": "https://docs.example.com/guide/arch?api_key=leak-me#frag" }
        }));
        let fetch_preview = fetch_card["args_preview"].as_str().expect("web_fetch args_preview");
        assert!(fetch_preview.contains("https://docs.example.com/guide/arch"));
        assert!(!fetch_preview.contains("leak-me"));

        let shell_card = super::scheduled_tool_card(&serde_json::json!({
            "id": "sh1",
            "name": "shell",
            "arguments": { "command": "API_TOKEN=secret123 curl -H 'Authorization: Bearer tok999' https://api.test\necho second" }
        }));
        let shell_preview = shell_card["args_preview"].as_str().expect("shell args_preview");
        assert!(shell_preview.contains("API_TOKEN=[REDACTED]"));
        assert!(shell_preview.contains("Bearer [REDACTED]"));
        assert!(!shell_preview.contains("secret123"));
        assert!(!shell_preview.contains("tok999"));
        assert!(!shell_preview.contains("second"));

        let spawn_card = super::scheduled_tool_card(&serde_json::json!({
            "id": "sp1",
            "name": "agent_spawn",
            "arguments": { "title": "Architecture audit", "agent_id": "reviewer", "objective": "Inspect Kageha router" }
        }));
        let spawn_preview = spawn_card["args_preview"].as_str().expect("agent_spawn args_preview");
        assert!(spawn_preview.contains("Architecture audit"));
        assert!(spawn_preview.contains("Inspect Kageha router"));
    }

    #[test]
    fn spawned_worker_metadata_survives_large_result_and_replay() {
        let job = serde_json::json!({"id":"job-123","objective":"Review the code","state":"queued",
            "spec":{"persona_id":"reviewer"},"details":"x".repeat(10_000)});
        let payload = serde_json::json!({"id":"call-1","name":"agent_spawn","status":"done","result_preview":job.to_string()});
        let card = super::event_frame(1, "turn", "tool_card", &payload)["tool_card"].clone();
        assert_eq!(card["subagent_graph"][0], serde_json::json!({"id":"job-123","job_id":"job-123",
            "name":"reviewer","task":"Review the code","status":"queued"}));
        assert_eq!(card["result_preview"], payload["result_preview"]);
        let titled = super::native_tool_card(2, &serde_json::json!({"name":"agent_spawn","status":"done","result_preview":serde_json::json!({"id":"job-123","objective":"Review the code","title":"Review","state":"running","spec":{"persona_id":"reviewer"}}).to_string()}));
        assert_eq!(titled["subagent_graph"][0]["name"], "Review");
        let failed = super::native_tool_card(2, &serde_json::json!({"name":"agent_spawn","status":"failed","result_preview":job.to_string()}));
        assert!(failed["subagent_graph"].is_null());
    }

    fn events_db() -> Database {
        events_db_from(Connection::open_in_memory().unwrap())
    }

    fn events_db_from(connection: Connection) -> Database {
        connection.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);").unwrap();
        initialize(&connection).unwrap();
        connection.execute("INSERT INTO ui_sessions(id,title,created_at,updated_at) VALUES ('chat','fixture',0,0)", []).unwrap();
        crate::agent_host::DatabaseState::open(connection).unwrap()
    }

    #[cfg(all(feature = "computer", target_os = "macos"))]
    #[test]
    fn live_messages_project_one_pair_even_when_input_transcription_arrives_late() {
        let dir = tempfile::tempdir().unwrap();
        let db = events_db_from(Connection::open(dir.path().join("chat.sqlite")).unwrap());
        db.lock().unwrap().execute_batch("CREATE UNIQUE INDEX live_request ON native_chat_turns(chat_id,request_id)").unwrap();
        let persona = json!({"id":"main","name":"Kageha"});
        live_message(&db, "chat", "live-test", &persona, "assistant", "Done").unwrap();
        live_message(&db, "chat", "live-test", &persona, "user", "Switch tabs").unwrap();
        let conn = db.lock().unwrap();
        let snapshot = session(&conn, "chat").unwrap().unwrap();
        assert_eq!(snapshot["messages"][0]["text"], "Switch tabs");
        assert_eq!(snapshot["messages"][1]["text"], "Done");
        assert_eq!(snapshot["messages"][1]["speaker"]["id"], "main");
        assert_eq!(snapshot["turns"].as_array().unwrap().len(), 1);
        assert!(snapshot["active_turn"].is_null());
    }

    #[test]
    fn startup_backfills_only_missing_terminal_events() {
        let db = events_db();
        let connection = db.lock().unwrap();
        connection.execute_batch(
            "INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES
             ('chat','existing','first request','saved answer','completed'),
             ('chat','missing','second request','partial answer','interrupted'),
             ('chat','active','third request',NULL,'running');",
        ).unwrap();
        let existing = turn_id("chat", "existing");
        let missing = turn_id("chat", "missing");
        let active = turn_id("chat", "active");
        insert_event(&connection, "chat", &existing, "done", json!({"message":"original completion"})).unwrap();
        insert_event(&connection, "chat", &existing, "event", json!({"kind":"worker_finished"})).unwrap();

        initialize(&connection).unwrap();
        initialize(&connection).unwrap();

        let mut terminal = connection.prepare(
            "SELECT payload FROM ui_events WHERE chat_id='chat' AND turn_id=? AND event='done' ORDER BY sequence",
        ).unwrap();
        let events = |statement: &mut rusqlite::Statement<'_>, turn: &str| -> Vec<Value> {
            statement.query_map([turn], |row| row.get::<_, String>(0)).unwrap()
                .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
                .collect()
        };
        assert_eq!(events(&mut terminal, &existing)[0]["message"], "original completion");
        assert_eq!(events(&mut terminal, &existing).len(), 1);
        let recovered = events(&mut terminal, &missing);
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0]["message"], "partial answer");
        assert_eq!(recovered[0]["failure_code"], "runtime_disconnected");
        assert!(events(&mut terminal, &active).is_empty());
    }

    #[test]
    fn session_pages_skip_erased_chats_before_paginating() {
        let dir = tempfile::tempdir().unwrap();
        let db = events_db_from(Connection::open(dir.path().join("chat.sqlite")).unwrap());
        let connection = db.lock().unwrap();
        connection.execute_batch(
            "INSERT INTO ui_sessions(id,title,created_at,updated_at) VALUES
                 ('erased-newest','Erased draft',0,5), ('recent','Recent chat',0,4),
                 ('internal','Internal chat',0,3), ('erased-middle','Erased chat',0,2),
                 ('archived','Archived chat',0,1);
             INSERT INTO ui_internal_sessions VALUES ('internal');
             INSERT INTO ui_session_flags(chat_id,pinned,archived) VALUES ('archived',0,1);",
        ).unwrap();
        let journal = crate::ui_approvals::owned(&connection).unwrap();
        for chat in ["erased-newest", "erased-middle"] {
            journal.erase_session(chat).unwrap();
        }
        initialize(&connection).unwrap();

        let first = sessions_page(&connection, 2, 0).unwrap();
        assert_eq!(first["sessions"][0]["session_id"], "recent");
        assert_eq!(first["sessions"][1]["session_id"], "archived");
        assert_eq!(first["sessions"][1]["archived"], true);
        assert!(first["sessions"][0].get("messages").is_none());
        assert_eq!(first["next_offset"], 2);
        let second = sessions_page(&connection, 2, 2).unwrap();
        assert_eq!(second["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(second["sessions"][0]["session_id"], "chat");
        assert!(second["next_offset"].is_null());
        assert!(session(&connection, "erased-newest").unwrap().is_none());
        assert!(session(&connection, "recent").unwrap().is_some());
    }

    #[test]
    fn lightweight_projection_returns_latest_status_without_history_dependencies() {
        let dir = tempfile::tempdir().unwrap();
        let db = events_db_from(Connection::open(dir.path().join("chat.sqlite")).unwrap());
        let c = db.lock().unwrap();
        for index in 0..125 {
            c.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,answer,status) VALUES ('chat',?,'Request',?,'completed')",
                params![format!("request-{index}"), "answer".repeat(1000)]).unwrap();
        }
        let full = session(&c,"chat").unwrap().unwrap();
        assert_eq!(full["turns"].as_array().unwrap().len(),100);
        assert_eq!(full["messages"].as_array().unwrap().len(),200);
        // Status/summary reads must not even query legacy transcript storage.
        c.execute_batch("DROP TABLE ui_legacy_messages; DROP TABLE ui_turn_uploads;").unwrap();
        let light = project_session(&c,"chat",false).unwrap().unwrap();
        assert_eq!(light["status"],full["status"]);
        assert_eq!(light["active_turn"],full["active_turn"]);
        assert_eq!(light["messages"],json!([]));
        assert_eq!(light["turns"].as_array().unwrap().len(),1);
        assert_eq!(light["turns"][0]["id"],full["turns"][99]["id"]);
        assert_eq!(light["live_message"],"");
    }

    #[test]
    fn session_snapshot_restores_followups_before_replay_and_after_completion() {
        let dir = tempfile::tempdir().unwrap();
        let db = events_db_from(Connection::open(dir.path().join("chat.sqlite")).unwrap());
        let turn = turn_id("chat", "request");
        {
            let c = db.lock().unwrap();
            c.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES ('chat','request','Original request','running')", []).unwrap();
            for (id, atts) in [("received", r#"["inputs/a.png"]"#), ("pending", r#"["inputs/b.png"]"#)] {
                c.execute("INSERT INTO ui_runtime_steering(run,id,turn,body,attachments) VALUES ('run',?,?,'Repeated follow-up',?)", params![id, turn, atts]).unwrap();
            }
        }
        for id in ["received", "before-publication"] {
            emit(&db, "chat", &turn, "event", json!({"kind":"user_inject","payload":{"message_id":id,"message":"Repeated follow-up","attachments":["inputs/a.png"]}})).unwrap();
        }
        let c = db.lock().unwrap();
        for status in ["running", "failed"] {
            if status == "failed" {
                c.execute("UPDATE native_chat_turns SET status='failed',answer='Saved reply'", []).unwrap();
            }
            let snapshot = session(&c, "chat").unwrap().unwrap();
            let rows = snapshot["messages"].as_array().unwrap();
            assert_eq!(rows[0]["text"], "Original request");
            let followups: Vec<_> = rows.iter().filter(|r| r["steering"].is_string()).map(|r| (r["message_id"].as_str().unwrap(), r["steering"].as_str().unwrap(), r["attachments"][0].as_str().unwrap())).collect();
            assert_eq!(followups, [("received","applied","inputs/a.png"),("before-publication","applied","inputs/a.png"),("pending","pending","inputs/b.png")]);
            if status == "running" {
                assert_eq!(snapshot["live_user_message"], "Original request");
                assert_eq!(rows.len(), 4);
            } else {
                assert_eq!(rows.last().unwrap()["text"], "Saved reply");
            }
        }
    }

    #[test]
    fn the_activity_allowlist_labels_every_agent_loop_event() {
        for kind in ["completion_check", "recovery", "continuation", "component_restarted",
            "component_degraded", "browser_manual_handoff", "model_fallback", "disk_low"] {
            assert!(event_label(kind).is_some_and(|label| !label.is_empty() && label.len() <= 24), "{kind}");
        }
        assert_eq!(event_label("tool_card"), None);
        // Host events get the label; a recovery event gets cause, action and result.
        let db = events_db();
        emit(&db, "chat", "turn", "event", json!({"kind":"disk_low","payload":{"free_bytes":1}})).unwrap();
        emit(&db, "chat", "turn", "event", json!({"kind":"recovery","payload":{"phase":"tool","status":"retrying"}})).unwrap();
        let frames = event_frames(&db.lock().unwrap(), "chat", "turn", 0).unwrap();
        assert_eq!((frames[0]["label"].as_str(), &frames[0]["interesting"]), (Some("Disk space low"), &json!(true)));
        let recovery = &frames[1]["payload"];
        assert_eq!((recovery["cause"].as_str(), recovery["action"].as_str(), recovery["result"].as_str()),
            (Some("tool"), Some("retrying"), Some("retrying")));
    }

    #[test]
    fn a_gate_decision_event_carries_its_fingerprint_and_stop_reason() {
        let db = events_db();
        let frame = json!({"kind":"completion_check","status":"continue","unmet":["file"],"blocked":[],
            "fingerprint":"abc123","stop_reason":"rejection_limit","required":1,"evidence":[]});
        record_gate_decision(&db, "chat", "turn", &frame).unwrap();
        // A frame from an older runtime still gets the fields, as null.
        record_gate_decision(&db, "chat", "turn", &json!({"kind":"completion_check","status":"ready"})).unwrap();
        let frames = event_frames(&db.lock().unwrap(), "chat", "turn", 0).unwrap();
        assert_eq!(frames.len(), 2);
        let check = &frames[0];
        assert_eq!((check["kind"].as_str(), check["label"].as_str()), (Some("completion_check"), Some("Checked the result")));
        let payload = &check["payload"];
        assert_eq!((payload["status"].as_str(), &payload["unmet"]), (Some("continue"), &json!(["file"])));
        assert_eq!((payload["fingerprint"].as_str(), payload["stop_reason"].as_str()), (Some("abc123"), Some("rejection_limit")));
        // No `kind` in the payload: the Run_Journal records it as the gate decision.
        assert!(payload.get("kind").is_none());
        let old = &frames[1]["payload"];
        assert!(old["fingerprint"].is_null() && old["stop_reason"].is_null() && old["unmet"] == json!([]));
    }

    #[test]
    fn replay_keeps_the_cursor_and_hides_retired_model_progress() {
        let old = serde_json::json!({
            "kind":"assistant_progress","payload":{"acknowledgment_id":"turn","text":"I’ll look into it."}
        });
        let saved = super::event_frame(42, "turn", "event", &old);
        assert_eq!(saved["sequence"], 42);
        assert!(saved["payload"].is_null());
        assert_eq!(old["payload"]["text"], "I’ll look into it.");

        let local = serde_json::json!({
            "kind":"assistant_progress","payload":{"origin":"local","text":"👀"}
        });
        let saved = super::event_frame(43, "turn", "event", &local);
        assert_eq!(saved["payload"], local["payload"]);
    }

    #[test]
    fn replay_returns_exactly_the_events_after_the_cursor_with_the_turn_status() {
        let db = events_db();
        let connection = db.lock().unwrap();
        connection.execute("INSERT INTO native_chat_turns(chat_id,request_id,message,status) VALUES ('chat','r1','hi','running')", []).unwrap();
        let turn = turn_id("chat", "r1");
        for n in 0..7 {
            insert_event(&connection, "chat", &turn, "status", json!({"label":format!("step {n}")})).unwrap();
        }
        insert_event(&connection, "other", "elsewhere", "status", json!({"label":"other chat"})).unwrap();
        let all = replay(&connection, "chat", "", 0, REPLAY_DEFAULT_LIMIT).unwrap();
        let sequences: Vec<i64> = all["events"].as_array().unwrap().iter().map(|e| e["sequence"].as_i64().unwrap()).collect();
        assert_eq!(sequences.len(), 7);
        assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!((all["next_after"].as_i64(), &all["has_more"]), (sequences.last().copied(), &json!(false)));
        assert_eq!((all["turn"]["turn_id"].as_str(), all["turn"]["status"].as_str(), &all["turn"]["running"]),
            (Some(turn.as_str()), Some("running"), &json!(true)));
        // After the third event: exactly the four that followed it.
        let missing = replay(&connection, "chat", &turn, sequences[2], REPLAY_DEFAULT_LIMIT).unwrap();
        let replayed: Vec<i64> = missing["events"].as_array().unwrap().iter().map(|e| e["sequence"].as_i64().unwrap()).collect();
        assert_eq!(replayed, sequences[3..]);
        // Bounded pages continue from `next_after` without skipping.
        let first = replay(&connection, "chat", "", 0, 3).unwrap();
        assert_eq!((first["events"].as_array().unwrap().len(), &first["has_more"]), (3, &json!(true)));
        let rest = replay(&connection, "chat", "", first["next_after"].as_i64().unwrap(), 2000).unwrap();
        assert_eq!(rest["events"][0]["sequence"].as_i64(), Some(sequences[3]));
        assert_eq!(rest["events"].as_array().unwrap().len(), 4);
        // Past the end: nothing, and the cursor stays.
        let end = replay(&connection, "chat", "", sequences[6], 10).unwrap();
        assert!(end["events"].as_array().unwrap().is_empty());
        assert_eq!(end["next_after"].as_i64(), Some(sequences[6]));
        connection.execute("UPDATE native_chat_turns SET status='completed'", []).unwrap();
        let done = replay(&connection, "chat", "", 0, 1).unwrap();
        assert_eq!((done["turn"]["status"].as_str(), &done["turn"]["running"]), (Some("success"), &json!(false)));
    }

    #[test]
    fn login_preserves_local_panel_links_and_rejects_open_redirects() {
        assert_eq!(login_next("/?session=shared&surface=computer"), "/?session=shared&surface=computer");
        for value in ["https://evil.test/", "//evil.test/", "/\\evil.test/", "/\nheader", "javascript:alert(1)"] { assert_eq!(login_next(value), "/"); }
        assert_eq!(html_attribute("\"><"), "&quot;&gt;&lt;");
        let page = login_page("/?session=shared&surface=computer", false);
        for expected in ["<title>Kageha sign in</title>", "<style>", "prefers-color-scheme: dark", "<form method=post action=/login>", "name=next value=\"/?session=shared&amp;surface=computer\"", "<label for=token>Access token</label>", "type=password name=token required autocomplete=current-password", "<button type=submit>Sign in</button>"] {
            assert!(page.contains(expected), "missing {expected}");
        }
        assert!(!page.contains("role=alert"));
        let failed = login_page("//evil.test/", true);
        assert!(failed.contains("name=next value=\"/\""));
        assert!(failed.contains("role=alert>Invalid access token"));
        assert!(login_page("/?q=\"<", false).contains("name=next value=\"/?q=%22%3C\""));
    }
    #[test]
    fn idle_reattachment_sends_paced_heartbeats_not_full_sessions() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);").unwrap();
        initialize(&connection).unwrap();
        let mut events = Events {
            db: crate::agent_host::DatabaseState::open(connection).unwrap(),
            chat: "chat".into(),
            turn: "turn".into(),
            cursor: 0,
            bytes: std::io::Cursor::new(Vec::new()),
            finished: false,
            reattach: true,
            heartbeat: std::time::Instant::now(),
            reader: None,
        };
        let start = std::time::Instant::now();
        let mut bytes = [0; 4096];
        let count = events.read(&mut bytes).unwrap();
        assert_eq!(&bytes[..count], b": heartbeat\n\n");
        assert!(start.elapsed() >= Duration::from_millis(150));
        assert_eq!(events.cursor, 0);
    }
    #[test]
    fn default_session_title_ignores_synthetic_canvas_and_attachment_dumps() {
        assert_eq!(
            routes::derive_default_session_title("Plan the release rollout", None).as_deref(),
            Some("Plan the release rollout")
        );
        assert_eq!(
            routes::derive_default_session_title("", Some("architecture.pdf")).as_deref(),
            Some("architecture.pdf")
        );
        assert_eq!(
            routes::derive_default_session_title(
                "Review this\n\nAttached files:\n- `uploads/1/spec.md`\n",
                Some("spec.md"),
            )
            .as_deref(),
            Some("Review this")
        );
        assert_eq!(
            routes::derive_default_session_title(
                "User clicked \"Apply settings\" (action \"apply\") in inline widget \"cfg\" (board version 1) with payload {\"a\":1}",
                None,
            ),
            None
        );
        assert_eq!(
            routes::derive_default_session_title("Continuing after your input", None),
            None
        );
    }
    #[test]
    fn recursive_workspace_listing_finds_nested_files_and_skips_env_and_git() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/nested")).unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join("src/nested/widget.tsx"), "export {};").unwrap();
        std::fs::write(dir.path().join(".env.local"), "SECRET=1").unwrap();
        std::fs::write(dir.path().join(".git/HEAD"), "ref: refs/heads/main").unwrap();

        let (files, truncated) = routes::list_workspace_files_recursive(dir.path(), "widget", 40);
        assert!(!truncated);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0]["path"], "src/nested/widget.tsx");

        let (all, _) = routes::list_workspace_files_recursive(dir.path(), "", 40);
        assert!(all.iter().all(|f| !f["path"].as_str().unwrap_or("").contains(".env")));
        assert!(all.iter().all(|f| !f["path"].as_str().unwrap_or("").contains(".git")));
    }

    #[test]
    fn session_projection_exposes_persisted_reasoning_effort() {
        let dir = tempfile::tempdir().unwrap();
        let connection = rusqlite::Connection::open(dir.path().join("ui.sqlite")).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY,chat_id TEXT,request_id TEXT,message TEXT,answer TEXT,status TEXT);",
            )
            .unwrap();
        initialize(&connection).unwrap();
        connection
            .execute(
                "INSERT INTO ui_sessions(id,title,created_at,updated_at) VALUES ('s-eff','Effort Test',1,1)",
                [],
            )
            .unwrap();
        crate::ui_store::put(
            &connection,
            "session-model",
            "s-eff",
            json!({"model": "gpt-6.1-terra", "reasoning_effort": "xhigh"}),
        )
        .unwrap();
        let projected = session_view::project_session(&connection, "s-eff", true)
            .unwrap()
            .unwrap();
        assert_eq!(projected["model_override"], "gpt-6.1-terra");
        assert_eq!(projected["reasoning_effort"], "xhigh");
        assert_eq!(projected["model_override_set"], true);
    }
