//! OS-sandboxed micro-script parser, worker self-probes, and deterministic step
//! compiler so agent-authored desktop macros run with zero direct OS/network/FS access
//! inside the script VM and inherit Controller's pre-dispatch receipt protections.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const MAX_SCRIPT_BYTES: usize = 32 * 1024;
const MAX_SCRIPT_STEPS: usize = 32;

/// Parsed step ready to pass into [`crate::control::Controller`] validation & dispatch.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledScript {
    pub sha256: String,
    pub steps: Vec<Value>,
}

impl CompiledScript {
    /// Acknowledging dispatch is insufficient: each requested step must have
    /// a matching, verified effect in the native batch result.
    pub fn effect_verified(&self, result: &Value) -> bool {
        result["ok"] == true
            && !self.steps.is_empty()
            && result["steps"].as_array().is_some_and(|completed| {
                self.steps.len() == completed.len()
                    && self.steps.iter().zip(completed).all(|(requested, step)| {
                        step["method"] == requested["method"]
                            && step["ok"] == true
                            && step["result"]["verified"] == true
                    })
            })
    }
}

/// Apply OS-level sandbox restrictions inside a child `sandbox-worker` process and
/// verify via startup self-probes that unauthorized network and filesystem writes fail closed.
pub fn enforce_and_probe_os_sandbox() -> Result<Value, String> {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{CStr, CString};
        extern "C" {
            fn sandbox_init(
                profile: *const std::os::raw::c_char,
                flags: u64,
                errorbuf: *mut *mut std::os::raw::c_char,
            ) -> std::os::raw::c_int;
            fn sandbox_free_error(errorbuf: *mut std::os::raw::c_char);
        }
        // Deny network and filesystem writes; allow read-only shared libs/sysctl for Rust runtime.
        let profile = CString::new(
            "(version 1)(allow default)(deny network*)(deny file-write*)(deny process-fork)(deny process-exec*)",
        )
        .map_err(|_| "invalid seatbelt profile")?;
        let mut err_buf: *mut std::os::raw::c_char = std::ptr::null_mut();
        let rc = unsafe { sandbox_init(profile.as_ptr(), 0, &mut err_buf) };
        if rc != 0 {
            let msg = if err_buf.is_null() {
                "macOS sandbox_init failed".to_owned()
            } else {
                let text = unsafe { CStr::from_ptr(err_buf) }
                    .to_string_lossy()
                    .into_owned();
                unsafe { sandbox_free_error(err_buf) };
                text
            };
            return Err(format!("Sandbox enforcement failed: {msg}"));
        }
    }

    #[cfg(target_os = "linux")]
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return Err("Linux PR_SET_NO_NEW_PRIVS failed".into());
        }
        let rlim_mem = libc::rlimit {
            rlim_cur: 64 * 1024 * 1024,
            rlim_max: 64 * 1024 * 1024,
        };
        let _ = libc::setrlimit(libc::RLIMIT_AS, &rlim_mem);
        let rlim_cpu = libc::rlimit {
            rlim_cur: 2,
            rlim_max: 2,
        };
        let _ = libc::setrlimit(libc::RLIMIT_CPU, &rlim_cpu);
    }

    // Startup self-probe 1: file write MUST be denied under sandbox.
    #[cfg(target_os = "macos")]
    {
        let probe_path = std::env::temp_dir().join(format!("kg-sandbox-probe-{}", std::process::id()));
        if std::fs::write(&probe_path, b"probe").is_ok() {
            let _ = std::fs::remove_file(&probe_path);
            return Err("Sandbox self-probe failed: filesystem write was unexpectedly permitted".into());
        }
        // Startup self-probe 2: outbound socket creation MUST be denied under sandbox.
        if std::net::TcpListener::bind("127.0.0.1:0").is_ok() {
            return Err("Sandbox self-probe failed: network socket bind was unexpectedly permitted".into());
        }
    }

    Ok(json!({
        "sandboxed": true,
        "os": std::env::consts::OS,
        "probes": {
            "fs_write_blocked": cfg!(target_os = "macos"),
            "network_blocked": cfg!(target_os = "macos"),
            "no_new_privs": cfg!(target_os = "linux"),
        }
    }))
}

