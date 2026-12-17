//! Regression test for the audited session, chat `6a4177e69258` ("Help me prepare for
//! system design interview for seequent"). Spec: autonomous-agent-loop, task 8.1; design
//! "Testing Strategy" > "Regression test for the audited session"; Requirements 4.4, 6.5,
//! 7.5 and 8.4.
//!
//! A scripted `ModelPort` replays the model's decisions from that chat against the real
//! Host: `ui_tools::Tools` (catalog, specialist tool policy and workspace tools)
//! and `kageha_runtime::execution::execute_turn` with the request's
//! persistence policy enabled. Only the model is scripted.
//!
//! This lives inside the crate rather than in `tests/` because `Tools`, the gate and the
//! hosted `ToolPort` adapter are `pub(crate)`. The turn runs through
//! `native_chat::execute_hosted_with_model`, the same wiring as the local execution path
//! with the provider model replaced.
use crate::native_chat::{self, ToolHost};
use crate::turn::Start;
use crate::ui_tools::Tools;
use crate::webui::{self, Controls, Database};
use kageha_runtime::lifecycle::RunStore;
use kageha_runtime::test_support::{text_reply, tool_call, tool_calls_reply, ScriptedModel};
use serde_json::{json, Value};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub(crate) const CHAT: &str = "6a4177e69258";
pub(crate) const REQUEST: &str = "request-1";
const PROMPT: &str = "Help me prepare for system design interview for seequent (check my email)";

/// A ~10 KB interview-prep answer, like the 10–16 KB answers regenerated in the audit.
fn audited_answer() -> String {
    let mut answer = String::from("# Seequent system design interview prep\n\n");
    let mut topic = 0;
    while answer.len() < 10 * 1024 {
        topic += 1;
        answer.push_str(&format!(
            "## Topic {topic}: geoscience data pipeline\n\
             - Ingest borehole and survey data from many sources; discuss idempotent uploads and versioning.\n\
             - Model storage for large 3D meshes: object storage plus a metadata index, chunked by spatial tile.\n\
             - Practice question: design collaborative editing for a shared geological model with conflict resolution.\n\n"
        ));
    }
    answer
}

