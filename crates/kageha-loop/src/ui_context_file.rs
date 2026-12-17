//! Two-layer editable working context (`workspace/.kageha/context.jsonl`) for Lean mode.
//!
//! `native-chats.sqlite` remains the immutable user-facing transcript rendered by the web UI.
//! In Lean mode, this module materializes the model's working context as line-delimited JSON
//! (one message object per line) inside the task workspace. The model can inspect, summarize,
//! or prune older lines directly via `read_file`, `edit_file`, or `shell`. Before each model
//! call, Kageha validates any edits and reloads the working context (rolling back cleanly on
//! invalid JSON or broken `tool_call_id` pairing, returning the concrete error to the model).

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub(crate) const RELATIVE_PATH: &str = ".kageha/context.jsonl";
pub(crate) const INVALID_RELATIVE_PATH: &str = ".kageha/context.jsonl.invalid";
const BACKUP_RELATIVE_PATH: &str = ".kageha/context.jsonl.last_good";

#[derive(Default)]
struct SyncState {
    last_written_hash: Option<String>,
    last_written_bytes: Option<Vec<u8>>,
    last_seen_len: usize,
    last_accepted_bytes: Option<Vec<u8>>,
    edited_pending: bool,
    last_archive_rel: Option<String>,
}

pub(crate) struct ContextFile {
    path: PathBuf,
    backup_path: PathBuf,
    invalid_path: PathBuf,
    state: Mutex<SyncState>,
}

impl ContextFile {
    pub(crate) fn for_workspace(workspace: &Path) -> Self {
        Self {
            path: workspace.join(RELATIVE_PATH),
            backup_path: workspace.join(BACKUP_RELATIVE_PATH),
            invalid_path: workspace.join(INVALID_RELATIVE_PATH),
            state: Mutex::new(SyncState::default()),
        }
    }

    /// Synchronize `messages` with `workspace/.kageha/context.jsonl` before a model call.
    ///
    /// - Ephemeral `[meter]` messages are never persisted to the file.
    /// - If the model edited `context.jsonl` since the last sync and it validates cleanly,
    ///   `*messages` is updated to the edited working context plus any newly produced
    ///   messages from the step that just finished.
    /// - If the model produced invalid JSON or orphaned tool calls, the last valid snapshot
    ///   is restored, the invalid edit is saved separately, and a concrete error is returned.
    pub(crate) fn sync_and_reload(&self, messages: &mut Vec<Value>) -> Option<String> {
        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(_) => return Some("context.jsonl synchronization lock unavailable".into()),
        };

        // Separate any trailing ephemeral `[meter]` message.
        let meter = if messages.last().is_some_and(is_meter_message) {
            messages.pop()
        } else {
            None
        };

        let result = self.sync_inner(&mut guard, messages);