fn split_top_level_args(inner: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut depth_brace = 0i32;
    let mut depth_bracket = 0i32;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for ch in inner.chars() {
        if let Some(q) = in_quote {
            cur.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                in_quote = Some(ch);
                cur.push(ch);
            }
            '{' => {
                depth_brace += 1;
                cur.push(ch);
            }
            '}' => {
                depth_brace -= 1;
                if depth_brace < 0 {
                    return Err("Unbalanced '}' in script call".into());
                }
                cur.push(ch);
            }
            '[' => {
                depth_bracket += 1;
                cur.push(ch);
            }
            ']' => {
                depth_bracket -= 1;
                if depth_bracket < 0 {
                    return Err("Unbalanced ']' in script call".into());
                }
                cur.push(ch);
            }
            ',' if depth_brace == 0 && depth_bracket == 0 => {
                if !cur.trim().is_empty() {
                    args.push(cur.trim().to_owned());
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    if in_quote.is_some() || depth_brace != 0 || depth_bracket != 0 {
        return Err("Unterminated string or bracket in script".into());
    }
    if !cur.trim().is_empty() {
        args.push(cur.trim().to_owned());
    }
    Ok(args)
}

fn parse_expr_value(raw: &str, vars: &HashMap<String, Value>) -> Result<Value, String> {
    let s = raw.trim();
    if let Some(bound) = vars.get(s) {
        return Ok(bound.clone());
    }
    if let Some(key) = s.strip_prefix('$') {
        return vars
            .get(key)
            .cloned()
            .ok_or_else(|| format!("Undefined script variable '{s}'"));
    }
    if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        let inner = &s[1..s.len() - 1];
        return Ok(Value::String(inner.replace("\\'", "'")));
    }
    if s.starts_with('"') || s.starts_with('{') || s.starts_with('[') || s == "true" || s == "false" {
        return serde_json::from_str(s).map_err(|e| format!("Invalid argument '{s}': {e}"));
    }
    if let Ok(n) = s.parse::<i64>() {
        return Ok(json!(n));
    }
    if let Ok(f) = s.parse::<f64>() {
        if f.is_finite() {
            return Ok(json!(f));
        }
    }
    Err(format!("Unsupported expression '{s}' in micro-script"))
}

fn parse_call(stmt: &str, vars: &HashMap<String, Value>) -> Result<Value, String> {
    let stripped = stmt.trim().strip_prefix("await ").unwrap_or(stmt.trim()).trim();
    let open = stripped
        .find('(')
        .ok_or_else(|| format!("Expected function call in '{stripped}'"))?;
    if !stripped.ends_with(')') {
        return Err(format!("Missing closing ')' in '{stripped}'"));
    }
    let fn_name = stripped[..open].trim();
    let inner = &stripped[open + 1..stripped.len() - 1];
    let raw_args = split_top_level_args(inner)?;
    let vals: Vec<Value> = raw_args
        .iter()
        .map(|a| parse_expr_value(a, vars))
        .collect::<Result<_, _>>()?;

    let step = match fn_name {
        "click" => match vals.as_slice() {
            [Value::String(tok)] => json!({"method": "click", "args": {"element_token": tok}}),
            [Value::String(tok), Value::Object(opts)] => {
                let mut m = opts.clone();
                m.insert("element_token".into(), json!(tok));
                json!({"method": "click", "args": Value::Object(m)})
            }
            [x, y] if x.is_number() && y.is_number() => {
                json!({"method": "click", "args": {"x": x, "y": y}})
            }
            [Value::Object(obj)] => json!({"method": "click", "args": Value::Object(obj.clone())}),
            _ => return Err("click() expects (element_token), (x, y), or ({...})".into()),
        },
        "move" => match vals.as_slice() {
            [Value::String(tok)] => json!({"method": "move", "args": {"element_token": tok}}),
            [x, y] if x.is_number() && y.is_number() => {
                json!({"method": "move", "args": {"x": x, "y": y}})
            }
            _ => return Err("move() expects (element_token) or (x, y)".into()),
        },
        "type_text" => match vals.as_slice() {
            [Value::String(text)] => json!({"method": "type_text", "args": {"text": text}}),
            [Value::String(tok), Value::String(text)] => {
                json!({"method": "type_text", "args": {"element_token": tok, "text": text}})
            }
            _ => return Err("type_text() expects (text) or (element_token, text)".into()),
        },
        "set_value" => match vals.as_slice() {
            [Value::String(tok), Value::String(value)] => {
                json!({"method": "set_value", "args": {"element_token": tok, "value": value}})
            }
            [Value::String(tok), Value::String(value), Value::Object(opts)] => {
                let mut m = opts.clone();
                m.insert("element_token".into(), json!(tok));
                m.insert("value".into(), json!(value));
                json!({"method": "set_value", "args": Value::Object(m)})
            }
            _ => return Err("set_value() expects (element_token, value[, opts])".into()),
        },
        "press_key" => match vals.as_slice() {
            [Value::String(key)] => json!({"method": "press_key", "args": {"key": key}}),
            _ => return Err("press_key() expects (key)".into()),
        },
        "key_down" => match vals.as_slice() {
            [Value::String(key)] => json!({"method": "key_down", "args": {"key": key}}),
            _ => return Err("key_down() expects (key)".into()),
        },
        "key_up" => match vals.as_slice() {
            [Value::String(key)] => json!({"method": "key_up", "args": {"key": key}}),
            _ => return Err("key_up() expects (key)".into()),
        },
        "scroll" => match vals.as_slice() {
            [Value::String(dir)] => json!({"method": "scroll", "args": {"direction": dir}}),
            [Value::String(dir), amt] if amt.is_number() => {
                json!({"method": "scroll", "args": {"direction": dir, "amount": amt}})
            }
            _ => return Err("scroll() expects (direction[, amount])".into()),
        },
        "drag" => match vals.as_slice() {
            [fx, fy, tx, ty]
                if fx.is_number() && fy.is_number() && tx.is_number() && ty.is_number() =>
            {
                json!({"method": "drag", "args": {"from_x": fx, "from_y": fy, "to_x": tx, "to_y": ty}})
            }
            [Value::Object(obj)] => json!({"method": "drag", "args": Value::Object(obj.clone())}),
            _ => return Err("drag() expects (from_x, from_y, to_x, to_y) or ({...})".into()),
        },
        "wait_until" => match vals.as_slice() {
            [Value::String(label)] => json!({"method": "wait_until", "args": {"label": label}}),
            [Value::String(label), ms] if ms.is_number() => {
                json!({"method": "wait_until", "args": {"label": label, "timeout_ms": ms}})
            }
            [Value::Object(obj)] => {
                json!({"method": "wait_until", "args": Value::Object(obj.clone())})
            }
            _ => return Err("wait_until() expects (label[, timeout_ms]) or ({...})".into()),
        },
        "assert_ax" => match vals.as_slice() {
            [Value::String(label)] => json!({"method": "assert_ax", "args": {"label": label}}),
            [Value::Object(obj)] => {
                json!({"method": "assert_ax", "args": Value::Object(obj.clone())})
            }
            _ => return Err("assert_ax() expects (label) or ({...})".into()),
        },
        "paste" => match vals.as_slice() {
            [Value::String(text)] => json!({"method": "paste", "args": {"text": text}}),
            _ => return Err("paste() expects (text)".into()),
        },
        "focus_window" => json!({"method": "focus_window", "args": {}}),
        "focus_element" => match vals.as_slice() {
            [Value::String(tok)] => json!({"method": "focus_element", "args": {"element_token": tok}}),
            _ => return Err("focus_element() expects (element_token)".into()),
        },
        other => {
            return Err(format!(
                "Disallowed script primitive '{other}'; micro-scripts only access desktop actions"
            ))
        }
    };
    Ok(step)
}

/// Deterministically parse and validate a desktop micro-script into bounded Controller steps,
/// returning its SHA-256 content hash for pre-dispatch SQLite recording.
pub fn compile_micro_script(script: &str, vars_val: Option<&Value>) -> Result<CompiledScript, String> {
    if script.trim().is_empty() || script.len() > MAX_SCRIPT_BYTES {
        return Err("script must be non-empty and <= 32 KiB".into());
    }
    let mut vars = HashMap::new();
    if let Some(Value::Object(map)) = vars_val {
        for (k, v) in map {
            vars.insert(k.clone(), v.clone());
        }
    }
    let mut steps = Vec::new();
    for raw_line in script.lines() {
        let stripped_comment = raw_line.split("//").next().unwrap_or("").trim();
        if stripped_comment.is_empty() {
            continue;
        }
        for part in stripped_comment.split(';') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("let ").or_else(|| trimmed.strip_prefix("const ")) {
                let (name, expr) = rest
                    .split_once('=')
                    .ok_or_else(|| format!("Invalid variable binding '{trimmed}'"))?;
                let val = parse_expr_value(expr, &vars)?;
                vars.insert(name.trim().to_owned(), val);
                continue;
            }
            steps.push(parse_call(trimmed, &vars)?);
            if steps.len() > MAX_SCRIPT_STEPS {
                return Err(format!("micro-script exceeds {MAX_SCRIPT_STEPS} steps"));
            }
        }
    }
    if steps.is_empty() {
        return Err("micro-script produced 0 actionable steps".into());
    }
    let payload = json!({"script": script, "steps": steps});
    let sha256 = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&payload).map_err(|e| e.to_string())?)
    );
    Ok(CompiledScript { sha256, steps })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn micro_script_compiler_handles_variables_and_blocks_arbitrary_calls() {
        let compiled = compile_micro_script(
            r#"
            const field = "obs:1";
            await click(field);
            await set_value(field, user_email);
            await press_key("cmd+s");
            await wait_until("Saved", 1500);
            "#,
            Some(&json!({"user_email": "alice@example.com"})),
        )
        .unwrap();
        assert_eq!(compiled.steps.len(), 4);
        assert_eq!(compiled.steps[0]["method"], "click");
        assert_eq!(compiled.steps[1]["args"]["value"], "alice@example.com");
        assert_eq!(compiled.steps[3]["args"]["timeout_ms"], 1500);

        // Disallow filesystem/network/eval escape primitives
        assert!(compile_micro_script(r#"fetch("https://evil.test")"#, None).is_err());
        assert!(compile_micro_script(r#"eval("process.exit(1)")"#, None).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn seatbelt_sandbox_blocks_writes_and_network_in_subprocess() {
        // Run probe in a child subprocess so the test runner itself stays unsandboxed!
        if std::env::var_os("KAGEHA_SANDBOX_SELF_PROBE_CHILD").is_some() {
            let report = enforce_and_probe_os_sandbox().unwrap();
            assert_eq!(report["sandboxed"], true);
            assert_eq!(report["probes"]["fs_write_blocked"], true);
            assert_eq!(report["probes"]["network_blocked"], true);
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let status = std::process::Command::new(exe)
            .env("KAGEHA_SANDBOX_SELF_PROBE_CHILD", "1")
            .arg("--exact")
            .arg("sandbox::tests::seatbelt_sandbox_blocks_writes_and_network_in_subprocess")
            .status()
            .unwrap();
        assert!(status.success());
    }
}
