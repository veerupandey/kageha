use kageha_computer::{control::Controller, DesktopBackend};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

#[derive(Clone, Default)]
struct Fake {
    mutations: Arc<Mutex<usize>>,
    fail: bool,
    preflight: bool,
    activity: Option<Arc<Mutex<Value>>>,
    background: Option<Arc<Mutex<Value>>>,
    last_call: Arc<Mutex<Option<(String, Value)>>>,
}
impl DesktopBackend for Fake {
    fn input_activity(&mut self) -> Result<Option<Value>, String> {
        Ok(self.activity.as_ref().map(|v| v.lock().unwrap().clone()))
    }
    fn supports_background_accessibility(&self) -> bool {
        self.background.is_some()
    }
    fn background_activity(&mut self, pid: u64, window: u64) -> Result<Value, String> {
        assert_eq!((pid, window), (3, 4));
        Ok(self.background.as_ref().unwrap().lock().unwrap().clone())
    }
    fn call(&mut self, method: &str, args: Value) -> Result<Value, String> {
        *self.last_call.lock().unwrap() = Some((method.to_owned(), args.clone()));
        match method {
            "get_window_state" => Ok(
                json!({"ok":true,"pid":args["pid"],"window_id":args["window_id"],"valid_element_tokens":["native-element:1","native-element:2"],"elements":[{"element_token":"native-element:1","role":"AXTextField"}]}),
            ),
            "capture_window" => {
                if self.fail {
                    return Err("Screen Recording permission revoked".into());
                }
                std::fs::write(
                    args["screenshot_out_file"].as_str().unwrap(),
                    b"\xff\xd8\xfftest",
                )
                .unwrap();
                Ok(
                    json!({"ok":true,"pid":args["pid"],"window_id":args["window_id"],"screenshot_file_path":args["screenshot_out_file"],"width":1,"height":1}),
                )
            }
            "set_value" => {
                if self.preflight {
                    return Ok(
                        json!({"ok":false,"execution_phase":"not_dispatched","error":{"message":"disabled control"}}),
                    );
                }
                *self.mutations.lock().unwrap() += 1;
                if self.fail {
                    Err("lost OS reply".into())
                } else {
                    Ok(json!({"ok":true,"verified":true,"effect":"confirmed"}))
                }
            }
            "click" | "paste" | "scroll" | "press_key" => {
                *self.mutations.lock().unwrap() += 1;
                Ok(json!({"ok":true,"verified":false,"status":"dispatched"}))
            }
            "launch_app" => {
                *self.mutations.lock().unwrap() += 1;
                Ok(json!({"ok":true,"launched":true,"bundle_id":args["bundle_id"]}))
            }
            "execute_batch" => {
                let count = args["steps"].as_array().map(Vec::len).unwrap_or(0);
                *self.mutations.lock().unwrap() += count;
                let steps: Vec<Value> = args["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| json!({"method":s["method"],"ok":true,"result":{"ok":true,"verified":true}}))
                    .collect();
                Ok(json!({"ok":true,"steps":steps}))
            }
            "display" => Ok(json!({"screenshot_file_path":args["screenshot_out_file"],"cursor":{"x":5,"y":6}})),
            "overlay_draw" => Ok(json!({"ok":true,"drawn":1})),
            "live_start" => Ok(json!({"ok":true,"layout":[{"id":1}]})),
            "live_steer" => Ok(json!({"ok":true})),
            "check_permissions" => Ok(json!({"accessibility":false,"screen_recording":false})),
            _ => Err(format!("unexpected fake call {method}")),
        }
    }
}
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        use std::os::unix::fs::DirBuilderExt;
        static IDS: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "computer-control-{}-{}",
            std::process::id(),
            IDS.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        Self(path)
    }
    fn journal(&self) -> PathBuf {
        self.0.join("actions.sqlite")
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn request<B: DesktopBackend>(service: &Controller<B>, op: &str, args: Value, id: &str, client: &str) -> Value {
    json!({"protocol":2,"service_epoch":service.epoch(),"workspace_id":"workspace","client_id":client,"request_id":id,"operation":op,"args":args})
}
fn call<B: DesktopBackend>(service: &mut Controller<B>, op: &str, args: Value, id: &str) -> Value {
    let r = request(service, op, args, id, "agent");
    service.handle(r)
}
fn setup(service: &mut Controller<Fake>) -> (String, String) {
    service.set_authorizer(|_, _, _| Ok(()));
    let lease = call(service, "acquire", json!({"ttl_ms":60000}), "lease")["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let observation = call(
        service,
        "observe",
        json!({"lease_id":lease,"pid":3,"window_id":4}),
        "observe",
    )["observation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    (lease, observation)
}
fn write(lease: &str, observation: &str) -> Value {
    json!({"lease_id":lease,"observation_id":observation,"action":{"method":"set_value","args":{"element_token":"native-element:1","value":"private-input-must-not-be-journaled"}}})
}
#[test]
fn duplicate_returns_receipt_without_dispatch_and_conflicting_id_is_rejected() {
    let directory = Directory::new();
    let fake = Fake::default();
    let mutations = fake.mutations.clone();
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    let args = write(&lease, &observation);
    let first = call(&mut service, "execute", args.clone(), "write-1");
    assert_eq!(first["receipt"]["state"], "verified");
    assert_eq!(
        call(&mut service, "execute", args.clone(), "write-1"),
        first
    );
    assert_eq!(*mutations.lock().unwrap(), 1);
    let mut changed = args.clone();
    changed["action"]["args"]["value"] = json!("different");
    assert_eq!(
        call(&mut service, "execute", changed, "write-1")["error"]["code"],
        "request_id_conflict"
    );
    assert_eq!(
        call(&mut service, "execute", args, "write-2")["error"]["code"],
        "observation_stale"
    );
    let bytes = std::fs::read(directory.journal()).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("private-input-must-not-be-journaled"));
}
#[test]
fn another_actor_cannot_steal_lease_observation_or_receipt() {
    let directory = Directory::new();
    let fake = Fake::default();
    let mutations = fake.mutations.clone();
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    let other = request(
        &service,
        "execute",
        write(&lease, &observation),
        "write",
        "other",
    );
    assert_eq!(service.handle(other)["error"]["code"], "lease_invalid");
    let other = request(
        &service,
        "acquire",
        json!({"ttl_ms":1000}),
        "steal",
        "other",
    );
    assert_eq!(service.handle(other)["error"]["code"], "desktop_busy");
    call(
        &mut service,
        "execute",
        write(&lease, &observation),
        "write",
    );
    let other = request(
        &service,
        "receipt",
        json!({"request_id":"write"}),
        "lookup",
        "other",
    );
    assert_eq!(service.handle(other)["error"]["code"], "receipt_not_found");
    assert_eq!(*mutations.lock().unwrap(), 1);
}
#[test]
fn host_takeover_invalidates_input_and_old_observation_after_reacquire() {
    let directory = Directory::new();
    let mut service = Controller::open(Fake::default(), &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    service.take_control();
    assert_eq!(
        call(
            &mut service,
            "execute",
            write(&lease, &observation),
            "write"
        )["error"]["code"],
        "lease_invalid"
    );
    let fresh = call(&mut service, "acquire", json!({"ttl_ms":1000}), "new-lease")["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        call(
            &mut service,
            "execute",
            write(&fresh, &observation),
            "write"
        )["error"]["code"],
        "observation_stale"
    );
}
#[test]
fn backend_error_is_unknown_recoverable_and_never_replayed() {
    let directory = Directory::new();
    let fake = Fake {
        fail: true,
        ..Default::default()
    };
    let mutations = fake.mutations.clone();
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    let args = write(&lease, &observation);
    let reply = call(&mut service, "execute", args.clone(), "unknown");
    assert_eq!(reply["status"], "unknown");
    assert_eq!(reply["execution_phase"], "dispatch_started");
    assert_eq!(call(&mut service, "execute", args, "unknown"), reply);
    assert_eq!(*mutations.lock().unwrap(), 1);
    let old_epoch = service.epoch().to_owned();
    drop(service);
    let mut restarted = Controller::open(Fake::default(), &directory.journal()).unwrap();
    assert_ne!(restarted.epoch(), old_epoch);
    let mut lookup = request(
        &restarted,
        "receipt",
        json!({"request_id":"unknown"}),
        "lookup",
        "agent",
    );
    lookup["service_epoch"] = json!(old_epoch);
    assert_eq!(restarted.handle(lookup), reply);
    let mut stale = request(
        &restarted,
        "acquire",
        json!({"ttl_ms":1000}),
        "lease",
        "agent",
    );
    stale["service_epoch"] = json!(old_epoch);
    assert_eq!(
        restarted.handle(stale)["error"]["code"],
        "service_epoch_stale"
    );
}
#[test]
fn crash_reservation_cannot_be_replayed_after_restart() {
    let directory = Directory::new();
    let mut service = Controller::open(Fake::default(), &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    let args = write(&lease, &observation);
    call(&mut service, "execute", args, "interrupted");
    drop(service);
    let db = rusqlite::Connection::open(directory.journal()).unwrap();
    db.execute(
        "UPDATE receipts SET response=NULL WHERE request_id='interrupted'",
        [],
    )
    .unwrap();
    drop(db);
    let mut service = Controller::open(Fake::default(), &directory.journal()).unwrap();
    let reply = call(
        &mut service,
        "receipt",
        json!({"request_id":"interrupted"}),
        "lookup",
    );
    assert_eq!(reply["receipt"]["state"], "unknown");
    assert_eq!(reply["retryable"], false);
}
#[test]
fn invalid_actions_do_not_consume_snapshot_or_dispatch() {
    let directory = Directory::new();
    let fake = Fake::default();
    let mutations = fake.mutations.clone();
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    for bad in [
        json!({"method":"set_value","args":{"element_token":"other","value":"text"}}),
        json!({"method":"set_value","args":{"element_token":"native-element:1","value":"text","session":"spoof"}}),
        json!({"method":"click","args":{"x":-1,"y":1}}),
        json!({"method":"press_key","args":{"key":[]}}),
    ] {
        let reply = call(
            &mut service,
            "execute",
            json!({"lease_id":lease,"observation_id":observation,"action":bad}),
            "bad",
        );
        assert_eq!(reply["execution_phase"], "not_dispatched");
    }
    assert_eq!(*mutations.lock().unwrap(), 0);
    assert_eq!(
        call(&mut service, "execute", write(&lease, &observation), "good")["receipt"]["state"],
        "verified"
    );
}
#[test]
fn private_journal_is_exclusive_and_rejects_insecure_or_symlink_storage() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let directory = Directory::new();
    let service = Controller::open(Fake::default(), &directory.journal()).unwrap();
    assert!(Controller::open(Fake::default(), &directory.journal()).is_err());
    drop(service);
    let link = directory.0.join("link");
    symlink(directory.journal(), &link).unwrap();
    assert!(Controller::open(Fake::default(), &link).is_err());
    std::fs::set_permissions(directory.journal(), std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Controller::open(Fake::default(), &directory.journal()).is_err());
}
#[test]
fn scope_labels_cannot_collide_at_separator_boundaries() {
    let directory = Directory::new();
    let mut service = Controller::open(Fake::default(), &directory.journal()).unwrap();
    let mut first = request(&service, "acquire", json!({"ttl_ms":1000}), "lease", "b:c");
    first["workspace_id"] = json!("a");
    let lease = service.handle(first)["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut other = request(
        &service,
        "release",
        json!({"lease_id":lease}),
        "release",
        "c",
    );
    other["workspace_id"] = json!("a:b");
    assert_eq!(service.handle(other)["error"]["code"], "lease_invalid");
}
#[test]
fn no_permission_probe_prompts_or_changes_control_lease() {
    let directory = Directory::new();
    let mut service = Controller::open(Fake::default(), &directory.journal()).unwrap();
    let permissions = call(&mut service, "permissions", json!({}), "permissions");
    assert_eq!(permissions["result"]["accessibility"], false);
    let (lease, observation) = setup(&mut service);
    let reply = call(
        &mut service,
        "execute",
        json!({"lease_id":lease,"observation_id":observation,"action":{"method":"click","args":{"element_token":"native-element:1"}}}),
        "click",
    );
    assert_eq!(reply["receipt"]["state"], "dispatched");
    assert_ne!(reply["receipt"]["state"], "verified");
}

#[test]
fn host_policy_receives_immutable_resolved_target_and_cannot_be_changed_by_rpc() {
    let directory = Directory::new();
    let fake = Fake::default();
    let mutations = fake.mutations.clone();
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    let lease = call(&mut service, "acquire", json!({"ttl_ms":60000}), "lease")["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let observation = call(
        &mut service,
        "observe",
        json!({"lease_id":lease,"pid":3,"window_id":4}),
        "observe",
    )["observation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        call(
            &mut service,
            "execute",
            write(&lease, &observation),
            "write"
        )["error"]["code"],
        "authorization_required"
    );
    assert_eq!(*mutations.lock().unwrap(), 0);
    service.set_authorizer(|scope, method, args| {
        assert_eq!(scope, "[\"workspace\",\"agent\"]");
        assert_eq!(method, "set_value");
        assert_eq!(args["pid"], 3);
        assert_eq!(args["window_id"], 4);
        assert!(args["session"]
            .as_str()
            .unwrap()
            .starts_with("control-computer-"));
        Err("host denied this destination".into())
    });
    assert_eq!(
        call(
            &mut service,
            "execute",
            write(&lease, &observation),
            "write"
        )["error"]["code"],
        "authorization_required"
    );
    assert_eq!(*mutations.lock().unwrap(), 0);
    assert_eq!(
        call(
            &mut service,
            "receipt",
            json!({"request_id":"write"}),
            "lookup"
        )["error"]["code"],
        "receipt_not_found"
    );
}
#[test]
fn expiry_does_not_reset_by_observing_and_reacquisition_requires_new_observation() {
    let directory = Directory::new();
    let mut service = Controller::open(Fake::default(), &directory.journal()).unwrap();
    service.set_authorizer(|_, _, _| Ok(()));
    let lease = call(&mut service, "acquire", json!({"ttl_ms":1}), "lease")["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    std::thread::sleep(std::time::Duration::from_millis(10));
    assert_eq!(
        call(
            &mut service,
            "observe",
            json!({"lease_id":lease,"pid":3,"window_id":4}),
            "observe"
        )["error"]["code"],
        "lease_invalid"
    );
    assert_eq!(
        call(
            &mut service,
            "renew",
            json!({"lease_id":lease,"ttl_ms":60000}),
            "renew"
        )["error"]["code"],
        "lease_invalid"
    );
    let (lease, observation) = setup(&mut service);
    assert_eq!(
        call(
            &mut service,
            "execute",
            write(&lease, &observation),
            "write"
        )["status"],
        "ok"
    );
}
#[test]
fn journal_failure_before_dispatch_sends_nothing_and_after_dispatch_stays_unknown() {
    let directory = Directory::new();
    let fake = Fake::default();
    let mutations = fake.mutations.clone();
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    let db = rusqlite::Connection::open(directory.journal()).unwrap();
    db.execute_batch("CREATE TRIGGER deny_reservation BEFORE INSERT ON receipts BEGIN SELECT RAISE(FAIL,'disk failure'); END;").unwrap();
    assert_eq!(
        call(
            &mut service,
            "execute",
            write(&lease, &observation),
            "write"
        )["execution_phase"],
        "not_dispatched"
    );
    assert_eq!(*mutations.lock().unwrap(), 0);
    db.execute_batch("DROP TRIGGER deny_reservation; CREATE TRIGGER deny_completion BEFORE UPDATE ON receipts BEGIN SELECT RAISE(FAIL,'disk failure'); END;").unwrap();
    let reply = call(
        &mut service,
        "execute",
        write(&lease, &observation),
        "write",
    );
    assert_eq!(reply["status"], "unknown");
    assert_eq!(*mutations.lock().unwrap(), 1);
    assert_eq!(
        call(
            &mut service,
            "execute",
            write(&lease, &observation),
            "write"
        )["receipt"]["state"],
        "unknown"
    );
    assert_eq!(*mutations.lock().unwrap(), 1);
}
#[test]
fn journal_capacity_never_evicts_previous_deduplication_records() {
    let directory = Directory::new();
    let fake = Fake::default();
    let mutations = fake.mutations.clone();
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    let db = rusqlite::Connection::open(directory.journal()).unwrap();
    db.execute_batch("WITH RECURSIVE numbers(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM numbers WHERE n<4096) INSERT INTO receipts(owner,request_id,intent,epoch) SELECT 'fixture',CAST(n AS TEXT),'reserved','old-epoch' FROM numbers;").unwrap();
    assert_eq!(
        call(
            &mut service,
            "execute",
            write(&lease, &observation),
            "write"
        )["error"]["code"],
        "journal_capacity"
    );
    assert_eq!(*mutations.lock().unwrap(), 0);
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM receipts", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        4096
    );
}

