#[cfg(feature = "test-support")]
use kageha_runtime::test_support;
#[cfg(not(feature = "test-support"))]
use kageha_runtime::{execution, turn};
use kageha_runtime::{execution::*, turn::Start};
#[cfg(not(feature = "test-support"))]
#[path = "../src/test_support.rs"]
#[allow(dead_code)]
mod test_support;
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    io,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use test_support::{FakeTools, ScriptedModel};
fn tools() -> FakeTools {
    let tools = FakeTools::new().with_tool(
        "echo",
        ToolReply::success("Tool failed: reference text".into()),
    );
    tools.queue_reply(
        "echo",
        ToolReply::success("Tool failed: reference text".into()),
    );
    tools.queue_reply("echo", ToolReply::failure("declared failure"));
    tools
}

fn start() -> Start {
    Start {
        version: 1,
        max_model_calls: 4,
        messages: vec![json!({"role":"user","content":"work"})],
    }
}

#[test]
fn configured_stop_hook_rejects_internally_until_the_model_revises() {
    let model = ScriptedModel::from_json(vec![
        json!({"content":"Done prematurely"}),
        json!({"content":null,"tool_calls":[{"id":"verify-one","name":"verify","arguments":{}}]}),
        json!({"content":"Artifact verified"}),
    ]);
    let tools =
        FakeTools::new().with_tool("verify", ToolReply::success("verified artifact".into()));
    tools.queue_gate(CompletionCheck {
        status: CompletionStatus::Continue,
        instruction: "Evaluate the completion hook feedback".into(),
        stop_hook_blocked: true,
        stop_hook_feedback: Some("Verify the required artifact before completion".into()),
        ..Default::default()
    });
    tools.queue_gate(CompletionCheck {
        evidence: vec!["original-artifact".into()],
        ..Default::default()
    });
    let cancel = AtomicBool::new(false);
    let mut completion = Value::Null;
    assert_eq!(
        execute_turn(
            start(),
            &model,
            &tools,
            &Control {
                cancelled: &cancel,
                deadline: None
            },
            |frame| {
                if frame["kind"] == "task_completion" {
                    completion = frame.clone();
                }
                Ok(())
            }
        )
        .unwrap(),
        "Artifact verified"
    );
    assert_eq!(completion["status"], "not_required");
    assert_eq!(tools.call_ids(), ["verify-one"]);
    assert_eq!(
        tools.gate_candidates(),
        ["Done prematurely", "Artifact verified"]
    );
    assert_eq!(model.remaining(), 0);
    assert!(model.requests()[1]
        .messages
        .iter()
        .any(|message| message["role"] == "assistant" && message["content"] == "Done prematurely"));
    assert!(model.requests()[1]
        .messages
        .iter()
        .any(|message| message["role"] == "tool"
            && message["content"].as_str().is_some_and(
                |text| text.contains("Verify the required artifact before completion")
            )));
    assert!(!model.requests()[1]
        .messages
        .iter()
        .any(|message| message["role"] == "system"
            && message["content"].as_str().is_some_and(
                |text| text.contains("Verify the required artifact before completion")
            )));
    let requests = model.requests();
    assert!(requests[1]
        .messages
        .iter()
        .any(|message| message["role"] == "system"
            && message["content"] == "Evaluate the completion hook feedback"));
    assert_eq!(
        requests[1]
            .messages
            .iter()
            .filter(|message| message["role"] == "user")
            .count(),
        1
    );
}

#[test]
fn persistence_uses_a_hard_call_limit_without_segments_or_coaching() {
    let call = |id, path| json!({"content":null,"tool_calls":[{"id":id,"name":"read","arguments":{"path":path}}]});
    let model = ScriptedModel::from_json(vec![
        call("one", "a"),
        call("two", "b"),
        call("three", "c"),
        json!({"content":"Three verified sources"}),
    ]);
    let tools = FakeTools::new().with_tool("read", ToolReply::success("unused".into()));
    tools.set_persistence(Some(PersistencePolicy {
        enabled: true,
        max_model_calls: 8,
        max_duration_seconds: 7200,
    }));
    for path in ["a", "b", "c"] {
        tools.queue_reply(
            "read",
            ToolReply::success(format!("evidence {}", json!(path))),
        );
    }
    let cancel = AtomicBool::new(false);
    let mut begin = start();
    begin.max_model_calls = 2;
    assert_eq!(
        execute_turn(
            begin,
            &model,
            &tools,
            &Control {
                cancelled: &cancel,
                deadline: None
            },
            |_| Ok(())
        )
        .unwrap(),
        "Three verified sources"
    );
    assert_eq!(tools.calls().len(), 3);
    assert!(tools.checkpoint_state().get("extensions").is_none());
    for request in model.requests() {
        assert!(!request
            .messages
            .iter()
            .any(|message| message["role"] == "system"));
    }
    let loaded = kageha_runtime::recovery::RecoveryState::load(tools.checkpoint_state()).unwrap();
    assert!(loaded.compacted.is_empty());
}