/// The Host's state for one chat turn: a file-backed WebUI database (the Task_Workspace
/// lives under the database's directory), the chat session, and a staged run whose
/// configuration has the request persistence policy enabled.
pub(crate) struct Fixture {
    pub(crate) directory: tempfile::TempDir,
    pub(crate) chat: String,
    pub(crate) db: Database,
    pub(crate) project: PathBuf,
    pub(crate) turn: String,
    pub(crate) controls: Controls,
    pub(crate) cancel: AtomicBool,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        Self::for_chat(CHAT)
    }

    pub(crate) fn for_chat(chat: &str) -> Self {
        Self::for_turn(chat, PROMPT, 64)
    }

    pub(crate) fn session(chat: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let project = directory.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let connection = rusqlite::Connection::open(directory.path().join("native.sqlite")).unwrap();
        connection.execute_batch("CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY AUTOINCREMENT,chat_id TEXT NOT NULL,request_id TEXT NOT NULL,message TEXT NOT NULL,answer TEXT,status TEXT NOT NULL,UNIQUE(chat_id,request_id)); CREATE UNIQUE INDEX native_chat_running ON native_chat_turns(chat_id) WHERE status IN ('running','waiting_for_unlock');").unwrap();
        webui::initialize(&connection).unwrap();
        connection.execute("INSERT INTO ui_sessions(id,title,created_at,updated_at) VALUES (?,?,0,0)", [chat, "Seequent prep"]).unwrap();
        crate::ui_approvals::main_default(&connection, chat, "main").unwrap();
        // The write path pauses below 5 GiB free (Requirement 3.7); this test is about the
        // gate, so it must not depend on the test machine's free space.
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let root = crate::ui_workspace::open_for_chat(&db, chat).unwrap().root().to_path_buf();
        crate::ui_tools::test_free_disk::set(&root, u64::MAX);
        Self { directory, chat: chat.into(), db, project, turn: webui::turn_id(chat, REQUEST), controls: Controls::default(), cancel: AtomicBool::new(false) }
    }

    pub(crate) fn for_turn(chat: &str, prompt: &str, max_model_calls: u32) -> Self {
        let fixture = Self::session(chat);
        let db = fixture.db.lock().unwrap();
        let mut configuration = json!({});
        crate::ui_persistence::admit(&db, &fixture.turn, &mut configuration).unwrap();
        assert_eq!(configuration["persistence"]["enabled"], true);
        let spec = crate::runtime_host::spec(&fixture.project, chat, REQUEST, &fixture.turn, "main", prompt, 0, None, None,
            vec![json!({"role":"user","content":prompt})], configuration, max_model_calls);
        crate::runtime_host::prepare(&db, &spec).unwrap();
        drop(db);
        crate::runtime_host::store(&fixture.db).unwrap().stage(&spec, max_model_calls as usize).unwrap();
        fixture
    }

    /// The real Host tool set for this turn, with `persona`'s specialist tool policy.
    pub(crate) fn tools(&self, persona: Value) -> Tools<'_> {
        Tools {
            db: &self.db,
            chat: &self.chat,
            turn: &self.turn,
            workspace: &self.project,
            cancel: &self.cancel,
            capability_discoveries: Default::default(),
            controls: &self.controls,
            persona,
            knowledge_scope: Value::Null,
            team_log: None,
            providers: Vec::new(),
            role_providers: Default::default(),
            depth: 0,
            remote: Value::Null,
            media_preferences: Value::Null,
            browser_constraints: Value::Null,
            scheduled: false,
            goal_mode: false,
            headless_ui: false,
            unattended_email: false,
            scheduled_team_coordinator: false,
            workflow: Value::Null,
            resume_receipts: Vec::new(),
            spilled_outputs: Default::default(),
            attachments: Default::default(),
            catalog_cache: Default::default(),
            connector_api: None,
        }
    }

    /// Runs one turn of the user's prompt and returns the final message and every frame.
    pub(crate) fn run(&self, model: &ScriptedModel, host: &dyn ToolHost) -> (String, Vec<Value>) {
        let mut frames = Vec::new();
        let start = Start { version: 1, max_model_calls: 64, messages: vec![json!({"role":"user","content":PROMPT})] };
        let answer = native_chat::execute_hosted_with_model(&self.project, start, model, host, &self.cancel, |frame| {
            // As in `webui::execute`; journaling is off unless a test installs a learning
            // store. The gate decision's event comes from the runtime's frame.
            let _ = frame;
            if frame["kind"] == "completion_check" {
                webui::record_gate_decision(&self.db, &self.chat, &self.turn, frame)?;
            }
            frames.push(frame.clone());
            Ok(())
        })
        .unwrap();
        (answer, frames)
    }

    /// Payloads of the Host `event` rows of one kind, in order.
    pub(crate) fn events(&self, kind: &str) -> Vec<Value> {
        let connection = self.db.lock().unwrap();
        let mut query = connection
            .prepare("SELECT payload FROM ui_events WHERE chat_id=? AND event='event' AND json_extract(payload,'$.kind')=? ORDER BY sequence")
            .unwrap();
        query
            .query_map([self.chat.as_str(), kind], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|text| serde_json::from_str(&text.unwrap()).unwrap())
            .collect()
    }

    pub(crate) fn workspace_root(&self) -> PathBuf {
        crate::ui_workspace::open_for_chat(&self.db, &self.chat).unwrap().root().to_path_buf()
    }
}

pub(crate) fn main_persona(tool_policy: Value) -> Value {
    json!({"id":"main","name":"Kageha","tool_policy":tool_policy})
}

/// The tool result the runtime returned to the model for `call_id`.
fn tool_result(frames: &[Value], call_id: &str) -> Value {
    frames
        .iter()
        .filter(|frame| frame["kind"] == "tool_results")
        .flat_map(|frame| frame["results"].as_array().cloned().unwrap_or_default())
        .find(|result| result["tool_call_id"] == call_id)
        .unwrap_or_else(|| panic!("no tool result for {call_id}"))
}

fn tool_json(frames: &[Value], call_id: &str) -> Value {
    let result = tool_result(frames, call_id);
    let content = result["content"].as_str().unwrap();
    serde_json::from_str(content).unwrap_or_else(|_| panic!("{call_id} returned non-JSON: {content}"))
}

/// Without file tools, denied artifact tools are omitted from specs and the model
/// delivers its answer directly without outcome-ledger scaffolding.
#[test]
fn without_file_tools_denied_tools_are_hidden_and_answer_is_delivered() {
    let fixture = Fixture::new();
    let no_artifact_tools = [
        "write_file", "edit_file", "generate_image", "text_to_speech", "shell",
        "gmail_download_attachment", "remote_verify_file", "remote_download", "agent_handoff_apply",
    ];
    let host = fixture.tools(main_persona(json!({"deny":no_artifact_tools})));
    let offered: Vec<String> = host.specs().iter().filter_map(|spec| spec["function"]["name"].as_str().map(str::to_owned)).collect();
    for denied in no_artifact_tools {
        assert!(!offered.iter().any(|name| name == denied), "{denied} must not be offered: {offered:?}");
    }
    for unavailable in ["agent_handoff_preview", "agent_handoff_apply", "record_required_outcomes"] {
        assert!(!offered.iter().any(|name| name == unavailable), "{unavailable} must not be offered: {offered:?}");
    }
    let answer = audited_answer();
    let model = ScriptedModel::new([text_reply(answer.clone())]);

    let (message, _frames) = fixture.run(&model, &host);

    assert_eq!(model.remaining(), 0);
    assert_eq!(message.trim(), answer.trim(), "the answer is delivered unchanged");
}