#[test]
fn releasing_an_expired_lease_disarms_the_helper_before_relaunch() {
    let directory = Directory::new();
    let fake = Fake { activity: Some(Arc::new(Mutex::new(json!({
        "available":true,"active":false,"revision":"idle"
    })))), ..Fake::default() };
    let mut service = Controller::open(fake.clone(), &directory.journal()).unwrap();
    service.set_authorizer(|_, _, _| Ok(()));
    let acquired = call(&mut service, "acquire", json!({"ttl_ms":1}), "short-lease");
    assert_eq!(acquired["status"], "ok", "{acquired}");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let released = call(&mut service, "release", json!({"lease_id":acquired["lease_id"]}), "release-expired");
    assert_eq!(released["status"], "ok", "{released}");
    drop(service);

    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    assert!(call(&mut service, "info", json!({}), "after-relaunch")["control"].is_null());
}
#[test]
fn separate_journals_cannot_own_the_same_real_adapter_identity() {
    struct Device(Fake);
    impl DesktopBackend for Device {
        fn desktop_id(&self) -> Option<&str> {
            Some("deterministic-test-desktop")
        }
        fn call(&mut self, method: &str, args: Value) -> Result<Value, String> {
            self.0.call(method, args)
        }
    }
    let one = Directory::new();
    let two = Directory::new();
    let first = Controller::open(Device(Fake::default()), &one.journal()).unwrap();
    assert!(Controller::open(Device(Fake::default()), &two.journal()).is_err());
    drop(first);
    assert!(Controller::open(Device(Fake::default()), &two.journal()).is_ok());
}

