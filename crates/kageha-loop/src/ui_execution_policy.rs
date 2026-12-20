//! Decide once at admission. Recovery and delegated work share the root decision.
use crate::webui::Database;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::io;

pub(crate) fn choose(config: &Value, prompt: &str) -> io::Result<Value> {
    let requested = match config.get("execution_mode") {
        None | Some(Value::Null) => "auto",
        Some(Value::String(s)) if matches!(s.as_str(), "auto" | "standard" | "persistent") => s,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Unknown execution mode",
            ))
        }
    };
    let goal = matches!(config["agent_mode"].as_str(), Some("goal" | "multitask"));
    let text = prompt.to_ascii_lowercase();
    let long = [
        "overnight",
        "keep monitoring",
        "until it passes",
        "until all tests pass",
        "keep working",
        "persistent mode",
    ]
    .iter()
    .any(|p| text.contains(p));
    let multi = text.split_whitespace().any(|w| {
        matches!(
            w,
            "build"
                | "create"
                | "implement"
                | "fix"
                | "prepare"
                | "research"
                | "compare"
                | "reconcile"
        )
    }) && text.split_whitespace().any(|w| {
        matches!(
            w.trim_matches(|c: char| !c.is_alphabetic()),
            "test" | "tests" | "verify" | "validate" | "check" | "report" | "deploy" | "sources"
        )
    });
    let (mode, reason) = match requested {
        "standard" | "persistent" => (requested, "Manual override"),
        _ if goal || config["scheduled_occurrence"] == true => {
            ("persistent", "Goal, team or scheduled work")
        }
        _ if long => ("persistent", "Extended work requested"),
        _ if multi => ("persistent", "Multiple steps with a deliverable or check"),
        _ => ("standard", "No extended execution requested"),
    };
    Ok(json!({"requested":requested,"mode":mode,"reason":reason}))
}

static WAKE_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn status(db: &Database, change: Option<bool>) -> io::Result<Value> {
    if let Some(value) = change {
        {
            let connection = db
                .lock()
                .map_err(|_| io::Error::other("Service state unavailable"))?;
            crate::ui_pause::set(&connection, value)?;
        }
        crate::ui_persistence::refresh_clocks(db)?;
    }
    let db = db
        .lock()
        .map_err(|_| io::Error::other("Service state unavailable"))?;
    let paused = crate::ui_pause::paused(&db);
    let (active, awake) = activity(&db)?;
    let (recovering, next_retry): (i64, Option<f64>) = db.query_row(
        "SELECT count(*), min(json_extract(spec,'$.input.configuration.resume_not_before'))
         FROM ui_runtime_runs WHERE state='prepared'
         AND json_extract(spec,'$.input.configuration.auto_recovery_continuation')=1",
        [], |r| Ok((r.get(0)?, r.get(1)?)),
    ).map_err(io::Error::other)?;
    Ok(
        json!({"paused":paused,"active":active,"recovering":recovering,"next_retry_at":next_retry,"wake_requested":awake && !paused,"awake":WAKE_HELD.load(std::sync::atomic::Ordering::Relaxed)}),
    )
}

fn activity(db: &Connection) -> io::Result<(u64, bool)> {
    db.query_row("SELECT count(distinct a.budget),coalesce(max(json_extract(b.execution_policy,'$.mode')='persistent'),0)
        FROM ui_request_activity a JOIN ui_request_budgets b ON b.id=a.budget
        WHERE a.paused=0 AND a.process=? AND a.heartbeat_ms>?",rusqlite::params![crate::ui_persistence::process_id(),crate::ui_persistence::now_ms()-10000],
        |r|Ok((r.get(0)?,r.get(1)?))).map_err(io::Error::other)
}

// Maintenance wakes can last only seconds. macOS exposes graphics capability
// on a full wake even when the display itself is idle (IOKit IOPM.h).
#[cfg(any(test, target_os = "macos"))]
fn maintenance_wake(registry: &str) -> bool {
    let capabilities = registry.lines().find_map(|line| {
        line.trim().strip_prefix("\"System Capabilities\" = ")?.parse::<u32>().ok()
    });
    // Unknown registry formats retain the existing dispatch behavior.
    capabilities.is_some_and(|bits| bits & 0x02 == 0)
}

#[cfg(target_os = "macos")]
pub(crate) fn defer_recovery() -> bool {
    use std::{process::Command, sync::Mutex, time::Instant};
    // Cache only a negative readiness result. Never reuse a full-wake sample
    // across sleep, when the monotonic clock may have barely advanced.
    static DEFERRED: Mutex<Option<Instant>> = Mutex::new(None);
    let Ok(mut deferred) = DEFERRED.lock() else { return false };
    if deferred.is_some_and(|at| at.elapsed().as_secs() < 10) {
        return true;
    }
    let wait = Command::new("/usr/sbin/ioreg")
        .args(["-r", "-n", "IOPMrootDomain", "-d", "1"])
        .output()
        .is_ok_and(|out| out.status.success() && maintenance_wake(&String::from_utf8_lossy(&out.stdout)));
    *deferred = wait.then(Instant::now);
    wait
}