/// With file tools, writing a deliverable under `outputs/` registers its `artifact_path`
/// and completes cleanly without requiring outcome-ledger bookkeeping.
#[test]
fn with_file_tools_written_artifact_is_registered_and_delivered() {
    let fixture = Fixture::new();
    let host = fixture.tools(main_persona(Value::Null));
    let answer = audited_answer();
    let model = ScriptedModel::new([
        tool_calls_reply([tool_call("write-1", "write_file", json!({"path":"outputs/prep-brief.md","content":answer}))]),
        text_reply(format!("{}\n\nSaved as outputs/prep-brief.md.", answer.trim())),
    ]);

    let (message, frames) = fixture.run(&model, &host);

    let written = tool_json(&frames, "write-1");
    assert_eq!(written["artifact_path"], "workspace/outputs/prep-brief.md", "{written}");
    assert_eq!(std::fs::read_to_string(fixture.workspace_root().join("outputs/prep-brief.md")).unwrap(), answer);
    assert_eq!(model.remaining(), 0);
    assert!(message.starts_with(answer.trim()), "{message}");
}

macro_rules! delegate_tools {
    () => {
    fn persistence_policy(&self) -> std::io::Result<Option<kageha_core::contracts::execution::PersistencePolicy>> { self.tools.persistence_policy() }
    fn completion_check(&self, candidate: &str, control: &kageha_runtime::execution::Control<'_>) -> std::io::Result<kageha_core::contracts::execution::CompletionCheck> {
        self.tools.completion_check(candidate, control)
    }
    fn before_tool(&self, call: &kageha_runtime::execution::ToolCall, control: &kageha_runtime::execution::Control<'_>) -> std::io::Result<()> { self.tools.before_tool(call, control) }
    fn recovery_revision(&self, call: &kageha_runtime::execution::ToolCall) -> std::io::Result<Option<String>> { self.tools.recovery_revision(call) }
    fn read_cache(&self, call: &kageha_runtime::execution::ToolCall) -> crate::ui_read_cache::Plan { self.tools.read_cache(call) }
    fn dispatch_access(&self, call: &kageha_runtime::execution::ToolCall) -> std::io::Result<kageha_runtime::execution::DispatchAccess> { self.tools.dispatch_access(call) }
    fn specs(&self) -> Vec<serde_json::Value> { self.tools.specs() }
    fn steering(&self) -> std::io::Result<Vec<serde_json::Value>> { self.tools.steering() }
    };
}
pub(crate) use delegate_tools;

/// Wraps the real Host tools and answers Gmail reads itself, counting how many reach
/// the connector. The read cache (task 13.1) sits above `invoke` in the hosted
/// `ToolPort`, so cache hits never reach this count.
struct CountingGmail<'a> {
    tools: &'a Tools<'a>,
    dispatches: AtomicUsize,
}

impl ToolHost for CountingGmail<'_> {
    delegate_tools!();
    fn invoke(&self, call: &Value) -> io::Result<String> {
        if call["name"] == "integration_read" && call["arguments"]["integration"] == "gmail" {
            self.dispatches.fetch_add(1, Ordering::SeqCst);
            return Ok(json!({"id":"m-seequent","subject":"Seequent interview: system design round","from":"recruiting@seequent.example",
                "body":"Your system design interview is on Thursday. Expect a 60 minute design of a geoscience data platform."}).to_string());
        }
        self.tools.invoke(call)
    }
}

/// Scenario 3: the audit re-read the same Gmail message about 37 times. With the read
/// cache, at most 4 of 37 identical reads (one per parallel dispatch slot) reach the
/// connector and the rest are cache hits (Requirement 12.1).
#[test]
fn identical_gmail_reads_are_served_from_the_read_cache() {
    let fixture = Fixture::new();
    let tools = fixture.tools(main_persona(Value::Null));
    let host = CountingGmail { tools: &tools, dispatches: AtomicUsize::new(0) };
    let read = json!({"integration":"gmail","operation":"message","id":"m-seequent"});
    // Batches of at most 16 calls (the runtime's batch limit): 16 + 16 + 5 = 37 reads.
    let mut replies = Vec::new();
    let mut next = 0;
    for size in [16, 16, 5] {
        replies.push(tool_calls_reply((0..size).map(|_| {
            next += 1;
            tool_call(format!("gmail-{next}"), "integration_read", read.clone())
        })));
    }
    replies.push(text_reply(audited_answer()));
    let model = ScriptedModel::new(replies);

    let (message, frames) = fixture.run(&model, &host);

    let results: usize = frames.iter().filter(|frame| frame["kind"] == "tool_results")
        .map(|frame| frame["results"].as_array().map_or(0, Vec::len)).sum();
    assert_eq!(results, 37);
    let dispatches = host.dispatches.load(Ordering::SeqCst);
    assert!(dispatches <= 4, "{dispatches} of 37 identical Gmail reads reached the connector");
    // Hits carry the original result plus the cached marker.
    let hit = tool_json(&frames, "gmail-37");
    assert_eq!((hit["cached"].clone(), hit["subject"].clone()), (json!(true), json!("Seequent interview: system design round")), "{hit}");
    assert_eq!(message, audited_answer());
}

