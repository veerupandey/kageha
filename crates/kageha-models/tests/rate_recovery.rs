use kageha_core::contracts::execution::{Control, ModelPort, ModelRequest};
use kageha_models::{HttpModel, ModelActivity, Provider};
use serde_json::json;
use std::{
    net::TcpListener,
    sync::{atomic::AtomicBool, Arc, Mutex},
    time::{Duration, Instant},
};

mod support;
use support::{reply, serve_requests};

#[test]
fn rate_limit_retries_only_the_model_request_and_honors_retry_after() {
    let mut first_arrival = None;
    let (url, server) = serve_requests(2, move |body| {
        assert_eq!(body["messages"][0]["content"], "Continue the existing draft");
        if let Some(first) = first_arrival {
            assert!(Instant::now().duration_since(first) >= Duration::from_secs(1));
            reply("200 OK", "", "application/json", &json!({"choices":[{"message":{
                "role":"assistant","content":"Recovered","tool_calls":[]
            }}]}).to_string())
        } else {
            first_arrival = Some(Instant::now());
            reply("429 Too Many Requests", "Retry-After: 1\r\n", "application/json",
                &json!({"error":"temporary"}).to_string())
        }
    });
    let activity = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&activity);
    let model = HttpModel::new(vec![Provider {
        url,
        key: String::new(),
        model: "fixture".into(),
        protocol: "openai_compat".into(),
        reasoning_effort: None,
        session_header: None,
    }])
    .unwrap()
    .with_activity(Some(Arc::new(move |event| observed.lock().unwrap().push(event))));
    let cancelled = AtomicBool::new(false);
    let reply = model
        .complete(
            ModelRequest {
                messages: vec![json!({"role":"user","content":"Continue the existing draft"})],
                tools: vec![],
                role: Default::default(),
            },
            &Control {
                cancelled: &cancelled,
                deadline: Some(Instant::now() + Duration::from_secs(8)),
            },
        )
        .unwrap();
    assert_eq!(reply.content, "Recovered");
    assert!(reply.tool_calls.is_empty());
    assert!(matches!(
        activity.lock().unwrap().as_slice(),
        [
            ModelActivity::Requesting { fallback: false, .. },
            ModelActivity::Failed { status: Some(429), .. },
            ModelActivity::Backoff { seconds: 1 },
            ModelActivity::Requesting { fallback: false, .. },
            ModelActivity::FirstVisibleOutput { .. },
        ]
    ));
    server.join().unwrap();
}

#[test]
fn permanent_primary_failure_is_reported_once_and_fallback_is_reused() {
    let (url, server) = serve_requests(3, |body| {
        let primary = body["model"] == "primary";
        let status = if primary { "401 Unauthorized" } else { "200 OK" };
        let body = if primary { json!({"error":"private-provider-body"}) } else {
            json!({"choices":[{"message":{"role":"assistant","content":"Recovered"}}]})
        };
        reply(status, "", "application/json", &body.to_string())
    });
    let activity = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&activity);
    let model = HttpModel::new(["primary", "backup"].into_iter().map(|name| Provider {
        url: url.clone(), key: String::new(), model: name.into(), protocol: "openai_compat".into(), reasoning_effort: None, session_header: None,
    }).collect()).unwrap().with_activity(Some(Arc::new(move |event| observed.lock().unwrap().push(event))));
    let cancelled = AtomicBool::new(false);
    for _ in 0..2 {
        let reply = model.complete(ModelRequest {
            messages: vec![json!({"role":"user","content":"Continue"})], tools: vec![], role: Default::default(),
        }, &Control { cancelled: &cancelled, deadline: Some(Instant::now() + Duration::from_secs(5)) }).unwrap();
        assert_eq!(reply.content, "Recovered");
    }
    assert_eq!(activity.lock().unwrap().iter().filter(|event|
        matches!(event, ModelActivity::Failed { status: Some(401), category: "authentication", .. })
    ).count(), 1);
    let models: Vec<_> = server.join().unwrap().into_iter().map(|body| body["model"].clone()).collect();
    assert_eq!(models, vec![json!("primary"), json!("backup"), json!("backup")]);
}

#[test]
fn unsupported_models_and_transient_outages_have_bounded_attempts() {
    // 404 fails once. A transient 503 gets 1 attempt plus 3 retries per pass, and the whole
    // chain is walked again after 15 s and 30 s waits; the next 60 s wait would pass the
    // 60 s deadline, so 3 passes run. Waits are skipped here.
    for (status, expected) in [(404, 1), (503, 12)] {
        let (url, server) = serve_requests(expected, move |_| {
            reply(&format!("{status} Failure"), "Retry-After: 1\r\n", "application/json", "{}")
        });
        let events = Arc::new(Mutex::new(Vec::new())); let observed = events.clone();
        let model = HttpModel::new(vec![Provider { url, key: String::new(), model: "fixture".into(), protocol: "openai_compat".into(), reasoning_effort: None, session_header: None }]).unwrap()
            .with_activity(Some(Arc::new(move |event| observed.lock().unwrap().push(event))))
            .with_wait(Arc::new(|_, control: &Control<'_>| control.check()));
        let cancel = AtomicBool::new(false);
        // The deadline leaves room for the computed 1 + 4 + 16 s of (skipped) waits.
        let result = model.complete(ModelRequest { messages: vec![json!({"role":"user","content":"test"})], tools: vec![], role: Default::default() }, &Control { cancelled: &cancel, deadline: Some(Instant::now()+Duration::from_secs(60)) });
        assert!(result.is_err());
        assert_eq!(events.lock().unwrap().iter().filter(|e| matches!(e, ModelActivity::Failed { .. })).count(), expected);
        server.join().unwrap();
    }
}

#[test]
fn total_deadline_stops_a_slow_provider_without_trying_more_routes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/chat/completions", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (_socket, _) = listener.accept().unwrap();
        std::thread::sleep(Duration::from_millis(700));
    });
    let model = HttpModel::new(vec![Provider { url, key: String::new(), model: "slow".into(), protocol: "openai_compat".into(), reasoning_effort: None, session_header: None }]).unwrap();
    let cancel = AtomicBool::new(false); let started = Instant::now();
    let error = model.complete(ModelRequest { messages: vec![json!({"role":"user","content":"test"})], tools: vec![], role: Default::default() }, &Control { cancelled: &cancel, deadline: Some(started+Duration::from_millis(150)) }).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert!(started.elapsed() < Duration::from_millis(600));
    server.join().unwrap();
}