        if let Some(m) = meter {
            messages.push(m);
        }
        result
    }

    /// Archive the current `.kageha/context.jsonl` before overflow compaction so raw turns
    /// remain inspectable under `.kageha/context.archive.<ms>.jsonl`.
    pub(crate) fn archive_before_trim(&self) -> Option<String> {
        let bytes = std::fs::read(&self.path).ok()?;
        if bytes.is_empty() {
            return None;
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let rel = format!(".kageha/context.archive.{stamp}.jsonl");
        let dest = self.path.parent()?.join(format!("context.archive.{stamp}.jsonl"));
        let tmp = dest.with_extension("jsonl.tmp");
        std::fs::write(&tmp, &bytes).ok()?;
        std::fs::rename(&tmp, &dest).ok()?;
        if let Ok(mut state) = self.state.lock() {
            state.last_archive_rel = Some(rel.clone());
        }
        Some(rel)
    }

    /// Take the relative path of the most recent overflow archive (once), if one was created.
    pub(crate) fn take_archive_rel(&self) -> Option<String> {
        self.state.lock().ok()?.last_archive_rel.take()
    }

    /// Mark the current `context.jsonl` snapshot as accepted by the model provider
    /// without redundantly re-reading the file from disk when we already hold the synced bytes.
    pub(crate) fn mark_accepted(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.edited_pending = false;
            if let Some(bytes) = state.last_written_bytes.clone().or_else(|| std::fs::read(&self.path).ok()) {
                state.last_accepted_bytes = Some(bytes);
            }
        }
    }

    fn record_written(state: &mut SyncState, hash: String, bytes: Vec<u8>, len: usize) {
        state.last_written_hash = Some(hash);
        state.last_written_bytes = Some(bytes);
        state.last_seen_len = len;
    }

    /// If the model edited `context.jsonl` and the provider rejected the transcript,
    /// restore the last provider-accepted snapshot and return its messages for retry.
    pub(crate) fn rollback_after_rejection(&self) -> Option<Vec<Value>> {
        let mut state = self.state.lock().ok()?;
        if !state.edited_pending {
            return None;
        }
        let prev = state.last_accepted_bytes.clone()?;
        state.edited_pending = false;
        if let Ok(bad) = std::fs::read(&self.path) {
            let _ = std::fs::write(&self.invalid_path, bad);
        }
        let restored = parse_and_validate(&prev).ok()?;
        if let Ok((hash, bytes)) = self.write_atomic(&restored) {
            Self::record_written(&mut state, hash, bytes, restored.len());
        }
        Some(restored)
    }

    /// Persist a final text-only assistant reply so the next turn in this chat sees it
    /// in `.kageha/context.jsonl` even when no follow-up tool call triggers another sync.
    pub(crate) fn record_final_reply(&self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let bytes = state.last_written_bytes.clone().or_else(|| std::fs::read(&self.path).ok());
        let Some(bytes) = bytes else { return };
        let Ok(mut existing) = parse_and_validate(&bytes) else {
            return;
        };
        let reply_msg = serde_json::json!({"role":"assistant","content":text});
        if existing.last() != Some(&reply_msg) {
            existing.push(reply_msg);
            if let Ok((hash, written)) = self.write_atomic(&existing) {
                Self::record_written(&mut state, hash, written, existing.len());
            }
        }
    }

    fn sync_inner(&self, state: &mut SyncState, messages: &mut Vec<Value>) -> Option<String> {
        let on_disk = std::fs::read(&self.path).ok();
        let disk_hash = on_disk.as_deref().map(sha256_hex);

        if state.last_written_hash.is_none() {
            // First step of this turn: if an existing valid `context.jsonl` exists from an
            // earlier turn in this chat, preserve its model-pruned history and append any
            // newer messages produced since the last synced message (including the prior
            // turn's assistant reply and the new user message).
            let mut edit_error = None;
            if let Some(bytes) = on_disk.as_deref() {
                match parse_and_validate(bytes) {
                    Err(error) => {
                        edit_error = Some(self.invalid_edit(error, Some(bytes)));
                    }
                    Ok(mut existing) => {
                        let anchor = existing
                            .iter()
                            .rev()
                            .find(|m| m["role"] != "system")
                            .and_then(|last| messages.iter().rposition(|m| m == last));
                        if let Some(idx) = anchor {
                            existing.extend(messages[idx + 1..].iter().cloned());
                        } else if let Some(latest_user_idx) =
                            messages.iter().rposition(|m| m["role"] == "user")
                        {
                            let latest_user = &messages[latest_user_idx];
                            let already_tail = existing
                                .iter()
                                .rev()
                                .find(|m| m["role"] == "user")
                                .is_some_and(|m| m == latest_user);
                            if !already_tail {
                                // If existing didn't record the prior turn's final assistant reply,
                                // include it before the new user turn.
                                if latest_user_idx > 0
                                    && messages[latest_user_idx - 1]["role"] == "assistant"
                                    && existing.last().is_some_and(|m| m["role"] != "assistant")
                                {
                                    existing.push(messages[latest_user_idx - 1].clone());
                                }
                                existing.extend(messages[latest_user_idx..].iter().cloned());
                            }
                        }
                        // Ensure leading system instructions from the current turn stay current.
                        let current_sys: Vec<Value> = messages
                            .iter()
                            .take_while(|m| m["role"] == "system")
                            .cloned()
                            .collect();
                        let rest: Vec<Value> = existing
                            .into_iter()
                            .skip_while(|m| m["role"] == "system")
                            .collect();
                        let mut merged = current_sys;
                        merged.extend(rest);
                        *messages = merged;
                    }
                }
            }
            match self.write_atomic(messages) {
                Ok((hash, bytes)) => Self::record_written(state, hash, bytes, messages.len()),
                Err(error) => return Some(format!("{}context.jsonl snapshot failed: {error}",
                    edit_error.map(|error| format!("{error}; ")).unwrap_or_default())),
            }
            return edit_error;
        }

        // Subsequent step in the same turn.
        let edited = disk_hash.as_deref() != state.last_written_hash.as_deref();
        if !edited {
            // Model did not edit the file; sync any new messages produced since last step.
            if messages.len() != state.last_seen_len {
                if let Ok((hash, bytes)) = self.write_atomic(messages) {
                    Self::record_written(state, hash, bytes, messages.len());
                }
            }
            return None;
        }

        // The file changed on disk — validate the model's edits.
        let parsed = match on_disk.as_deref() {
            Some(bytes) => parse_and_validate(bytes),
            None => Err("context.jsonl was deleted".into()),
        };
        match parsed {
            Ok(mut edited_msgs) => {
                // Append any newly produced messages from the step that just finished
                // (for example, the `edit_file` / `shell` tool call + result that edited this file)
                // so the active tool-call/result pair stays intact for the provider.
                if state.last_seen_len < messages.len() {
                    for msg in &messages[state.last_seen_len..] {
                        if edited_msgs.last() != Some(msg) {
                            edited_msgs.push(msg.clone());
                        }
                    }
                }
                // Re-validate after appending tail messages just in case.
                if let Err(err) = validate_messages(&edited_msgs) {
                    let error = self.invalid_edit(err, on_disk.as_deref());
                    self.restore_snapshot(state, messages);
                    return Some(error);
                }
                *messages = edited_msgs;
                if let Ok((hash, bytes)) = self.write_atomic(messages) {
                    Self::record_written(state, hash, bytes, messages.len());
                    state.edited_pending = true;
                }
                None
            }
            Err(err) => {
                let error = self.invalid_edit(err, on_disk.as_deref());
                self.restore_snapshot(state, messages);
                Some(error)
            }
        }
    }

    fn invalid_edit(&self, error: String, bytes: Option<&[u8]>) -> String {
        let snapshot = match bytes.map(|bytes| std::fs::write(&self.invalid_path, bytes)) {
            Some(Ok(())) => format!("Invalid edit saved at {INVALID_RELATIVE_PATH}."),
            Some(Err(error)) => format!("Could not save invalid edit: {error}."),
            None => "The working context file is missing.".into(),
        };
        format!("{RELATIVE_PATH}: {error}. Continuing with the last valid working context. {snapshot}")
    }

    fn write_atomic(&self, messages: &[Value]) -> io::Result<(String, Vec<u8>)> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let has_inline_image = messages.iter().any(|msg| {
            msg["content"].as_array().is_some_and(|parts| {
                parts.iter().any(|p| p["type"] == "image_url")
            })
        });
        let persisted_owned;
        let to_persist: &[Value] = if has_inline_image {
            let mut snapshot = messages.to_vec();
            crate::native_chat::prune_old_inline_images_over(&mut snapshot, 0, 0);
            persisted_owned = snapshot;
            &persisted_owned
        } else {
            messages
        };
        let mut buf = String::new();
        for msg in to_persist {
            if is_meter_message(msg) {
                continue;
            }
            let line = serde_json::to_string(msg).map_err(io::Error::other)?;
            buf.push_str(&line);
            buf.push('\n');
        }
        let bytes = buf.into_bytes();
        let tmp = self.path.with_extension("jsonl.tmp");
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, &self.path)?;
        let _ = std::fs::write(&self.backup_path, &bytes);
        Ok((sha256_hex(&bytes), bytes))
    }

    fn restore_snapshot(&self, state: &mut SyncState, messages: &[Value]) {
        // Keep new tool call/result pairs as well as the last valid history.
        if let Ok((hash, bytes)) = self.write_atomic(messages) {
            Self::record_written(state, hash, bytes, messages.len());
            return;
        }
        if let Ok(bytes) = std::fs::read(&self.backup_path) {
            let _ = std::fs::write(&self.path, &bytes);
            state.last_written_hash = Some(sha256_hex(&bytes));
            state.last_written_bytes = Some(bytes);
        }
    }
}

