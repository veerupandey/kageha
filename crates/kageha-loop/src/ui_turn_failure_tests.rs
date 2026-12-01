//! Turn failures from the first live run (spec autonomous-agent-loop, task 31.1,
//! Requirement 20.11). Each test serves the real chat API (`webui::handle`) from a fresh
//! database, as right after a server start, with a model endpoint that answers every
//! request.
//!
//! Turn 151 of chat `4cc7ad0ecb63` sent two photos of 2.9 MB each and no text. The
//! turn failed after 212 ms without a model call: `ui_attachments::decorate` refused the
//! images because together they exceed the 4 MiB that one message may inline, and the
//! failure path reported only "The agent stopped before completing this turn".
use crate::webui::{self, Database};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ANSWER: &str = "These are two screenshots.";
/// The sizes of `IMG_7776.jpeg` and `IMG_7777.jpeg` in the live run.
const PHOTO_BYTES: [usize; 2] = [2_857_818, 2_978_706];

/// An OpenAI-compatible model endpoint that answers every request with `ANSWER`.
struct Provider {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    server: Arc<tiny_http::Server>,
}
impl Provider {
    fn start() -> Self {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let url = format!("http://{}/v1/chat/completions", server.server_addr());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (incoming, seen) = (server.clone(), requests.clone());
        std::thread::spawn(move || {
            for mut request in incoming.incoming_requests() {
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                seen.lock().unwrap().push(serde_json::from_str(&body).unwrap_or(Value::Null));
                let reply = json!({"choices":[{"message":{"role":"assistant","content":ANSWER}}]}).to_string();
                let header = tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap();
                let _ = request.respond(tiny_http::Response::from_string(reply).with_header(header));
            }
        });
        Self { url, requests, server }
    }
}
impl Drop for Provider {
    fn drop(&mut self) {
        self.server.unblock();
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    db: Database,
    chat: String,
    provider: Provider,
    api: Arc<tiny_http::Server>,
}

impl Fixture {
    /// A fresh chat `chat` with an executor model `fixture` and a planner model `planner`.
    fn new(chat: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let project = directory.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let provider = Provider::start();
        let connection = Connection::open(directory.path().join("native-chats.sqlite")).unwrap();
        // The table `server::run` creates.
        connection.execute_batch(
            "CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY AUTOINCREMENT,chat_id TEXT NOT NULL,
                 request_id TEXT NOT NULL,message TEXT NOT NULL,answer TEXT,status TEXT NOT NULL,UNIQUE(chat_id,request_id));
             CREATE UNIQUE INDEX native_chat_running ON native_chat_turns(chat_id) WHERE status IN ('running','waiting_for_unlock');",
        ).unwrap();
        webui::initialize(&connection).unwrap();
        crate::ui_credentials::use_disposable_key(&connection).unwrap();
        connection.execute("INSERT INTO ui_sessions(id,title,created_at,updated_at) VALUES (?,?,0,0)", [chat, "Photos"]).unwrap();
        crate::ui_approvals::main_default(&connection, chat, "main").unwrap();
        for id in ["fixture", "planner"] {
            crate::ui_store::put(&connection, "model", id, json!({"id":id,"provider":"environment",
                "model":id,"base_url":provider.url,"protocol":"openai_compat",
                // An image-capable executor, so attached photos are inlined (Requirement 20.2).
                "vision":id == "fixture"})).unwrap();
        }
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        let root = crate::ui_workspace::open_for_chat(&db, chat).unwrap().root().to_path_buf();
        crate::ui_tools::test_free_disk::set(&root, u64::MAX);
        let api = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let (incoming, served) = (api.clone(), db.clone());
        let controls: webui::Controls = Arc::new(Mutex::new(Default::default()));
        std::thread::spawn(move || {
            for request in incoming.incoming_requests() {
                let (db, controls, project) = (served.clone(), controls.clone(), project.clone());
                std::thread::spawn(move || {
                    let _ = webui::handle(request, db, controls, &project);
                });
            }
        });
        Self { _directory: directory, db, chat: chat.into(), provider, api }
    }