#[test]
fn waiting_for_host_approval_cannot_extend_input_authority() {
    let directory = Directory::new();
    let fake = Fake::default();
    let mutations = fake.mutations.clone();
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    let lease = call(&mut service, "acquire", json!({"ttl_ms":150}), "lease")["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let observed = call(
        &mut service,
        "observe",
        json!({"lease_id":lease,"pid":3,"window_id":4}),
        "observe",
    );
    let observation = observed["observation_id"].as_str().unwrap().to_owned();
    service.set_authorizer(|_, _, _| {
        std::thread::sleep(std::time::Duration::from_millis(180));
        Ok(())
    });
    let reply = call(
        &mut service,
        "execute",
        write(&lease, &observation),
        "waiting-for-approval",
    );
    assert_eq!(reply["error"]["code"], "lease_invalid");
    assert_eq!(reply["execution_phase"], "not_dispatched");
    assert_eq!(*mutations.lock().unwrap(), 0);
    assert_eq!(
        call(
            &mut service,
            "receipt",
            json!({"request_id":"waiting-for-approval"}),
            "lookup"
        )["error"]["code"],
        "receipt_not_found"
    );
}

#[test]
fn native_preflight_refusal_is_durable_without_becoming_an_unknown_dispatch() {
    let directory = Directory::new();
    let fake = Fake {
        preflight: true,
        ..Default::default()
    };
    let mutations = fake.mutations.clone();
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    let args = write(&lease, &observation);
    let reply = call(&mut service, "execute", args.clone(), "preflight");
    assert_eq!(reply["status"], "error");
    assert_eq!(reply["receipt"]["state"], "not_dispatched");
    assert_eq!(reply["error"]["code"], "native_preflight_refused");
    assert_eq!(reply["execution_phase"], "not_dispatched");
    assert_eq!(call(&mut service, "execute", args, "preflight"), reply);
    assert_eq!(
        call(
            &mut service,
            "receipt",
            json!({"request_id":"preflight"}),
            "lookup"
        ),
        reply
    );
    assert_eq!(*mutations.lock().unwrap(), 0);
}

