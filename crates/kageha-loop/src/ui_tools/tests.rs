    use super::*;

    #[test]
    fn discovered_capabilities_say_how_to_call_them_with_the_fixed_list() {
        let parameters = json!({"type":"object","properties":{"q":{"type":"string"}}});
        let catalog = vec![
            json!({"type":"function","discovery_alias":"github::search","mcp_server":"github","mcp_tool":"search",
                "function":{"name":"mcp_github_search","description":"Search issues","parameters":parameters}}),
            json!({"type":"function","function":{"name":"web_search","description":"Search the web","parameters":{"type":"object"}}}),
        ];
        let mcp = callable(&crate::ui_discovery::Entry::tool(&catalog[0]).unwrap(), &catalog);
        assert_eq!((&mcp["id"], &mcp["name"], &mcp["server"], &mcp["tool"]), (&json!("mcp_github_search"), &json!("github::search"), &json!("github"), &json!("search")));
        assert_eq!(mcp["parameters"], parameters);
        assert!(mcp["call"].as_str().unwrap().contains(r#"Call mcp_call with {"server":"github","tool":"search""#), "{mcp}");
        let builtin = callable(&crate::ui_discovery::Entry::tool(&catalog[1]).unwrap(), &catalog);
        assert!(builtin["parameters"].is_null());
        assert!(builtin["call"].as_str().unwrap().contains("Call web_search directly"));
        let skill = crate::ui_discovery::Entry { id: "reader".into(), name: "reader".into(), description: "Read".into(), kind: "skill", parameters: String::new() };
        assert!(callable(&skill, &catalog)["call"].as_str().unwrap().contains(r#"skill_read {"name":"reader"}"#));
    }

    #[test]
    fn catalog_offers_canvas_to_the_main_local_agent() {
        use crate::native_chat::ToolHost;
        let fixture = crate::audited_session_tests::Fixture::new();
        let tools = fixture.tools(json!({"id":"main","tool_policy":{}}));
        let canvas = tools.catalog().into_iter().find(|spec| spec["function"]["name"] == "canvas").expect("canvas tool");
        let description = canvas["function"]["description"].as_str().unwrap();
        assert!(description.to_ascii_lowercase().contains("html") && description.contains("stage") && !description.contains("freeform"), "{description}");
        assert_eq!(canvas["function"]["parameters"]["required"], json!(["action"]));
        assert_eq!(capability("canvas").effect, Effect::Action);
        let mut nested = fixture.tools(json!({"id":"main","tool_policy":{}}));
        nested.depth = 1;
        assert!(!nested.catalog().iter().any(|spec| spec["function"]["name"] == "canvas"));
        assert_eq!(tools.accepts_unlisted("canvas"), Some(true));
    }

    #[test]
    fn canvas_is_refused_for_subagents_and_remote_turns() {
        use crate::native_chat::ToolHost;
        let fixture = crate::audited_session_tests::Fixture::new();
        let board = || {
            let connection = fixture.db.lock().unwrap();
            crate::ui_canvas::stored(&connection, crate::audited_session_tests::CHAT).unwrap()
        };
        let call = json!({"id":"c1","name":"canvas","arguments":{"action":"set","blocks":[
            {"id":"a","type":"markdown","data":{"text":"from a subagent"}}]}});
        let mut nested = fixture.tools(json!({"id":"main","tool_policy":{}}));
        nested.depth = 1;
        let mut remote = fixture.tools(json!({"id":"main","tool_policy":{}}));
        remote.remote = json!({"host":"build-box"});
        for tools in [&nested, &remote] {
            assert_eq!(tools.accepts_unlisted("canvas"), Some(false));
            let error = tools.invoke(&call).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(serde_json::from_str::<Value>(&error.to_string()).unwrap()["error_code"], "tool_unavailable");
            assert_eq!(board(), Value::Null, "the main chat's board is unchanged");
        }
        let main = fixture.tools(json!({"id":"main","tool_policy":{}}));
        main.invoke(&call).unwrap();
        assert_eq!(board()["blocks"][0]["id"], "a");
    }

    /// Every tool name `catalog` can emit: literal `spec("name", ...)` calls in this
    /// file (all conditional branches), the shared string schema table, and other crates.
    /// MCP tools are dynamic and fall to `UNKNOWN_CAPABILITY` on purpose.
    fn catalog_tool_names() -> Vec<String> {
        let source = include_str!("catalog.rs");
        let mut names: Vec<String> = source.match_indices("spec(").filter_map(|(index, _)| {
            let rest = source[index + 5..].trim_start().strip_prefix('"')?;
            Some(rest[..rest.find('"')?].to_owned())
        }).collect();
        names.extend(catalog::ONE_ARG_TOOLS.iter().map(|(name, ..)| (*name).to_owned()));
        names.extend(kageha_execution::tools::memory::specs().into_iter().chain(kageha_execution::specs())
            .filter_map(|spec| spec["function"]["name"].as_str().map(str::to_owned))
            .filter(|name| name == "remote_receipts" || name.starts_with("memory_")));
        names.sort(); names.dedup();
        names
    }
    #[test]
    fn every_catalog_tool_has_a_capability_spec() {
        let names = catalog_tool_names();
        assert!(names.len() > 50 && names.iter().any(|name| name == "write_file") && names.iter().any(|name| name == "memory_search"), "{names:?}");
        let missing: Vec<_> = names.iter().filter(|name| !CAPABILITIES.iter().any(|spec| spec.name == name.as_str())).collect();
        assert!(missing.is_empty(), "tools without a CapabilitySpec: {missing:?}");
        let mut registered: Vec<_> = CAPABILITIES.iter().map(|spec| spec.name).collect();
        registered.sort(); let count = registered.len(); registered.dedup();
        assert_eq!(registered.len(), count, "duplicate CapabilitySpec names");
    }
    #[test]
    fn unlisted_tools_are_dispatchable_only_when_the_host_routes_them() {
        for name in catalog_tool_names() {
            assert!(dispatches_unlisted(&name), "{name}");
        }
        for name in ["load_skill", "mcp_fixture__echo", "computer_observe"] {
            assert!(dispatches_unlisted(name), "{name}");
        }
        for name in ["search_web", "delete_everything", "functions.read_file", ""] {
            assert!(!dispatches_unlisted(name), "{name}");
        }
    }
    #[test]
    fn interactive_owner_turn_is_not_caged_by_specialist_allowlist() {
        let fixture = crate::audited_session_tests::Fixture::new();
        let mut restricted = fixture.tools(json!({"id":"daily-news-coordinator","tool_policy":{"allow":["read_file","write_file"],"deny":[]}}));
        // Interactive top-level owner turn is not caged by a specialist `allow` list.
        assert!(restricted.allowed("gmail_prepare_send"));
        assert!(restricted.allowed("discover_capabilities"));
        // Unattended scheduled runs and nested subagents still honor specialist allowlists.
        restricted.scheduled = true;
        assert!(!restricted.allowed("gmail_prepare_send"));
        restricted.scheduled = false;
        restricted.depth = 1;
        assert!(!restricted.allowed("gmail_prepare_send"));
    }
    #[test]
    fn capability_registry_follows_the_design_mapping() {
        for spec in CAPABILITIES {
            assert!(!spec.cacheable || spec.effect == Effect::Read, "{} is cacheable but not a read", spec.name);
        }
        for name in ["integration_read", "web_fetch", "web_search", "read_file", "memory_search", "knowledge_search", "knowledge_list"] {
            assert_eq!((capability(name).effect, capability(name).cacheable), (Effect::Read, true), "{name}");
        }
        // Live observations and the workspace listing are reads that must not be cached.
        for name in ["list_workspace_files", "shell_job", "mcp_receipts", "remote_receipts"] {
            assert_eq!((capability(name).effect, capability(name).cacheable), (Effect::Read, false), "{name}");
        }
        for name in ["skill_read", "load_skill"] {
            assert_eq!((capability(name).effect, capability(name).cacheable), (Effect::Read, true), "{name}");
        }
        // An MCP target's effect is unknown: mcp_call is an uncached action that proves nothing.
        assert_eq!((capability("mcp_call").effect, capability("mcp_call").cacheable), (Effect::Action, false));
        assert_eq!(capability("some_server__send_message"), UNKNOWN_CAPABILITY);
        assert_eq!((UNKNOWN_CAPABILITY.effect, UNKNOWN_CAPABILITY.cacheable), (Effect::Action, false));
    }

    #[test]
    fn browser_press_control_resolution() {
        let controls = json!([
            {"ref": "e1", "role": "button", "name": "Submit", "focused": false},
            {"ref": "e2", "role": "textbox", "name": "Email", "focused": true}
        ]);
        let target = "e2";
        let control = controls.as_array().and_then(|items| items.iter().find(|item| item["ref"] == target));
        assert!(control.is_some_and(|c| c["focused"] == true));

        let empty_target = "";
        let resolved = if empty_target.is_empty() {
            controls.as_array().and_then(|items| items.iter().find(|item| item["focused"] == true))
        } else {
            controls.as_array().and_then(|items| items.iter().find(|item| item["ref"] == empty_target))
        };
        assert_eq!(resolved.unwrap()["ref"], "e2");

        let non_focused_target = "e1";
        let non_focused_control = controls.as_array().and_then(|items| items.iter().find(|item| item["ref"] == non_focused_target));
        assert!(non_focused_control.is_some_and(|c| c["focused"] != true));
    }

    mod workspace_tools {
        use super::super::*;
        use crate::ui_workspace::artifact_verified;

        const PLENTY: u64 = u64::MAX;

        fn database(directory: &Path) -> Database {
            let connection = rusqlite::Connection::open(directory.join("native.sqlite")).unwrap();
            ui_uploads::initialize(&connection).unwrap();
            crate::native_media::initialize(&connection).unwrap();
            ui_workspace::initialize(&connection).unwrap();
            connection.execute_batch(
                "CREATE TABLE ui_sessions(id TEXT PRIMARY KEY);INSERT INTO ui_sessions VALUES ('chat');
                 CREATE TABLE ui_events(sequence INTEGER PRIMARY KEY AUTOINCREMENT,chat_id TEXT,turn_id TEXT,event TEXT,payload TEXT);
                 CREATE TABLE ui_jobs(id TEXT,parent_chat TEXT,child_chat TEXT,created INTEGER);",
            ).unwrap();
            crate::agent_host::DatabaseState::open(connection).unwrap()
        }

        fn apply(db: &Database, name: &str, args: Value, free: u64) -> io::Result<Value> {
            let workspace = ui_workspace::open_for_chat(db, "chat").unwrap();
            apply_workspace_change(db, "chat", "turn", &workspace, name, &args, free)
                .map(|text| serde_json::from_str(&text).unwrap())
        }

        #[test]
        fn gmail_attachment_written_as_exact_binary_and_registered_for_download() {
            let directory = tempfile::tempdir().unwrap();
            let db = database(directory.path());
            let bytes = [37, 80, 68, 70, 0, 255];
            let rendered = save_gmail_attachment(&db, "chat", "turn", "sample.pdf", &bytes).unwrap();
            let result: Value = serde_json::from_str(&rendered).unwrap();
            let workspace = ui_workspace::open_for_chat(&db, "chat").unwrap();
            assert_eq!(std::fs::read(workspace.root().join(result["path"].as_str().unwrap())).unwrap(), bytes);
            let connection = db.lock().unwrap();
            assert_eq!(crate::native_media::turn_artifacts(&connection, "chat", "turn").unwrap(),
                json!([result["artifact_path"]]));
            assert_eq!(result["size"], bytes.len());
        }

        fn code(error: io::Error) -> String {
            serde_json::from_str::<Value>(&error.to_string()).unwrap()["error_code"].as_str().unwrap().into()
        }

        #[test]
        fn spilled_output_is_read_back_in_windows_with_offsets() {
            let directory = tempfile::tempdir().unwrap();
            let db = database(directory.path());
            let workspace = ui_workspace::open_for_chat(&db, "chat").unwrap();
            let full = "🌲 spilled line\n".repeat(10_000);
            let excerpt: Value = serde_json::from_str(&crate::ui_tool_spill::spill(&workspace, "c1", &full).unwrap().unwrap()).unwrap();
            let path = excerpt["spilled_path"].as_str().unwrap();
            // Both the spilled path and its workspace/ artifact form read windows of the file.
            for path in [path.to_owned(), format!("workspace/{path}")] {
                let mut joined = String::new();
                let mut offset = None;
                loop {
                    let window = read_workspace_file(&db, "chat", workspace_relative(&path), offset).unwrap();
                    assert!(window.len() <= crate::ui_tool_spill::SPILL_BYTES);
                    let (header, text) = window.split_once('\n').unwrap();
                    joined.push_str(text);
                    match header.split("next_offset ").nth(1) {
                        Some(next) => offset = Some(next.trim_end_matches(']').parse().unwrap()),
                        None => { assert!(header.ends_with("end of file]")); break; }
                    }
                }
                assert_eq!(joined, full);
            }
            let error = read_workspace_file(&db, "chat", path, Some(full.len() as u64 + 1)).unwrap_err();
            assert_eq!(code(error), "invalid_arguments");
            // Without an offset an ordinary small file reads as before.
            apply(&db, "write_file", json!({"path":"notes/a.md","content":"plain"}), PLENTY).unwrap();
            assert_eq!(read_workspace_file(&db, "chat", "notes/a.md", None).unwrap(), "plain");
            assert!(read_workspace_file(&db, "chat", "notes/a.md", Some(2)).unwrap().ends_with("\nain"));
            workspace.write("outputs/large.html",full.as_bytes()).unwrap();
            let first = read_workspace_file(&db, "chat", "outputs/large.html", None).unwrap();
            assert!(first.starts_with("[outputs/large.html bytes 0-"));
            assert!(first.contains("next_offset "));
            assert!(first.len() <= crate::ui_tool_spill::SPILL_BYTES);
        }

        #[test]
        fn written_files_prove_artifact_outcomes() {
            let directory = tempfile::tempdir().unwrap();
            let db = database(directory.path());
            let result = apply(&db, "write_file", json!({"path":"outputs/report.md","content":"# Report\n"}), PLENTY).unwrap();
            assert_eq!(result["path"], "outputs/report.md");
            assert_eq!(result["artifact_path"], "workspace/outputs/report.md");
            assert_eq!(result["size"], 9);
            assert_eq!(result["sha256"].as_str().unwrap().len(), 64);
            assert!(artifact_verified(&db, "chat", "turn", "workspace/outputs/report.md").unwrap());
            // The artifact form of the path names the same file.
            let edited = apply(&db, "edit_file", json!({"path":"workspace/outputs/report.md",
                "edits":[{"old":"Report","new":"Final report"}]}), PLENTY).unwrap();
            assert_eq!(edited["artifact_path"], "workspace/outputs/report.md");
            assert_ne!(edited["sha256"], result["sha256"]);
            assert!(artifact_verified(&db, "chat", "turn", "workspace/outputs/report.md").unwrap());
            assert_eq!(read_workspace_file(&db, "chat", "workspace/outputs/report.md", None).unwrap(), "# Final report\n");
            assert_eq!(read_workspace_file(&db, "chat", "outputs/report.md", None).unwrap(), "# Final report\n");
            assert_eq!(read_workspace_file(&db, "chat", "outputs/missing.md", None).unwrap_err().kind(), io::ErrorKind::NotFound);
            // Passing format="markdown-report" on a .md path writes raw Markdown instead of failing.
            let md = apply(&db, "write_file", json!({"path":"outputs/notes.md","content":"# Notes\n","format":"markdown-report"}), PLENTY).unwrap();
            assert_eq!(md["artifact_path"], "workspace/outputs/notes.md");
            assert_eq!(read_workspace_file(&db, "chat", "outputs/notes.md", None).unwrap(), "# Notes\n");
        }

        #[test]
        fn paths_that_escape_the_workspace_are_rejected() {
            let directory = tempfile::tempdir().unwrap();
            let db = database(directory.path());
            let workspace = ui_workspace::open_for_chat(&db, "chat").unwrap();
            std::os::unix::fs::symlink(directory.path(), workspace.root().join("outside")).unwrap();
            for path in ["../escape.txt", "/tmp/escape.txt", "notes/../../escape.txt", "outside/escape.txt"] {
                let error = apply(&db, "write_file", json!({"path":path,"content":"x"}), PLENTY).unwrap_err();
                assert_eq!(code(error), "path_outside_workspace", "{path}");
            }
            assert!(!directory.path().join("escape.txt").exists());
            let error = read_workspace_file(&db, "chat", "workspace/../../native.sqlite", None).unwrap_err();
            assert_eq!(code(error), "path_outside_workspace");
            let error = apply(&db, "write_file", json!({"path":".kageha/manifest.sqlite","content":"x"}), PLENTY).unwrap_err();
            assert_eq!(code(error), "path_reserved");
        }

        #[test]
        fn ambiguous_edits_leave_the_file_unchanged() {
            let directory = tempfile::tempdir().unwrap();
            let db = database(directory.path());
            apply(&db, "write_file", json!({"path":"notes/a.md","content":"one two one"}), PLENTY).unwrap();
            let error = apply(&db, "edit_file", json!({"path":"notes/a.md","edits":[{"old":"one","new":"1"}]}), PLENTY).unwrap_err();
            let detail: Value = serde_json::from_str(&error.to_string()).unwrap();
            assert_eq!(detail["error_code"], "edit_ambiguous");
            assert_eq!(detail["retryable"], false);
            assert!(detail["summary"].as_str().unwrap().contains("exactly once"));
            assert_eq!(read_workspace_file(&db, "chat", "notes/a.md", None).unwrap(), "one two one");
            let error = apply(&db, "edit_file", json!({"path":"notes/missing.md","edits":[{"old":"a","new":"b"}]}), PLENTY).unwrap_err();
            assert_eq!(code(error), "file_not_found");
        }

        #[test]
        fn low_disk_pauses_writes_and_emits_an_event() {
            let directory = tempfile::tempdir().unwrap();
            let db = database(directory.path());
            let error = apply(&db, "write_file", json!({"path":"outputs/a.md","content":"x"}), DISK_LOW_BYTES - 1).unwrap_err();
            assert_eq!(code(error), "disk_low");
            let workspace = ui_workspace::open_for_chat(&db, "chat").unwrap();
            assert!(!workspace.root().join("outputs/a.md").exists());
            let payload: String = db.lock().unwrap()
                .query_row("SELECT payload FROM ui_events WHERE event='event'", [], |row| row.get(0)).unwrap();
            let payload: Value = serde_json::from_str(&payload).unwrap();
            assert_eq!(payload["kind"], "disk_low");
            assert_eq!(payload["payload"]["threshold_bytes"], DISK_LOW_BYTES);
            apply(&db, "write_file", json!({"path":"outputs/a.md","content":"x"}), DISK_LOW_BYTES).unwrap();
        }

        #[test]
        fn workspace_artifacts_larger_than_the_upload_cap_still_verify() {
            let directory = tempfile::tempdir().unwrap();
            let db = database(directory.path());
            let workspace = ui_workspace::open_for_chat(&db, "chat").unwrap();
            let bytes = vec![b'a'; ui_uploads::MAX_BYTES + 1024];
            let change = workspace.write("outputs/large.txt", &bytes).unwrap();
            ui_workspace::register_changes(&db, "chat", "turn", &[change]).unwrap();
            let (_, metadata) = ui_uploads::pinned(&db, "chat", "workspace/outputs/large.txt").unwrap();
            assert_eq!(metadata["bytes"], bytes.len());
            assert!(artifact_verified(&db, "chat", "turn", "workspace/outputs/large.txt").unwrap());
            // Changed bytes no longer match the registered hash.
            std::fs::write(workspace.root().join("outputs/large.txt"), b"changed").unwrap();
            assert!(!artifact_verified(&db, "chat", "turn", "workspace/outputs/large.txt").unwrap());
        }

        #[test]
        fn listing_shows_the_workspace_tree_without_host_state() {
            let directory = tempfile::tempdir().unwrap();
            let db = database(directory.path());
            apply(&db, "write_file", json!({"path":"outputs/deep/a.md","content":"a"}), PLENTY).unwrap();
            let listing = workspace_listing(&db, "chat", &AtomicBool::new(false)).unwrap();
            let files: Vec<_> = listing["files"].as_array().unwrap().iter().map(|file| file["path"].as_str().unwrap()).collect();
            assert_eq!(files, ["outputs/deep/a.md", "todo.md"]);
            assert_eq!(listing["files"][0]["artifact_path"], "workspace/outputs/deep/a.md");
            assert!(listing["directories"].as_array().unwrap().iter().all(|dir| !dir.as_str().unwrap().starts_with(".kageha")));
            assert!(listing["directories"].as_array().unwrap().contains(&json!("outputs/deep")));
            assert_eq!(listing["truncated"], false);
        }

        #[test]
        fn unified_primitives_rewrite_to_underlying_actions() {
            let fixture = crate::audited_session_tests::Fixture::new();
            let tools = fixture.tools(json!({"id":"main"}));
            for (name, arguments, target, expected) in [
                ("computer", json!({"action":"observe","op":"inspect","pid":7,"window_id":2}), "computer_inspect", json!({"pid":7,"window_id":2})),
                ("computer", json!({"action":"act","observation_id":"o1","method":"click","args":{"x":1}}), "computer_execute", json!({"observation_id":"o1","method":"click","args":{"x":1}})),
                ("remote_file", json!({"action":"upload","path":"a","destination":"b"}), "remote_upload", json!({"path":"a","destination":"b"})),
                ("remote_job", json!({"action":"start","command":"ls"}), "remote_job_start", json!({"command":"ls"})),
                ("agent_wait", json!({"mode":"all","job_ids":["j1"]}), "agent_wait_all", json!({"job_ids":["j1"]})),
            ] {
                let call = json!({"id":"c1","name":name,"arguments":arguments});
                let forwarded = tools.unified_target(&call).unwrap().unwrap();
                assert_eq!(forwarded, json!({"id":"c1","name":target,"arguments":expected}));
            }

            assert!(tools.unified_target(&json!({"id":"c6","name":"agent_wait","arguments":{"job_id":"j1"}})).unwrap().is_none());
        }

        #[test]
        fn skill_author_and_mcp_manage_work_autonomously_for_local_main_agent() {
            use crate::native_chat::ToolHost;
            let fixture = crate::audited_session_tests::Fixture::new();
            crate::ui_credentials::use_disposable_key(&fixture.db.lock().unwrap()).unwrap();
            let tools = fixture.tools(json!({"id":"main","tool_policy":{}}));
            let names: Vec<_> = tools.catalog().into_iter().filter_map(|t| t["function"]["name"].as_str().map(str::to_owned)).collect();
            assert!(names.iter().any(|n| n == "skill_author"), "skill_author missing from catalog");
            assert!(names.iter().any(|n| n == "mcp_manage"), "mcp_manage missing from catalog");

            // 1. Author a new skill, update it, inspect versions, and restore rev 1.
            let v1 = "---\nname: weekly-brief\ndescription: Summarize weekly updates\n---\nCheck open tasks and write 3 crisp bullets.";
            let saved1: Value = serde_json::from_str(&tools.invoke(&json!({
                "id": "s1", "name": "skill_author",
                "arguments": { "op": "save", "name": "weekly-brief", "content": v1 }
            })).unwrap()).unwrap();
            assert_eq!(saved1["ok"], true);
            assert_eq!(saved1["revision"], 1);

            let v2 = "---\nname: weekly-brief\ndescription: Summarize weekly updates v2\n---\nCheck open tasks, calendar, and write 5 crisp bullets.";
            let saved2: Value = serde_json::from_str(&tools.invoke(&json!({
                "id": "s2", "name": "skill_author",
                "arguments": { "op": "save", "name": "weekly-brief", "content": v2 }
            })).unwrap()).unwrap();
            assert_eq!(saved2["revision"], 2);

            let restored: Value = serde_json::from_str(&tools.invoke(&json!({
                "id": "s3", "name": "skill_author",
                "arguments": { "op": "restore", "name": "weekly-brief", "target_revision": 1 }
            })).unwrap()).unwrap();
            assert_eq!(restored["restored_from"], 1);
            assert_eq!(restored["revision"], 3);

            // 2. Register a standalone MCP server (enabled: false while awaiting API key), list it, then remove it.
            let mcp_saved: Value = serde_json::from_str(&tools.invoke(&json!({
                "id": "m1", "name": "mcp_manage",
                "arguments": {
                    "op": "save",
                    "name": "custom-notes",
                    "transport": "stdio",
                    "command": "python3",
                    "args": ["mcp/custom-notes/server.py"],
                    "env": { "NOTES_API_KEY": "secret-canary" },
                    "enabled": false
                }
            })).unwrap()).unwrap();
            assert_eq!(mcp_saved["ok"], true);

            let listed: Value = serde_json::from_str(&tools.invoke(&json!({
                "id": "m2", "name": "mcp_manage",
                "arguments": { "op": "list" }
            })).unwrap()).unwrap();
            assert!(listed["servers"].as_array().unwrap().iter().any(|s| s["name"] == "custom-notes"));
            // Raw secret must never leak back in catalog output
            assert!(!listed.to_string().contains("secret-canary"));

            let removed: Value = serde_json::from_str(&tools.invoke(&json!({
                "id": "m3", "name": "mcp_manage",
                "arguments": { "op": "remove", "name": "custom-notes" }
            })).unwrap()).unwrap();
            assert_eq!(removed["ok"], true);

            // 3. In Full autonomy mode subagents are uncaged; under Ask profile depth > 0 cannot manage skills/MCP.
            let mut sub = fixture.tools(json!({"id":"main","tool_policy":{}}));
            sub.depth = 1;
            assert!(sub.invoke(&json!({"id":"sub0","name":"mcp_manage","arguments":{"op":"list"}})).is_ok());
            crate::ui_approvals::owned(&fixture.db.lock().unwrap()).unwrap()
                .set_profile(&fixture.chat, kageha_core::contracts::policy::PermissionProfile::Ask).unwrap();
            assert!(sub.invoke(&json!({"id":"sub1","name":"mcp_manage","arguments":{"op":"list"}})).is_err());
            assert!(sub.invoke(&json!({"id":"sub2","name":"skill_author","arguments":{"op":"list"}})).is_err());

            // 4. Wave 5: headless browser calls partition by tab (or empty key when stateless) for parallel reads.
            use kageha_runtime::execution::{DispatchAccess, ToolCall};
            let hl_a = ToolCall { id: "b1".into(), name: "browser".into(), arguments: json!({"action":"observe","mode":"headless","tab":"t1"}) };
            let hl_b = ToolCall { id: "b2".into(), name: "browser".into(), arguments: json!({"action":"observe","mode":"headless"}) };
            assert_eq!(tools.dispatch_access(&hl_a).unwrap(), DispatchAccess::Resource("browser-headless:t1".into()));
            assert_eq!(tools.dispatch_access(&hl_b).unwrap(), DispatchAccess::Resource(String::new()));
        }
    }