    /// Saves a JPEG upload of `size` bytes, as `ui_uploads::upload` does, and returns its path.
    fn upload(&self, name: &str, size: usize) -> String {
        let mut bytes = vec![0u8; size];
        bytes[..4].copy_from_slice(b"\xff\xd8\xff\xe0");
        let relative = format!("inputs/{:032x}-{name}", size);
        let root = crate::ui_uploads::root(&self.db, &self.chat).unwrap();
        std::fs::create_dir_all(root.join("inputs")).unwrap();
        std::fs::write(root.join(&relative), &bytes).unwrap();
        self.db.lock().unwrap().execute(
            "INSERT INTO ui_uploads(chat_id,path,filename,mime,sha256,size) VALUES (?,?,?,?,?,?)",
            params![self.chat, relative, name, "image/jpeg", format!("{:x}", Sha256::digest(&bytes)), size],
        ).unwrap();
        relative
    }

    /// Submits a message to `/api/chat/send`, which answers when the turn is done.
    fn send(&self, request: &str, message: &str, attachments: &[String]) -> (u16, Value) {
        let body = json!({"session_id":self.chat,"client_request_id":request,"message":message,
            "attachments":attachments,"model":"fixture","planner_model":"planner",
            "capability_preferences":{"vision":"auto"}}).to_string();
        let address = self.api.server_addr().to_ip().unwrap();
        let mut stream = std::net::TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(120))).unwrap();
        write!(stream, "POST /api/chat/send HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(json!(body)))
    }

    fn done(&self, turn: &str) -> Value {
        let payload: String = self.db.lock().unwrap().query_row(
            "SELECT payload FROM ui_events WHERE turn_id=? AND event='done'", [turn], |row| row.get(0)).unwrap();
        serde_json::from_str(&payload).unwrap()
    }

    fn result(&self, turn: &str) -> Value {
        let result: String = self.db.lock().unwrap().query_row(
            "SELECT result FROM ui_runtime_results WHERE turn=?", [turn], |row| row.get(0)).unwrap();
        serde_json::from_str(&result).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.api.unblock();
        if let Ok(host) = crate::runtime_host::get(&self.db) {
            let _ = host.supervisor.shutdown();
        }
    }
}

/// The user message of the first model request.
fn first_user_message(fixture: &Fixture) -> Value {
    let requests = fixture.provider.requests.lock().unwrap();
    let first = requests.iter().find(|r| r["tools"].as_array().is_some_and(|tools| !tools.is_empty())).expect("the executor was called");
    first["messages"].as_array().unwrap().iter().rev().find(|m| m["role"] == "user").unwrap().clone()
}

#[test]
fn a_first_turn_with_two_large_photos_and_no_text_reaches_the_model() {
    let fixture = Fixture::new("photos-chat");
    let paths: Vec<String> = ["IMG_7776.jpeg", "IMG_7777.jpeg"].iter().zip(PHOTO_BYTES)
        .map(|(name, size)| fixture.upload(name, size)).collect();
    let (status, done) = fixture.send("request-photos", "", &paths);
    assert_eq!(status, 200, "{done}");
    let turn = webui::turn_id(&fixture.chat, "request-photos");
    let done = fixture.done(&turn);
    assert_eq!(done["status"], "success", "{done}");
    assert!(done["failure_code"].is_null() && done["failure_detail"].is_null(), "{done}");
    // The first photo fits the 4 MiB inline limit; the second stays a file, and the
    // message says so.
    let user = first_user_message(&fixture);
    let blocks = user["content"].as_array().expect("image content parts");
    assert_eq!(blocks.iter().filter(|block| block["type"] == "image_url").count(), 1, "{}", blocks[0]);
    let text = blocks[0]["text"].as_str().unwrap();
    assert!(text.contains(&format!("- `{}`", paths[0])) && text.contains(&format!("- `{}`", paths[1])), "{text}");
    assert!(text.contains(&format!("[Host note: the images `{}` are not shown inline", paths[1])), "{text}");
}

