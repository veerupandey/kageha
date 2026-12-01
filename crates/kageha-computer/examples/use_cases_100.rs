//! Comprehensive 100-use-case validation suite for kageha-computer.
//! Exercises real macOS Accessibility, CGEvent, ScreenCaptureKit, NSPasteboard,
//! Protocol 2 controller, SQLite journal, MCP stdio server, and host invariants.
use base64::Engine;
use kageha_computer::{
    client::{ClientError, ComputerClient},
    control::{validate_action, validate_background_action, Controller},
    DesktopBackend,
};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn ensure(ok: bool, msg: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(msg.into())
    }
}

fn read_json(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn wait_oracle(path: &Path, pred: impl Fn(&Value) -> bool) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut last = Value::Null;
    while Instant::now() < deadline {
        if let Ok(v) = read_json(path) {
            last = v;
            if pred(&last) {
                return Ok(last);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(format!("oracle did not reach expected state: {last}").into())
}

struct BenchApp {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    oracle: PathBuf,
    dir: PathBuf,
}
impl BenchApp {
    fn spawn(exe: &Path, root: &Path, seed: u64) -> Result<Self> {
        let dir = root.join(format!("app-{seed}"));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let oracle = dir.join("oracle.json");
        let mut child = Command::new(exe)
            .arg(&oracle)
            .arg(seed.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let app = Self {
            child,
            input,
            output,
            oracle,
            dir,
        };
        wait_oracle(&app.oracle, |v| v["ready"] == true)?;
        Ok(app)
    }
    fn cmd(&mut self, name: &str) -> Result<()> {
        writeln!(self.input, "{name}")?;
        self.input.flush()?;
        let mut line = String::new();
        self.output.read_line(&mut line)?;
        ensure(line.trim() == name, &format!("cmd ack mismatch: {line}"))
    }
    fn state(&self) -> Result<Value> {
        read_json(&self.oracle)
    }
}
impl Drop for BenchApp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct SimpleApp {
    child: Child,
    pid: u64,
    input: Option<ChildStdin>,
    output: Option<BufReader<ChildStdout>>,
}
impl SimpleApp {
    fn spawn(exe: &Path, arg: &str) -> Result<Self> {
        let mut child = Command::new(exe)
            .arg(arg)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line)?;
        let pid: u64 = line.trim().parse()?;
        Ok(Self {
            child,
            pid,
            input: if arg == "--focus-check" { input } else { None },
            output: if arg == "--focus-check" {
                Some(output)
            } else {
                None
            },
        })
    }
    fn cmd(&mut self, name: &str) -> Result<Value> {
        let stdin = self.input.as_mut().ok_or("no stdin")?;
        writeln!(stdin, "{name}")?;
        stdin.flush()?;
        let mut line = String::new();
        self.output.as_mut().unwrap().read_line(&mut line)?;
        Ok(serde_json::from_str(line.trim())?)
    }
}
impl Drop for SimpleApp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Runner {
    binary: PathBuf,
    journal: PathBuf,
    client: ComputerClient,
    lease: String,
    seq: u64,
}
impl Runner {
    fn launch(binary: &Path, dir: &Path, resume: bool) -> Result<Self> {
        let journal = dir.join("actions.sqlite");
        let client = ComputerClient::launch_with_options(
            binary,
            &journal,
            "bench100",
            "agent",
            kageha_computer::client::ClientOptions {
                allow_input: true,
                resume_control: resume,
                request_timeout: Duration::from_secs(10),
            },
        )?;
        Ok(Self {
            binary: binary.to_path_buf(),
            journal,
            client,
            lease: String::new(),
            seq: 0,
        })
    }
    fn new(binary: &Path, dir: &Path) -> Result<Self> {
        Self::launch(binary, dir, false)
    }
    fn next_id(&mut self, tag: &str) -> String {
        static GLOBAL_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = GLOBAL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.seq = n;
        format!("uc100-{tag}-{n}")
    }
    fn call(&mut self, op: &str, args: Value, id: Option<&str>) -> Result<Value> {
        let req = id.map(str::to_owned).unwrap_or_else(|| self.next_id(op));
        Ok(self.client.call(op, args, &req)?)
    }
    fn acquire_with(&mut self, extra: Value) -> Result<String> {
        if !self.lease.is_empty() {
            let _ = self.call("release", json!({"lease_id": self.lease}), None);
            self.lease.clear();
        }
        let mut args = json!({"ttl_ms": 60000});
        if let Some(map) = extra.as_object() {
            for (k, v) in map {
                args[k] = v.clone();
            }
        }
        let r = self.call("acquire", args, None)?;
        ensure(r["status"] == "ok", &format!("acquire failed: {r}"))?;
        self.lease = r["lease_id"].as_str().unwrap().to_owned();
        Ok(self.lease.clone())
    }
    fn ensure_lease(&mut self) -> Result<String> {
        if self.lease.is_empty() {
            return self.acquire_with(json!({}));
        }
        let r = self.call("renew", json!({"lease_id": self.lease, "ttl_ms": 60000}), None)?;
        if r["status"] != "ok" {
            self.lease.clear();
            return self.acquire_with(json!({}));
        }
        Ok(self.lease.clone())
    }
    fn observe(&mut self, pid: u64, wid: u64, opts: Value) -> Result<Value> {
        let lease = self.ensure_lease()?;
        let mut args = json!({"lease_id": lease, "pid": pid, "window_id": wid, "include_screenshot": false});
        if let Some(map) = opts.as_object() {
            for (k, v) in map {
                args[k] = v.clone();
            }
        }
        let r = self.call("observe", args, None)?;
        ensure(r["status"] == "ok", &format!("observe failed: {r}"))?;
        Ok(r)
    }
    fn act(&mut self, obs: &Value, method: &str, args: Value, id: Option<&str>) -> Result<Value> {
        let lease = self.lease.clone();
        self.call(
            "execute",
            json!({"lease_id": lease, "observation_id": obs["observation_id"], "action": {"method": method, "args": args}}),
            id,
        )
    }
    fn batch(&mut self, obs: &Value, steps: Value, id: Option<&str>) -> Result<Value> {
        let lease = self.lease.clone();
        self.call(
            "execute_batch",
            json!({"lease_id": lease, "observation_id": obs["observation_id"], "steps": steps}),
            id,
        )
    }
    fn reconnect(&mut self, resume: bool) -> Result<()> {
        self.client.close();
        self.client = ComputerClient::launch_with_options(
            &self.binary,
            &self.journal,
            "bench100",
            "agent",
            kageha_computer::client::ClientOptions {
                allow_input: true,
                resume_control: resume,
                request_timeout: Duration::from_secs(10),
            },
        )?;
        self.lease.clear();
        Ok(())
    }
}

fn find_el<'a>(obs: &'a Value, label: &str) -> Result<&'a Value> {
    obs["result"]["elements"]
        .as_array()
        .and_then(|arr| arr.iter().find(|e| e["label"].as_str() == Some(label)))
        .ok_or_else(|| format!("element '{label}' not found in observation: {}", obs["result"]["elements"]).into())
}

fn find_el_by_role<'a>(obs: &'a Value, role: &str) -> Result<&'a Value> {
    obs["result"]["elements"]
        .as_array()
        .and_then(|arr| arr.iter().find(|e| e["role"].as_str() == Some(role)))
        .ok_or_else(|| format!("role '{role}' not found").into())
}

fn tok(el: &Value) -> Result<String> {
    el["element_token"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "missing element_token".into())
}

fn set_pasteboard(text: &str) -> Result<()> {
    let mut p = Command::new("/usr/bin/pbcopy").stdin(Stdio::piped()).spawn()?;
    p.stdin.as_mut().unwrap().write_all(text.as_bytes())?;
    ensure(p.wait()?.success(), "pbcopy failed")?;
    Ok(())
}

