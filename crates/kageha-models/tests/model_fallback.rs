//! Retries and chain fallback of one model call (design section 10, Requirements 10.3
//! and 14.5), against a scripted local HTTP server. Waits are injected and recorded,
//! except in the cancellation test.
use kageha_core::contracts::execution::{model_failure, Control, ModelFailureKind, ModelPort, ModelRequest, Role};
use kageha_models::{HttpModel, ModelActivity, Provider};
use serde_json::{json, Value};
use std::{
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

mod support;
use support::{reply, serve_requests};

fn serve(responses: Vec<String>) -> (String, std::thread::JoinHandle<Vec<Value>>) {
    let count = responses.len();
    let mut responses = responses.into_iter();
    serve_requests(count, move |_| responses.next().unwrap())
}

fn models(requests: Vec<Value>) -> Vec<String> {
    requests.into_iter().map(|body| body["model"].as_str().unwrap().to_owned()).collect()
}

fn ok(text: &str) -> String {
    let body = json!({"choices":[{"message":{"role":"assistant","content":text}}]}).to_string();
    reply("200 OK", "", "application/json", &body)
}
fn error(status: &str, headers: &str) -> String {
    reply(status, headers, "application/json", r#"{"error":{"code":"temporary"}}"#)
}

/// A chain of `models` on the scripted server, with recorded activity and waits.
struct Chain {
    model: HttpModel,
    events: Arc<Mutex<Vec<ModelActivity>>>,
    waits: Arc<Mutex<Vec<Duration>>>,
}
fn chain(url: &str, models: &[&str], record_waits: bool) -> Chain {
    let events = Arc::new(Mutex::new(Vec::new()));
    let waits = Arc::new(Mutex::new(Vec::new()));
    let (observed, recorded) = (events.clone(), waits.clone());
    let providers = models
        .iter()
        .map(|name| Provider { url: url.into(), key: String::new(), model: (*name).into(), protocol: "openai_compat".into(), reasoning_effort: None, session_header: None })
        .collect();
    let mut model = HttpModel::new(providers)
        .unwrap()
        .with_activity(Some(Arc::new(move |event| observed.lock().unwrap().push(event))));
    if record_waits {
        model = model.with_wait(Arc::new(move |delay, control: &Control<'_>| {
            recorded.lock().unwrap().push(delay);
            control.check()
        }));
    }
    Chain { model, events, waits }
}
fn ask(model: &HttpModel, role: Role, cancelled: &AtomicBool) -> io::Result<Value> {
    let request = ModelRequest { messages: vec![json!({"role":"user","content":"Continue"})], tools: vec![], role };
    // No call deadline: a wait longer than the time left would be skipped for the next model.
    let control = Control { cancelled, deadline: None };
    model.complete(request, &control).map(|reply| reply.content)
}
fn fallbacks(events: &Mutex<Vec<ModelActivity>>) -> Vec<(Role, String, String, &'static str)> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            ModelActivity::Fallback { role, from, to, cause } => Some((*role, from.clone(), to.clone(), *cause)),
            _ => None,
        })
        .collect()
}
fn within(delay: Duration, base: u64) -> bool {
    let base = Duration::from_secs(base);
    delay >= base && delay <= base + base / 4
}