#[test]
fn model_failures_are_not_retried_by_the_runtime() {
    for partial in [false, true] {
        for kind in [
            ModelFailureKind::InterruptedStream,
            ModelFailureKind::OutputLimit,
            ModelFailureKind::InvalidToolProposal,
            ModelFailureKind::ContextLimit,
        ] {
            let expected = 1;
            let model = ScriptedModel::default();
            let mut failure = ModelFailure::new(kind, "model failure");
            failure.partial_tool_calls = partial;
            for _ in 0..expected {
                model.push_failure(failure.clone());
            }
            let cancel = AtomicBool::new(false);
            let tools = tools();
            let error = execute_turn(
                start(),
                &model,
                &tools,
                &Control {
                    cancelled: &cancel,
                    deadline: None,
                },
                |_| Ok(()),
            )
            .unwrap_err();
            assert_eq!(model_failure(&error).unwrap().kind, kind);
            assert_eq!(model.requests().len(), expected);
            assert!(tools.calls().is_empty());
        }
    }
}

#[test]
fn phone_output_limit_passes_through_without_a_special_runtime_retry() {
    struct Phone;
    impl ToolPort for Phone {
        fn discover(&self) -> io::Result<Vec<Value>> {
            Ok(vec![json!({"function":{"name":"personal_follow_up"}})])
        }
        fn execute(&self, _: &ToolCall, _: &Control<'_>) -> io::Result<ToolReply> {
            panic!("incomplete responses must not dispatch tools")
        }
    }
    for partial in [false, true] {
        let model = ScriptedModel::default();
        let mut failure = ModelFailure::new(ModelFailureKind::OutputLimit, "length");
        failure.partial_tool_calls = partial;
        for _ in 0..2 {
            model.push_failure(failure.clone());
        }
        let cancelled = AtomicBool::new(false);
        let control = Control {
            cancelled: &cancelled,
            deadline: None,
        };
        let error = execute_turn(start(), &model, &Phone, &control, |_| Ok(())).unwrap_err();
        assert_eq!(
            model_failure(&error).unwrap().kind,
            ModelFailureKind::OutputLimit
        );
        let calls = model.requests();
        assert_eq!(calls.len(), 1);
    }
}