#[test]
fn preview_is_read_only_survives_input_takeover_and_cannot_cross_owners() {
    let directory = Directory::new();
    let backend = Fake::default();
    let mutations = backend.mutations.clone();
    let mut service = Controller::open(backend, &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    let current = call(
        &mut service,
        "observe",
        json!({"lease_id":lease,"pid":42,"window_id":7}),
        "preview-observe",
    );
    let token = current["preview_id"].as_str().unwrap();
    let frame = call(
        &mut service,
        "preview",
        json!({"preview_id":token}),
        "frame",
    );
    assert_eq!(frame["status"], "ok");
    assert!(frame["result"]["image"]["data"].as_str().is_some());
    let foreign = request(
        &service,
        "preview",
        json!({"preview_id":token}),
        "foreign",
        "other",
    );
    assert_eq!(service.handle(foreign)["error"]["code"], "preview_expired");
    let input = call(
        &mut service,
        "execute",
        json!({"lease_id":lease,"observation_id":current["observation_id"],"action":{"method":"set_value","args":{"element_token":"native-element:1","value":"edited"}}}),
        "input",
    );
    assert_eq!(input["status"], "ok");
    service.take_control();
    assert_eq!(
        call(
            &mut service,
            "preview",
            json!({"preview_id":token}),
            "after-take"
        )["status"],
        "ok"
    );
    assert_eq!(*mutations.lock().unwrap(), 1);
    let denied = call(
        &mut service,
        "execute",
        json!({"lease_id":lease,"observation_id":observation,"action":{"method":"click","args":{"element_token":"native-element:1"}}}),
        "denied",
    );
    assert_eq!(denied["execution_phase"], "not_dispatched");
    assert_eq!(*mutations.lock().unwrap(), 1);
}

fn monitored() -> (Fake, Arc<Mutex<Value>>) {
    let activity = Arc::new(Mutex::new(
        json!({"available":true,"revision":"native:0","active":false}),
    ));
    (
        Fake {
            activity: Some(activity.clone()),
            ..Default::default()
        },
        activity,
    )
}
#[test]
fn human_input_pauses_input_but_inspection_and_receipts_survive_restart() {
    let directory = Directory::new();
    let (fake, activity) = monitored();
    let mutations = fake.mutations.clone();
    let mut service = Controller::open(fake.clone(), &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    let original = call(
        &mut service,
        "execute",
        write(&lease, &observation),
        "saved",
    );
    assert_eq!(original["receipt"]["state"], "verified");
    let observation = call(
        &mut service,
        "observe",
        json!({"lease_id":lease,"pid":3,"window_id":4}),
        "new",
    )["observation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    activity.lock().unwrap()["revision"] = json!("native:1");
    let blocked = call(
        &mut service,
        "execute",
        write(&lease, &observation),
        "blocked",
    );
    assert_eq!(blocked["control"]["reason"], "human_input");
    assert_eq!(*mutations.lock().unwrap(), 1);
    let inspected = call(
        &mut service,
        "inspect",
        json!({"pid":3,"window_id":4}),
        "inspect",
    );
    assert_eq!(inspected["status"], "ok");
    assert_eq!(inspected["read_only"], true);
    assert_eq!(
        call(&mut service, "resume_control", json!({}), "model-resume")["status"],
        "error"
    );
    drop(service);
    let mut recovered = Controller::open(fake, &directory.journal()).unwrap();
    recovered.set_authorizer(|_, _, _| Ok(()));
    assert_eq!(
        call(&mut recovered, "acquire", json!({"ttl_ms":60000}), "lease2")["control"]["reason"],
        "human_input"
    );
    assert_eq!(
        call(
            &mut recovered,
            "receipt",
            json!({"request_id":"saved"}),
            "lookup"
        )["receipt"]["state"],
        "verified"
    );
    recovered.resume_control().unwrap();
    let (new_lease, _) = setup(&mut recovered);
    let denied = call(
        &mut recovered,
        "execute",
        write(&new_lease, inspected["inspection_id"].as_str().unwrap()),
        "inspection-input",
    );
    assert_eq!(denied["status"], "error");
    assert_eq!(*mutations.lock().unwrap(), 1);
}
#[test]
fn crash_of_armed_controller_requires_explicit_host_resume() {
    let directory = Directory::new();
    let (fake, _) = monitored();
    let mut service = Controller::open(fake.clone(), &directory.journal()).unwrap();
    setup(&mut service);
    drop(service);
    let mut recovered = Controller::open(fake, &directory.journal()).unwrap();
    assert_eq!(
        call(
            &mut recovered,
            "acquire",
            json!({"ttl_ms":60000}),
            "after-crash"
        )["control"]["reason"],
        "helper_restarted"
    );
    assert_eq!(
        call(
            &mut recovered,
            "inspect",
            json!({"pid":3,"window_id":4}),
            "view"
        )["status"],
        "ok"
    );
    recovered.resume_control().unwrap();
    assert_eq!(
        call(
            &mut recovered,
            "acquire",
            json!({"ttl_ms":60000}),
            "explicit"
        )["status"],
        "ok"
    );
}
#[test]
fn intervention_during_authorization_never_dispatches() {
    let directory = Directory::new();
    let (fake, activity) = monitored();
    let mutations = fake.mutations.clone();
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    service.set_authorizer(move |_, _, _| {
        activity.lock().unwrap()["revision"] = json!("native:2");
        Ok(())
    });
    let result = call(
        &mut service,
        "execute",
        write(&lease, &observation),
        "approval-race",
    );
    assert_eq!(result["control"]["reason"], "human_input");
    assert_eq!(*mutations.lock().unwrap(), 0);
}
#[test]
fn lost_monitoring_and_held_physical_input_fail_closed() {
    for (field, value, reason) in [
        ("available", json!(false), "monitor_unavailable"),
        ("active", json!(true), "human_input"),
    ] {
        let directory = Directory::new();
        let (fake, activity) = monitored();
        let mut service = Controller::open(fake, &directory.journal()).unwrap();
        let (lease, observation) = setup(&mut service);
        activity.lock().unwrap()[field] = value;
        if field == "active" {
            activity.lock().unwrap()["revision"] = json!("external-key-down");
        }
        assert_eq!(
            call(&mut service, "execute", write(&lease, &observation), "lost")["control"]["reason"],
            reason
        );
        assert!(service.resume_control().is_err());
    }
}

#[test]
fn own_queued_key_state_without_external_revision_does_not_pause_lease() {
    let directory = Directory::new();
    let (fake, activity) = monitored();
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    activity.lock().unwrap()["active"] = json!(true);
    let result = call(
        &mut service,
        "execute",
        write(&lease, &observation),
        "own-key-still-queued",
    );
    assert_eq!(result["receipt"]["state"], "verified");
    assert!(result.get("control").is_none());
}

#[test]
fn background_input_ignores_other_apps_and_rechecks_target_after_approval() {
    let directory = Directory::new();
    let desktop = Arc::new(Mutex::new(json!({"available":true,"active":true,"revision":"physical-1"})));
    let target = Arc::new(Mutex::new(json!({"available":true,"active":false,"revision":"target-1","coverage_revision":0})));
    let backend = Fake {
        activity: Some(desktop.clone()),
        background: Some(target.clone()),
        ..Default::default()
    };
    let mutations = backend.mutations.clone();
    let mut controller = Controller::open(backend.clone(), &directory.journal()).unwrap();
    controller.set_authorizer(|_, _, native| {
        assert_eq!(native["background_only"], true);
        Ok(())
    });
    let acquired = call(&mut controller, "acquire", json!({"ttl_ms":60000,"background":true}), "acquire-background");
    let lease = acquired["lease_id"].as_str().unwrap();
    let observe_args = json!({"lease_id":lease,"pid":3,"window_id":4});
    let background_observe = |controller: &mut Controller<Fake>, id| {
        call(controller, "observe", observe_args.clone(), id)
    };
    let execute = |controller: &mut Controller<Fake>, view: &Value, id| {
        call(controller, "execute", json!({"lease_id":lease,"observation_id":view["observation_id"],
            "action":{"method":"set_value","args":{"element_token":"native-element:1","value":"fixture"}}}), id)
    };
    let first = background_observe(&mut controller, "observe-first");
    assert_eq!(first["status"], "ok", "{first}");
    desktop.lock().unwrap()["revision"] = json!("physical-2");
    let rejected = call(&mut controller, "execute", json!({"lease_id":lease,
        "observation_id":first["observation_id"],"action":{"method":"press_key","args":{"key":"return"}}}), "no-shortcut");
    assert_eq!(rejected["error"]["code"], "background_action_unavailable", "{rejected}");
    let written = execute(&mut controller, &first, "background-write");
    assert_eq!(written["receipt"]["state"], "verified", "{written}");
    assert_eq!(*mutations.lock().unwrap(), 1);

    let second = background_observe(&mut controller, "observe-second");
    assert_eq!(second["status"], "ok", "{second}");
    let activate = target.clone();
    controller.set_authorizer(move |_, _, _| {
        activate.lock().unwrap()["revision"] = json!("target-2");
        Ok(())
    });
    let raced = execute(&mut controller, &second, "during-approval");
    assert_eq!(raced["error"]["code"], "background_target_in_use", "{raced}");
    assert!(raced["control"].is_null(), "{raced}");
    assert_eq!(*mutations.lock().unwrap(), 1);

    target.lock().unwrap()["active"] = json!(true);
    let busy = background_observe(&mut controller, "observe-active");
    assert_eq!(busy["error"]["code"], "background_target_in_use", "{busy}");
    target.lock().unwrap()["active"] = json!(false);
    assert_eq!(background_observe(&mut controller, "observe-returned")["status"], "ok");
    target.lock().unwrap()["available"] = json!(false);
    let interrupted = call(&mut controller, "activity", json!({}), "monitor-lost");
    assert_eq!(interrupted["control"]["reason"], "monitor_unavailable");
    drop(controller);

    let mut restarted = Controller::open(backend, &directory.journal()).unwrap();
    let info = call(&mut restarted, "info", json!({}), "info-after-restart");
    assert_eq!(info["background_accessibility"], true);
    assert_eq!(info["control"]["reason"], "monitor_unavailable");
    let receipt = call(&mut restarted, "receipt", json!({"request_id":"background-write"}), "read-receipt");
    assert_eq!(receipt["receipt"]["state"], "verified");
    assert_eq!(*mutations.lock().unwrap(), 1);
}

#[test]
fn background_mouse_batch_stays_bound_to_the_observed_window_during_other_input() {
    let directory = Directory::new();
    let desktop = Arc::new(Mutex::new(json!({"available":true,"active":true,"revision":"physical-1"})));
    let target = Arc::new(Mutex::new(json!({"available":true,"active":false,"revision":"target-1","coverage_revision":0})));
    let backend = Fake {
        activity: Some(desktop.clone()),
        background: Some(target.clone()),
        ..Default::default()
    };
    let last_call = backend.last_call.clone();
    let mut controller = Controller::open(backend, &directory.journal()).unwrap();
    controller.set_authorizer(move |_, _, _| {
        desktop.lock().unwrap()["revision"] = json!("physical-2");
        Ok(())
    });
    let acquired = call(&mut controller, "acquire", json!({"ttl_ms":60000,"mode":"background"}), "acquire");
    let lease = &acquired["lease_id"];
    let observation_args = json!({"lease_id":lease,"pid":3,"window_id":4});
    let observed = call(&mut controller, "observe", observation_args.clone(), "observe");
    let batch = json!({"lease_id":lease,"observation_id":observed["observation_id"],"steps":[
        {"method":"move","args":{"x":10,"y":20}},
        {"method":"click","args":{"x":10,"y":20}},
        {"method":"drag","args":{"from_x":10,"from_y":20,"to_x":60,"to_y":20}},
        {"method":"scroll","args":{"direction":"down"}}
    ]});
    let result = call(&mut controller, "execute_batch", batch, "mouse-batch");
    assert_eq!(result["status"], "ok", "{result}");
    let (method, native) = last_call.lock().unwrap().take().unwrap();
    assert_eq!(method, "execute_batch");
    for step in native["steps"].as_array().unwrap() {
        let args = &step["args"];
        assert_eq!(args["background_only"], true);
        assert_eq!(args["pid"], 3);
        assert_eq!(args["window_id"], 4);
        assert_eq!(args["activity_revision"], "target-1");
        assert!(args.get("delivery_mode").is_none());
    }
    target.lock().unwrap()["active"] = json!(true);
    let busy = call(&mut controller, "observe", observation_args, "observe-in-use");
    assert_eq!(busy["error"]["code"], "background_target_in_use");
    assert!(busy["control"].is_null(), "{busy}");
}

#[test]
fn execute_batch_validates_all_steps_consumes_observation_and_records_receipt() {
    let directory = Directory::new();
    let fake = Fake::default();
    let mutations = fake.mutations.clone();
    let last_call = fake.last_call.clone();
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    service.set_authorizer(|_, _, _| Ok(()));
    let lease = call(
        &mut service,
        "acquire",
        json!({"ttl_ms":60000,"allowed_bundle_ids":["com.apple.TextEdit"],"blocked_urls":["169.254.169.254"]}),
        "acq",
    )["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let obs = call(
        &mut service,
        "observe",
        json!({"lease_id":lease,"pid":3,"window_id":4,"disable_diff":true,"include_menubar":true}),
        "obs-1",
    );
    assert_eq!(obs["status"], "ok");
    let (_, obs_args) = last_call.lock().unwrap().clone().unwrap();
    assert_eq!(obs_args["disable_diff"], true);
    assert_eq!(obs_args["include_menubar"], true);
    assert_eq!(obs_args["allowed_bundle_ids"], json!(["com.apple.TextEdit"]));
    assert_eq!(obs_args["blocked_urls"], json!(["169.254.169.254"]));

    let oid = obs["observation_id"].as_str().unwrap();
    let batch = call(
        &mut service,
        "execute_batch",
        json!({
            "lease_id": lease,
            "observation_id": oid,
            "steps": [
                {"method":"click","args":{"element_token":"native-element:2","count":2,"button":"right"}},
                {"method":"set_value","args":{"element_token":"native-element:1","value":"hello"}},
                {"method":"scroll","args":{"direction":"down","amount":5,"x":40,"y":60,"by":"page"}}
            ]
        }),
        "batch-1",
    );
    assert_eq!(batch["status"], "ok", "{batch}");
    assert_eq!(batch["receipt"]["state"], "verified", "{batch}");
    assert_eq!(*mutations.lock().unwrap(), 3);
    // Replaying same request_id returns cached receipt without repeating mutations.
    let replayed = call(
        &mut service,
        "execute_batch",
        json!({
            "lease_id": lease,
            "observation_id": oid,
            "steps": [
                {"method":"click","args":{"element_token":"native-element:2","count":2,"button":"right"}},
                {"method":"set_value","args":{"element_token":"native-element:1","value":"hello"}},
                {"method":"scroll","args":{"direction":"down","amount":5,"x":40,"y":60,"by":"page"}}
            ]
        }),
        "batch-1",
    );
    assert_eq!(replayed, batch);
    assert_eq!(*mutations.lock().unwrap(), 3);
    // Consumed observation rejects a second batch.
    assert_eq!(
        call(
            &mut service,
            "execute_batch",
            json!({"lease_id":lease,"observation_id":oid,"steps":[{"method":"focus_window","args":{}}]}),
            "batch-2",
        )["error"]["code"],
        "observation_stale"
    );
}

#[test]
fn paste_validation_screen_lock_and_orphan_capture_cleanup_work() {
    let directory = Directory::new();
    let captures_dir = directory.journal().with_file_name("actions.sqlite.captures");
    std::fs::create_dir_all(&captures_dir).unwrap();
    let orphan = captures_dir.join("stale.jpg");
    std::fs::write(&orphan, b"stale").unwrap();

    let activity = Arc::new(Mutex::new(
        json!({"available":false,"revision":"r1","active":false,"screen_locked":true,"unavailable_reason":"screen_locked"}),
    ));
    let fake = Fake {
        activity: Some(activity.clone()),
        ..Default::default()
    };
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    assert!(!orphan.exists(), "orphan capture file must be cleaned on open");
    service.set_authorizer(|_, _, _| Ok(()));
    let locked = call(&mut service, "acquire", json!({"ttl_ms":5000}), "acq-locked");
    assert_eq!(locked["error"]["code"], "screen_locked");
    assert_eq!(locked["control"]["reason"], "screen_locked");

    assert!(kageha_computer::control::validate_action("paste", &json!({"text":"hi","format":"md"})).is_ok());
    assert!(kageha_computer::control::validate_action("paste", &json!({"text":"hi","format":"rtf"})).is_err());
    assert!(kageha_computer::control::validate_background_action("paste", &json!({"element_token":"e1","text":"hi"})).is_err());
}

#[test]
fn rolling_receipt_archival_preserves_lookup_and_retains_unknowns() {
    let directory = Directory::new();
    {
        let mut service = Controller::open(Fake::default(), &directory.journal()).unwrap();
        let (lease, observation) = setup(&mut service);
        // Seed 4096 completed receipts directly in SQLite alongside 1 unknown receipt.
        drop(lease);
        drop(observation);
    }
    let conn = rusqlite::Connection::open(directory.journal()).unwrap();
    let verified_reply = json!({"status":"ok","receipt":{"request_id":"seed","state":"verified"}}).to_string();
    conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
    for i in 0..4095 {
        conn.execute(
            "INSERT INTO receipts(owner,request_id,intent,epoch,response) VALUES('[\"workspace\",\"agent\"]',?,?,?,?)",
            rusqlite::params![format!("seed-{i}"), "intent", "e0", verified_reply],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO receipts(owner,request_id,intent,epoch,response) VALUES('[\"workspace\",\"agent\"]','kept-unknown','intent','e0',NULL)",
        [],
    )
    .unwrap();
    conn.execute_batch("COMMIT;").unwrap();
    drop(conn);

    let mut service = Controller::open(Fake::default(), &directory.journal()).unwrap();
    let (lease, observation) = setup(&mut service);
    let fresh = call(&mut service, "execute", write(&lease, &observation), "fresh-4097");
    assert_eq!(fresh["receipt"]["state"], "verified", "{fresh}");
    // Oldest archived completed receipt is still retrievable via receipt lookup.
    let archived = call(&mut service, "receipt", json!({"request_id":"seed-0"}), "lookup-archived");
    assert_eq!(archived["receipt"]["state"], "verified", "{archived}");
    // Unresolved unknown receipt stays unknown and is never archived away.
    let unknown = call(&mut service, "receipt", json!({"request_id":"kept-unknown"}), "lookup-unknown");
    assert_eq!(unknown["receipt"]["state"], "unknown", "{unknown}");
}

#[test]
fn protocol2_launch_app_enforces_denylist_replay_and_reveal_confinement() {
    let directory = Directory::new();
    let fake = Fake::default();
    let mutations = fake.mutations.clone();
    let mut service = Controller::open(fake, &directory.journal()).unwrap();
    service.set_authorizer(|_, _, _| Ok(()));

    for denied_id in ["com.apple.Passwords", "com.apple.keychainaccess"] {
        let rep = call(
            &mut service,
            "launch_app",
            json!({"bundle_id": denied_id}),
            &format!("deny-{denied_id}"),
        );
        assert_eq!(rep["status"], "error", "{rep}");
        assert_eq!(rep["execution_phase"], "not_dispatched", "{rep}");
        assert_eq!(rep["error"]["code"], "app_denied", "{rep}");
    }
    assert_eq!(*mutations.lock().unwrap(), 0);

    let bad_reveal = call(
        &mut service,
        "launch_app",
        json!({"bundle_id":"com.apple.TextEdit","reveal_path":"/tmp"}),
        "bad-reveal-bundle",
    );
    assert_eq!(bad_reveal["status"], "error");
    assert_eq!(bad_reveal["execution_phase"], "not_dispatched");

    let rel_reveal = call(
        &mut service,
        "launch_app",
        json!({"bundle_id":"com.apple.finder","reveal_path":"relative/file.txt"}),
        "bad-reveal-rel",
    );
    assert_eq!(rel_reveal["status"], "error");
    assert_eq!(rel_reveal["execution_phase"], "not_dispatched");
    assert_eq!(*mutations.lock().unwrap(), 0);

    let first = call(
        &mut service,
        "launch_app",
        json!({"bundle_id":"com.apple.TextEdit"}),
        "launch-te-1",
    );
    assert_eq!(first["status"], "ok", "{first}");
    assert_eq!(first["receipt"]["state"], "verified", "{first}");
    assert_eq!(*mutations.lock().unwrap(), 1);

    let replayed = call(
        &mut service,
        "launch_app",
        json!({"bundle_id":"com.apple.TextEdit"}),
        "launch-te-1",
    );
    assert_eq!(replayed, first);
    assert_eq!(*mutations.lock().unwrap(), 1);

    let conflict = call(
        &mut service,
        "launch_app",
        json!({"bundle_id":"com.apple.Notes"}),
        "launch-te-1",
    );
    assert_eq!(conflict["error"]["code"], "request_id_conflict");
    assert_eq!(*mutations.lock().unwrap(), 1);
}

#[test]
fn protocol2_middle_click_and_duration_validation() {
    use kageha_computer::control::validate_action;

    assert!(validate_action("click", &json!({"x":10,"y":20,"button":"middle","duration_ms":250})).is_ok());
    assert!(validate_action("click", &json!({"x":10,"y":20,"button":"middle","duration_ms":0})).is_err());
    assert!(validate_action("click", &json!({"x":10,"y":20,"button":"middle","duration_ms":5001})).is_err());
    assert!(validate_action("press_key", &json!({"key":"f12","duration_ms":120})).is_ok());
    assert!(validate_action("press_key", &json!({"key":"f12","duration_ms":0})).is_err());
    assert!(validate_action("press_key", &json!({"key":"f12","duration_ms":9000})).is_err());
}

#[test]
fn protocol2_phase1_actions_condense_and_text_range_validation() {
    use kageha_computer::control::{validate_action, validate_background_action};

    // move, key_down, key_up, drag path, drag_handle, wait_until, assert_ax, settle_ms
    assert!(validate_action("move", &json!({"element_token":"tok:1","settle_ms":50})).is_ok());
    assert!(validate_background_action("move", &json!({"element_token":"tok:1"})).is_ok());
    assert!(validate_background_action("move", &json!({"x":10,"y":20})).is_ok());
    assert!(validate_background_action("move", &json!({"x":10,"y":20,"delivery_mode":"foreground"})).is_err());
    assert!(validate_action("key_down", &json!({"key":"shift"})).is_ok());
    assert!(validate_action("key_up", &json!({"key":"shift"})).is_ok());
    assert!(validate_action("drag", &json!({"path":[{"x":0,"y":0},{"x":20,"y":10},{"x":40,"y":30}]})).is_ok());
    assert!(validate_action("drag", &json!({"path":[{"x":0,"y":0}]})).is_err());
    assert!(validate_action("drag_handle", &json!({"phase":"start","x":10,"y":20})).is_ok());
    assert!(validate_action("drag_handle", &json!({"phase":"move_to","x":30,"y":40})).is_ok());
    assert!(validate_action("drag_handle", &json!({"phase":"end"})).is_ok());
    assert!(validate_action("drag_handle", &json!({"phase":"start"})).is_err());
    assert!(validate_action("wait_until", &json!({"role":"AXButton","label":"Save","timeout_ms":1000})).is_ok());
    assert!(validate_action("assert_ax", &json!({"element_token":"tok:1","expected_value":"ok","enabled":true})).is_ok());
    assert!(validate_background_action("wait_until", &json!({"role":"AXButton"})).is_ok());
    assert!(validate_background_action("assert_ax", &json!({"role":"AXButton"})).is_ok());
    assert!(validate_action("set_value", &json!({"element_token":"tok:1","value":"hi","animated":true,"fallback_type_on_unchanged":true,"settle_ms":100})).is_ok());
    assert!(validate_action("click", &json!({"element_token":"tok:1","substring":"Sign in","occurrence":0})).is_ok());
}

#[derive(Clone, Default)]
struct Phase1Backend {
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    held_releases: Arc<Mutex<usize>>,
    unverified_batch_method: Option<&'static str>,
}
impl DesktopBackend for Phase1Backend {
    fn release_held_inputs(&mut self) {
        *self.held_releases.lock().unwrap() += 1;
    }
    fn call(&mut self, method: &str, args: Value) -> Result<Value, String> {
        self.calls.lock().unwrap().push((method.to_owned(), args.clone()));
        match method {
            "get_window_state" => Ok(json!({
                "ok": true,
                "pid": args["pid"],
                "window_id": args["window_id"],
                "bundle_id": args["allowed_bundle_ids"][0],
                "valid_element_tokens": ["tok:0", "tok:1"],
                "elements": [
                    {"element_token": "tok:0", "role": "AXTextField", "label": "Email"},
                    {"element_token": "tok:1", "role": "AXButton", "label": "Save"}
                ]
            })),
            "inspect_region" => {
                if let Some(p) = args["screenshot_out_file"].as_str() {
                    std::fs::write(p, b"\x89PNG\r\n\x1a\n").unwrap();
                }
                Ok(json!({
                    "ok": true,
                    "pid": args["pid"],
                    "window_id": args["window_id"],
                    "screenshot_file_path": args["screenshot_out_file"],
                    "width": 320,
                    "height": 160,
                    "crop_bounds": {"x": 10.0, "y": 20.0, "width": 160.0, "height": 80.0, "zoom": args["zoom"]}
                }))
            }
            "capture_window" => Err("target URL blocked".into()),
            "poll_preview_frame" => Ok(json!({
                "ok": true, "pid": args["pid"], "window_id": 999,
                "has_frame": true, "data_base64": "must not leave the adapter"
            })),
            "execute_batch" => {
                let steps: Vec<Value> = args["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|step| {
                        let verified = self.unverified_batch_method.is_none_or(|method| step["method"] != method);
                        json!({"method":step["method"],"ok":true,"result":{"ok":true,"verified":verified}})
                    })
                    .collect();
                Ok(json!({"ok": true, "steps": steps}))
            }
            _ => Ok(json!({"ok": true, "verified": true})),
        }
    }
}

#[test]
fn preview_requests_keep_the_granted_capture_policy_and_window() {
    let dir = Directory::new();
    let backend = Phase1Backend::default();
    let calls = backend.calls.clone();
    let mut ctrl = Controller::open(backend, &dir.journal()).unwrap();
    let acq = call(&mut ctrl, "acquire", json!({"ttl_ms": 10000,
        "allowed_bundle_ids": ["com.fixture.App"], "blocked_urls": ["lease.test"]}), "acq");
    let lease = &acq["lease_id"];
    let inspected = call(&mut ctrl, "inspect", json!({"pid":3,"window_id":4,
        "expected_bundle_id":"com.fixture.App","blocked_urls":["inspection.test"]}), "inspect");
    assert_eq!(inspected["status"], "ok", "{inspected}");
    call(&mut ctrl, "release", json!({"lease_id":lease}), "release");
    let args = json!({"preview_id":inspected["preview_id"]});
    let still = call(&mut ctrl, "preview", args.clone(), "still");
    assert_eq!(still["error"]["code"], "preview_unavailable");
    call(&mut ctrl, "start_preview_stream", args.clone(), "start");
    let poll = call(&mut ctrl, "poll_preview_frame", args, "poll");
    assert_eq!(poll["error"]["code"], "preview_binding_failed");
    assert!(poll.get("result").is_none());
    let calls = calls.lock().unwrap();
    for method in ["capture_window", "start_preview_stream", "poll_preview_frame"] {
        let (_, args) = calls.iter().find(|(called, _)| called == method).unwrap();
        assert_eq!(args["pid"], 3);
        assert_eq!(args["window_id"], 4);
        assert_eq!(args["allowed_bundle_ids"], json!(["com.fixture.App"]));
        assert_eq!(args["blocked_urls"], json!(["lease.test", "inspection.test"]));
    }
}

#[test]
fn protocol2_condense_flag_resolve_text_range_and_cleanup() {
    let dir = Directory::new();
    let backend = Phase1Backend::default();
    let calls = backend.calls.clone();
    let releases = backend.held_releases.clone();
    let mut ctrl = Controller::open(backend, &dir.journal()).unwrap();
    ctrl.set_authorizer(|_, _, _| Ok(()));

    let acq = call(&mut ctrl, "acquire", json!({"ttl_ms": 10000}), "acq-1");
    let lease = acq["lease_id"].as_str().unwrap();

    let insp = call(&mut ctrl, "inspect", json!({"pid": 3, "window_id": 4, "expected_bundle_id":"com.fixture.App", "condense": false, "blocked_urls": ["secret.local"]}), "insp-1");
    assert!(calls.lock().unwrap().iter().any(|(method,args)|
        method=="get_window_state" && args["allowed_bundle_ids"]==json!(["com.fixture.App"])));
    assert_eq!(insp["status"], "ok");
    let empty = call(&mut ctrl, "inspect",
        json!({"pid":3,"window_id":4,"include_accessibility_tree":false}), "insp-empty");
    assert_eq!(empty["status"], "error");

    let obs = call(&mut ctrl, "observe", json!({"lease_id": lease, "pid": 3, "window_id": 4, "condense": false}), "obs-1");
    let obs_id = obs["observation_id"].as_str().unwrap();

    // Mid-batch wait_until & assert_ax still work on same unconsumed observation
    let bat = call(&mut ctrl, "execute_batch", json!({
        "lease_id": lease,
        "observation_id": obs_id,
        "steps": [
            {"method": "move", "args": {"element_token": "tok:1"}},
            {"method": "wait_until", "args": {"element_token": "tok:1", "timeout_ms": 200}},
            {"method": "assert_ax", "args": {"element_token": "tok:1", "enabled": true}}
        ]
    }), "bat-1");
    assert_eq!(bat["status"], "ok", "{bat}");

    let _ = call(&mut ctrl, "release", json!({"lease_id": lease}), "rel-1");
    assert!(*releases.lock().unwrap() >= 1);

    let recorded = calls.lock().unwrap();
    let get_state_args = recorded.iter().find(|(m, _)| m == "get_window_state").unwrap();
    assert_eq!(get_state_args.1["condense"], false);
    assert_eq!(get_state_args.1["blocked_urls"], json!(["secret.local"]));
}

#[test]
fn protocol2_phase4_som_region_virtual_script_and_cache() {
    let dir = Directory::new();
    let backend = Phase1Backend::default();
    let calls = backend.calls.clone();
    let mut ctrl = Controller::open(backend, &dir.journal()).unwrap();
    ctrl.set_authorizer(|_, _, _| Ok(()));

    // Acquire virtual workspace lease without cursor lock
    let acq = call(&mut ctrl, "acquire", json!({"ttl_ms": 15000, "mode": "virtual"}), "vacq-1");
    assert_eq!(acq["status"], "ok", "{acq}");
    assert_eq!(acq["mode"], "virtual");
    let lease = acq["lease_id"].as_str().unwrap();

    // Observe with include_marks overlay option
    let obs = call(&mut ctrl, "observe", json!({"lease_id": lease, "pid": 3, "window_id": 4, "include_marks": true}), "vobs-1");
    assert_eq!(obs["status"], "ok", "{obs}");
    let obs_id = obs["observation_id"].as_str().unwrap();

    // HiDPI crop region around element_token without consuming observation_id
    let reg = call(&mut ctrl, "inspect_region", json!({"observation_id": obs_id, "element_token": "tok:1", "zoom": 2.5}), "vreg-1");
    assert_eq!(reg["status"], "ok", "{reg}");
    assert_eq!(reg["result"]["crop_bounds"]["zoom"], 2.5);
    assert!(ctrl.observation_image(&reg).unwrap().is_some());

    let _ = call(&mut ctrl, "release", json!({"lease_id": lease}), "vrel-1");
    let recorded = calls.lock().unwrap();
    assert!(recorded.iter().any(|(m, _)| m == "acquire_virtual_display"));
    assert!(recorded.iter().any(|(m, _)| m == "release_virtual_display"));
    assert!(recorded.iter().any(|(m, a)| m == "get_window_state" && a["include_marks"] == true));
}

#[test]
fn live_screen_batch_needs_no_observation_and_stale_input_never_dispatches() {
    let dir = Directory::new();
    let activity = Arc::new(Mutex::new(json!({"active":false,"available":true,"revision":"one","cancel_generation":7})));
    let fake = Fake { activity: Some(activity.clone()), ..Fake::default() };
    let mut service = Controller::open(fake.clone(), &dir.journal()).unwrap();
    service.set_authorizer(|_, _, _| Ok(()));
    assert_eq!(call(&mut service, "live_start", json!({"all":true}), "start")["cancel_generation"], 7);
    let lease = call(&mut service, "acquire", json!({"ttl_ms":60000}), "lease");
    let batch = json!({"lease_id":lease["lease_id"],"cancel_generation":7,"steps":[
        {"method":"double_click","args":{"x":-120,"y":20}},
        {"method":"hotkey","args":{"keys":["cmd","a"]}}]});
    assert_eq!(call(&mut service, "execute_batch", batch.clone(), "act")["status"], "ok");
    let (_, native) = fake.last_call.lock().unwrap().clone().unwrap();
    assert_eq!(native["steps"][0]["args"]["count"], 2);
    assert_eq!(native["steps"][1]["args"]["key"], "cmd+a");
    assert_eq!(native["cancel_generation"], 7);
    activity.lock().unwrap()["cancel_generation"] = json!(8);
    assert_eq!(call(&mut service, "execute_batch", batch.clone(), "late")["error"]["code"], "human_intervention");
    assert_eq!(*fake.mutations.lock().unwrap(), 2);
    assert_eq!(call(&mut service, "live_steer", json!({"cancel_generation":8}), "steer")["status"], "ok");
    assert_eq!(call(&mut service, "execute_batch", batch.clone(), "old")["error"]["code"], "human_intervention");
    let mut next = batch;
    next["cancel_generation"] = json!(8);
    assert_eq!(call(&mut service, "execute_batch", next, "new")["status"], "ok");
    assert_eq!(*fake.mutations.lock().unwrap(), 4);
}

#[test]
fn ordinary_screen_input_is_bound_to_the_observed_activity_generation() {
    let dir = Directory::new();
    let activity = Arc::new(Mutex::new(json!({"active":false,"available":true,"revision":"one","cancel_generation":0})));
    let fake = Fake { activity: Some(activity.clone()), ..Fake::default() };
    let mut service = Controller::open(fake.clone(), &dir.journal()).unwrap();
    service.set_authorizer(|_, _, _| Ok(()));
    assert_eq!(call(&mut service, "display", json!({}), "screen")["result"]["cursor"]["x"], 5);
    let lease = call(&mut service, "acquire", json!({"ttl_ms":60000}), "lease");
    let action = json!({"lease_id":lease["lease_id"],"cancel_generation":0,"action":{"method":"right_click","args":{"x":10,"y":20}}});
    assert_eq!(call(&mut service, "execute", action.clone(), "first")["status"], "ok");
    activity.lock().unwrap()["cancel_generation"] = json!(1);
    assert_eq!(call(&mut service, "execute", action, "late")["error"]["code"], "human_intervention");
    assert_eq!(*fake.mutations.lock().unwrap(), 1);
}

#[test]
fn screen_batch_supports_pixel_scroll_paste_sleep_and_blocks_local_auth() {
    let dir = Directory::new();
    let activity = Arc::new(Mutex::new(json!({"active":false,"available":true,"revision":"r1","cancel_generation":3})));
    let fake = Fake { activity: Some(activity), ..Fake::default() };
    let mut service = Controller::open(fake.clone(), &dir.journal()).unwrap();
    service.set_authorizer(|_, _, _| Ok(()));
    let auth_blocked = call(&mut service, "launch_app", json!({
        "bundle_id": "com.apple.LocalAuthenticationRemoteService",
        "allowed_bundle_ids": ["com.apple.LocalAuthenticationRemoteService"]
    }), "deny-local-auth");
    assert_eq!(auth_blocked["status"], "error");
    assert!(auth_blocked.to_string().contains("app_denied"));
    let lease = call(&mut service, "acquire", json!({"ttl_ms":60000}), "lease");
    let batch = json!({"lease_id":lease["lease_id"],"cancel_generation":3,"steps":[
        {"method":"scroll","args":{"direction":"down","amount":420,"by":"pixel"}},
        {"method":"scroll","args":{"dx":-60,"dy":180,"by":"pixel"}},
        {"method":"sleep","args":{"ms":150}},
        {"method":"paste","args":{"text":"instant-live-paste"}}
    ]});
    assert_eq!(call(&mut service, "execute_batch", batch, "native-batch")["status"], "ok");
    assert_eq!(*fake.mutations.lock().unwrap(), 4);
}

#[test]
fn private_motion_fields_are_rejected_and_overlay_draw_forwards_lease_policy() {
    let dir = Directory::new();
    let fake = Fake::default();
    let mut service = Controller::open(fake.clone(), &dir.journal()).unwrap();
    let (lease, obs) = setup(&mut service);
    let single = call(&mut service, "execute", json!({
        "lease_id": lease, "observation_id": obs,
        "action": {"method": "click", "args": {"x": 10, "y": 10, "_cursor_speed": "deliberate"}}
    }), "bad-single-motion");
    assert_eq!(single["status"], "error");
    let batch = call(&mut service, "execute_batch", json!({
        "lease_id": lease, "observation_id": obs,
        "steps": [{"method": "click", "args": {"x": 10, "y": 10, "_click_pause_ms": 500}}]
    }), "bad-batch-motion");
    assert_eq!(batch["status"], "error");
    assert_eq!(*fake.mutations.lock().unwrap(), 0);

    assert_eq!(call(&mut service, "release", json!({"lease_id": lease}), "release-first")["status"], "ok");
    let scoped = call(&mut service, "acquire", json!({
        "ttl_ms": 60000, "allowed_bundle_ids": ["com.apple.TextEdit"], "blocked_urls": ["bank.example"]
    }), "scoped-lease");
    assert_eq!(scoped["status"], "ok");
    let drawn = call(&mut service, "overlay_draw", json!({
        "shape": "rect", "x": 10, "y": 10, "width": 80, "height": 40, "window_id": 42,
        "allowed_bundle_ids": ["com.apple.Terminal"], "blocked_urls": [], "allow_terminals": true
    }), "scoped-overlay");
    assert_eq!(drawn["status"], "ok");
    let (method, native) = fake.last_call.lock().unwrap().clone().unwrap();
    assert_eq!(method, "overlay_draw");
    assert_eq!(native["allowed_bundle_ids"], json!(["com.apple.TextEdit"]));
    assert_eq!(native["blocked_urls"], json!(["bank.example"]));
    assert_eq!(native["allow_terminals"], json!(false));
}

#[test]
fn observe_defaults_to_1568_and_double_escape_is_not_classified_as_human_input() {
    let dir = Directory::new();
    let activity = Arc::new(Mutex::new(json!({
        "active": false, "available": true, "revision": "r1",
        "cancel_generation": 0, "double_escape_generation": 0, "coverage_revision": 0
    })));
    let fake = Fake { activity: Some(activity.clone()), ..Fake::default() };
    let mut service = Controller::open(fake.clone(), &dir.journal()).unwrap();
    service.set_authorizer(|_, _, _| Ok(()));
    let lease = call(&mut service, "acquire", json!({"ttl_ms": 60000}), "lease")["lease_id"].as_str().unwrap().to_owned();
    let obs = call(&mut service, "observe", json!({"lease_id": lease, "pid": 3, "window_id": 4, "include_screenshot": false}), "obs");
    assert_eq!(obs["status"], "ok");
    let (method, native) = fake.last_call.lock().unwrap().clone().unwrap();
    assert_eq!(method, "get_window_state");
    assert_eq!(native["max_image_dimension"], 1568);
    let insp = call(&mut service, "inspect", json!({"pid": 3, "window_id": 4, "include_screenshot": false, "image_format": "png"}), "insp");
    assert_eq!(insp["status"], "ok");

    // Double Escape must persist as "double_escape", never auto-resumable "human_input".
    activity.lock().unwrap()["revision"] = json!("r2");
    activity.lock().unwrap()["double_escape_generation"] = json!(1);
    let blocked = call(&mut service, "execute", json!({
        "lease_id": lease, "observation_id": obs["observation_id"],
        "action": {"method": "click", "args": {"element_token": "native-element:1"}}
    }), "after-esc");
    assert_eq!(blocked["status"], "error");
    assert_eq!(blocked["control"]["reason"], "double_escape");

    // Explicit operator resume clears double_escape; now test double Escape arriving AFTER a human_input hold.
    service.resume_control().unwrap();
    let lease2 = call(&mut service, "acquire", json!({"ttl_ms": 60000}), "lease2")["lease_id"].as_str().unwrap().to_owned();
    let obs2 = call(&mut service, "observe", json!({"lease_id": lease2, "pid": 3, "window_id": 4, "include_screenshot": false}), "obs2");
    // First Escape triggers human_input hold.
    activity.lock().unwrap()["revision"] = json!("r3");
    let first_hold = call(&mut service, "execute", json!({
        "lease_id": lease2, "observation_id": obs2["observation_id"],
        "action": {"method": "click", "args": {"element_token": "native-element:1"}}
    }), "after-first-esc");
    assert_eq!(first_hold["control"]["reason"], "human_input");
    // Second Escape advances double_escape_generation while human_input hold is already active.
    activity.lock().unwrap()["double_escape_generation"] = json!(2);
    // An incidental resume attempt must NOT silently swallow the double Escape: it upgrades the hold and fails.
    assert!(service.resume_control().is_err());
    // Explicit second operator resume now succeeds cleanly.
    service.resume_control().unwrap();
}