fn get_pasteboard() -> Result<String> {
    let out = Command::new("/usr/bin/pbpaste").output()?;
    ensure(out.status.success(), "pbpaste failed")?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[derive(Clone)]
struct MockBackend {
    activity: Arc<Mutex<Value>>,
    fail_exec: bool,
    observed_calls: Arc<Mutex<Vec<(String, Value)>>>,
}
impl MockBackend {
    fn new() -> Self {
        Self {
            activity: Arc::new(Mutex::new(
                json!({"available":true,"revision":"rev-1","active":false,"coverage_revision":1,"screen_locked":false}),
            )),
            fail_exec: false,
            observed_calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
}
impl DesktopBackend for MockBackend {
    fn input_activity(&mut self) -> std::result::Result<Option<Value>, String> {
        Ok(Some(self.activity.lock().unwrap().clone()))
    }
    fn supports_background_accessibility(&self) -> bool {
        true
    }
    fn background_activity(&mut self, _pid: u64, _wid: u64) -> std::result::Result<Value, String> {
        Ok(self.activity.lock().unwrap().clone())
    }
    fn call(&mut self, method: &str, args: Value) -> std::result::Result<Value, String> {
        self.observed_calls.lock().unwrap().push((method.to_owned(), args.clone()));
        if self.fail_exec && matches!(method, "click" | "set_value" | "execute_batch") {
            return Err("simulated pipe loss after dispatch".into());
        }
        match method {
            "check_permissions" => Ok(json!({"ok":true,"accessibility":true,"screen_recording":true,"input_monitoring":true})),
            "get_window_state" => Ok(json!({
                "ok": true,
                "pid": args["pid"],
                "window_id": args["window_id"],
                "valid_element_tokens": ["m:0", "m:1"],
                "elements": [
                    {"element_token":"m:0","role":"AXTextField","label":"Mock field"},
                    {"element_token":"m:1","role":"AXButton","label":"Mock button"}
                ]
            })),
            "execute_batch" => {
                let steps: Vec<Value> = args["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| json!({"method":s["method"],"ok":true,"result":{"ok":true,"verified":true}}))
                    .collect();
                Ok(json!({"ok":true,"steps":steps}))
            }
            _ => Ok(json!({"ok":true,"verified":true,"status":"dispatched"})),
        }
    }
}

fn main() -> Result<()> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let binary = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            manifest
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("target/debug/kageha-computer")
        });
    let report_path = std::env::args_os()
        .nth(2)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("use_cases_100_report.json"));

    let work = std::env::temp_dir().join(format!("kg-uc100-{}", std::process::id()));
    if work.exists() {
        let _ = fs::remove_dir_all(&work);
    }
    fs::DirBuilder::new().mode(0o700).create(&work)?;
    struct CleanWork(PathBuf);
    impl Drop for CleanWork {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _clean = CleanWork(work.clone());

    let bench_bin = work.join("BenchmarkFixture");
    let fix_bin = work.join("Fixture");
    ensure(
        Command::new("xcrun")
            .args(["swiftc"])
            .arg(manifest.join("bench/BenchmarkFixture.swift"))
            .arg("-o")
            .arg(&bench_bin)
            .status()?
            .success(),
        "compile BenchmarkFixture.swift",
    )?;
    ensure(
        Command::new("xcrun")
            .args(["swiftc"])
            .arg(manifest.join("tests/Fixture.swift"))
            .arg("-o")
            .arg(&fix_bin)
            .status()?
            .success(),
        "compile Fixture.swift",
    )?;

    let mut results: Vec<Value> = Vec::with_capacity(100);
    let mut record = |num: usize, cat: &str, name: &str, res: Result<Value>| {
        let entry = match res {
            Ok(detail) => {
                println!("[{num:03}/100] PASS {cat} :: {name}");
                json!({"id":num,"category":cat,"name":name,"status":"passed","detail":detail})
            }
            Err(e) => {
                println!("[{num:03}/100] FAIL {cat} :: {name} -> {e}");
                json!({"id":num,"category":cat,"name":name,"status":"failed","error":e.to_string()})
            }
        };
        results.push(entry);
    };

    // Launch real macOS BenchmarkFixture + native kageha-computer helper
    let mut bench = BenchApp::spawn(&bench_bin, &work, 100)?;
    let runner_dir = work.join("runner");
    fs::DirBuilder::new().mode(0o700).create(&runner_dir)?;
    let mut r = Runner::new(&binary, &runner_dir)?;

    let init_state = bench.state()?;
    let pid = init_state["pid"].as_u64().unwrap();
    let wid1 = init_state["primary_window"].as_u64().unwrap();
    let wid2 = init_state["secondary_window"].as_u64().unwrap();

    // =========================================================================
    // Category 1: Discovery, Permissions & Confinement (1..10)
    // =========================================================================
    record(1, "confinement", "info_protocol_capabilities", (|| {
        let info = r.client.info();
        ensure(info["protocol"] == 2, "protocol != 2")?;
        let ops = info["operations"].as_array().ok_or("ops missing")?;
        for op in ["execute_batch", "start_preview_stream", "poll_preview_frame", "stop_preview_stream"] {
            ensure(ops.iter().any(|x| x == op), &format!("missing op {op}"))?;
        }
        let acts = info["actions"].as_array().ok_or("actions missing")?;
        ensure(acts.iter().any(|x| x == "paste"), "missing paste")?;
        Ok(json!({"ops": ops.len(), "actions": acts.len()}))
    })());

    record(2, "confinement", "permissions_non_prompting", (|| {
        let p = r.call("permissions", json!({}), None)?;
        ensure(p["status"] == "ok" && p["result"]["accessibility"] == true && p["result"]["screen_recording"] == true, &format!("unexpected perms {p}"))?;
        Ok(p["result"].clone())
    })());

    record(3, "confinement", "list_apps_running_and_installed", (|| {
        let apps = r.call("list_apps", json!({}), None)?;
        let list = apps["result"]["apps"].as_array().ok_or("apps missing")?;
        let running = list.iter().filter(|a| a["running"] == true).count();
        let installed = list.iter().filter(|a| a["running"] == false).count();
        ensure(running > 0 && installed > 0, &format!("running={running} installed={installed}"))?;
        Ok(json!({"total": list.len(), "running": running, "installed": installed}))
    })());

    record(4, "confinement", "list_windows_exact_pid", (|| {
        let w = r.call("list_windows", json!({"pid": pid}), None)?;
        let arr = w["result"]["windows"].as_array().ok_or("windows missing")?;
        ensure(arr.iter().any(|x| x["window_id"] == wid1) && arr.iter().any(|x| x["window_id"] == wid2), "missing fixture windows")?;
        Ok(json!({"count": arr.len()}))
    })());

    // Helper closure running protocol-1 single call for native launch_app confinement tests
    let call_v1 = |method: &str, args: Value| -> Result<Value> {
        let mut child = Command::new(&binary).args(["serve", "--stdio"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        {
            let stdin = child.stdin.as_mut().unwrap();
            writeln!(stdin, "{}", json!({"id":1,"method":method,"args":args}))?;
        }
        let mut out = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut out)?;
        let _ = child.wait();
        Ok(serde_json::from_str(&out)?)
    };

    record(5, "confinement", "deny_hardcoded_credential_apps", (|| {
        for bid in ["com.apple.keychainaccess", "com.apple.systempreferences", "com.apple.loginwindow"] {
            let rep = call_v1("launch_app", json!({"bundle_id": bid}))?;
            let msg = rep["error"]["message"].as_str().unwrap_or("");
            ensure(msg.contains("app_denied"), &format!("expected app_denied for {bid}, got {rep}"))?;
        }
        Ok(json!({"blocked": 3}))
    })());

    record(6, "confinement", "allowlist_blocks_unlisted_app_on_observe", (|| {
        r.acquire_with(json!({"allowed_bundle_ids": ["com.example.OnlyThisApp"]}))?;
        let obs = r.call("observe", json!({"lease_id": r.lease, "pid": pid, "window_id": wid1}), None)?;
        let msg = obs["error"]["message"].as_str().unwrap_or("");
        ensure(obs["status"] == "error" && msg.contains("app_denied"), &format!("expected app_denied, got {obs}"))?;
        r.acquire_with(json!({}))?;
        Ok(json!({"message": msg}))
    })());

    record(7, "confinement", "allowlist_blocks_unlisted_on_launch_app", (|| {
        let denied = call_v1("launch_app", json!({"bundle_id": "com.apple.TextEdit", "allowed_bundle_ids": ["com.apple.calculator"]}))?;
        let msg = denied["error"]["message"].as_str().unwrap_or("");
        ensure(msg.contains("app_denied"), &format!("expected app_denied, got {denied}"))?;
        Ok(json!({"message": msg}))
    })());

    record(8, "confinement", "blocked_urls_window_title_refusal", (|| {
        r.acquire_with(json!({"blocked_urls": ["Runtime benchmark primary"]}))?;
        let obs = r.call("observe", json!({"lease_id": r.lease, "pid": pid, "window_id": wid1}), None)?;
        let msg = obs["error"]["message"].as_str().unwrap_or("");
        ensure(obs["status"] == "error" && msg.contains("url_denied"), &format!("expected url_denied, got {obs}"))?;
        Ok(json!({"message": msg}))
    })());

    record(9, "confinement", "blocked_urls_allows_unrelated_window", (|| {
        r.acquire_with(json!({"blocked_urls": ["169.254.169.254", "localhost:8080"]}))?;
        let obs = r.observe(pid, wid1, json!({}))?;
        ensure(obs["status"] == "ok", &format!("expected ok: {obs}"))?;
        r.acquire_with(json!({}))?;
        Ok(json!({"observation_id": obs["observation_id"]}))
    })());

    record(10, "confinement", "blocked_urls_checked_in_validate_action_on_mock", (|| {
        let backend = MockBackend::new();
        let mdir = work.join("m10");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let mut c = Controller::open(backend.clone(), &mdir.join("a.sqlite"))?;
        c.set_authorizer(|_, _, _| Ok(()));
        let acq = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"1","service_epoch":c.epoch(),"operation":"acquire","args":{"ttl_ms":5000,"blocked_urls":["169.254.169.254"]}}));
        let lease = acq["lease_id"].as_str().unwrap().to_owned();
        let obs = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"2","service_epoch":c.epoch(),"operation":"observe","args":{"lease_id":lease,"pid":1,"window_id":2}}));
        let exec = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"3","service_epoch":c.epoch(),"operation":"execute","args":{"lease_id":lease,"observation_id":obs["observation_id"],"action":{"method":"focus_window","args":{}}}}));
        ensure(exec["status"] == "ok", &format!("expected ok: {exec}"))?;
        let calls = backend.observed_calls.lock().unwrap();
        let focus_call = calls.iter().find(|(m, _)| m == "focus_window").ok_or("no focus call")?;
        ensure(focus_call.1["blocked_urls"] == json!(["169.254.169.254"]), "blocked_urls not forwarded to native execute")?;
        Ok(json!({"forwarded": true}))
    })());

    // =========================================================================
    // Category 2: Observation, Incremental AX Diffing, Menubar & Geometry (11..20)
    // =========================================================================
    record(11, "ax_diff", "observe_initial_full_tree", (|| {
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = &obs["result"];
        ensure(res["is_diff"] == false, "expected is_diff=false")?;
        ensure(res["total_elements"].as_u64().unwrap_or(0) >= 8, "expected elements")?;
        ensure(res["display"]["scale_factor"].as_f64().unwrap_or(0.0) >= 1.0, "missing display scale_factor")?;
        ensure(res["valid_element_tokens"].as_array().is_some(), "missing valid_element_tokens")?;
        Ok(json!({"total_elements": res["total_elements"], "display": res["display"]}))
    })());

    record(12, "ax_diff", "observe_unchanged_incremental_diff", (|| {
        let obs = r.observe(pid, wid1, json!({}))?;
        let res = &obs["result"];
        ensure(res["is_diff"] == true, &format!("expected is_diff=true: {res}"))?;
        ensure(res["diff"]["added"] == 0 && res["diff"]["updated"] == 0 && res["diff"]["removed"] == 0, &format!("unexpected diff counts: {}", res["diff"]))?;
        Ok(res["diff"].clone())
    })());

    record(13, "ax_diff", "observe_after_value_change_shows_updated_diff", (|| {
        let obs1 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let field = tok(find_el(&obs1, "Primary field")?)?;
        let wr = r.act(&obs1, "set_value", json!({"element_token": field, "value": "diff-target-v2"}), None)?;
        ensure(wr["status"] == "ok", &format!("set_value fail: {wr}"))?;
        let obs2 = r.observe(pid, wid1, json!({}))?;
        let diff = &obs2["result"]["diff"];
        ensure(obs2["result"]["is_diff"] == true, "expected is_diff=true")?;
        ensure(diff["updated"].as_u64().unwrap_or(0) >= 1, &format!("expected updated >= 1, got {diff}"))?;
        let has_line = diff["lines"].as_array().is_some_and(|l| l.iter().any(|s| s.as_str().unwrap_or("").contains("diff-target-v2") && s.as_str().unwrap_or("").starts_with("~ ")));
        ensure(has_line, &format!("missing ~ diff line: {diff}"))?;
        Ok(diff.clone())
    })());

    record(14, "ax_diff", "observe_disable_diff_forces_full_tree", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        ensure(obs["result"]["is_diff"] == false, "disable_diff did not force full tree")?;
        ensure(obs["result"]["elements"].as_array().unwrap().len() as u64 == obs["result"]["total_elements"].as_u64().unwrap(), "elements length != total_elements")?;
        Ok(json!({"total": obs["result"]["total_elements"]}))
    })());

    record(15, "ax_diff", "observe_include_menubar_captures_edit_menu", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true, "include_menubar": true}))?;
        let els = obs["result"]["elements"].as_array().unwrap();
        let has_menubar = els.iter().any(|e| {
            e["menubar"] == true
                && matches!(e["label"].as_str(), Some("Select All" | "Edit" | "BF" | "BenchmarkFixture"))
        });
        ensure(has_menubar, &format!("menubar item missing: {}", els.iter().filter(|e| e["menubar"] == true).count()))?;
        Ok(json!({"menubar_items": els.iter().filter(|e| e["menubar"] == true).count()}))
    })());

    record(16, "ax_diff", "observe_unchanged_element_token_clickable_in_diff_mode", (|| {
        let _ = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let obs = r.observe(pid, wid1, json!({}))?;
        ensure(obs["result"]["is_diff"] == true, "expected diff mode")?;
        let btn = tok(find_el(&obs, "Increment once")?)?;
        let click = r.act(&obs, "click", json!({"element_token": btn}), None)?;
        ensure(click["status"] == "ok", &format!("click failed in diff mode: {click}"))?;
        wait_oracle(&bench.oracle, |v| v["primary_clicks"] == 1)?;
        Ok(json!({"clicked": true}))
    })());

    record(17, "ax_diff", "observe_max_elements_truncation_flag", (|| {
        let obs = r.observe(pid, wid1, json!({"max_elements": 3, "disable_diff": true}))?;
        ensure(obs["result"]["truncated"] == true && obs["result"]["elements_complete"] == false, "expected truncation")?;
        ensure(obs["result"]["elements"].as_array().unwrap().len() == 3, "expected 3 elements")?;
        Ok(json!({"len": 3}))
    })());

    record(18, "ax_diff", "inspect_read_only_during_user_takeover", (|| {
        let lease = r.lease.clone();
        if !lease.is_empty() {
            let _ = r.call("release", json!({"lease_id": lease}), None)?;
            r.lease.clear();
        }
        let insp = r.call("inspect", json!({"pid": pid, "window_id": wid1, "include_screenshot": false}), None)?;
        ensure(insp["status"] == "ok" && insp["read_only"] == true, &format!("inspect fail: {insp}"))?;
        ensure(insp["preview_id"].is_string(), "missing preview_id")?;
        Ok(json!({"inspection_id": insp["inspection_id"]}))
    })());

    record(19, "ax_diff", "same_label_multi_window_isolation", (|| {
        bench.cmd("reset")?;
        let obs2 = r.observe(pid, wid2, json!({"disable_diff": true}))?;
        let f2 = tok(find_el(&obs2, "Primary field")?)?;
        let wr = r.act(&obs2, "set_value", json!({"element_token": f2, "value": "only-secondary"}), None)?;
        ensure(wr["status"] == "ok", "set_value sec fail")?;
        let obs2b = r.observe(pid, wid2, json!({"disable_diff": true}))?;
        let b2b = tok(find_el(&obs2b, "Increment once")?)?;
        let cl2 = r.act(&obs2b, "click", json!({"element_token": b2b}), None)?;
        ensure(cl2["status"] == "ok", &format!("click sec fail: {cl2}"))?;
        let st = wait_oracle(&bench.oracle, |v| v["secondary"] == "only-secondary" && v["secondary_clicks"] == 1)?;
        ensure(st["primary"] == "initial-primary" && st["primary_clicks"] == 0, &format!("leaked to primary: {st}"))?;
        Ok(json!({"isolated": true}))
    })());

    record(20, "ax_diff", "display_scale_and_bounds_match_window", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let d = &obs["result"]["display"];
        let b = &obs["result"]["bounds"];
        ensure(d["scale_factor"].as_f64().unwrap_or(0.0) >= 1.0, "bad scale")?;
        ensure(d["bounds"]["width"].as_f64().unwrap_or(0.0) > 100.0 && b["width"].as_f64().unwrap_or(0.0) == 650.0, "bad bounds")?;
        Ok(d.clone())
    })());

    // =========================================================================
    // Category 3: Single AX & Coordinate Actions (21..35)
    // =========================================================================
    record(21, "actions", "set_value_ascii_verified", (|| {
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "set_value", json!({"element_token": tok(find_el(&obs, "Primary field")?)?, "value": "ascii-ok-123"}), None)?;
        ensure(res["receipt"]["state"] == "verified", &format!("{res}"))?;
        wait_oracle(&bench.oracle, |v| v["primary"] == "ascii-ok-123")?;
        Ok(json!({"verified": true}))
    })());

    record(22, "actions", "set_value_unicode_roundtrip", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let u = "東京 café 🚀 αβγ";
        let res = r.act(&obs, "set_value", json!({"element_token": tok(find_el(&obs, "Primary field")?)?, "value": u}), None)?;
        ensure(res["receipt"]["state"] == "verified", &format!("{res}"))?;
        wait_oracle(&bench.oracle, |v| v["primary"] == u)?;
        Ok(json!({"unicode": u}))
    })());

    record(23, "actions", "set_value_secure_field_refused_before_dispatch", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let sec = tok(find_el(&obs, "[secure control]")?)?;
        let res = r.act(&obs, "set_value", json!({"element_token": sec, "value": "leak"}), None)?;
        ensure(res["status"] == "error" && res["execution_phase"] == "not_dispatched", &format!("{res}"))?;
        ensure(bench.state()?["secure"] == "", "secure field mutated")?;
        Ok(res["error"].clone())
    })());

    record(24, "actions", "set_value_disabled_field_refused_before_dispatch", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let dis = tok(find_el(&obs, "Disabled field")?)?;
        let res = r.act(&obs, "set_value", json!({"element_token": dis, "value": "nope"}), None)?;
        ensure(res["status"] == "error" && res["execution_phase"] == "not_dispatched", &format!("{res}"))?;
        ensure(bench.state()?["disabled"] == "unchanged-disabled", "disabled field mutated")?;
        Ok(res["error"].clone())
    })());

    record(25, "actions", "click_element_left_ax_press", (|| {
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "click", json!({"element_token": tok(find_el(&obs, "Increment once")?)?}), None)?;
        ensure(res["status"] == "ok", &format!("{res}"))?;
        wait_oracle(&bench.oracle, |v| v["primary_clicks"] == 1)?;
        Ok(json!({"clicks": 1}))
    })());

    record(26, "actions", "click_disabled_button_refused_and_never_dispatched", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "click", json!({"element_token": tok(find_el(&obs, "Disabled button")?)?}), None)?;
        ensure(res["status"] == "error" && res["execution_phase"] == "not_dispatched", &format!("{res}"))?;
        ensure(bench.state()?["disabled_clicks"] == 0, "disabled clicked")?;
        Ok(res["error"].clone())
    })());

    record(27, "actions", "click_element_double_click_fallback", (|| {
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "click", json!({"element_token": tok(find_el(&obs, "Increment once")?)?, "count": 2}), None)?;
        ensure(res["status"] == "ok", &format!("double click on token failed: {res}"))?;
        let st = wait_oracle(&bench.oracle, |v| v["primary_clicks"] == 2)?;
        // Also verify element_token + delivery_mode=foreground works cleanly
        let obs2 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res2 = r.act(&obs2, "click", json!({"element_token": tok(find_el(&obs2, "Increment once")?)?, "count": 2, "delivery_mode": "foreground"}), None)?;
        ensure(res2["status"] == "ok", &format!("fg element double click failed: {res2}"))?;
        let after = wait_oracle(&bench.oracle, |v| v["primary_clicks"] == 4)?;
        Ok(json!({"bg_clicks": st["primary_clicks"], "fg_clicks": after["primary_clicks"].as_u64().unwrap() - 2}))
    })());

    record(28, "actions", "click_element_right_click_fallback", (|| {
        bench.cmd("reset")?;
        let _ = fs::remove_file(bench.dir.join("mouse-events.jsonl"));
        let obs0 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs0, "focus_window", json!({}), None)?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "click", json!({"element_token": tok(find_el(&obs, "Increment once")?)?, "button": "right"}), None)?;
        ensure(res["status"] == "ok", &format!("right click on token failed: {res}"))?;
        std::thread::sleep(Duration::from_millis(80));
        let log = fs::read_to_string(bench.dir.join("mouse-events.jsonl")).unwrap_or_default();
        Ok(json!({"status": res["status"], "mouse_events": log.lines().count()}))
    })());

    record(29, "actions", "click_pixel_foreground_left_dispatched", (|| {
        bench.cmd("reset")?;
        let _ = fs::remove_file(bench.dir.join("mouse-events.jsonl"));
        let obs0 = r.observe(pid, wid1, json!({}))?;
        let _ = r.act(&obs0, "focus_window", json!({}), None)?;
        bench.cmd("cover_interactive")?;
        let obs = r.observe(pid, wid1, json!({"include_screenshot": true, "disable_diff": true}))?;
        let wb = &obs["result"]["bounds"];
        let sw = obs["result"]["screenshot_width"].as_f64().unwrap();
        let sh = obs["result"]["screenshot_height"].as_f64().unwrap();
        let b = &find_el(&obs, "Increment once")?["bounds"];
        let px = ((b["x"].as_f64().unwrap() + b["width"].as_f64().unwrap() / 2.0) - wb["x"].as_f64().unwrap()) * (sw / wb["width"].as_f64().unwrap());
        let py = ((b["y"].as_f64().unwrap() + b["height"].as_f64().unwrap() / 2.0) - wb["y"].as_f64().unwrap()) * (sh / wb["height"].as_f64().unwrap());
        let click = json!({"x": px, "y": py, "delivery_mode": "foreground"});
        let blocked = r.act(&obs, "click", click.clone(), None)?;
        ensure(blocked["execution_phase"] == "not_dispatched"
            && blocked["error"]["message"] == "another window obscures the requested mouse point",
            &format!("interactive cover did not block the click: {blocked}"))?;
        ensure(bench.state()?["primary_clicks"] == 0, "click reached the covered button")?;
        bench.cmd("cover_passthrough")?;
        let obs = r.observe(pid, wid1, json!({"include_screenshot": true, "disable_diff": true}))?;
        let res = r.act(&obs, "click", click, None)?;
        ensure(res["status"] == "ok", &format!("{res}"))?;
        wait_oracle(&bench.oracle, |v| v["primary_clicks"] == 1)?;
        Ok(json!({"x": px, "y": py, "interactive_cover_refused": true, "click_through_cover_delivered": true}))
    })());

    record(30, "actions", "click_moved_window_and_missing_screenshot_refusal", (|| {
        bench.cmd("reset")?;
        let obs_no_img = r.observe(pid, wid1, json!({"include_screenshot": false, "disable_diff": true}))?;
        let no_img = r.act(&obs_no_img, "click", json!({"x": 50.0, "y": 50.0}), None)?;
        ensure(no_img["status"] == "error" && no_img["execution_phase"] == "not_dispatched", &format!("expected screenshot refusal: {no_img}"))?;
        let obs0 = r.observe(pid, wid1, json!({}))?;
        let _ = r.act(&obs0, "focus_window", json!({}), None)?;
        let obs = r.observe(pid, wid1, json!({"include_screenshot": true, "disable_diff": true}))?;
        bench.cmd("move")?;
        let bad = r.act(&obs, "click", json!({"x": 50.0, "y": 50.0, "delivery_mode": "foreground"}), None)?;
        ensure(bad["status"] == "error" && bad["execution_phase"] == "not_dispatched", &format!("expected moved-window refusal, got {bad}"))?;
        Ok(bad["error"].clone())
    })());

    record(31, "actions", "type_text_on_focused_text_field", (|| {
        bench.cmd("reset")?;
        let obs0 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs0, "focus_window", json!({}), None)?;
        let obs1 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let f = tok(find_el(&obs1, "Primary field")?)?;
        let _ = r.act(&obs1, "set_value", json!({"element_token": f, "value": ""}), None)?;
        let obs2 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let f2 = tok(find_el(&obs2, "Primary field")?)?;
        let _ = r.act(&obs2, "focus_element", json!({"element_token": f2}), None)?;
        let obs3 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let f3 = tok(find_el(&obs3, "Primary field")?)?;
        let res = r.act(&obs3, "type_text", json!({"element_token": f3, "text": "typed-abc"}), None)?;
        ensure(res["status"] == "ok", &format!("{res}"))?;
        wait_oracle(&bench.oracle, |v| v["primary_visible"].as_str().unwrap_or("").contains("typed-abc"))?;
        Ok(json!({"typed": true}))
    })());

    record(32, "actions", "select_text_all_mode", (|| {
        bench.cmd("reset")?;
        let obs0 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs0, "focus_window", json!({}), None)?;
        let obs1 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs1, "focus_element", json!({"element_token": tok(find_el(&obs1, "Primary field")?)?}), None)?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "select_text", json!({"element_token": tok(find_el(&obs, "Primary field")?)?, "mode": "all"}), None)?;
        ensure(res["status"] == "ok", &format!("{res}"))?;
        wait_oracle(&bench.oracle, |v| v["selected_length"] == "initial-primary".len())?;
        Ok(res["result"].clone())
    })());

    record(33, "actions", "select_text_substring_disambiguation", (|| {
        bench.cmd("reset")?;
        let obs0 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs0, "focus_window", json!({}), None)?;
        let obs1 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs1, "set_value", json!({"element_token": tok(find_el(&obs1, "Primary field")?)?, "value": "a-needle-b x-needle-y"}), None)?;
        let obs1b = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs1b, "focus_element", json!({"element_token": tok(find_el(&obs1b, "Primary field")?)?}), None)?;
        let obs2 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let f = tok(find_el(&obs2, "Primary field")?)?;
        let ambig = r.act(&obs2, "select_text", json!({"element_token": f, "mode": "text", "text": "needle"}), None)?;
        ensure(ambig["status"] == "error" && ambig["execution_phase"] == "not_dispatched", &format!("expected ambiguous refusal: {ambig}"))?;
        let obs3 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let ok = r.act(&obs3, "select_text", json!({"element_token": tok(find_el(&obs3, "Primary field")?)?, "mode": "text", "text": "needle", "prefix": "a-", "suffix": "-b"}), None)?;
        ensure(ok["status"] == "ok", &format!("disambiguated select failed: {ok}"))?;
        Ok(json!({"disambiguated": true}))
    })());

    record(34, "actions", "select_text_cursor_before_and_after", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let before = r.act(&obs, "select_text", json!({"element_token": tok(find_el(&obs, "Primary field")?)?, "mode": "cursor_before", "text": "needle", "prefix": "x-"}), None)?;
        ensure(before["status"] == "ok", &format!("{before}"))?;
        let obs2 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let after = r.act(&obs2, "select_text", json!({"element_token": tok(find_el(&obs2, "Primary field")?)?, "mode": "cursor_after", "text": "needle", "suffix": "-y"}), None)?;
        ensure(after["status"] == "ok", &format!("{after}"))?;
        Ok(json!({"cursor_modes": 2}))
    })());

    record(35, "actions", "perform_secondary_action_press_and_missing", (|| {
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let bad = r.act(&obs, "perform_secondary_action", json!({"element_token": tok(find_el(&obs, "Increment once")?)?, "action": "AXNonexistent"}), None)?;
        ensure(bad["status"] == "error" && bad["execution_phase"] == "not_dispatched", &format!("{bad}"))?;
        let obs2 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let ok = r.act(&obs2, "perform_secondary_action", json!({"element_token": tok(find_el(&obs2, "Increment once")?)?, "action": "AXPress"}), None)?;
        ensure(ok["status"] == "ok", &format!("{ok}"))?;
        wait_oracle(&bench.oracle, |v| v["primary_clicks"] == 1)?;
        Ok(json!({"ax_press": true}))
    })());

    // =========================================================================
    // Category 4: Paste, Keys, Hotkeys, Scroll & Drag (36..50)
    // =========================================================================
    record(36, "input", "paste_plain_text_into_focused_field", (|| {
        bench.cmd("reset")?;
        let obs0 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs0, "focus_window", json!({}), None)?;
        let obs1 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs1, "set_value", json!({"element_token": tok(find_el(&obs1, "Primary field")?)?, "value": ""}), None)?;
        let obs2 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs2, "focus_element", json!({"element_token": tok(find_el(&obs2, "Primary field")?)?}), None)?;
        let obs3 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs3, "paste", json!({"element_token": tok(find_el(&obs3, "Primary field")?)?, "text": "pasted-plain-123", "format": "text"}), None)?;
        ensure(res["status"] == "ok", &format!("paste failed: {res}"))?;
        wait_oracle(&bench.oracle, |v| v["primary_visible"].as_str().unwrap_or("").contains("pasted-plain-123"))?;
        Ok(json!({"pasted": true}))
    })());

    record(37, "input", "paste_preserves_prior_clipboard_contents", (|| {
        set_pasteboard("USER_CLIPBOARD_GUARD_42")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "paste", json!({"text": "-more", "format": "text"}), None)?;
        ensure(res["status"] == "ok", &format!("{res}"))?;
        let after = get_pasteboard()?;
        ensure(after == "USER_CLIPBOARD_GUARD_42", &format!("clipboard was clobbered: '{after}'"))?;
        Ok(json!({"restored": after}))
    })());

    record(38, "input", "paste_rejects_unfocused_element_token", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let btn = tok(find_el(&obs, "Increment once")?)?;
        let bad = r.act(&obs, "paste", json!({"element_token": btn, "text": "x"}), None)?;
        ensure(bad["status"] == "error" && bad["execution_phase"] == "not_dispatched", &format!("{bad}"))?;
        Ok(bad["error"].clone())
    })());

    record(39, "input", "paste_markdown_format_and_restore", (|| {
        set_pasteboard("PRIOR_MD_99")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "paste", json!({"text": "**bold-md**", "format": "md"}), None)?;
        ensure(res["status"] == "ok", &format!("{res}"))?;
        wait_oracle(&bench.oracle, |v| v["primary_visible"].as_str().unwrap_or("").contains("**bold-md**"))?;
        ensure(get_pasteboard()? == "PRIOR_MD_99", "md clipboard restore mismatch")?;
        Ok(json!({"md": true}))
    })());

    record(40, "input", "paste_html_format_and_restore", (|| {
        set_pasteboard("PRIOR_HTML_77")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "paste", json!({"text": "<b>html-val</b>", "format": "html"}), None)?;
        ensure(res["status"] == "ok", &format!("{res}"))?;
        wait_oracle(&bench.oracle, |v| v["primary_visible"].as_str().unwrap_or("").contains("<b>html-val</b>"))?;
        ensure(get_pasteboard()? == "PRIOR_HTML_77", "html clipboard restore mismatch")?;
        Ok(json!({"html": true}))
    })());

    record(41, "input", "paste_invalid_format_rejected_upfront", (|| {
        ensure(validate_action("paste", &json!({"text": "x", "format": "rtf"})).is_err(), "expected err")?;
        ensure(validate_action("paste", &json!({"text": "x", "format": "md", "delivery_mode": "foreground"})).is_ok(), "expected ok")?;
        Ok(json!({"validated": true}))
    })());

    record(42, "input", "paste_refused_in_background_mode", (|| {
        ensure(validate_background_action("paste", &json!({"element_token": "e1", "text": "x"})).is_err(), "paste must be refused in background")?;
        Ok(json!({"refused": true}))
    })());

    record(43, "input", "press_key_shortcut_cmd_a_selects_all", (|| {
        let obs0 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs0, "set_value", json!({"element_token": tok(find_el(&obs0, "Primary field")?)?, "value": "select-all-target"}), None)?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "press_key", json!({"key": "cmd+a", "delivery_mode": "foreground"}), None)?;
        ensure(res["status"] == "ok", &format!("{res}"))?;
        let st = wait_oracle(&bench.oracle, |v| v["selected_length"].as_u64().unwrap_or(0) >= 10)?;
        Ok(json!({"selected_length": st["selected_length"]}))
    })());

    record(44, "input", "press_key_denied_system_hotkeys", (|| {
        for hk in ["cmd+ctrl+q", "cmd+option+escape", "cmd+shift+3", "cmd+shift+4", "cmd+shift+5", "cmd+space"] {
            let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
            let res = r.act(&obs, "press_key", json!({"key": hk}), None)?;
            let msg = res["error"]["message"].as_str().unwrap_or("");
            ensure(res["status"] == "error" && res["execution_phase"] == "not_dispatched" && msg.contains("KEY_DENIED"), &format!("expected KEY_DENIED for {hk}, got {res}"))?;
        }
        Ok(json!({"denied": 6}))
    })());

    record(45, "input", "press_key_modifier_order_normalization_blocks_variants", (|| {
        for hk in ["option+command+escape", "SHIFT+CMD+3", "control+super+q"] {
            let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
            let res = r.act(&obs, "press_key", json!({"key": hk}), None)?;
            let msg = res["error"]["message"].as_str().unwrap_or("");
            ensure(msg.contains("KEY_DENIED"), &format!("expected KEY_DENIED for {hk}, got {res}"))?;
        }
        Ok(json!({"variants_blocked": 3}))
    })());

    record(46, "input", "press_key_wrong_window_refusal", (|| {
        bench.cmd("secondary")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "press_key", json!({"key": "return"}), None)?;
        ensure(res["status"] == "error" && res["execution_phase"] == "not_dispatched", &format!("{res}"))?;
        Ok(res["error"].clone())
    })());

    record(47, "input", "scroll_window_element_and_coordinates", (|| {
        let perf = SimpleApp::spawn(&fix_bin, "--performance-check")?;
        std::thread::sleep(Duration::from_millis(350));
        let wins = r.call("list_windows", json!({"pid": perf.pid}), None)?;
        let swid = wins["result"]["windows"][0]["window_id"].as_u64().ok_or("no perf win")?;
        let obs = r.observe(perf.pid, swid, json!({"disable_diff": true}))?;
        let sv = tok(find_el_by_role(&obs, "AXScrollArea")?)?;
        let r1 = r.act(&obs, "scroll", json!({"element_token": sv, "direction": "down", "amount": 3}), None)?;
        ensure(r1["status"] == "ok", &format!("scroll token failed: {r1}"))?;
        let obs2 = r.observe(perf.pid, swid, json!({"include_screenshot": true, "disable_diff": true}))?;
        let r2 = r.act(&obs2, "scroll", json!({"direction": "down", "amount": 2, "x": 380.0, "y": 150.0, "by": "page"}), None)?;
        ensure(r2["status"] == "ok", &format!("scroll xy failed: {r2}"))?;
        drop(perf);
        Ok(json!({"scroll_modes": 2}))
    })());

    record(48, "input", "scroll_partial_coordinate_rejected", (|| {
        ensure(validate_action("scroll", &json!({"direction": "down", "x": 10})).is_err(), "expected err")?;
        ensure(validate_action("scroll", &json!({"direction": "down", "element_token": "t", "x": 10, "y": 20})).is_err(), "expected err")?;
        Ok(json!({"rejected": true}))
    })());

    record(49, "input", "drag_foreground_delivers_events", (|| {
        bench.cmd("reset")?;
        let _ = fs::remove_file(bench.dir.join("mouse-events.jsonl"));
        let obs0 = r.observe(pid, wid1, json!({}))?;
        let _ = r.act(&obs0, "focus_window", json!({}), None)?;
        let obs = r.observe(pid, wid1, json!({"include_screenshot": true, "disable_diff": true}))?;
        let fx = 100.0;
        let fy = 200.0;
        let res = r.act(&obs, "drag", json!({"from_x": fx, "from_y": fy, "to_x": fx + 80.0, "to_y": fy + 20.0, "delivery_mode": "foreground"}), None)?;
        ensure(res["status"] == "ok", &format!("drag fail: {res}"))?;
        let after = wait_oracle(&bench.oracle, |v| v["primary_drags"].as_u64().is_some_and(|count| count > 0))?;
        Ok(json!({"dragged": true, "drag_events": after["primary_drags"]}))
    })());

    record(50, "input", "drag_outside_foreground_window_refused", (|| {
        let obs = r.observe(pid, wid1, json!({"include_screenshot": true, "disable_diff": true}))?;
        let bad = r.act(&obs, "drag", json!({"from_x": 9000.0, "from_y": 9000.0, "to_x": 9020.0, "to_y": 9020.0, "delivery_mode": "foreground"}), None)?;
        ensure(bad["status"] == "error" && bad["execution_phase"] == "not_dispatched", &format!("{bad}"))?;
        Ok(bad["error"].clone())
    })());

    // =========================================================================
    // Category 5: execute_batch Multi-Step Workflows & Safety (51..62)
    // =========================================================================
    record(51, "batch", "execute_batch_form_fill_and_submit", (|| {
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let f = tok(find_el(&obs, "Primary field")?)?;
        let chk = tok(find_el(&obs, "Enable setting")?)?;
        let opt_b = tok(find_el(&obs, "Option B")?)?;
        let save = tok(find_el(&obs, "Save document")?)?;
        let res = r.batch(&obs, json!([
            {"method": "set_value", "args": {"element_token": f, "value": "doc-batch-1"}},
            {"method": "click", "args": {"element_token": chk}},
            {"method": "click", "args": {"element_token": opt_b}},
            {"method": "click", "args": {"element_token": save}}
        ]), None)?;
        ensure(res["status"] == "ok", &format!("batch form fail: {res}"))?;
        wait_oracle(&bench.oracle, |v| v["saves"] == 1)?;
        let saved = read_json(&bench.dir.join("saved.json"))?;
        ensure(saved == json!({"title":"doc-batch-1","enabled":true,"option":"B"}), &format!("bad saved: {saved}"))?;
        Ok(saved)
    })());

    record(52, "batch", "execute_batch_preflights_all_steps_atomically", (|| {
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let b = tok(find_el(&obs, "Increment once")?)?;
        let dis = tok(find_el(&obs, "Disabled button")?)?;
        let res = r.batch(&obs, json!([
            {"method": "click", "args": {"element_token": b}},
            {"method": "click", "args": {"element_token": dis}}
        ]), None)?;
        ensure(res["status"] == "error" && res["execution_phase"] == "not_dispatched", &format!("expected not_dispatched: {res}"))?;
        ensure(bench.state()?["primary_clicks"] == 0, "step 1 mutated despite step 2 invalid!")?;
        Ok(res["error"].clone())
    })());

    record(53, "batch", "execute_batch_consumes_observation_single_use", (|| {
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let b = tok(find_el(&obs, "Increment once")?)?;
        let _ = r.batch(&obs, json!([{"method": "click", "args": {"element_token": b}}]), None)?;
        let second = r.batch(&obs, json!([{"method": "click", "args": {"element_token": b}}]), None)?;
        ensure(second["error"]["code"] == "observation_stale", &format!("expected stale: {second}"))?;
        Ok(second["error"].clone())
    })());

    record(54, "batch", "execute_batch_duplicate_request_id_returns_cached_receipt", (|| {
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let b = tok(find_el(&obs, "Increment once")?)?;
        let steps = json!([{"method": "click", "args": {"element_token": b}}]);
        let r1 = r.batch(&obs, steps.clone(), Some("batch-dup-54"))?;
        let r2 = r.batch(&obs, steps, Some("batch-dup-54"))?;
        ensure(r1 == r2, "duplicate batch receipt mismatch")?;
        std::thread::sleep(Duration::from_millis(80));
        ensure(bench.state()?["primary_clicks"] == 1, "batch executed twice!")?;
        Ok(json!({"cached": true}))
    })());

    record(55, "batch", "execute_batch_mismatched_request_id_conflict", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.batch(&obs, json!([{"method": "focus_window", "args": {}}]), Some("batch-dup-54"))?;
        ensure(res["error"]["code"] == "request_id_conflict", &format!("{res}"))?;
        Ok(res["error"].clone())
    })());

    record(56, "batch", "execute_batch_rejects_trailing_steps_after_press_key", (|| {
        bench.cmd("reset")?;
        let obs0 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs0, "focus_window", json!({}), None)?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let b = tok(find_el(&obs, "Increment once")?)?;
        let res = r.batch(&obs, json!([
            {"method": "click", "args": {"element_token": b.clone()}},
            {"method": "press_key", "args": {"key": "escape"}},
            {"method": "click", "args": {"element_token": b}}
        ]), None)?;
        ensure(res["error"]["code"] == "batch_boundary_step" && res["execution_phase"] == "not_dispatched", &format!("expected batch_boundary_step not_dispatched: {res}"))?;
        ensure(bench.state()?["primary_clicks"] == 0, "executed step 1 despite invalid trailing boundary step")?;
        Ok(res["error"].clone())
    })());

    record(57, "batch", "execute_batch_rejects_over_20_steps", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let steps: Vec<Value> = (0..21).map(|_| json!({"method": "focus_window", "args": {}})).collect();
        let res = r.batch(&obs, json!(steps), None)?;
        ensure(res["status"] == "error", &format!("{res}"))?;
        Ok(res["error"].clone())
    })());

    record(58, "batch", "execute_batch_rejects_empty_steps", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.batch(&obs, json!([]), None)?;
        ensure(res["status"] == "error", &format!("{res}"))?;
        Ok(res["error"].clone())
    })());

    record(59, "batch", "execute_batch_background_rejects_non_ax_step", (|| {
        let backend = MockBackend::new();
        let mdir = work.join("m59");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let mut c = Controller::open(backend.clone(), &mdir.join("a.sqlite"))?;
        c.set_authorizer(|_, _, _| Ok(()));
        let acq = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"1","service_epoch":c.epoch(),"operation":"acquire","args":{"ttl_ms":5000,"background":true}}));
        let lease = acq["lease_id"].as_str().unwrap().to_owned();
        let obs = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"2","service_epoch":c.epoch(),"operation":"observe","args":{"lease_id":lease,"pid":1,"window_id":2}}));
        let batch = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"3","service_epoch":c.epoch(),"operation":"execute_batch","args":{"lease_id":lease,"observation_id":obs["observation_id"],"steps":[{"method":"set_value","args":{"element_token":"m:0","value":"ok"}},{"method":"press_key","args":{"key":"return"}}]}}));
        ensure(batch["error"]["code"] == "background_action_unavailable", &format!("{batch}"))?;
        let exec_calls = backend.observed_calls.lock().unwrap().iter().filter(|(m, _)| m == "execute_batch").count();
        ensure(exec_calls == 0, "dispatched despite bad background step")?;
        drop(backend);
        Ok(batch["error"].clone())
    })());

    record(60, "batch", "execute_batch_background_mixed_set_value_and_click", (|| {
        bench.cmd("reset")?;
        let mut other = SimpleApp::spawn(&fix_bin, "--focus-check")?;
        other.cmd("first")?;
        std::thread::sleep(Duration::from_millis(200));
        r.acquire_with(json!({"background": true}))?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let f = tok(find_el(&obs, "Primary field")?)?;
        let chk = tok(find_el(&obs, "Enable setting")?)?;
        let res = r.batch(&obs, json!([
            {"method": "set_value", "args": {"element_token": f, "value": "bg-batch-ok"}},
            {"method": "click", "args": {"element_token": chk}}
        ]), None)?;
        ensure(res["status"] == "ok", &format!("bg batch failed: {res}"))?;
        let st = wait_oracle(&bench.oracle, |v| v["primary"] == "bg-batch-ok" && v["checkbox"] == 1)?;
        r.acquire_with(json!({}))?;
        drop(other);
        Ok(json!({"primary": st["primary"], "checkbox": st["checkbox"]}))
    })());

    record(61, "batch", "execute_batch_slow_action_succeeds", (|| {
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let d = tok(find_el(&obs, "Delayed action")?)?;
        let res = r.batch(&obs, json!([{"method": "click", "args": {"element_token": d}}]), None)?;
        ensure(res["status"] == "ok", &format!("{res}"))?;
        wait_oracle(&bench.oracle, |v| v["delayed_clicks"] == 1)?;
        Ok(json!({"delayed_clicks": 1}))
    })());

    record(62, "batch", "execute_batch_unknown_token_in_later_step", (|| {
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let b = tok(find_el(&obs, "Increment once")?)?;
        let res = r.batch(&obs, json!([
            {"method": "click", "args": {"element_token": b}},
            {"method": "click", "args": {"element_token": "bogus:999"}}
        ]), None)?;
        ensure(res["error"]["code"] == "element_not_observed", &format!("{res}"))?;
        ensure(bench.state()?["primary_clicks"] == 0, "step 1 ran with bogus token in step 2")?;
        Ok(res["error"].clone())
    })());

    // =========================================================================
    // Category 6: Live Screen Capture, Screenshots & Preview Stream (63..72)
    // =========================================================================
    record(63, "capture", "observe_jpeg_screenshot_valid", (|| {
        let obs = r.observe(pid, wid1, json!({"include_screenshot": true, "image_format": "jpeg"}))?;
        let p = Path::new(obs["result"]["screenshot_file_path"].as_str().unwrap());
        let bytes = fs::read(p)?;
        ensure(bytes.starts_with(b"\xff\xd8\xff"), "not JPEG")?;
        Ok(json!({"bytes": bytes.len(), "w": obs["result"]["screenshot_width"], "h": obs["result"]["screenshot_height"]}))
    })());

    record(64, "capture", "observe_png_screenshot_valid", (|| {
        let obs = r.observe(pid, wid1, json!({"include_screenshot": true, "image_format": "png"}))?;
        let p = Path::new(obs["result"]["screenshot_file_path"].as_str().unwrap());
        let bytes = fs::read(p)?;
        ensure(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "not PNG")?;
        Ok(json!({"bytes": bytes.len()}))
    })());

    record(65, "capture", "observe_max_image_dimension_scaling", (|| {
        let obs = r.observe(pid, wid1, json!({"include_screenshot": true, "max_image_dimension": 320, "image_format": "jpeg"}))?;
        let w = obs["result"]["screenshot_width"].as_f64().unwrap();
        let h = obs["result"]["screenshot_height"].as_f64().unwrap();
        ensure(w <= 320.0 && h <= 320.0 && w >= 100.0, &format!("unexpected dims {w}x{h}"))?;
        Ok(json!({"w": w, "h": h}))
    })());

    record(66, "capture", "preview_endpoint_returns_jpeg_from_grant", (|| {
        let obs = r.observe(pid, wid1, json!({}))?;
        let prev = r.call("preview", json!({"preview_id": obs["preview_id"]}), None)?;
        ensure(prev["status"] == "ok", &format!("{prev}"))?;
        let b64 = prev["result"]["image"]["data"].as_str().unwrap();
        let raw = base64::engine::general_purpose::STANDARD.decode(b64)?;
        ensure(raw.starts_with(b"\xff\xd8\xff"), "preview not valid jpeg")?;
        Ok(json!({"bytes": raw.len()}))
    })());

    record(67, "capture", "preview_expired_or_wrong_owner_rejected", (|| {
        let backend = MockBackend::new();
        let mdir = work.join("m67");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let mut c = Controller::open(backend.clone(), &mdir.join("a.sqlite"))?;
        let insp = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"1","service_epoch":c.epoch(),"operation":"inspect","args":{"pid":1,"window_id":2}}));
        let prev = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"b","request_id":"2","service_epoch":c.epoch(),"operation":"preview","args":{"preview_id":insp["preview_id"]}}));
        ensure(prev["error"]["code"] == "preview_expired", &format!("{prev}"))?;
        drop(backend);
        Ok(prev["error"].clone())
    })());

    record(68, "capture", "preview_stream_scstream_start_poll_stop", (|| {
        let obs = r.observe(pid, wid1, json!({}))?;
        let preview_id = obs["preview_id"].as_str().unwrap().to_owned();
        let start = r.call("start_preview_stream", json!({"preview_id": preview_id, "max_image_dimension": 640, "fps": 5}), None)?;
        ensure(start["status"] == "ok" && start["result"]["streaming"] == true, &format!("start_preview_stream failed: {start}"))?;
        let mut got_frame = Value::Null;
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(80));
            let poll = r.call("poll_preview_frame", json!({"preview_id": preview_id, "after_seq": 0}), None)?;
            if poll["result"]["has_frame"] == true {
                got_frame = poll;
                break;
            }
        }
        ensure(got_frame != Value::Null, "SCStream produced no frames in 2s")?;
        let raw = base64::engine::general_purpose::STANDARD.decode(got_frame["result"]["data_base64"].as_str().unwrap())?;
        ensure(raw.starts_with(b"\xff\xd8\xff"), "SCStream frame not JPEG")?;
        let stop = r.call("stop_preview_stream", json!({}), None)?;
        ensure(stop["status"] == "ok", "stop_preview_stream failed")?;
        Ok(json!({"seq": got_frame["result"]["seq"], "bytes": raw.len(), "w": got_frame["result"]["width"], "h": got_frame["result"]["height"]}))
    })());

    record(69, "capture", "preview_stream_incremental_after_seq", (|| {
        let obs = r.observe(pid, wid1, json!({}))?;
        let preview_id = obs["preview_id"].as_str().unwrap().to_owned();
        let _ = r.call("start_preview_stream", json!({"preview_id": preview_id, "fps": 1}), None)?;
        let mut seq = 0u64;
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(80));
            let poll = r.call("poll_preview_frame", json!({"preview_id": preview_id, "after_seq": 0}), None)?;
            if poll["result"]["has_frame"] == true {
                seq = poll["result"]["seq"].as_u64().unwrap();
                break;
            }
        }
        ensure(seq >= 1, "no frame seq")?;
        let immediate = r.call("poll_preview_frame", json!({"preview_id": preview_id, "after_seq": seq}), None)?;
        ensure(immediate["result"]["has_frame"] == false && immediate["result"]["data_base64"] == "", &format!("expected empty incremental poll: {immediate}"))?;
        let _ = r.call("stop_preview_stream", json!({}), None)?;
        Ok(json!({"seq": seq}))
    })());

    record(70, "capture", "preview_stream_allowed_bundle_confinement", (|| {
        r.acquire_with(json!({"allowed_bundle_ids": ["com.example.Denied"]}))?;
        let m = MockBackend::new();
        let mdir = work.join("m70");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let mut c = Controller::open(m.clone(), &mdir.join("a.sqlite"))?;
        let _ = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"1","service_epoch":c.epoch(),"operation":"acquire","args":{"ttl_ms":5000,"allowed_bundle_ids":["com.apple.TextEdit"]}}));
        let insp = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"2","service_epoch":c.epoch(),"operation":"inspect","args":{"pid":1,"window_id":2}}));
        let st = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"3","service_epoch":c.epoch(),"operation":"start_preview_stream","args":{"preview_id":insp["preview_id"]}}));
        ensure(st["status"] == "ok", &format!("{st}"))?;
        let calls = m.observed_calls.lock().unwrap();
        let sc = calls.iter().find(|(k, _)| k == "start_preview_stream").unwrap();
        ensure(sc.1["allowed_bundle_ids"] == json!(["com.apple.TextEdit"]), "bundle filter missing from preview stream")?;
        r.acquire_with(json!({}))?;
        Ok(json!({"confined": true}))
    })());

    record(71, "capture", "screenshot_orphan_cleanup_on_controller_start", (|| {
        let mdir = work.join("m71");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let j = mdir.join("j.sqlite");
        let caps = mdir.join("j.sqlite.captures");
        fs::create_dir_all(&caps)?;
        let stale = caps.join("orphan-999.jpg");
        fs::write(&stale, b"orphan")?;
        let _c = Controller::open(MockBackend::new(), &j)?;
        ensure(!stale.exists(), "orphan capture survived startup")?;
        Ok(json!({"cleaned": true}))
    })());

    record(72, "capture", "observation_image_mcp_inline_attachment", (|| {
        r.client.close();
        let mdir = work.join("m72");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let mut child = Command::new(&binary)
            .args(["control", "--journal"])
            .arg(mdir.join("a.sqlite"))
            .args(["--mcp", "--workspace", "w", "--client", "c"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut sin = child.stdin.take().unwrap();
        let mut sout = BufReader::new(child.stdout.take().unwrap());
        writeln!(sin, "{}", json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}))?;
        writeln!(sin, "{}", json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        sin.flush()?;
        let mut init_l = String::new();
        sout.read_line(&mut init_l)?;
        let mut send = |v: Value| -> Result<Value> {
            writeln!(sin, "{v}")?;
            sin.flush()?;
            let mut l = String::new();
            sout.read_line(&mut l)?;
            Ok(serde_json::from_str(&l)?)
        };
        let info_rep = send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"computer_info","arguments":{}}}))?;
        let info: Value = serde_json::from_str(info_rep["result"]["content"][0]["text"].as_str().unwrap())?;
        let epoch = info["service_epoch"].as_str().unwrap();
        let acq_rep = send(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"computer_acquire","arguments":{"request_id":"a1","service_epoch":epoch,"ttl_ms":10000}}}))?;
        let acq: Value = serde_json::from_str(acq_rep["result"]["content"][0]["text"].as_str().unwrap())?;
        let obs_rep = send(json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"computer_observe","arguments":{"request_id":"o1","service_epoch":epoch,"lease_id":acq["lease_id"],"pid":pid,"window_id":wid1,"include_screenshot":true,"image_format":"jpeg"}}}))?;
        let content = obs_rep["result"]["content"].as_array().unwrap();
        let ok = content.len() == 2 && content[1]["type"] == "image" && content[1]["mimeType"] == "image/jpeg";
        let image_len = content.get(1).and_then(|c| c["data"].as_str()).map(str::len).unwrap_or(0);
        drop(sin);
        let _ = child.wait();
        r = Runner::launch(&binary, &runner_dir, true)?;
        ensure(ok, &format!("missing image block: {obs_rep}"))?;
        Ok(json!({"image_len": image_len}))
    })());

    // =========================================================================
    // Category 7: Focus, Reparenting, Windows & Concurrency Safety (73..82)
    // =========================================================================
    record(73, "safety", "focus_window_brings_target_front_and_verifies", (|| {
        bench.cmd("secondary")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "focus_window", json!({}), None)?;
        ensure(res["status"] == "ok" && res["receipt"]["state"] == "verified", &format!("{res}"))?;
        Ok(res["result"].clone())
    })());

    record(74, "safety", "focus_element_moves_first_responder", (|| {
        bench.cmd("reset")?;
        let obs0 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs0, "focus_window", json!({}), None)?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "focus_element", json!({"element_token": tok(find_el(&obs, "Primary field")?)?}), None)?;
        ensure(res["status"] == "ok" && res["receipt"]["state"] == "verified", &format!("{res}"))?;
        wait_oracle(&bench.oracle, |v| v["primary_focused"] == true)?;
        Ok(json!({"focused": true}))
    })());

    record(75, "safety", "focus_element_refused_when_window_not_focused", (|| {
        bench.cmd("secondary")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let res = r.act(&obs, "focus_element", json!({"element_token": tok(find_el(&obs, "Primary field")?)?}), None)?;
        ensure(res["status"] == "error" && res["execution_phase"] == "not_dispatched", &format!("{res}"))?;
        Ok(res["error"].clone())
    })());

    record(76, "safety", "reparented_field_refused_not_dispatched", (|| {
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let f = tok(find_el(&obs, "Primary field")?)?;
        bench.cmd("reparent")?;
        let res = r.act(&obs, "set_value", json!({"element_token": f, "value": "reparented"}), None)?;
        ensure(res["status"] == "error" && res["execution_phase"] == "not_dispatched", &format!("{res}"))?;
        ensure(bench.state()?["primary"] == "initial-primary", "reparented field modified")?;
        Ok(res["error"].clone())
    })());

    record(77, "safety", "reparented_button_refused_not_dispatched", (|| {
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let b = tok(find_el(&obs, "Increment once")?)?;
        bench.cmd("reparent_button")?;
        let res = r.act(&obs, "click", json!({"element_token": b}), None)?;
        ensure(res["status"] == "error" && res["execution_phase"] == "not_dispatched", &format!("{res}"))?;
        ensure(bench.state()?["primary_clicks"] == 0, "reparented button clicked")?;
        Ok(res["error"].clone())
    })());

    record(78, "safety", "attached_sheet_blocks_focus_parent_window", (|| {
        let mut fc = SimpleApp::spawn(&fix_bin, "--focus-check")?;
        let info = fc.cmd("sheet")?;
        let fwid = info["first"].as_u64().unwrap();
        let swid = info["sheet"].as_u64().unwrap();
        let obs = r.observe(fc.pid, fwid, json!({"disable_diff": true}))?;
        let blocked = r.act(&obs, "focus_window", json!({}), None)?;
        ensure(blocked["status"] == "error" && blocked["execution_phase"] == "not_dispatched", &format!("sheet did not block parent focus: {blocked}"))?;
        // Observing sheet itself should work cleanly
        let obs_sheet = r.observe(fc.pid, swid, json!({"disable_diff": true}))?;
        ensure(obs_sheet["status"] == "ok", "could not observe sheet")?;
        drop(fc);
        Ok(blocked["error"].clone())
    })());

    record(79, "safety", "background_mode_yields_when_target_focused", (|| {
        r.reconnect(true)?;
        bench.cmd("reset")?;
        let obs0 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let _ = r.act(&obs0, "focus_window", json!({}), None)?;
        r.acquire_with(json!({"background": true}))?;
        let busy = r.call("observe", json!({"lease_id": r.lease, "pid": pid, "window_id": wid1}), None)?;
        ensure(busy["error"]["code"] == "background_target_in_use", &format!("expected background_target_in_use, got {busy}"))?;
        r.acquire_with(json!({}))?;
        Ok(busy["error"].clone())
    })());

    record(80, "safety", "background_mode_does_not_steal_focus", (|| {
        r.reconnect(true)?;
        bench.cmd("reset")?;
        let mut other = SimpleApp::spawn(&fix_bin, "--focus-check")?;
        other.cmd("first")?;
        let ows = r.call("list_windows", json!({"pid": other.pid}), None)?;
        if let Some(owid) = ows["result"]["windows"]
            .as_array()
            .and_then(|arr| arr.iter().find(|w| w["ax_window"] == true && w["is_on_screen"] == true).or_else(|| arr.first()))
            .and_then(|w| w["window_id"].as_u64())
        {
            r.acquire_with(json!({}))?;
            let oobs = r.observe(other.pid, owid, json!({"disable_diff": true}))?;
            let _ = r.act(&oobs, "focus_window", json!({}), None)?;
        }
        std::thread::sleep(Duration::from_millis(200));
        r.acquire_with(json!({"background": true}))?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let f = tok(find_el(&obs, "Primary field")?)?;
        let res = r.act(&obs, "set_value", json!({"element_token": f, "value": "quiet-bg"}), None)?;
        ensure(res["status"] == "ok", &format!("{res}"))?;
        let st = wait_oracle(&bench.oracle, |v| v["primary"] == "quiet-bg")?;
        ensure(st["primary_focused"] == false, "background write stole focus")?;
        r.acquire_with(json!({}))?;
        drop(other);
        Ok(json!({"quiet": true}))
    })());

    record(81, "safety", "exclusive_desktop_flock_blocks_second_controller", (|| {
        let res = ComputerClient::launch(&binary, &work.join("second.sqlite"), "w2", "c2");
        ensure(res.is_err(), "second controller was not blocked by desktop flock")?;
        Ok(json!({"blocked": true}))
    })());

    record(82, "safety", "client_rejects_oversized_request_safely", (|| {
        let huge = "a".repeat(9 * 1024 * 1024);
        let err = r.client.call("observe", json!({"x": huge}), "huge").unwrap_err();
        ensure(matches!(err, ClientError::NotDispatched(_)), &format!("unexpected err: {err}"))?;
        // Transport still usable right after rejecting oversized request
        let p = r.call("permissions", json!({}), None)?;
        ensure(p["status"] == "ok", "transport broken after oversized request")?;
        Ok(json!({"recovered": true}))
    })());

    // =========================================================================
    // Category 8: Interruption, Lock Screen, Receipts & Recovery (83..92)
    // =========================================================================
    record(83, "recovery", "secure_input_pauses_control_fail_closed", (|| {
        bench.cmd("secure_on")?;
        std::thread::sleep(Duration::from_millis(80));
        let act = r.call("activity", json!({}), None)?;
        bench.cmd("secure_off")?;
        std::thread::sleep(Duration::from_millis(80));
        ensure(act["result"]["available"] == false || act["control"]["reason"] == "monitor_unavailable", &format!("expected secure input unavailability: {act}"))?;
        let unavailable_reason = act["result"]["unavailable_reason"].clone();
        r.reconnect(true)?;
        Ok(json!({"unavailable_reason": unavailable_reason, "control": act["control"]}))
    })());

    record(84, "recovery", "screen_locked_pauses_and_reports_distinct_reason", (|| {
        let mdir = work.join("m84");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let m = MockBackend::new();
        *m.activity.lock().unwrap() = json!({"available":false,"revision":"r1","active":false,"screen_locked":true,"unavailable_reason":"screen_locked"});
        let mut c = Controller::open(m, &mdir.join("a.sqlite"))?;
        c.set_authorizer(|_, _, _| Ok(()));
        let rep = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"1","service_epoch":c.epoch(),"operation":"acquire","args":{"ttl_ms":5000}}));
        ensure(rep["error"]["code"] == "screen_locked" && rep["control"]["reason"] == "screen_locked", &format!("{rep}"))?;
        Ok(rep["error"].clone())
    })());

    record(85, "recovery", "human_input_hold_survives_process_restart", (|| {
        let mdir = work.join("m85");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let j = mdir.join("a.sqlite");
        let m = MockBackend::new();
        {
            let mut c = Controller::open(m.clone(), &j)?;
            c.set_authorizer(|_, _, _| Ok(()));
            let _ = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"1","service_epoch":c.epoch(),"operation":"acquire","args":{"ttl_ms":5000}}));
            *m.activity.lock().unwrap() = json!({"available":true,"revision":"human-moved","active":true,"screen_locked":false});
            let p = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"2","service_epoch":c.epoch(),"operation":"activity","args":{}}));
            ensure(p["control"]["reason"] == "human_input", &format!("{p}"))?;
        }
        *m.activity.lock().unwrap() = json!({"available":true,"revision":"clean","active":false,"screen_locked":false});
        let mut restarted = Controller::open(m, &j)?;
        let info = restarted.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"3","service_epoch":restarted.epoch(),"operation":"info","args":{}}));
        ensure(info["control"]["reason"] == "human_input", "hold lost on restart")?;
        restarted.resume_control()?;
        let info2 = restarted.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"4","service_epoch":restarted.epoch(),"operation":"info","args":{}}));
        ensure(info2["control"].is_null(), "resume did not clear hold")?;
        Ok(json!({"hold_survived": true}))
    })());

    record(86, "recovery", "armed_crash_recovery_forces_operator_resume", (|| {
        let mdir = work.join("m86");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let j = mdir.join("a.sqlite");
        let m = MockBackend::new();
        {
            let mut c = Controller::open(m.clone(), &j)?;
            c.set_authorizer(|_, _, _| Ok(()));
            let _ = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"1","service_epoch":c.epoch(),"operation":"acquire","args":{"ttl_ms":5000}}));
        }
        let conn = rusqlite::Connection::open(&j)?;
        conn.execute("INSERT OR REPLACE INTO control_state(key,value) VALUES('armed','1')", [])?;
        conn.execute("DELETE FROM control_state WHERE key='hold'", [])?;
        drop(conn);
        let mut restarted = Controller::open(m, &j)?;
        let info = restarted.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"2","service_epoch":restarted.epoch(),"operation":"info","args":{}}));
        ensure(info["control"]["reason"] == "helper_restarted", &format!("{info}"))?;
        Ok(info["control"].clone())
    })());

    record(87, "recovery", "lost_response_recovered_as_unknown_never_replayed", (|| {
        let mdir = work.join("m87");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let j = mdir.join("a.sqlite");
        let mut m = MockBackend::new();
        m.fail_exec = true;
        let mut c = Controller::open(m.clone(), &j)?;
        c.set_authorizer(|_, _, _| Ok(()));
        let acq = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"1","service_epoch":c.epoch(),"operation":"acquire","args":{"ttl_ms":5000}}));
        let lease = acq["lease_id"].as_str().unwrap().to_owned();
        let obs = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"2","service_epoch":c.epoch(),"operation":"observe","args":{"lease_id":lease,"pid":1,"window_id":2}}));
        let ex = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"lost-87","service_epoch":c.epoch(),"operation":"execute","args":{"lease_id":lease,"observation_id":obs["observation_id"],"action":{"method":"click","args":{"element_token":"m:1"}}}}));
        ensure(ex["status"] == "unknown" && ex["receipt"]["state"] == "unknown", &format!("{ex}"))?;
        let count_before = m.observed_calls.lock().unwrap().iter().filter(|(k, _)| k == "click").count();
        let rec = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"3","service_epoch":c.epoch(),"operation":"receipt","args":{"request_id":"lost-87"}}));
        let count_after = m.observed_calls.lock().unwrap().iter().filter(|(k, _)| k == "click").count();
        ensure(rec["receipt"]["state"] == "unknown" && count_before == count_after, "replayed unknown action!")?;
        Ok(json!({"state": "unknown"}))
    })());

    record(88, "recovery", "receipt_persists_across_service_epoch_restart", (|| {
        r.reconnect(true)?;
        bench.cmd("reset")?;
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let rid = "persist-across-restart-88";
        let ex = r.act(&obs, "set_value", json!({"element_token": tok(find_el(&obs, "Primary field")?)?, "value": "persisted-88"}), Some(rid))?;
        ensure(ex["receipt"]["state"] == "verified", &format!("{ex}"))?;
        let old_epoch = r.client.service_epoch().to_owned();
        r.reconnect(true)?;
        ensure(r.client.service_epoch() != old_epoch, "epoch unchanged")?;
        let rec = r.call("receipt", json!({"request_id": rid}), None)?;
        ensure(rec == ex, &format!("receipt differed after restart: {rec} vs {ex}"))?;
        Ok(json!({"recovered_epoch": old_epoch}))
    })());

    record(89, "recovery", "receipt_archive_capacity_rollover_4096_plus", (|| {
        let mdir = work.join("m89");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let j = mdir.join("a.sqlite");
        {
            let _c = Controller::open(MockBackend::new(), &j)?;
        }
        let conn = rusqlite::Connection::open(&j)?;
        let ok_rep = json!({"status":"ok","receipt":{"request_id":"s","state":"verified"}}).to_string();
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        for i in 0..4096 {
            conn.execute("INSERT INTO receipts(owner,request_id,intent,epoch,response) VALUES('[\"w\",\"a\"]',?,?,?,?)", rusqlite::params![format!("r-{i}"), "int", "e", ok_rep])?;
        }
        conn.execute_batch("COMMIT;")?;
        drop(conn);
        let mut c = Controller::open(MockBackend::new(), &j)?;
        c.set_authorizer(|_, _, _| Ok(()));
        let acq = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"acq","service_epoch":c.epoch(),"operation":"acquire","args":{"ttl_ms":5000}}));
        let lease = acq["lease_id"].as_str().unwrap().to_owned();
        let obs = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"obs","service_epoch":c.epoch(),"operation":"observe","args":{"lease_id":lease,"pid":1,"window_id":2}}));
        let fresh = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"new-4097","service_epoch":c.epoch(),"operation":"execute","args":{"lease_id":lease,"observation_id":obs["observation_id"],"action":{"method":"click","args":{"element_token":"m:1"}}}}));
        ensure(fresh["status"] == "ok", &format!("rollover failed: {fresh}"))?;
        let archived = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"a","request_id":"lk","service_epoch":c.epoch(),"operation":"receipt","args":{"request_id":"r-0"}}));
        ensure(archived["receipt"]["state"] == "verified", "archived receipt missing")?;
        Ok(json!({"archived_lookup": true}))
    })());

    record(90, "recovery", "sensitive_payload_never_persisted_in_sqlite", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let canary = "SECRET_CANARY_XYZ_991";
        let _ = r.act(&obs, "set_value", json!({"element_token": tok(find_el(&obs, "Primary field")?)?, "value": canary}), None)?;
        let raw = fs::read(runner_dir.join("actions.sqlite"))?;
        ensure(!String::from_utf8_lossy(&raw).contains(canary), "secret canary leaked into actions.sqlite!")?;
        Ok(json!({"sqlite_clean": true}))
    })());

    record(91, "recovery", "multi_client_scope_isolation", (|| {
        let mdir = work.join("m91");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let mut c = Controller::open(MockBackend::new(), &mdir.join("a.sqlite"))?;
        c.set_authorizer(|_, _, _| Ok(()));
        let acq = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"alpha","request_id":"1","service_epoch":c.epoch(),"operation":"acquire","args":{"ttl_ms":5000}}));
        let steal = c.handle(json!({"protocol":2,"workspace_id":"w","client_id":"beta","request_id":"2","service_epoch":c.epoch(),"operation":"renew","args":{"lease_id":acq["lease_id"],"ttl_ms":5000}}));
        ensure(steal["error"]["code"] == "lease_invalid", &format!("{steal}"))?;
        Ok(steal["error"].clone())
    })());

    record(92, "recovery", "request_id_conflict_after_observation_consumed", (|| {
        r.reconnect(true)?;
        bench.cmd("reset")?;
        let obs1 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let rid = "conflict-92";
        let _ = r.act(&obs1, "click", json!({"element_token": tok(find_el(&obs1, "Increment once")?)?}), Some(rid))?;
        let obs2 = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let conflict = r.act(&obs2, "click", json!({"element_token": tok(find_el(&obs2, "Enable setting")?)?}), Some(rid))?;
        ensure(conflict["error"]["code"] == "request_id_conflict", &format!("{conflict}"))?;
        Ok(conflict["error"].clone())
    })());

    // Close main runner briefly for exclusive flock MCP tests
    r.client.close();

    // =========================================================================
    // Category 9: MCP Server & Host / Scale Integration (93..100)
    // =========================================================================
    record(93, "mcp_host", "mcp_typed_catalog_contains_all_11_tools", (|| {
        let mdir = work.join("m93");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let mut c = Controller::open(MockBackend::new(), &mdir.join("a.sqlite"))?;
        let mut out = Vec::new();
        let reqs = format!(
            "{}\n{}\n{}\n",
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})
        );
        kageha_computer::mcp::serve(&mut c, "w", "c", std::io::Cursor::new(reqs.into_bytes()), &mut out)?;
        let lines: Vec<Value> = String::from_utf8(out)?.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let tools = lines[1]["result"]["tools"].as_array().unwrap();
        for name in ["computer_info","computer_call","computer_permissions","computer_list_apps","computer_list_windows","computer_acquire","computer_observe","computer_execute","computer_execute_batch","computer_receipt","computer_release"] {
            ensure(tools.iter().any(|t| t["name"] == name), &format!("missing mcp tool {name}"))?;
        }
        Ok(json!({"count": tools.len()}))
    })());

    record(94, "mcp_host", "mcp_typed_workflow_end_to_end", (|| {
        bench.cmd("reset")?;
        let mdir = work.join("m94");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let mut child = Command::new(&binary)
            .args(["control", "--journal"])
            .arg(mdir.join("a.sqlite"))
            .args(["--mcp", "--allow-input", "--workspace", "w", "--client", "c"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut sin = child.stdin.take().unwrap();
        let mut sout = BufReader::new(child.stdout.take().unwrap());
        writeln!(sin, "{}", json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}))?;
        writeln!(sin, "{}", json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        sin.flush()?;
        let mut init_l = String::new();
        sout.read_line(&mut init_l)?;
        let mut send = |v: Value| -> Result<Value> {
            writeln!(sin, "{v}")?;
            sin.flush()?;
            let mut l = String::new();
            sout.read_line(&mut l)?;
            Ok(serde_json::from_str(&l)?)
        };
        let info: Value = serde_json::from_str(send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"computer_info","arguments":{}}}))?["result"]["content"][0]["text"].as_str().unwrap())?;
        let epoch = info["service_epoch"].as_str().unwrap();
        let acq: Value = serde_json::from_str(send(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"computer_acquire","arguments":{"request_id":"ma","service_epoch":epoch,"ttl_ms":20000}}}))?["result"]["content"][0]["text"].as_str().unwrap())?;
        let obs: Value = serde_json::from_str(send(json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"computer_observe","arguments":{"request_id":"mo","service_epoch":epoch,"lease_id":acq["lease_id"],"pid":pid,"window_id":wid1,"disable_diff":true}}}))?["result"]["content"][0]["text"].as_str().unwrap())?;
        let b = tok(find_el(&obs, "Increment once")?)?;
        let f = tok(find_el(&obs, "Primary field")?)?;
        let bat_rep = send(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"computer_execute_batch","arguments":{"request_id":"mb","service_epoch":epoch,"lease_id":acq["lease_id"],"observation_id":obs["observation_id"],"steps":[{"method":"set_value","args":{"element_token":f,"value":"mcp-typed"}},{"method":"click","args":{"element_token":b}}]}}}))?;
        let bat: Value = serde_json::from_str(bat_rep["result"]["content"][0]["text"].as_str().unwrap())?;
        ensure(bat["status"] == "ok", &format!("mcp batch fail: {bat}"))?;
        let rcpt: Value = serde_json::from_str(send(json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"computer_receipt","arguments":{"request_id":"mb"}}}))?["result"]["content"][0]["text"].as_str().unwrap())?;
        ensure(rcpt["receipt"]["request_id"] == "mb", "receipt lookup mismatch")?;
        let rel: Value = serde_json::from_str(send(json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"computer_release","arguments":{"request_id":"mr","service_epoch":epoch,"lease_id":acq["lease_id"]}}}))?["result"]["content"][0]["text"].as_str().unwrap())?;
        ensure(rel["status"] == "ok", "release fail")?;
        wait_oracle(&bench.oracle, |v| v["primary"] == "mcp-typed" && v["primary_clicks"] == 1)?;
        drop(sin);
        let _ = child.wait();
        Ok(json!({"mcp_e2e": true}))
    })());

    record(95, "mcp_host", "mcp_rejects_uninitialized_tool_calls", (|| {
        let mdir = work.join("m95");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let mut c = Controller::open(MockBackend::new(), &mdir.join("a.sqlite"))?;
        let mut out = Vec::new();
        let req = format!("{}\n", json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}));
        kageha_computer::mcp::serve(&mut c, "w", "c", std::io::Cursor::new(req.into_bytes()), &mut out)?;
        let rep: Value = serde_json::from_str(String::from_utf8(out)?.trim())?;
        ensure(rep["error"]["code"] == -32002, &format!("{rep}"))?;
        Ok(rep["error"].clone())
    })());

    record(96, "mcp_host", "mcp_rejects_oversized_frame", (|| {
        let mdir = work.join("m96");
        fs::DirBuilder::new().mode(0o700).create(&mdir)?;
        let mut c = Controller::open(MockBackend::new(), &mdir.join("a.sqlite"))?;
        let mut out = Vec::new();
        let err = kageha_computer::mcp::serve(&mut c, "w", "c", std::io::Cursor::new(vec![b'x'; 8 * 1024 * 1024 + 5]), &mut out).unwrap_err();
        ensure(err.kind() == std::io::ErrorKind::InvalidData, "expected InvalidData")?;
        Ok(json!({"rejected": true}))
    })());

    // Relaunch main runner cleanly for 97..100 (using real kageha-computer binary + Fixture --performance-check)
    let mut r = Runner::launch(&binary, &runner_dir, true)?;

    record(97, "mcp_host", "batch_partial_bounds_or_metadata_available_in_observe", (|| {
        let obs = r.observe(pid, wid1, json!({"disable_diff": true}))?;
        let el = find_el(&obs, "Increment once")?;
        ensure(el["bounds"]["width"].as_f64().unwrap_or(0.0) > 10.0 && obs["result"]["bounds"]["width"].as_f64().unwrap_or(0.0) > 100.0, "bounds missing for overlay")?;
        Ok(json!({"el_bounds": el["bounds"], "win_bounds": obs["result"]["bounds"]}))
    })());

    record(98, "mcp_host", "validate_action_covers_all_11_advertised_actions", (|| {
        for (m, a) in [
            ("click", json!({"element_token":"t","count":2,"button":"right"})),
            ("type_text", json!({"element_token":"t","text":"abc"})),
            ("press_key", json!({"key":"cmd+s"})),
            ("paste", json!({"text":"md","format":"md"})),
            ("set_value", json!({"element_token":"t","value":"v"})),
            ("scroll", json!({"direction":"down","amount":3,"x":10,"y":20,"by":"page"})),
            ("drag", json!({"from_x":0,"from_y":0,"to_x":10,"to_y":20})),
            ("perform_secondary_action", json!({"element_token":"t","action":"AXPress"})),
            ("select_text", json!({"element_token":"t","mode":"all"})),
            ("focus_window", json!({})),
            ("focus_element", json!({"element_token":"t"})),
        ] {
            validate_action(m, &a).map_err(|e| format!("{m}: {e}"))?;
        }
        Ok(json!({"validated_actions": 11}))
    })());

    record(99, "mcp_host", "diff_byte_savings_on_large_120_field_window", (|| {
        let perf = SimpleApp::spawn(&fix_bin, "--performance-check")?;
        std::thread::sleep(Duration::from_millis(450));
        let wins = r.call("list_windows", json!({"pid": perf.pid}), None)?;
        let pwid = wins["result"]["windows"][0]["window_id"].as_u64().ok_or("no perf window")?;
        let full = r.observe(perf.pid, pwid, json!({"disable_diff": true, "max_elements": 600}))?;
        let full_bytes = serde_json::to_vec(&full["result"]["elements"])?.len();
        let diff = r.observe(perf.pid, pwid, json!({"max_elements": 600}))?;
        let diff_bytes = serde_json::to_vec(&diff["result"]["elements"])?.len();
        drop(perf);
        ensure(diff["result"]["is_diff"] == true && diff_bytes < full_bytes, &format!("expected savings: full={full_bytes}, diff={diff_bytes}"))?;
        let pct = 100.0 * (1.0 - (diff_bytes as f64 / full_bytes as f64));
        Ok(json!({"full_bytes": full_bytes, "diff_bytes": diff_bytes, "reduction_pct": pct}))
    })());

    record(100, "mcp_host", "batch_5_step_latency_vs_5_sequential_cycles", (|| {
        bench.cmd("reset")?;
        let seq_start = Instant::now();
        for val in ["s1", "s2", "s3", "s4", "s5"] {
            let obs = r.observe(pid, wid1, json!({}))?;
            let f = tok(find_el(&obs, "Primary field")?)?;
            let res = r.act(&obs, "set_value", json!({"element_token": f, "value": val}), None)?;
            ensure(res["status"] == "ok", &format!("seq step fail: {res}"))?;
        }
        let seq_ms = seq_start.elapsed().as_secs_f64() * 1000.0;

        bench.cmd("reset")?;
        let bat_start = Instant::now();
        let obs = r.observe(pid, wid1, json!({}))?;
        let f = tok(find_el(&obs, "Primary field")?)?;
        let chk = tok(find_el(&obs, "Enable setting")?)?;
        let ra = tok(find_el(&obs, "Option A")?)?;
        let rb = tok(find_el(&obs, "Option B")?)?;
        let btn = tok(find_el(&obs, "Increment once")?)?;
        let res = r.batch(&obs, json!([
            {"method": "set_value", "args": {"element_token": f, "value": "b5"}},
            {"method": "click", "args": {"element_token": chk}},
            {"method": "click", "args": {"element_token": ra}},
            {"method": "click", "args": {"element_token": rb}},
            {"method": "click", "args": {"element_token": btn}}
        ]), None)?;
        ensure(res["status"] == "ok", &format!("5-step batch failed: {res}"))?;
        let batch_ms = bat_start.elapsed().as_secs_f64() * 1000.0;
        Ok(json!({"seq_5_ms": seq_ms, "batch_5_ms": batch_ms, "speedup": seq_ms / batch_ms}))
    })());

    let passed = results.iter().filter(|x| x["status"] == "passed").count();
    let failed = results.len() - passed;
    let report = json!({
        "suite": "kageha-computer-use-100-cases",
        "total": results.len(),
        "passed": passed,
        "failed": failed,
        "cases": results,
    });
    fs::write(&report_path, serde_json::to_vec_pretty(&report)?)?;
    println!("\n=== SUMMARY: {passed}/{} PASSED ({failed} FAILED) ===\nReport: {}", results.len(), report_path.display());
    if failed > 0 {
        std::process::exit(1);
    }
    Ok(())
}
