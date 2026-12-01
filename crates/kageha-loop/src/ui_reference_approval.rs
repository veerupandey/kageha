use crate::{
    ui_uploads::MAX_PAST_FILES,
    webui::{self, Database},
};
use regex::Regex;
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::{io, sync::LazyLock};

fn required_count(message: &str) -> Option<usize> {
    static EARLIER_FILES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?ix)
        \A\s*(?:(?:can|could|would)\s+you\s+)?(?:please\s+)?
        (?:use|reuse|bring(?:\s+in)?|attach|import|copy)\s+
        (?:(?:me|all|the|my|our|these|those)\s+){0,3}
        (?P<count>both|two|three|four|five|six|seven|eight|[2-8])\s+
        (?:(?:approved|saved|verified|original|exact|different|existing|matching|campaign|matcha|scene|
            motion|packaging|product|visual|source|reference|earlier|older|prior|previous)\s+){0,5}
        (?:files|references|photos|images|pictures|screenshots|clips|videos|attachments)\s+
        (?:from\s+(?:(?:the|our|my|your|those|an?)\s+)?
            (?:(?:earlier|previous|prior|past|older|other|another)\s+(?:chats?|conversations?)\b
              |(?P<shorthand>earlier|before)\b)
          |(?:that\s+)?(?:i|we)\s+(?:already\s+)?(?:sent|shared|uploaded)\s+(?:you\s+)?(?:earlier|before)\b)
    ").expect("valid earlier-file request pattern")
    });
    static SHORTHAND_END: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\A(?:$|[.,!?;:]|\s+(?:for|and|but|with|into|as|to)\b)")
            .expect("valid earlier-file shorthand ending")
    });
    static MULTIPLE_EARLIER_COUNTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?ix)
        \b(?:and|plus|also|instead)\s+(?:the\s+|all\s+)?
        (?:one|both|two|three|four|five|six|seven|eight|[1-8])\b
        [^.!?;]{0,100}\b(?:earlier|previous|prior|past|before|older|another)\b
    ",
        )
        .expect("valid multiple earlier-file count pattern")
    });

    // The first instruction is the saved owner request. Later paragraphs can
    // contain gateway context, pasted quotes, or historical instructions.
    let first = message.lines().next()?.trim();
    if first.len() > 2048 {
        return None;
    }
    let found = EARLIER_FILES.captures(first)?;
    let tail = &first[found.get(0)?.end()..];
    if found.name("shorthand").is_some() && !SHORTHAND_END.is_match(tail)
        || MULTIPLE_EARLIER_COUNTS.is_match(tail)
    {
        return None;
    }
    let count = match found.name("count")?.as_str().to_ascii_lowercase().as_str() {
        "both" | "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        digit => digit.parse().ok()?,
    };
    (count <= MAX_PAST_FILES).then_some(count)
}

fn split_response(state: &Value, call_id: &str) -> bool {
    if call_id.is_empty() {
        return false;
    }
    let Some(dispatched) = state["dispatched"].as_array() else {
        return false;
    };
    let attachments = || {
        dispatched.iter().filter(|call| {
            call["effect"] == "action"
                && matches!(
                    call["name"].as_str(),
                    Some("attach_past_files" | "attach_past_file")
                )
        })
    };
    attachments().any(|call| call["id"] == call_id) && attachments().take(2).count() > 1
}