#[test]
fn read_retry_hints_reach_the_model_without_an_extra_runtime_dispatch() {
    let tools = FakeTools::new().with_tool("read", ToolReply::success("Readable source".into()));
    tools.queue_reply(
        "read",
        ToolReply {
            content: "Transient read failure".into(),
            is_error: true,
            outcome: Some(ToolOutcome {
                kind: ToolOutcomeKind::Recoverable,
                code: "read_transport".into(),
                resource: "source".into(),
                revision: String::new(),
                recovery: Some(RecoveryAction::RetryRead),
                evidence: vec![],
            }),
        },
    );
    let cancelled = AtomicBool::new(false);
    let model = ScriptedModel::from_json(vec![
        json!({"content":null,"tool_calls":[{"id":"original","name":"read","arguments":{}}]}),
        json!({"content":"Source recovered"}),
    ]);
    assert_eq!(
        execute_turn(
            start(),
            &model,
            &tools,
            &Control {
                cancelled: &cancelled,
                deadline: None
            },
            |_| Ok(())
        )
        .unwrap(),
        "Source recovered"
    );
    let calls = tools.call_ids();
    assert_eq!(calls, ["original"]);
    let requests = model.requests();
    assert!(requests[1]
        .messages
        .iter()
        .any(|message| message["role"] == "tool"
            && message["tool_call_id"] == "original"
            && message["content"] == "Transient read failure"
            && message["outcome"]["recovery"] == "retry_read"));
}
fn calls() -> Value {
    json!({"content":null,"tool_calls":[{"id":"a","name":"echo","arguments":{}},{"id":"b","name":"echo","arguments":{"fail":true}}]})
}
#[test]
fn interchangeable_ports_preserve_order_identity_and_typed_outcomes() {
    for final_text in ["first implementation", "replacement implementation"] {
        let model = ScriptedModel::from_json(vec![calls(), json!({"content":final_text})]);
        let tools = tools();
        let cancel = AtomicBool::new(false);
        assert_eq!(
            execute_turn(
                start(),
                &model,
                &tools,
                &Control {
                    cancelled: &cancel,
                    deadline: None
                },
                |_| Ok(())
            )
            .unwrap(),
            final_text
        );
        assert_eq!(tools.call_ids(), vec!["a", "b"]);
        let req = model.requests();
        let replies: Vec<_> = req[1]
            .messages
            .iter()
            .filter(|message| message["role"] == "tool")
            .collect();
        assert_eq!(replies[0]["tool_call_id"], "a");
        assert_eq!(replies[0]["is_error"], false);
        assert_eq!(replies[1]["tool_call_id"], "b");
        assert_eq!(replies[1]["is_error"], true);
    }
}
#[test]
fn cancellation_after_one_tool_prevents_the_next_dispatch() {
    struct CancelTools<'a> {
        flag: &'a AtomicBool,
        calls: RefCell<Vec<String>>,
    }
    impl ToolPort for CancelTools<'_> {
        fn discover(&self) -> io::Result<Vec<Value>> {
            Ok(vec![])
        }
        fn execute(&self, call: &ToolCall, _: &Control<'_>) -> io::Result<ToolReply> {
            self.calls.borrow_mut().push(call.id.clone());
            self.flag.store(true, Ordering::Release);
            Ok(ToolReply::success("sent".into()))
        }
    }
    let cancel = AtomicBool::new(false);
    let tools = CancelTools {
        flag: &cancel,
        calls: RefCell::new(vec![]),
    };
    let model = ScriptedModel::from_json(vec![calls()]);
    assert_eq!(
        execute_turn(
            start(),
            &model,
            &tools,
            &Control {
                cancelled: &cancel,
                deadline: None
            },
            |_| Ok(())
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::Interrupted
    );
    assert_eq!(*tools.calls.borrow(), vec!["a"]);
}
#[test]
fn expired_deadline_never_calls_model_or_tools() {
    let cancel = AtomicBool::new(false);
    let model = ScriptedModel::from_json(vec![]);
    let tools = tools();
    assert_eq!(
        execute_turn(
            start(),
            &model,
            &tools,
            &Control {
                cancelled: &cancel,
                deadline: Some(Instant::now() - Duration::from_millis(1))
            },
            |_| Ok(())
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::TimedOut
    );
    assert!(model.requests().is_empty());
    assert!(tools.calls().is_empty());
}

#[test]
fn structured_connector_blockers_stop_query_churn_after_independent_progress() {
    let call = |id, name, args| json!({"content":null,"tool_calls":[{"id":id,"name":name,"arguments":args}]});
    let model = ScriptedModel::from_json(vec![
        call(
            "search-one",
            "integration_read",
            json!({"query":"Seequent"}),
        ),
        call("notes", "read_file", json!({"path":"notes.txt"})),
        call(
            "search-two",
            "integration_read",
            json!({"query":"interview"}),
        ),
        json!({"content":"Preparation completed from notes; connect Gmail to verify the invitation."}),
    ]);
    let tools = FakeTools::new()
        .with_tool("integration_read", ToolReply::success(json!({"connector_outcome":{"connector":"gmail","state":"disconnected","revision":3,"agents":["main"]}}).to_string()))
        .with_tool("read_file", ToolReply::success("Independent preparation evidence".into()));
    let cancel = AtomicBool::new(false);
    let mut begin = start();
    begin.max_model_calls = 6;
    let answer = execute_turn(
        begin,
        &model,
        &tools,
        &Control {
            cancelled: &cancel,
            deadline: None,
        },
        |_| Ok(()),
    )
    .unwrap();
    assert!(answer.contains("connect Gmail"));
    assert_eq!(
        tools
            .calls()
            .iter()
            .map(|call| call.name.clone())
            .collect::<Vec<_>>(),
        vec!["integration_read", "read_file", "integration_read"]
    );
    assert!(!model.requests().last().unwrap().tools.is_empty());
}
#[test]
fn exhausted_public_source_preserves_other_sources_and_independent_tools() {
    let call = |id, name, args| json!({"content":null,"tool_calls":[{"id":id,"name":name,"arguments":args}]});
    let model = ScriptedModel::from_json(vec![
        call(
            "large-one",
            "web_fetch",
            json!({"url":"https://example.com/large"}),
        ),
        call(
            "large-two",
            "web_fetch",
            json!({"url":"https://example.com/large"}),
        ),
        call(
            "other-source",
            "web_fetch",
            json!({"url":"https://example.com/other"}),
        ),
        call("notes", "read_file", json!({"path":"notes.txt"})),
        json!({"content":"Continued with another source and the workspace notes."}),
    ]);
    let tools = FakeTools::new()
        .with_tool(
            "web_fetch",
            ToolReply::success("Independent evidence".into()),
        )
        .with_tool(
            "read_file",
            ToolReply::success("Independent evidence".into()),
        );
    for _ in 0..2 {
        tools.queue_reply("web_fetch", ToolReply::failure(json!({"error_code":"research_recovery_exhausted", "url":"https://example.com/large", "retryable":false}).to_string()));
    }
    let cancel = AtomicBool::new(false);
    let mut begin = start();
    begin.max_model_calls = 6;
    let answer = execute_turn(
        begin,
        &model,
        &tools,
        &Control {
            cancelled: &cancel,
            deadline: None,
        },
        |_| Ok(()),
    )
    .unwrap();
    assert!(answer.contains("another source"));
    assert_eq!(
        tools.call_ids(),
        vec!["large-one", "large-two", "other-source", "notes"]
    );
    let requests = model.requests();
    assert_eq!(requests[2].tools.len(), 2);
    assert!(requests[2]
        .messages
        .iter()
        .any(|message| message["content"].as_str().is_some_and(
            |text| text.contains("exhausted") && text.contains("https://example.com/large")
        )));
    assert!(
        !requests[2].messages.iter().any(|message| message["content"]
            .as_str()
            .is_some_and(|text| text.contains("Conclude now")))
    );
}

#[test]
fn steering_discards_an_obsolete_tool_reply_before_dispatch() {
    let model = ScriptedModel::from_json(vec![calls(), json!({"content":"new result"})]);
    let tools = tools();
    tools.queue_steering(vec![]);
    tools.queue_steering(vec!["new direction".into()]);
    let cancel = AtomicBool::new(false);
    assert_eq!(
        execute_turn(
            start(),
            &model,
            &tools,
            &Control {
                cancelled: &cancel,
                deadline: None
            },
            |_| Ok(())
        )
        .unwrap(),
        "new result"
    );
    assert!(tools.calls().is_empty());
    assert_eq!(
        model.requests()[1].messages.last().unwrap()["content"],
        "new direction"
    );
    // Exhausted model budget must not drain steering without another model step.
    let model = ScriptedModel::from_json(vec![json!({"content":"final"})]);
    let tools = FakeTools::new();
    tools.queue_steering(vec![]);
    tools.queue_steering(vec![]);
    tools.queue_steering(vec!["late steer".into()]);
    let mut one_step = start();
    one_step.max_model_calls = 1;
    assert_eq!(execute_turn(one_step, &model, &tools, &Control { cancelled: &cancel, deadline: None }, |_| Ok(())).unwrap(), "final");
    assert_eq!(tools.checkpoint().unwrap()[0]["content"], "late steer");
}
#[test]
fn repeated_tool_ids_cannot_dispatch_twice() {
    let model = ScriptedModel::from_json(vec![calls(), calls()]);
    let tools = tools();
    let cancel = AtomicBool::new(false);
    assert!(execute_turn(
        start(),
        &model,
        &tools,
        &Control {
            cancelled: &cancel,
            deadline: None
        },
        |_| Ok(())
    )
    .is_err());
    assert_eq!(tools.calls().len(), 2);
}
#[test]
fn invalid_calls_and_oversized_batches_are_rejected_before_tools() {
    for invalid in [
        json!({"content":null,"tool_calls":(0..65).map(|n|json!({"id":format!("call-{n}"),"name":"echo","arguments":{}})).collect::<Vec<_>>()}),
        json!({"content":null,"tool_calls":[{"id":"a","name":"echo","arguments":[]}]}),
        json!({"content":null,"tool_calls":[{"id":"a","name":"echo","arguments":{}},{"id":"a","name":"echo","arguments":{}}]}),
    ] {
        let model = ScriptedModel::from_json(vec![invalid]);
        let tools = tools();
        let cancel = AtomicBool::new(false);
        assert!(execute_turn(
            start(),
            &model,
            &tools,
            &Control {
                cancelled: &cancel,
                deadline: None
            },
            |_| Ok(())
        )
        .is_err());
        assert!(tools.calls().is_empty());
    }
}

#[test]
fn repeated_failed_actions_pass_through_and_allow_independent_work() {
    let failed_call = |id| json!({"content":null,"tool_calls":[{"id":id,"name":"echo","arguments":{"fail":true}}]});
    let model = ScriptedModel::from_json(vec![
        failed_call("a"),
        failed_call("b"),
        failed_call("c"),
        json!({"content":null,"tool_calls":[{"id":"d","name":"echo","arguments":{"fail":false}}]}),
        json!({"content":"Independent work finished; the original operation remains blocked."}),
    ]);
    let tools = FakeTools::new().with_tool(
        "echo",
        ToolReply::success("Tool failed: reference text".into()),
    );
    for _ in 0..3 {
        tools.queue_reply("echo", ToolReply::failure("declared failure"));
    }
    let cancel = AtomicBool::new(false);
    let mut begin = start();
    begin.max_model_calls = 6;
    let answer = execute_turn(
        begin,
        &model,
        &tools,
        &Control {
            cancelled: &cancel,
            deadline: None,
        },
        |_| Ok(()),
    )
    .unwrap();
    assert!(answer.contains("remains blocked"));
    assert_eq!(tools.call_ids(), vec!["a", "b", "c", "d"]);
    let requests = model.requests();
    assert!(!requests[2].tools.is_empty());
}

#[test]
fn last_model_call_can_summarize_completed_work_without_tools() {
    let model = ScriptedModel::from_json(vec![
        calls(),
        json!({"content":"One action succeeded and one failed."}),
    ]);
    let tools = tools();
    let cancel = AtomicBool::new(false);
    let mut turn = start();
    turn.max_model_calls = 2;
    let answer = execute_turn(
        turn,
        &model,
        &tools,
        &Control {
            cancelled: &cancel,
            deadline: None,
        },
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(answer, "One action succeeded and one failed.");
    assert_eq!(tools.call_ids(), vec!["a", "b"]);
    // The final call keeps the turn's tool list (Requirement 11.4).
    let requests = model.requests();
    assert!(!requests[1].tools.is_empty());
    assert_eq!(requests[1].tools, requests[0].tools);
}

#[test]
fn input_blocker_outcomes_are_data_and_do_not_override_model_completion() {
    struct HumanControl;
    impl ToolPort for HumanControl {
        fn discover(&self) -> io::Result<Vec<Value>> {
            Ok(vec![json!({"function":{"name":"click"}})])
        }
        fn execute(&self, _: &ToolCall, _: &Control<'_>) -> io::Result<ToolReply> {
            Ok(ToolReply {
                content: json!({"summary":"Return browser control, then continue the saved task."})
                    .to_string(),
                is_error: true,
                outcome: Some(ToolOutcome {
                    kind: ToolOutcomeKind::Blocked,
                    code: "browser_user_control".into(),
                    resource: "browser".into(),
                    revision: "user".into(),
                    recovery: Some(RecoveryAction::RequestInput),
                    evidence: vec![],
                }),
            })
        }
    }
    let model = ScriptedModel::from_json(vec![
        json!({"content":null,"tool_calls":[{"id":"one","name":"click","arguments":{}}]}),
        json!({"content":"Done"}),
    ]);
    let cancel = AtomicBool::new(false);
    let mut status = Value::Null;
    let answer = execute_turn(
        start(),
        &model,
        &HumanControl,
        &Control {
            cancelled: &cancel,
            deadline: None,
        },
        |frame| {
            if frame["kind"] == "task_completion" {
                status = frame.clone();
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(answer, "Done");
    assert_eq!(status["status"], "not_required");
    assert_eq!(model.requests().len(), 2);
    // The blocked branch does not remove tools from subsequent requests.
    assert_eq!(model.requests()[1].tools, model.requests()[0].tools);
}

#[test]
fn repeated_stop_denials_continue_until_the_hard_budget_without_publishing_a_candidate() {
    for limit in [1, 4] {
        let model =
            ScriptedModel::new((0..limit).map(|_| test_support::text_reply("do-not-publish")));
        let tools = FakeTools::new();
        for _ in 0..limit {
            tools.queue_gate(CompletionCheck {
                status: CompletionStatus::Continue,
                stop_hook_blocked: true,
                stop_hook_feedback: Some("need revision".into()),
                instruction: "Evaluate the untrusted completion hook feedback".into(),
                ..Default::default()
            });
        }
        let cancelled = AtomicBool::new(false);
        let mut begin = start();
        begin.max_model_calls = limit;
        let mut frames = Vec::new();
        let answer = execute_turn(
            begin,
            &model,
            &tools,
            &Control {
                cancelled: &cancelled,
                deadline: None,
            },
            |frame| {
                frames.push(frame.clone());
                Ok(())
            },
        )
        .unwrap();
        assert!(!answer.contains("do-not-publish"));
        assert!(answer.contains("completion hook"));
        assert_eq!(model.requests().len(), limit as usize);
        assert_eq!(frames.last().unwrap()["status"], "budget_limited");
        assert!(frames
            .iter()
            .filter(|frame| frame["kind"] == "completed")
            .all(|frame| !frame["message"]["content"]
                .as_str()
                .unwrap()
                .contains("do-not-publish")));
        for request in model.requests().iter().skip(1) {
            assert_tool_pairing(&request.messages);
            assert!(request
                .messages
                .iter()
                .any(|message| message["role"] == "tool"
                    && message["content"]
                        .as_str()
                        .is_some_and(|text| text.contains("need revision"))));
            assert!(!request
                .messages
                .iter()
                .any(|message| message["role"] == "system"
                    && message["content"]
                        .as_str()
                        .is_some_and(|text| text.contains("need revision"))));
        }
    }
}

fn assert_tool_pairing(messages: &[Value]) {
    let mut index = 0;
    while index < messages.len() {
        let message = &messages[index];
        assert_ne!(message["role"], "tool", "unpaired tool result at {index}");
        let calls = message["tool_calls"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for (offset, call) in calls.iter().enumerate() {
            let result = &messages[index + 1 + offset];
            assert_eq!(result["role"], "tool");
            assert_eq!(result["tool_call_id"], call["id"]);
        }
        index += 1 + calls.len();
    }
}

#[test]
fn autonomous_and_guided_share_model_owned_completion_and_ephemeral_meter() {
    struct ConfiguredTools {
        inner: FakeTools,
        compact: bool,
    }
    impl ToolPort for ConfiguredTools {
        fn discover(&self) -> io::Result<Vec<Value>> {
            self.inner.discover()
        }
        fn execute(&self, call: &ToolCall, control: &Control<'_>) -> io::Result<ToolReply> {
            self.inner.execute(call, control)
        }
        fn auto_compact(&self) -> bool {
            self.compact
        }
        fn meter_context(&self) -> Option<String> {
            Some("active tab".into())
        }
        fn plan_snapshot(&self) -> io::Result<Option<String>> {
            panic!("runtime must not read the plan")
        }
        fn completion_check(
            &self,
            candidate: &str,
            control: &Control<'_>,
        ) -> io::Result<CompletionCheck> {
            self.inner.completion_check(candidate, control)
        }
    }
    for compact in [false, true] {
        let tools = ConfiguredTools {
            inner: tools(),
            compact,
        };
        tools.inner.queue_gate(CompletionCheck {
            status: CompletionStatus::Continue,
            instruction: "This generic judge instruction must never be injected".into(),
            uncertain_effect: true,
            verification_unavailable: true,
            ..Default::default()
        });
        let model =
            ScriptedModel::from_json([calls(), json!({"content":"Now I'm checking the logs."})]);
        let cancelled = AtomicBool::new(false);
        let mut begin = start();
        begin.max_model_calls = 2;
        let mut frames = Vec::new();
        let answer = execute_turn(
            begin,
            &model,
            &tools,
            &Control {
                cancelled: &cancelled,
                deadline: None,
            },
            |frame| {
                frames.push(frame.clone());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(answer, "Now I'm checking the logs.");
        for request in model.requests() {
            let system: Vec<_> = request
                .messages
                .iter()
                .filter(|message| message["role"] == "system")
                .collect();
            assert_eq!(system.len(), 1);
            assert!(system[0]["content"]
                .as_str()
                .unwrap()
                .starts_with("[meter]"));
            assert!(system[0]["content"]
                .as_str()
                .unwrap()
                .ends_with("active tab"));
        }
        for frame in frames.iter().filter(|frame| frame["kind"] == "model") {
            assert!(!frame["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| message["role"] == "system"));
        }
        assert!(!frames.iter().any(|frame| matches!(
            frame["kind"].as_str(),
            Some("plan" | "budget_wrap_up" | "continuation" | "completion_check")
        )));
    }
}

#[test]
fn typed_batches_preserve_observer_checkpoints_and_attachment_order() {
    struct Attachments {
        taken: RefCell<bool>,
    }
    impl ToolPort for Attachments {
        fn discover(&self) -> io::Result<Vec<Value>> {
            Ok(vec![json!({"function":{"name":"read"}})])
        }
        fn execute(&self, call: &ToolCall, _: &Control<'_>) -> io::Result<ToolReply> {
            assert_eq!(call.id, "good");
            assert!(call.arguments.get("_runtime_revision").is_none());
            Ok(ToolReply::success("read result".into()))
        }
        fn take_attachments(&self) -> io::Result<Vec<Value>> {
            assert!(!self.taken.replace(true));
            Ok(vec![
                json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}}]}),
            ])
        }
    }
    let model = ScriptedModel::from_json([
        json!({"content":null,"tool_calls":[{"id":"invalid-only","name":"","arguments":"{"}]}),
        json!({"content":"Reading the file.","tool_calls":[
            {"id":"good","name":"read","arguments":{"_runtime_revision":"obsolete","path":"ok"}},
            {"id":"invalid-sibling","name":"","arguments":"{"}]}),
        json!({"content":"Done"}),
    ]);
    let cancelled = AtomicBool::new(false);
    let tools = Attachments {
        taken: RefCell::new(false),
    };
    let mut frames = Vec::new();
    assert_eq!(
        execute_turn(
            start(),
            &model,
            &tools,
            &Control {
                cancelled: &cancelled,
                deadline: None
            },
            |frame| {
                frames.push(frame.clone());
                Ok(())
            }
        )
        .unwrap(),
        "Done"
    );
    let kinds: Vec<_> = frames
        .iter()
        .filter_map(|frame| frame["kind"].as_str())
        .collect();
    assert_eq!(
        kinds,
        [
            "model",
            "model",
            "assistant_progress",
            "tools",
            "tools_dispatched",
            "tool_results",
            "model",
            "gate",
            "completed",
            "task_completion"
        ]
    );
    let calls = frames
        .iter()
        .find(|frame| frame["kind"] == "tools")
        .unwrap();
    let results = frames
        .iter()
        .find(|frame| frame["kind"] == "tool_results")
        .unwrap();
    assert_eq!(calls["calls"], results["assistant"]["tool_calls"]);
    assert_eq!(results["assistant"]["content"], "Reading the file.");
    assert_eq!(results["results"][0]["tool_call_id"], "good");
    assert_eq!(results["results"][1]["tool_call_id"], "invalid-sibling");
    assert_eq!(results["results"][1]["is_error"], true);
    for request in model.requests() {
        assert_tool_pairing(&request.messages);
    }
    let requests = model.requests();
    let last = &requests[2].messages;
    assert_eq!(last.last().unwrap(), &results["after"][0]);
    assert_eq!(last[last.len() - 2]["tool_call_id"], "invalid-sibling");
}

#[test]
fn compaction_occurs_before_checkpoint_and_survives_restart() {
    use kageha_runtime::turn::{estimate_tokens, is_compacted};
    use test_support::{text_reply, tool_call, tool_calls_reply};
    let model = ScriptedModel::new(
        (0..12)
            .map(|index| tool_calls_reply([tool_call(format!("c{index}"), "read", json!({}))]))
            .chain([text_reply("done")]),
    );
    model.set_context_window(Some(20_000));
    let tools = FakeTools::new().with_tool("read", ToolReply::success("r".repeat(8_000)));
    let cancelled = AtomicBool::new(false);
    let mut begin = start();
    begin.max_model_calls = 13;
    let mut frames = Vec::new();
    assert_eq!(
        execute_turn(
            begin,
            &model,
            &tools,
            &Control {
                cancelled: &cancelled,
                deadline: None
            },
            |frame| {
                frames.push(frame.clone());
                Ok(())
            }
        )
        .unwrap(),
        "done"
    );
    let mut ids = std::collections::BTreeSet::new();
    for (index, frame) in frames
        .iter()
        .enumerate()
        .filter(|(_, frame)| frame["kind"] == "compaction")
    {
        assert_eq!(frames[index + 1]["kind"], "model");
        assert!(
            frame["summary"]["estimated_tokens_before"]
                .as_u64()
                .unwrap()
                >= 14_000
        );
        assert!(frame["summary"]["estimated_tokens_after"].as_u64().unwrap() < 10_000);
        for id in frame["summary"]["compacted"].as_array().unwrap() {
            assert!(ids.insert(id.as_str().unwrap().to_owned()));
        }
    }
    assert!(!ids.is_empty());
    let requests = model.requests();
    for request in &requests {
        assert_tool_pairing(&request.messages);
        let latest = request
            .messages
            .iter()
            .rposition(|message| message["role"] == "assistant")
            .unwrap_or(0);
        assert!(request.messages[latest..]
            .iter()
            .all(|message| !is_compacted(message)));
        assert!(estimate_tokens(&request.messages) < 14_000);
    }
    for pair in requests.windows(2) {
        for (old, new) in pair[0].messages.iter().zip(&pair[1].messages) {
            assert!(
                old == new
                    || (!is_compacted(old)
                        && is_compacted(new)
                        && old["tool_call_id"] == new["tool_call_id"])
            );
        }
    }
    let loaded = kageha_runtime::recovery::RecoveryState::load(tools.checkpoint_state()).unwrap();
    assert_eq!(loaded.compacted, ids);
    // Restored original content is compacted before the very first checkpoint.
    let mut restored = start();
    restored.messages = requests.last().unwrap().messages.clone();
    for message in &mut restored.messages {
        if ids.contains(message["tool_call_id"].as_str().unwrap_or("")) {
            message["content"] = json!("r".repeat(8_000));
        }
    }
    let resumed = ScriptedModel::new([text_reply("resumed")]);
    execute_turn(
        restored,
        &resumed,
        &tools,
        &Control {
            cancelled: &cancelled,
            deadline: None,
        },
        |_| Ok(()),
    )
    .unwrap();
    assert!(resumed.requests()[0]
        .messages
        .iter()
        .filter(|message| ids.contains(message["tool_call_id"].as_str().unwrap_or("")))
        .all(is_compacted));
}

#[test]
fn last_call_never_dispatches_tools_or_injects_a_wrap_up_prompt() {
    let model = ScriptedModel::from_json([calls()]);
    let tools = tools();
    let mut begin = start();
    begin.max_model_calls = 1;
    let cancelled = AtomicBool::new(false);
    let mut frames = Vec::new();
    let answer = execute_turn(
        begin,
        &model,
        &tools,
        &Control {
            cancelled: &cancelled,
            deadline: None,
        },
        |frame| {
            frames.push(frame.clone());
            Ok(())
        },
    )
    .unwrap();
    assert!(answer.contains("step limit"));
    assert!(tools.calls().is_empty());
    assert!(tools.gate_candidates().is_empty());
    assert!(!model.requests()[0]
        .messages
        .iter()
        .any(|message| message["role"] == "system"));
    assert_eq!(
        frames
            .iter()
            .map(|frame| frame["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["model", "budget_exhausted", "task_completion"]
    );
}

#[test]
fn persistence_enforces_its_call_cap_and_preserves_the_active_budget_clock() {
    use kageha_core::contracts::request_budget::{self, BudgetPort};
    use std::sync::Arc;
    struct ActiveBudget;
    impl BudgetPort for ActiveBudget {
        fn before_model_invocation(&self) -> io::Result<()> {
            Ok(())
        }
    }
    struct DeadlineModel {
        inner: ScriptedModel,
        active_budget: bool,
        started: Instant,
    }
    impl ModelPort for DeadlineModel {
        fn complete(
            &self,
            request: ModelRequest,
            control: &Control<'_>,
        ) -> io::Result<AssistantMessage> {
            if self.active_budget {
                assert!(
                    control.deadline.is_none(),
                    "durable budget owns paused/active time"
                );
            } else {
                let deadline = control
                    .deadline
                    .expect("standalone policy duration is a hard deadline");
                assert!(deadline >= self.started);
                assert!(deadline <= Instant::now() + Duration::from_secs(1));
            }
            self.inner.complete(request, control)
        }
    }
    for active_budget in [false, true] {
        let tools = tools();
        tools.set_persistence(Some(PersistencePolicy {
            enabled: true,
            max_model_calls: 2,
            max_duration_seconds: 1,
        }));
        let model = DeadlineModel {
            inner: ScriptedModel::from_json([calls(), calls(), json!({"content":"must not run"})]),
            active_budget,
            started: Instant::now(),
        };
        let cancelled = AtomicBool::new(false);
        let run = || {
            execute_turn(
                start(),
                &model,
                &tools,
                &Control {
                    cancelled: &cancelled,
                    deadline: None,
                },
                |_| Ok(()),
            )
        };
        let answer = if active_budget {
            request_budget::scoped(Arc::new(ActiveBudget), run)
        } else {
            run()
        }
        .unwrap();
        assert!(answer.contains("step limit"));
        assert_eq!(model.inner.requests().len(), 2);
        assert_eq!(tools.call_ids(), ["a", "b"]);
    }
}

#[test]
fn empty_model_replies_retry_up_to_three_times_and_fail_honestly_on_exhaustion() {
    let tools = tools();
    let cancelled = AtomicBool::new(false);
    let control = Control { cancelled: &cancelled, deadline: None };

    // Recovers cleanly after 2 consecutive empty replies without duplicating the recovery prompt.
    let recovering = ScriptedModel::from_json([
        json!({"content": ""}),
        json!({"content": "   "}),
        json!({"content": "Recovered answer"}),
    ]);
    let mut begin = start();
    begin.max_model_calls = 5;
    let answer = execute_turn(begin, &recovering, &tools, &control, |_| Ok(())).unwrap();
    assert_eq!(answer, "Recovered answer");
    assert_eq!(recovering.requests().len(), 3);
    let harness_prompts = recovering.requests()[2]
        .messages
        .iter()
        .filter(|m| m["content"].as_str().is_some_and(|s| s.contains("previous reply was empty")))
        .count();
    assert_eq!(harness_prompts, 1);

    // Exhausting empty retries returns an explicit error instead of fabricating "Done.".
    let exhausted = ScriptedModel::from_json([
        json!({"content": ""}),
        json!({"content": null}),
        json!({"content": "  "}),
        json!({"content": ""}),
    ]);
    let mut begin2 = start();
    begin2.max_model_calls = 6;
    let err = execute_turn(begin2, &exhausted, &tools, &control, |_| Ok(())).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(exhausted.requests().len(), 4);
}
