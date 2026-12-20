use super::*;
use crate::{
    execution::{execute_turn, Control, ToolReply},
    store::SqliteRunStore,
    test_support::{text_reply, tool_call, tool_calls_reply, FakeTools, ScriptedModel},
    turn::Start,
};
use serde_json::json;
use std::sync::mpsc;

struct Gate {
    paused: AtomicBool,
    reported: AtomicBool,
    blocked: mpsc::Sender<()>,
}

impl RunExecutor for Gate {
    fn with_admission(&self, admit: &mut dyn FnMut()) {
        if self.paused.load(Ordering::Acquire) {
            if !self.reported.swap(true, Ordering::AcqRel) {
                let _ = self.blocked.send(());
            }
        } else {
            self.reported.store(false, Ordering::Release);
            admit();
        }
    }
    fn execute(&self, _: &RunRecord, _: Arc<AtomicBool>) -> Result<Completion> {
        unreachable!()
    }
    fn inspect(&self, _: &RunRecord) -> Result<Option<Completion>> {
        Ok(None)
    }
    fn publish(&self, _: &RunRecord) -> Result<()> {
        Ok(())
    }
}

fn fixture(test: impl FnOnce(&Arc<Supervisor>, &Gate, mpsc::Receiver<()>)) {
    let dir = std::env::temp_dir().join(format!("kageha-pause-{}", uuid::Uuid::new_v4()));
    let store = Arc::new(SqliteRunStore::open(&dir.join("runtime.sqlite")).unwrap());
    let (blocked, rx) = mpsc::channel();
    let gate = Arc::new(Gate { paused: AtomicBool::new(false), reported: AtomicBool::new(false), blocked });
    let supervisor = Supervisor::new(store, gate.clone(), Limits::default()).unwrap();
    test(&supervisor, &gate, rx);
    drop(supervisor);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pause_holds_claims_and_only_releases_explicit_activations() {
    fixture(|supervisor, gate, _| {
        for id in ["queued", "deferred", "cancelled", "staged"] {
            supervisor.stage(&RunSpec {
                id: id.into(), session: id.into(), turn: id.into(), request: id.into(),
                parent: None, parent_run: None, agent: "main".into(), objective: "test".into(),
                depth: 0, input: Value::Null,
            }).unwrap();
        }
        supervisor.activate("queued").unwrap();
        gate.paused.store(true, Ordering::Release);
        assert_eq!(supervisor.activate("deferred").unwrap().state, RunState::Staged);
        supervisor.activate("cancelled").unwrap();
        supervisor.cancel("cancelled").unwrap();
        assert!(supervisor.claim(0).unwrap().is_none());
        gate.paused.store(false, Ordering::Release);
        for id in ["queued", "deferred"] {
            assert_eq!(supervisor.claim(0).unwrap().unwrap().spec.id, id);
        }
        assert!(supervisor.claim(0).unwrap().is_none());
        assert_eq!(supervisor.store.get("cancelled").unwrap().unwrap().state, RunState::Cancelled);
    });
}

#[test]
fn pause_keeps_the_pending_batch_and_cancellation_stops_the_next_model_call() {
    fixture(|supervisor, gate, blocked| {
        let model = ScriptedModel::new([
            tool_calls_reply([tool_call("one", "read", json!({}))]),
            text_reply("done"),
        ]);
        let tools = FakeTools::new().with_tool("read", ToolReply::success("receipt".into()));
        let cancel = AtomicBool::new(false);
        let slot = worker_slots::Slot::acquire(supervisor, 0).unwrap();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| worker_slots::with_slot(Some(slot), || {
                let control = Control {
                    cancelled: &cancel,
                    deadline: Some(Instant::now() + Duration::from_secs(5)),
                };
                let start = Start { version: 1, max_model_calls: 3, messages: vec![] };
                execute_turn(start, &model, &tools, &control, |frame| {
                    if frame["kind"] == "tools" || frame["kind"] == "tool_results" {
                        gate.paused.store(true, Ordering::Release);
                    }
                    Ok(())
                })
            }));
            blocked.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(tools.calls().is_empty());
            gate.paused.store(false, Ordering::Release);
            blocked.recv_timeout(Duration::from_secs(2)).unwrap();
            cancel.store(true, Ordering::Release);
            assert_eq!(worker.join().unwrap().unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        });
        assert_eq!(tools.call_ids(), ["one"]);
        assert_eq!(model.requests().len(), 1);
    });
}