#[test]
fn an_unrecognized_setup_error_is_logged_and_its_redacted_detail_reaches_the_result_and_done_event() {
    let fixture = Fixture::new("failing-chat");
    let turn = webui::turn_id(&fixture.chat, "request-fails");
    let token = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    crate::ui_turn_failure::test_hooks::inject(&turn, "Model routing setup failed",
        &format!("provider answered 401 for token={token}"));
    let (status, reply) = fixture.send("request-fails", "Summarize my notes", &[]);
    assert_eq!(status, 200, "{reply}");
    let done = fixture.done(&turn);
    assert_eq!((done["status"].as_str(), done["failure_code"].as_str()), (Some("error"), Some("execution_failed")), "{done}");
    let detail = done["failure_detail"].as_str().expect("failure_detail");
    assert!(detail.starts_with("Model routing setup failed: provider answered 401 for token="), "{detail}");
    assert!(detail.contains("[redacted]") && !detail.contains(token), "{detail}");
    let result = fixture.result(&turn);
    assert_eq!(result["failure_detail"], done["failure_detail"], "{result}");
    assert_eq!(result["failure_id"], done["failure_id"], "{result}");
    // One log line names the failure id, the chat and the turn.
    let lines = crate::ui_turn_failure::test_hooks::logged(&turn);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let expected = format!("turn failed failure_id={} chat={} turn={turn} error=Model routing setup failed: provider answered 401 for token=",
        result["failure_id"].as_str().unwrap(), fixture.chat);
    assert!(lines[0].starts_with(&expected) && !lines[0].contains(token), "{}", lines[0]);
    // The model was never called.
    assert!(fixture.provider.requests.lock().unwrap().is_empty());
}