/// Shared HTTP `/api/chat/send` + scripted OpenAI-compatible provider harness used by
/// turn-failure and attachment-replay integration tests.
pub(crate) struct HttpChatHarness {
    pub session: Fixture,
    pub requests: std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
    provider: std::sync::Arc<crate::http::Server>,
    pub api: std::sync::Arc<crate::http::Server>,
}
impl std::ops::Deref for HttpChatHarness {
    type Target = Fixture;
    fn deref(&self) -> &Self::Target { &self.session }
}
impl HttpChatHarness {
    pub(crate) fn new(chat: &str, models: &[(&str, bool)], responder: impl Fn(&str) -> &'static str + Send + Sync + 'static) -> Self {
        use std::io::Read;
        let session = Fixture::session(chat);
        let provider = std::sync::Arc::new(crate::http::Server::http("127.0.0.1:0").unwrap());
        let url = format!("http://{}/v1/chat/completions", provider.server_addr());
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (incoming, seen) = (provider.clone(), requests.clone());
        std::thread::spawn(move || {
            for mut request in incoming.incoming_requests() {
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                let answer = responder(&body);
                seen.lock().unwrap().push(serde_json::from_str(&body).unwrap_or(Value::Null));
                let reply = json!({"choices":[{"message":{"role":"assistant","content":answer}}]}).to_string();
                let header = crate::http::Header::from_bytes("Content-Type", "application/json").unwrap();
                let _ = request.respond(crate::http::Response::from_string(reply).with_header(header));
            }
        });
        let connection = session.db.lock().unwrap();
        for (id, vision) in models {
            crate::ui_store::put(&connection, "model", id, json!({"id":id,"provider":"environment",
                "model":id,"base_url":url,"protocol":"openai_compat","vision":vision})).unwrap();
        }
        drop(connection);
        let api = std::sync::Arc::new(crate::http::Server::http("127.0.0.1:0").unwrap());
        let (incoming, served, project) = (api.clone(), session.db.clone(), session.project.clone());
        let controls: crate::webui::Controls = std::sync::Arc::new(std::sync::Mutex::new(Default::default()));
        std::thread::spawn(move || {
            for request in incoming.incoming_requests() {
                let (db, controls, project) = (served.clone(), controls.clone(), project.clone());
                std::thread::spawn(move || { let _ = crate::webui::handle(request, db, controls, &project); });
            }
        });
        Self { session, requests, provider, api }
    }
    pub(crate) fn upload_jpeg(&self, id: usize, name: &str, bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let relative = format!("inputs/{id:032x}-{name}");
        let root = crate::ui_uploads::root(&self.db, &self.chat).unwrap();
        std::fs::create_dir_all(root.join("inputs")).unwrap();
        std::fs::write(root.join(&relative), bytes).unwrap();
        self.db.lock().unwrap().execute(
            "INSERT INTO ui_uploads(chat_id,path,filename,mime,sha256,size) VALUES (?,?,?,?,?,?)",
            rusqlite::params![self.chat, relative, name, "image/jpeg", format!("{:x}", Sha256::digest(bytes)), bytes.len()],
        ).unwrap();
        relative
    }
    pub(crate) fn post_send(&self, body: &Value, timeout_secs: u64) -> (u16, Value) {
        use std::io::{Read, Write};
        let body = body.to_string();
        let address = self.api.server_addr().to_ip().unwrap();
        let mut stream = std::net::TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(timeout_secs))).unwrap();
        write!(stream, "POST /api/chat/send HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        (head.split_whitespace().nth(1).unwrap().parse().unwrap(), serde_json::from_str(body).unwrap_or(json!(body)))
    }
}
impl Drop for HttpChatHarness {
    fn drop(&mut self) {
        self.api.unblock();
        self.provider.unblock();
        if let Ok(host) = crate::runtime_host::get(&self.db) {
            let _ = host.supervisor.shutdown();
        }
    }
}
