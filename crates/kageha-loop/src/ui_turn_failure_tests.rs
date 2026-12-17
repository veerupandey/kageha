//! Turn failures from the first live run (spec autonomous-agent-loop, task 31.1,
//! Requirement 20.11). Each test serves the real chat API (`webui::handle`) from a fresh
//! database, as right after a server start, with a model endpoint that answers every
//! request.
//!
//! Turn 151 of chat `4cc7ad0ecb63` sent two photos of 2.9 MB each and no text. The
//! turn failed after 212 ms without a model call: `ui_attachments::decorate` refused the
//! images because together they exceed the 4 MiB that one message may inline, and the
//! failure path reported only "The agent stopped before completing this turn".
use crate::audited_session_tests::HttpChatHarness;
use crate::webui;
use serde_json::{json, Value};
use std::io::Read;
use std::time::Duration;

const ANSWER: &str = "These are two screenshots.";
/// The sizes of `IMG_7776.jpeg` and `IMG_7777.jpeg` in the live run.
const PHOTO_BYTES: [usize; 2] = [2_857_818, 2_978_706];

struct Fixture(HttpChatHarness);
impl std::ops::Deref for Fixture {
    type Target = HttpChatHarness;
    fn deref(&self) -> &Self::Target { &self.0 }
}
impl Fixture {
    /// A fresh chat `chat` with an executor model `fixture` and a planner model `planner`.
    fn new(chat: &str) -> Self {
        Self(HttpChatHarness::new(chat, &[("fixture", true), ("planner", false)], |_| ANSWER))
    }

    /// Saves a JPEG upload of `size` bytes, as `ui_uploads::upload` does, and returns its path.
    fn upload(&self, name: &str, size: usize) -> String {
        let mut bytes = vec![0u8; size];
        bytes[..4].copy_from_slice(b"\xff\xd8\xff\xe0");
        self.upload_jpeg(size, name, &bytes)
    }

    /// Submits a message to `/api/chat/send`, which answers when the turn is done.
    fn send(&self, request: &str, message: &str, attachments: &[String]) -> (u16, Value) {
        self.post_send(&json!({"session_id":self.chat,"client_request_id":request,"message":message,
            "attachments":attachments,"model":"fixture","planner_model":"planner",
            "capability_preferences":{"vision":"auto"}}), 120)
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

/// The user message of the first model request.
fn first_user_message(fixture: &Fixture) -> Value {
    let requests = fixture.requests.lock().unwrap();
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
    assert!(fixture.requests.lock().unwrap().is_empty());
}

#[test]
fn executor_runs_without_retired_role_or_synthetic_local_reaction() {
    let fixture = Fixture::new("workspace-reaction");
    let main = crate::http::Server::http("127.0.0.1:0").unwrap();
    let retired = crate::http::Server::http("127.0.0.1:0").unwrap();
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
    std::thread::scope(|scope| {
        let client_run = scope.spawn(|| {
            let client = reqwest::blocking::Client::builder().timeout(timeout).build().unwrap();
            let base = format!("http://{}", fixture.api.server_addr());
            client
                .post(format!("{base}/api/chat/stream"))
                .json(&json!({
                    "session_id":fixture.chat,"client_request_id":"overlap",
                    "model":"fixture","planner_model":"planner","capability_preferences":{"vision":"auto"},
                    "message":message,"event_stream":"session"
                }))
                .send().unwrap().error_for_status().unwrap();
        });
        let first = main.recv_timeout(timeout).unwrap().expect("executor started");
        client_run.join().unwrap();

        let answer = |request: crate::http::Request, message: Value| {
            request.respond(crate::http::Response::from_string(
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
    assert_eq!(frames.iter().filter(|frame| frame["payload"]["origin"] == "local").count(), 0);
}