// -s prevents system sleep on AC only, -i would also work on battery.
// Check AC separately because we only want to suppress idle sleep, never explicit sleep.
#[cfg(target_os = "macos")]
pub(crate) fn power_monitor(db: &Database) -> io::Result<()> {
    use std::{
        process::{Child, Command, Stdio},
        time::Duration,
    };
    let weak = std::sync::Arc::downgrade(db);
    std::thread::Builder::new()
        .name("persistent-power".into())
        .spawn(move || {
            let mut hold: Option<Child> = None;
            loop {
                let state = weak.upgrade().map(|db| status(&db, None));
                let needed = matches!(&state,Some(Ok(s)) if s["wake_requested"]==true)
                    && Command::new("/usr/bin/pmset")
                        .args(["-g", "batt"])
                        .output()
                        .is_ok_and(|o| {
                            o.status.success()
                                && String::from_utf8_lossy(&o.stdout)
                                    .lines()
                                    .next()
                                    .is_some_and(|s| s.contains("AC Power"))
                        });
                if hold
                    .as_mut()
                    .is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))))
                {
                    hold = None;
                }
                if needed && hold.is_none() {
                    hold = Command::new("/usr/bin/caffeinate")
                        .args(["-i", "-w", &std::process::id().to_string()])
                        .stdin(Stdio::null())
                        .spawn()
                        .ok();
                } else if !needed {
                    if let Some(mut child) = hold.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                }
                WAKE_HELD.store(hold.is_some(), std::sync::atomic::Ordering::Relaxed);
                if state.is_none() {
                    break;
                }
                std::thread::sleep(Duration::from_secs(3));
            }
        })?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maintenance_wakes_defer_recovery_until_full_wake() {
        for bits in [0, 1, 9, 13] {
            assert!(maintenance_wake(&format!("  \"System Capabilities\" = {bits}")));
        }
        for sample in ["  \"System Capabilities\" = 15", "\"System Capabilities\" = 3", "", "unknown"] {
            assert!(!maintenance_wake(sample));
        }
    }

    #[test]
    fn consecutive_failures_track_one_worker_and_resource_revision() {
        use kageha_core::contracts::execution::{ToolCall, ToolOutcome, ToolOutcomeKind};
        let db = Connection::open_in_memory().unwrap();
        crate::ui_persistence::initialize(&db).unwrap();
        let mut call = ToolCall {
            id: "a".into(),
            name: "read_file".into(),
            arguments: json!({"path":"a"}),
        };
        let mut outcome = ToolOutcome {
            kind: ToolOutcomeKind::Recoverable,
            code: "missing".into(),
            resource: "a".into(),
            revision: "1".into(),
            recovery: None,
            evidence: vec![],
        };
        for i in 1..=4 {
            call.id = i.to_string();
            observe(&db, "root/one", &call, &outcome).unwrap();
            assert_eq!(attempts(&db, "root/one"), i);
            assert_eq!(attempts(&db, "root/two"), 0);
        }
        outcome.revision = "2".into();
        observe(&db, "root/one", &call, &outcome).unwrap();
        assert_eq!(attempts(&db, "root/one"), 1);
        outcome.kind = ToolOutcomeKind::Success;
        observe(&db, "root/one", &call, &outcome).unwrap();
        assert_eq!(attempts(&db, "root/one"), 0);
    }
    #[test]
    fn overrides_and_auto() {
        for (s, mode) in [
            ("Build an app and test it.", "persistent"),
            ("What is the weather?", "standard"),
            ("Keep monitoring overnight", "persistent"),
        ] {
            assert_eq!(choose(&json!({}), s).unwrap()["mode"], mode);
        }
        assert_eq!(
            choose(
                &json!({"agent_mode":"goal","execution_mode":"standard"}),
                ""
            )
            .unwrap()["mode"],
            "standard"
        );
        assert!(choose(&json!({"execution_mode":"other"}), "").is_err());
    }
}

// Only store a digest. A successful observation, changed arguments or a new
// resource revision breaks the streak. A worker cannot stall another worker.
pub(crate) fn observe(
    db: &Connection,
    turn: &str,
    call: &kageha_core::contracts::execution::ToolCall,
    outcome: &kageha_core::contracts::execution::ToolOutcome,
) -> rusqlite::Result<()> {
    use kageha_core::contracts::execution::ToolOutcomeKind;
    use sha2::{Digest, Sha256};
    if !matches!(
        outcome.kind,
        ToolOutcomeKind::Recoverable | ToolOutcomeKind::Blocked
    ) {
        db.execute("DELETE FROM ui_attempt_streak WHERE turn=?", [turn])?;
        return Ok(());
    }
    let digest = Sha256::digest(
        json!([
            call.name,
            call.arguments,
            outcome.code,
            outcome.resource,
            outcome.revision
        ])
        .to_string()
        .as_bytes(),
    );
    db.execute("INSERT INTO ui_attempt_streak(turn,digest,attempts) VALUES(?,?,1)
        ON CONFLICT(turn) DO UPDATE SET attempts=CASE WHEN digest=excluded.digest THEN attempts+1 ELSE 1 END,digest=excluded.digest",rusqlite::params![turn,&digest[..]])?;
    Ok(())
}
pub(crate) fn attempts(db: &Connection, turn: &str) -> u32 {
    db.query_row(
        "SELECT attempts FROM ui_attempt_streak WHERE turn=?",
        [turn],
        |r| r.get(0),
    )
    .unwrap_or(0)
}