/// Validate before creating an approval or copying any earlier file. A rejected
/// selection lets the current turn combine its exact selections and try again.
pub(crate) fn validate_reference_approval(
    db: &Database,
    chat: &str,
    turn: &str,
    call_id: &str,
    selection_len: usize,
) -> io::Result<()> {
    let connection = db
        .lock()
        .map_err(|_| io::Error::other("Database unavailable"))?;
    let current = connection
        .query_row(
            &format!(
                "SELECT request_id,message FROM native_chat_turns WHERE chat_id=? AND status IN {}",
                crate::ui_turn_resume::LIVE_STATUSES
            ),
            [chat],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(io::Error::other)?;
    if let Some(count) = current
        .filter(|(request, _)| webui::turn_id(chat, request) == turn)
        .and_then(|(_, message)| required_count(&message))
        .filter(|count| selection_len < *count)
    {
        return Err(io::Error::other(format!("The owner requested {count} files from earlier chats. Use one attach_past_files call with the exact versions of the full set, including any of those versions already in this chat. No files were copied.")));
    }
    let checkpoint: Option<String> = connection
        .query_row(
            "SELECT state FROM ui_turn_checkpoints WHERE turn_id=? AND step='tools_dispatched'
         AND phase IN ('dispatching','blocked_dispatching')",
            [turn],
            |row| row.get(0),
        )
        .optional()
        .map_err(io::Error::other)?;
    if let Some(state) = checkpoint {
        let state: Value = serde_json::from_str(&state).map_err(io::Error::other)?;
        if split_response(&state, call_id) {
            return Err(io::Error::other("Combine the exact filenames and versions from these separate reference calls in one attach_past_files call. The split calls do not copy files or ask for approval."));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{params, Connection};
    use serde_json::json;

    #[test]
    fn explicit_earlier_count_is_distinct_from_current_or_quoted_context() {
        for (message,count) in [
            ("Use the two approved campaign references from earlier", Some(2)),
            ("Use all 3 files from our earlier chats.", Some(3)),
            ("Can you please bring in both files from another chat?", Some(2)),
            ("Use six images that I already uploaded earlier", Some(6)),
            ("Use two images from our earlier chats and one from this chat", Some(2)),
            ("Use two images and one clip from an earlier chat", None),
            ("Use two images from an earlier chat and three from a previous conversation", None),
            ("Use two images from earlier and three from before", None),
            ("Use two images from this chat and one from another chat", None),
            ("Use at least two files from earlier chats", None),
            ("Use nine files from earlier chats", None),
            ("Use two files from an earlier draft", None),
            ("Use whatever photos you need.\n\nUse the two approved campaign references from earlier", None),
            ("> Use two files from earlier chats", None),
        ] {
            assert_eq!(required_count(message),count,"{message}");
        }
    }

    #[test]
    fn guard_uses_exact_running_turn_and_only_dispatched_reference_actions() {
        let db =
            crate::agent_host::DatabaseState::open(Connection::open_in_memory().unwrap()).unwrap();
        let turn = webui::turn_id("chat", "request");
        let other = webui::turn_id("chat", "older");
        {
            let connection = db.lock().unwrap();
            connection.execute_batch("CREATE TABLE native_chat_turns(chat_id TEXT,request_id TEXT,message TEXT,status TEXT);
              INSERT INTO native_chat_turns VALUES('chat','request','Use two files from earlier chats','running');
              INSERT INTO native_chat_turns VALUES('chat','older','Use three files from earlier chats','completed');").unwrap();
            crate::ui_job_controls::initialize(&connection).unwrap();
        }
        let validate =
            |turn, call, files| validate_reference_approval(&db, "chat", turn, call, files);
        assert!(validate(&turn, "one", 1)
            .unwrap_err()
            .to_string()
            .contains("requested 2"));
        assert!(validate(&other, "one", 1).is_ok());
        assert!(validate(&turn, "combined", 2).is_ok());

        let record = |calls: Value| {
            let connection = db.lock().unwrap();
            connection.execute("INSERT OR REPLACE INTO ui_turn_checkpoints(turn_id,messages,calls,phase,updated,step,state)
              VALUES(?,'[]','[]','dispatching',0,'tools_dispatched',?)",params![turn,json!({"dispatched":calls}).to_string()]).unwrap();
        };
        record(json!([
            {"id":"one","name":"attach_past_files","effect":"action"},
            {"id":"older-alias","name":"attach_past_file","effect":"action"},
        ]));
        assert!(validate(&turn, "one", 2)
            .unwrap_err()
            .to_string()
            .contains("separate reference calls"));
        assert!(validate(&turn, "older-alias", 2).is_err());
        assert!(validate(&turn, "no-matching-checkpoint-call", 2).is_ok());
        record(json!([
            {"id":"one","name":"attach_past_files","effect":"action"},
            {"id":"find","name":"find_past_files","effect":"read"},
        ]));
        assert!(validate(&turn, "one", 2).is_ok());
    }
}