fn is_meter_message(msg: &Value) -> bool {
    msg["role"] == "system"
        && msg["content"]
            .as_str()
            .is_some_and(|c| c.starts_with("[meter] "))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

pub(crate) fn parse_and_validate(bytes: &[u8]) -> Result<Vec<Value>, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "context.jsonl is not valid UTF-8".to_owned())?;
    let mut messages = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .map_err(|e| format!("line {}: invalid JSON ({e})", idx + 1))?;
        messages.push(value);
    }
    validate_messages(&messages)?;
    Ok(messages)
}

fn validate_messages(messages: &[Value]) -> Result<(), String> {
    if messages.is_empty() {
        return Err("context.jsonl cannot be empty".into());
    }
    let mut seen_user = false;
    let mut seen_call_ids = HashSet::new();
    let mut pending = HashSet::new();
    for (idx, msg) in messages.iter().enumerate() {
        let Some(obj) = msg.as_object() else {
            return Err(format!("line {}: message must be a JSON object", idx + 1));
        };
        let Some(role) = obj.get("role").and_then(Value::as_str) else {
            return Err(format!("line {}: missing string role", idx + 1));
        };
        if role != "tool" && !pending.is_empty() {
            return Err(format!("line {}: missing tool result for {:?}", idx + 1, pending));
        }
        if obj.get("content").is_some_and(|content| !content.is_null() && !content.is_string() && !content.is_array()) {
            return Err(format!("line {}: content must be text, content parts, or null", idx + 1));
        }
        match role {
            "system" => {}
            "user" => seen_user = true,
            "assistant" => {
                if let Some(calls) = obj.get("tool_calls") {
                    let calls: Vec<kageha_core::contracts::execution::ToolCall> =
                        serde_json::from_value(calls.clone())
                            .map_err(|error| format!("line {}: invalid tool_calls ({error})", idx + 1))?;
                    for call in calls {
                        call.validate().map_err(|error| format!("line {}: {error}", idx + 1))?;
                        if !seen_call_ids.insert(call.id.clone()) {
                            return Err(format!("line {}: duplicate tool call id {:?}", idx + 1, call.id));
                        }
                        pending.insert(call.id);
                    }
                }
            }
            "tool" => {
                let Some(id) = obj.get("tool_call_id").and_then(Value::as_str) else {
                    return Err(format!("line {}: tool message missing tool_call_id", idx + 1));
                };
                if !pending.remove(id) {
                    return Err(format!("line {}: orphaned tool_call_id {id:?}", idx + 1));
                }
            }
            other => return Err(format!("line {}: unsupported role {other:?}", idx + 1)),
        }
    }
    if !pending.is_empty() {
        return Err(format!("missing tool results for {pending:?}"));
    }
    if !seen_user {
        return Err("context.jsonl must retain at least one user message".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn materializes_and_reloads_model_pruned_context_preserving_new_tool_pair() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ContextFile::for_workspace(dir.path());
        let mut msgs = vec![
            json!({"role":"system","content":"Environment: lean"}),
            json!({"role":"user","content":"Check logs"}),
            json!({"role":"assistant","content":"","tool_calls":[{"id":"c1","name":"shell","arguments":{}}]}),
            json!({"role":"tool","tool_call_id":"c1","content":"huge old output"}),
            json!({"role":"system","content":"[meter] step=1/40"}),
        ];

        assert_eq!(ctx.sync_and_reload(&mut msgs), None);
        let file = dir.path().join(RELATIVE_PATH);
        let written = std::fs::read_to_string(&file).unwrap();
        assert!(!written.contains("[meter]"), "meter must stay ephemeral");
        assert!(written.contains("huge old output"));

        // Simulate the model pruning the old c1 tool pair from context.jsonl via edit_file.
        let pruned = format!(
            "{}\n{}\n",
            json!({"role":"system","content":"Environment: lean"}),
            json!({"role":"user","content":"Check logs"}),
        );
        std::fs::write(&file, pruned).unwrap();

        // Next step arrives with the edit_file tool call + result appended in memory.
        msgs.pop(); // old meter
        msgs.push(json!({"role":"assistant","content":"","tool_calls":[{"id":"c2","name":"edit_file","arguments":{}}]}));
        msgs.push(json!({"role":"tool","tool_call_id":"c2","content":"ok"}));
        msgs.push(json!({"role":"system","content":"[meter] step=2/40"}));

        assert_eq!(ctx.sync_and_reload(&mut msgs), None);
        assert_eq!(msgs.len(), 5); // sys, user, c2 assistant, c2 tool, meter
        assert!(!msgs.iter().any(|m| m["tool_call_id"] == "c1"));
        assert!(msgs.iter().any(|m| m["tool_call_id"] == "c2"));
    }

    #[test]
    fn invalid_edit_or_orphaned_tool_result_rolls_back_and_reports_error() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ContextFile::for_workspace(dir.path());
        let mut msgs = vec![
            json!({"role":"system","content":"Environment: lean"}),
            json!({"role":"user","content":"Hello"}),
        ];
        assert_eq!(ctx.sync_and_reload(&mut msgs), None);

        // Corrupt JSON
        let file = dir.path().join(RELATIVE_PATH);
        std::fs::write(&file, "{not json}\n").unwrap();
        let err = ctx.sync_and_reload(&mut msgs).expect("expected parse error");
        assert!(err.contains("invalid JSON"));
        assert_eq!(msgs.len(), 2);

        // Orphaned tool_call_id
        let orphaned = format!(
            "{}\n{}\n",
            json!({"role":"user","content":"Hello"}),
            json!({"role":"tool","tool_call_id":"missing","content":"oops"}),
        );
        std::fs::write(&file, orphaned).unwrap();
        let err = ctx.sync_and_reload(&mut msgs).expect("expected pairing error");
        assert!(err.contains("orphaned tool_call_id"));
        // Backup restored so next call is clean
        assert_eq!(ctx.sync_and_reload(&mut msgs), None);
    }

    #[test]
    fn invalid_edits_keep_new_tool_pairs_in_the_fallback_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ContextFile::for_workspace(dir.path());
        let mut messages = vec![json!({"role":"user","content":"edit context"})];
        assert_eq!(ctx.sync_and_reload(&mut messages), None);
        std::fs::write(dir.path().join(RELATIVE_PATH), "invalid JSON").unwrap();
        messages.extend([
            json!({"role":"assistant","tool_calls":[{"id":"edit","name":"edit_file","arguments":{}}]}),
            json!({"role":"tool","tool_call_id":"edit","content":"edited"}),
        ]);
        assert!(ctx.sync_and_reload(&mut messages).unwrap().contains("invalid JSON"));
        let saved = parse_and_validate(&std::fs::read(dir.path().join(RELATIVE_PATH)).unwrap()).unwrap();
        assert_eq!(saved, messages);
    }

    #[test]
    fn invalid_existing_context_is_reported_and_preserved_on_a_new_turn() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(RELATIVE_PATH);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        for invalid in ["{bad json}", r#"{"role":"invalid","content":"x"}"#] {
            std::fs::write(&file, invalid).unwrap();
            let ctx = ContextFile::for_workspace(dir.path());
            let mut messages = vec![json!({"role":"user","content":"hello"})];
            let error = ctx.sync_and_reload(&mut messages).unwrap();
            assert!(error.contains("line 1:"), "{error}");
            assert!(error.contains(INVALID_RELATIVE_PATH));
            assert_eq!(std::fs::read_to_string(dir.path().join(INVALID_RELATIVE_PATH)).unwrap(), invalid);
            assert_eq!(parse_and_validate(&std::fs::read(&file).unwrap()).unwrap(), messages);
        }
    }

    #[test]
    fn schema_and_tool_pairing_errors_are_concrete() {
        for (lines, expected) in [
            (vec![json!({"role":"user","content":42})], "content must be"),
            (vec![json!({"role":"user"}), json!({"role":"assistant","tool_calls":{}})], "invalid tool_calls"),
            (vec![json!({"role":"user"}), json!({"role":"assistant","tool_calls":[{"id":"x","name":"shell","arguments":{}}]})], "missing tool results"),
            (vec![json!({"role":"user"}), json!({"role":"assistant","tool_calls":[{"id":"x","name":"shell","arguments":{}}]}),
                json!({"role":"tool","tool_call_id":"x"}), json!({"role":"tool","tool_call_id":"x"})], "orphaned tool_call_id"),
        ] {
            let text = lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
            let error = parse_and_validate(text.as_bytes()).unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn persists_pruned_history_across_subsequent_turns_in_same_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(RELATIVE_PATH);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            format!(
                "{}\n{}\n{}\n",
                json!({"role":"system","content":"old sys"}),
                json!({"role":"user","content":"Turn 1 summary"}),
                json!({"role":"assistant","content":"Done 1"}),
            ),
        )
        .unwrap();

        let ctx = ContextFile::for_workspace(dir.path());
        let mut msgs = vec![
            json!({"role":"system","content":"new sys"}),
            json!({"role":"user","content":"Full raw turn 1 from sqlite"}),
            json!({"role":"assistant","content":"Full raw reply 1 from sqlite"}),
            json!({"role":"user","content":"Turn 2 question"}),
        ];
        assert_eq!(ctx.sync_and_reload(&mut msgs), None);
        assert_eq!(msgs[0]["content"], "new sys");
        assert_eq!(msgs[1]["content"], "Turn 1 summary");
        assert_eq!(msgs[2]["content"], "Done 1");
        assert_eq!(msgs[3]["content"], "Turn 2 question");
    }

    #[test]
    fn preserves_prior_turn_assistant_reply_across_turns() {
        let dir = tempfile::tempdir().unwrap();
        let turn1 = ContextFile::for_workspace(dir.path());
        let mut t1_msgs = vec![
            json!({"role":"system","content":"sys"}),
            json!({"role":"user","content":"First UI message"}),
        ];
        assert_eq!(turn1.sync_and_reload(&mut t1_msgs), None);
        turn1.record_final_reply("Native UI answer");

        let turn2 = ContextFile::for_workspace(dir.path());
        let mut t2_msgs = vec![
            json!({"role":"system","content":"sys"}),
            json!({"role":"user","content":"First UI message"}),
            json!({"role":"assistant","content":"Native UI answer"}),
            json!({"role":"user","content":"Slow UI message"}),
        ];
        assert_eq!(turn2.sync_and_reload(&mut t2_msgs), None);
        assert!(t2_msgs
            .iter()
            .any(|m| m["role"] == "assistant" && m["content"] == "Native UI answer"));
        assert!(t2_msgs
            .iter()
            .any(|m| m["role"] == "user" && m["content"] == "Slow UI message"));
    }
}