#[test]
fn matcha_subagent_research_works_with_a_strict_chat_template() {
    let request_text = "Use subagents to research";
    let goal = "Find source-backed product details for the matcha launch.";
    let (url, server) = serve_requests(2, move |body| {
        let messages = body["messages"].as_array().unwrap();
        if messages.windows(2).any(|pair| pair[0]["role"] == "system" && pair[1]["role"] == "system") {
            return reply("400 Bad Request", "", "application/json",
                r#"{"error":{"message":"Consecutive system messages are unsupported by this chat template"}}"#);
        }
        if messages.last().unwrap()["content"] == request_text {
            let proposal = json!({"choices":[{"finish_reason":"tool_calls","message":{
                "role":"assistant","tool_calls":[{"id":"worker-1","type":"function","function":{
                    "name":"agent_spawn","arguments":json!({"agent_id":"main","objective":goal}).to_string()
                }}]
            }}]}).to_string();
            return reply("200 OK", "", "application/json", &proposal);
        }
        assert_eq!(messages[0]["content"], "Complete your assigned research.\n\nRead only the supplied sources.");
        assert_eq!(messages.last().unwrap()["content"], goal);
        ok("The source describes the Signature Ceremonial tin.")
    });
    let model = HttpModel::new(vec![Provider {
        url, key:String::new(), model:"strict-fixture".into(), protocol:"openai_compat".into(), reasoning_effort: None, session_header: None,
    }]).unwrap().with_timeout(Duration::from_secs(3)).unwrap();
    let cancelled = AtomicBool::new(false);
    let control = Control {cancelled:&cancelled,deadline:None};
    let master = model.complete(ModelRequest {
        messages: vec![
            json!({"role":"system","content":"Keep working on the current topic."}),
            json!({"role":"system","content":"Use an independent worker for delegated research."}),
            json!({"role":"user","content":"Research assets and product facts for my matcha launch."}),
            json!({"role":"assistant","content":"I can check the product and visual sources."}),
            json!({"role":"user","content":request_text}),
        ],
        tools: vec![json!({"type":"function","function":{"name":"agent_spawn","parameters":{
            "type":"object","properties":{"agent_id":{"type":"string"},"objective":{"type":"string"}},
            "required":["agent_id","objective"]
        }}})],
        role: Role::Executor,
    },&control).unwrap();
    assert_eq!(master.tool_calls.len(),1);
    let call = &master.tool_calls[0];
    assert_eq!(call.name,"agent_spawn");
    assert_eq!(call.arguments["objective"],goal);

    let worker = model.complete(ModelRequest {
        messages: vec![
            json!({"role":"system","content":"Complete your assigned research."}),
            json!({"role":"system","content":"Read only the supplied sources."}),
            json!({"role":"user","content":call.arguments["objective"]}),
        ],
        tools:vec![],
        role:Role::Executor,
    },&control).unwrap();
    assert_eq!(worker.content,"The source describes the Signature Ceremonial tin.");
    assert_eq!(models(server.join().unwrap()),["strict-fixture";2]);
}

#[test]
fn server_errors_retry_the_same_model_with_backoff() {
    let (url, server) = serve(vec![error("503 Unavailable", ""), error("502 Bad Gateway", ""), ok("Recovered")]);
    let chain = chain(&url, &["primary", "backup"], true);
    let reply = ask(&chain.model, Role::Executor, &AtomicBool::new(false)).unwrap();
    assert_eq!(reply, "Recovered");
    assert_eq!(models(server.join().unwrap()), ["primary"; 3]);
    let waits = chain.waits.lock().unwrap().clone();
    assert!(waits.len() == 2 && within(waits[0], 1) && within(waits[1], 4), "{waits:?}");
    assert!(fallbacks(&chain.events).is_empty());
}

#[test]
fn rate_limits_honor_retry_after_then_fall_back_along_the_chain() {
    let (url, server) = serve(vec![
        error("429 Too Many Requests", "Retry-After: 30\r\n"),
        error("429 Too Many Requests", "Retry-After: 2\r\n"),
        error("429 Too Many Requests", "Retry-After: 600\r\n"),
        error("429 Too Many Requests", "Retry-After: 30\r\n"),
        ok("From backup"),
    ]);
    let chain = chain(&url, &["primary", "backup"], true);
    let reply = ask(&chain.model, Role::Planner, &AtomicBool::new(false)).unwrap();
    assert_eq!(reply, "From backup");
    assert_eq!(models(server.join().unwrap()), ["primary", "primary", "primary", "primary", "backup"]);
    // Retry-After when it is longer than the backoff, capped at 60 s.
    let waits = chain.waits.lock().unwrap().clone();
    assert_eq!(waits.len(), 3, "{waits:?}");
    assert_eq!(waits[0], Duration::from_secs(30));
    assert!(within(waits[1], 4), "{waits:?}");
    assert_eq!(waits[2], Duration::from_secs(60));
    assert_eq!(fallbacks(&chain.events), [(Role::Planner, "primary".into(), "backup".into(), "rate_limited")]);
}

#[test]
fn rate_limit_retries_are_shared_across_distinct_routes_and_reset_next_response() {
    let (url, server) = serve(vec![
        reply("401 Unauthorized", "", "application/json", r#"{"error":{"code":"expired_secret_key"}}"#),
        error("429 Too Many Requests", "Retry-After: 2\r\n"),
        error("429 Too Many Requests", ""),
        error("429 Too Many Requests", ""),
        error("429 Too Many Requests", ""),
        error("429 Too Many Requests", "Retry-After: 30\r\n"),
        ok("Distinct fallback"),
        error("429 Too Many Requests", "Retry-After: 3\r\n"),
        ok("Next response"),
    ]);
    let chain = chain(&url, &["expired", "fast", "fast", "expired", "other", "last"], true);
    let cancelled = AtomicBool::new(false);
    assert_eq!(ask(&chain.model, Role::Executor, &cancelled).unwrap(), "Distinct fallback");
    assert_eq!(ask(&chain.model, Role::Executor, &cancelled).unwrap(), "Next response");
    assert_eq!(models(server.join().unwrap()), [
        "expired", "fast", "fast", "fast", "fast", "other", "last", "last", "last",
    ]);
    let waits = chain.waits.lock().unwrap();
    assert_eq!(waits.len(), 4, "{waits:?}");
    assert_eq!(waits[0], Duration::from_secs(2));
    assert!(within(waits[1], 4) && within(waits[2], 16), "{waits:?}");
    assert_eq!(waits[3], Duration::from_secs(3));
    assert_eq!(fallbacks(&chain.events), [
        (Role::Executor, "expired".into(), "fast".into(), "auth"),
        (Role::Executor, "fast".into(), "other".into(), "rate_limited"),
        (Role::Executor, "other".into(), "last".into(), "rate_limited"),
    ]);
}

#[test]
fn authentication_failure_falls_back_at_once() {
    let (url, server) = serve(vec![error("401 Unauthorized", ""), ok("From backup")]);
    let chain = chain(&url, &["primary", "backup"], true);
    assert_eq!(ask(&chain.model, Role::Reviewer, &AtomicBool::new(false)).unwrap(), "From backup");
    assert_eq!(models(server.join().unwrap()), ["primary", "backup"]);
    assert!(chain.waits.lock().unwrap().is_empty());
    assert_eq!(fallbacks(&chain.events), [(Role::Reviewer, "primary".into(), "backup".into(), "auth")]);
}

#[test]
fn a_partially_streamed_tool_call_is_not_retried_or_sent_elsewhere() {
    let stream = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call\",\"function\":{\"name\":\"write\",\"arguments\":\"{\"}}]}}]}\n\n";
    let (url, server) = serve(vec![reply("200 OK", "", "text/event-stream", stream)]);
    let chain = chain(&url, &["primary", "backup"], true);
    let error = ask(&chain.model, Role::Executor, &AtomicBool::new(false)).unwrap_err();
    let failure = model_failure(&error).unwrap();
    assert_eq!(failure.kind, ModelFailureKind::InterruptedStream);
    assert!(failure.partial_tool_calls);
    assert_eq!(models(server.join().unwrap()), ["primary"]);
    assert!(chain.waits.lock().unwrap().is_empty() && fallbacks(&chain.events).is_empty());
}

#[test]
fn a_context_limit_surfaces_typed_for_compaction() {
    let body = r#"{"error":{"code":"context_length_exceeded"}}"#;
    let (url, server) = serve(vec![reply("400 Bad Request", "", "application/json", body)]);
    let chain = chain(&url, &["primary", "backup"], true);
    let error = ask(&chain.model, Role::Executor, &AtomicBool::new(false)).unwrap_err();
    assert_eq!(model_failure(&error).unwrap().kind, ModelFailureKind::ContextLimit);
    assert_eq!(models(server.join().unwrap()), ["primary"]);
    assert!(fallbacks(&chain.events).is_empty());
}

#[test]
fn cancellation_stops_the_wait_between_attempts() {
    let (url, server) = serve(vec![error("503 Unavailable", "Retry-After: 30\r\n")]);
    let chain = chain(&url, &["primary", "backup"], false);
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        flag.store(true, Ordering::Release);
    });
    let started = Instant::now();
    let error = ask(&chain.model, Role::Executor, &cancelled).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert!(started.elapsed() < Duration::from_secs(5));
    canceller.join().unwrap();
    assert_eq!(models(server.join().unwrap()), ["primary"]);
    assert!(chain.events.lock().unwrap().iter().any(|event| matches!(event, ModelActivity::Backoff { seconds: 30 })));
    assert!(fallbacks(&chain.events).is_empty());
}

