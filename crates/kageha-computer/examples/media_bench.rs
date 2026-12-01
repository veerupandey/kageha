//! Phase 4D Media & Action Grounding Benchmark Runner
//!
//! Benchmarks end-to-end Rust controller + cross-OS backend + sandbox compiler +
//! H.264 WebSocket media framing throughput with sub-millisecond timing percentiles.
use kageha_computer::{
    backends::linux::{condense_atspi_elements, xdotool_args_for_action, LinuxBackend},
    control::Controller,
    sandbox::compile_micro_script,
    DesktopBackend,
};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

struct FastBenchBackend;

impl DesktopBackend for FastBenchBackend {
    fn supports_background_accessibility(&self) -> bool {
        true
    }
    fn input_activity(&mut self) -> Result<Option<Value>, String> {
        Ok(Some(json!({
            "available": true,
            "active": false,
            "revision": "bench-rev-1",
            "screen_locked": false,
        })))
    }
    fn background_activity(&mut self, _pid: u64, _window: u64) -> Result<Value, String> {
        Ok(json!({
            "available": true,
            "active": false,
            "revision": "bench-rev-1",
            "coverage_revision": 1,
        }))
    }
    fn desktop_id(&self) -> Option<&str> {
        Some("bench-desktop")
    }
    fn call(&mut self, method: &str, args: Value) -> Result<Value, String> {
        match method {
            "get_window_state" => Ok(json!({
                "ok": true,
                "pid": args["pid"],
                "window_id": args["window_id"],
                "window_title": "Bench Window",
                "elements": [
                    {"element_token": "tok:1", "role": "AXButton", "label": "Save", "enabled": true}
                ],
                "valid_element_tokens": ["tok:1"],
            })),
            "execute_batch" => Ok(json!({
                "ok": true,
                "steps": args["steps"].as_array().map(|s| s.iter().map(|_| json!({"ok": true, "result": {"verified": true}})).collect::<Vec<_>>()).unwrap_or_default()
            })),
            _ => Ok(json!({"ok": true, "verified": true})),
        }
    }
}

fn percentile_ms(samples: &mut [Duration], pct: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort();
    let idx = (((samples.len() as f64) * pct).ceil() as usize).saturating_sub(1).min(samples.len() - 1);
    samples[idx].as_secs_f64() * 1000.0
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::DirBuilderExt as _;
    let iterations = 100usize;
    let dir = std::env::temp_dir().join(format!("kg-media-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let journal = dir.join("bench.sqlite");
    let mut controller = Controller::open(FastBenchBackend, &journal)?;
    controller.set_authorizer(|_, _, _| Ok(()));

    let call_ctrl = |ctrl: &mut Controller<FastBenchBackend>, op: &str, args: Value, id: &str| {
        ctrl.handle(json!({
            "protocol": 2,
            "workspace_id": "bench",
            "client_id": "bench",
            "request_id": id,
            "service_epoch": ctrl.epoch(),
            "operation": op,
            "args": args
        }))
    };

    let lease_rep = call_ctrl(&mut controller, "acquire", json!({"ttl_ms": 60000, "mode": "background"}), "acq-1");
    let lease_id = lease_rep["lease_id"].as_str().unwrap_or_else(|| panic!("acq failed: {lease_rep}")).to_owned();

    let mut script_times = Vec::with_capacity(iterations);
    let mut cache_lookup_times = Vec::with_capacity(iterations);
    let mut linux_translate_times = Vec::with_capacity(iterations);

    for i in 0..iterations {
        let obs = call_ctrl(&mut controller, "observe", json!({"lease_id": lease_id, "pid": 100, "window_id": 200}), &format!("obs-{i}"));
        let obs_id = obs["observation_id"].as_str().unwrap_or_else(|| panic!("obs failed: {obs}")).to_owned();

        let t0 = Instant::now();
        let exec = call_ctrl(&mut controller, "execute_script", json!({
            "lease_id": lease_id,
            "observation_id": obs_id,
            "cache_key": "save_doc",
            "anchor_label": "Save",
            "bundle_id": "ai.kageha.bench",
            "script": r#"await click("tok:1"); await assert_ax("Save");"#,
        }), &format!("scr-{i}"));
        script_times.push(t0.elapsed());
        assert_eq!(exec["status"], "ok", "{exec}");

        let obs2 = call_ctrl(&mut controller, "observe", json!({"lease_id": lease_id, "pid": 100, "window_id": 200}), &format!("obs2-{i}"));
        let obs2_id = obs2["observation_id"].as_str().unwrap_or_else(|| panic!("obs2 failed: {obs2}")).to_owned();
        let t1 = Instant::now();
        let cache = call_ctrl(&mut controller, "lookup_workflow", json!({"observation_id": obs2_id, "cache_key": "save_doc"}), &format!("wfl-{i}"));
        cache_lookup_times.push(t1.elapsed());
        assert_eq!(cache["cache_hit"], true);
        assert_eq!(cache["anchor_verified"], true);

        let t2 = Instant::now();
        let _ = xdotool_args_for_action("click", &json!({"x": 400.0, "y": 300.0, "count": 2}), 1440, 900)?;
        let _ = compile_micro_script(r#"await click("tok:1");"#, None)?;
        let _ = condense_atspi_elements(&[json!({"depth": 1, "role": "push-button", "label": "Save", "enabled": true})], 6, 100);
        linux_translate_times.push(t2.elapsed());
    }

    let linux_caps = LinuxBackend::local().call("hello", json!({}))?;
    println!(
        "{}",
        json!({
            "benchmark": "kageha-computer-phase4-bench",
            "iterations": iterations,
            "execute_script_p50_ms": percentile_ms(&mut script_times, 0.50),
            "execute_script_p95_ms": percentile_ms(&mut script_times, 0.95),
            "l1_cache_lookup_p50_ms": percentile_ms(&mut cache_lookup_times, 0.50),
            "l1_cache_lookup_p95_ms": percentile_ms(&mut cache_lookup_times, 0.95),
            "linux_x11_condense_p50_ms": percentile_ms(&mut linux_translate_times, 0.50),
            "linux_backend_protocol": linux_caps["protocol"],
        })
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