#[test]
fn workspace_reaction_arrives_within_five_seconds_and_the_executor_continues() {
    use std::io::{BufRead, BufReader};
    use std::time::Instant;

    let fixture = Fixture::new("workspace-reaction");
    let main = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let retired = tiny_http::Server::http("127.0.0.1:0").unwrap();
    {
        let conn = fixture.db.lock().unwrap();
        for (name, endpoint) in [("fixture", &main), ("brief", &retired)] {
            crate::ui_store::put(&conn, "model", name, json!({
                "id":name,"provider":"environment","model":name,"protocol":"openai_compat",
                "base_url":format!("http://{}/v1/chat/completions", endpoint.server_addr())
            })).unwrap();
        }
        crate::ui_store::put(&conn, "setting", "roles", json!({"acknowledgment":"brief"})).unwrap();
    }
    let root = crate::ui_workspace::open_for_chat(&fixture.db, &fixture.chat).unwrap();
    std::fs::write(root.root().join("fixture.txt"), "violet").unwrap();
    let timeout = Duration::from_secs(5);
    let message = "Read the file fixture.txt and tell me the color.";
    let started = Instant::now();
    std::thread::scope(|scope| {
        let reaction = scope.spawn(|| {
            let client = reqwest::blocking::Client::builder().timeout(timeout).build().unwrap();
            let base = format!("http://{}", fixture.api.server_addr());
            let mut payload = json!({
                "session_id":fixture.chat,"client_request_id":"overlap",
                "model":"fixture","planner_model":"planner","capability_preferences":{"vision":"auto"},
                "message":message,"event_stream":"session"
            });
            let accepted: Value = client
                .post(format!("{base}/api/chat/stream"))
                .json(&payload)
                .send().unwrap().error_for_status().unwrap().json().unwrap();
            let after = accepted["after_sequence"].as_i64().unwrap();
            let response = client
                .get(format!("{base}/api/sessions/{}/live/stream?after={after}&include_live=0", fixture.chat))
                .send().unwrap().error_for_status().unwrap();
            let is_reaction = |frame: &Value| {
                frame["kind"] == "assistant_progress" && frame["payload"]["origin"] == "local"
            };
            let data = |line: String| -> Option<Value> {
                serde_json::from_str(line.strip_prefix("data: ")?).ok()
            };
            let frame = BufReader::new(response).lines().map(Result::unwrap).filter_map(data).find_map(|packet| {
                packet["events"].as_array()?.iter().find(|frame| is_reaction(frame)).cloned()
            }).expect("workspace reaction should reach the session stream while the model is pending");
            let elapsed = started.elapsed();
            assert!(elapsed < timeout, "reaction took {elapsed:?} on the session stream");

            payload.as_object_mut().unwrap().remove("event_stream");
            let legacy = client
                .post(format!("{base}/api/chat/stream"))
                .json(&payload)
                .send().unwrap().error_for_status().unwrap();
            let replayed = BufReader::new(legacy).lines().map(Result::unwrap)
                .filter_map(data).find(is_reaction)
                .expect("the turn stream should flush the reaction while the model is pending");
            assert!(started.elapsed() < timeout, "reaction was delayed on the turn stream");
            assert_eq!(replayed["sequence"], frame["sequence"]);
            (frame, elapsed)
        });
        let first = main.recv_timeout(timeout).unwrap().expect("executor started before the reaction");
        let executor_started = started.elapsed();
        let (frame, elapsed) = reaction.join().unwrap();
        assert!(executor_started < elapsed, "executor waited for the reaction");
        assert_eq!(frame["payload"]["text"], "👀");
        assert!(elapsed < timeout, "reaction took {elapsed:?}");
        eprintln!("Workspace reaction reached the stream in {elapsed:?}");

        let answer = |request: tiny_http::Request, message: Value| {
            request.respond(tiny_http::Response::from_string(
                json!({"choices":[{"message":message}]}).to_string()
            )).unwrap();
        };
        answer(first, json!({"role":"assistant","content":null,"tool_calls":[{
            "id":"read","type":"function","function":{"name":"read_file","arguments":r#"{"path":"fixture.txt"}"#}
        }]}));
        let mut second = main.recv_timeout(timeout).unwrap().expect("executor continued after reading the file");
        let mut body = String::new();
        second.as_reader().read_to_string(&mut body).unwrap();
        assert!(body.contains("violet"), "executor should receive the file contents");
        assert!(!body.contains("👀"), "the reaction should stay out of model context");
        answer(second, json!({"role":"assistant","content":"violet"}));
    });
    assert_eq!(fixture.send("overlap", message, &[]).1["message"], "violet");
    assert!(retired.try_recv().unwrap().is_none(), "the old role should make no calls");
    let turn = webui::turn_id(&fixture.chat, "overlap");
    let connection = fixture.db.lock().unwrap();
    let calls: u32 = connection.query_row(
        "SELECT used_model_calls FROM ui_request_budgets WHERE id=?", [&turn], |row| row.get(0),
    ).unwrap();
    assert_eq!(calls, 2);
    let frames = webui::event_frames(&connection, &fixture.chat, &turn, 0).unwrap();
    assert_eq!(frames.iter().filter(|frame| frame["payload"]["origin"] == "local").count(), 1);
}

#[test]
fn a_quick_answer_suppresses_the_workspace_reaction() {
    let fixture = Fixture::new("quick-answer");
    let started = std::time::Instant::now();
    let (status, result) = fixture.send("quick", "Hello!", &[]);
    assert_eq!(status, 200);
    assert_eq!(result["message"], ANSWER);
    // Check after the one-shot timer would have fired.
    std::thread::sleep(Duration::from_millis(2200).saturating_sub(started.elapsed()));
    let turn = webui::turn_id(&fixture.chat, "quick");
    let frames = webui::event_frames(&fixture.db.lock().unwrap(), &fixture.chat, &turn, 0).unwrap();
    assert!(!frames.iter().any(|frame| frame["payload"]["origin"] == "local"));
}