#[test]
fn interactive_chain_patience_bounds_retries_and_emits_non_secret_route() {
    let (url, server) = serve(vec![
        error("429 Too Many Requests", "Retry-After: 1\r\n"),
        error("429 Too Many Requests", "Retry-After: 1\r\n"),
        error("429 Too Many Requests", "Retry-After: 1\r\n"),
        error("429 Too Many Requests", "Retry-After: 1\r\n"),
        error("429 Too Many Requests", "Retry-After: 1\r\n"),
        error("429 Too Many Requests", "Retry-After: 1\r\n"),
        error("429 Too Many Requests", "Retry-After: 1\r\n"),
    ]);
    let mut chain = chain(&url, &["primary", "backup"], true);
    chain.model = chain
        .model
        .with_chain_patience(kageha_models::retry::INTERACTIVE_CHAIN_PATIENCE);
    let err = ask(&chain.model, Role::Executor, &AtomicBool::new(false)).unwrap_err();
    assert_eq!(model_failure(&err).unwrap().http_status, Some(429));
    // Round 0: primary (1 + 3 rate-limit retries) + backup (1) = 5 calls.
    // Round 1 (after 15s <= 30s): primary (1, no extra 429 retries because cap is shared across rounds) + backup (1) = 2 calls.
    // Round 2 would need 15 + 30 = 45s > 30s, so it stops immediately. Total = 7 calls.
    let seen = models(server.join().unwrap());
    assert_eq!(seen.len(), 7, "expected bounded interactive passes, got {seen:?}");
    let routes: Vec<String> = chain
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            ModelActivity::Failed { route, .. } => Some(route.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(routes.len(), 7);
    assert!(routes.iter().all(|r| r.starts_with("openai_compat@127.0.0.1#")));
}

#[test]
fn shared_route_health_fast_failover_skips_429_retries_and_demotes_across_turns() {
    let health = Arc::new(kageha_models::RouteHealth::new());
    let (url, server) = serve(vec![
        // Turn 1: primary 429 -> fast failover directly to backup (0 retries on primary) -> backup OK
        error("429 Too Many Requests", "Retry-After: 60\r\n"),
        ok("turn-1-backup"),
        // Turn 2 (fresh HttpModel sharing RouteHealth): backup tried FIRST -> 1 call OK
        ok("turn-2-backup"),
        // Turn 3 (both cooled): backup gets 429; since primary is ALSO cooled, backup retains retries (1+3) then falls back to primary
        error("429 Too Many Requests", "Retry-After: 60\r\n"),
        error("429 Too Many Requests", "Retry-After: 60\r\n"),
        error("429 Too Many Requests", "Retry-After: 60\r\n"),
        error("429 Too Many Requests", "Retry-After: 60\r\n"),
        ok("turn-3-recovered"),
    ]);

    let turn1 = chain(&url, &["primary", "backup"], true);
    let m1 = turn1.model.with_route_health(health.clone()).with_fast_failover(true);
    let r1 = ask(&m1, Role::Executor, &AtomicBool::new(false)).unwrap();
    assert_eq!(r1, "turn-1-backup");

    let turn2 = chain(&url, &["primary", "backup"], true);
    let m2 = turn2.model.with_route_health(health.clone()).with_fast_failover(true);
    let r2 = ask(&m2, Role::Executor, &AtomicBool::new(false)).unwrap();
    assert_eq!(r2, "turn-2-backup");

    // Turn 3: backup gets 429 -> primary is also cooled, so backup does NOT skip to empty; falls back to primary and succeeds
    let turn3 = chain(&url, &["primary", "backup"], true);
    let m3 = turn3
        .model
        .with_route_health(health.clone())
        .with_fast_failover(true)
        .with_chain_patience(Duration::ZERO);
    let r3 = ask(&m3, Role::Executor, &AtomicBool::new(false)).unwrap();
    assert_eq!(r3, "turn-3-recovered");

    let seen = models(server.join().unwrap());
    // Turn 1: [primary, backup], Turn 2: [backup], Turn 3: [backup, primary] (backup failed -> primary succeeded)
    assert_eq!(seen[0], "primary");
    assert_eq!(seen[1], "backup");
    assert_eq!(seen[2], "backup");
    assert_eq!(seen[3], "backup");
    assert_eq!(*seen.last().unwrap(), "primary");
}
