//! Recall uses the paired mailbox's verified command journal and confirmed sends.
use super::{configured, message, Pair, Thread};
use crate::webui::Database;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{collections::BTreeSet, io};

const MAX_CANDIDATES: usize = 96;
const MAX_CONTEXT_ROWS: usize = 5;
const MAX_CONTEXT_CHARS: usize = 16_000;

struct Candidate {
    id: String,
    parent: String,
    thread: String,
    message: Value,
    owner_request: String,
}

impl Candidate {
    fn subject(&self) -> &str {
        self.message["subject"].as_str().unwrap_or_default()
    }

    fn body(&self) -> &str {
        self.message["body"].as_str().unwrap_or_default()
    }

    fn searchable(&self) -> String {
        format!("{}\n{}\n{}", self.subject(), self.owner_request, self.body())
    }
}

fn reply_subject(mut subject: &str) -> String {
    subject = subject.trim();
    while let Some(rest) = subject.get(3..).filter(|_| {
        subject.get(..3).is_some_and(|prefix| prefix.eq_ignore_ascii_case("re:"))
    }) {
        subject = rest.trim_start();
    }
    subject.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn words(value: &str) -> BTreeSet<String> {
    value.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| word.chars().count() >= 3)
        .map(str::to_lowercase)
        .filter(|word| !matches!(word.as_str(),
            "the" | "and" | "for" | "with" | "more" | "can" | "you" | "please" | "send"
                | "that" | "this" | "what" | "about" | "from" | "have" | "email"))
        .collect()
}

fn local_output_id(reply: &str) -> Option<&str> {
    reply.strip_prefix('<').and_then(|id| id.strip_suffix("@kageha.local>"))
        .filter(|id| id.strip_prefix("mail-").is_some_and(|digest|
            digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())))
}

fn provider_output_id(db: &Database, pair: &Pair, reply: &str) -> Option<String> {
    if !message::message_id(reply) {
        return None;
    }
    // Gmail can replace the submitted RFC Message-ID. Resolve the header that
    // appeared on the owner's copy back to a confirmed send in this pairing.
    let query = format!("rfc822msgid:{reply}");
    let found = pair.mailbox.get(db, "messages", &[
        ("labelIds", "SENT"), ("q", &query), ("maxResults", "2")
    ]).ok()?;
    let [item] = found["messages"].as_array()?.as_slice() else { return None };
    if !found["nextPageToken"].is_null() {
        return None;
    }
    let provider = item["id"].as_str().filter(|id| message::provider_id(id))?;
    let thread = item["threadId"].as_str().filter(|id| message::provider_id(id))?;
    let receipt = pair.mailbox.get(
        db, &format!("messages/{provider}"),
        &[("format", "metadata"), ("metadataHeaders", "Message-ID")],
    ).ok()?;
    let header = message::header(&receipt["payload"], "Message-ID").ok().flatten();
    if receipt["id"] != provider || receipt["threadId"] != thread || header != Some(reply)
        || !receipt["labelIds"].as_array()?.iter().any(|label| label == "SENT")
    {
        return None;
    }
    db.lock().ok()?.query_row(
        "SELECT id FROM ui_email_output
         WHERE pair=? AND provider=? AND provider_thread=? AND state='sent'
           AND json_extract(message,'$.formatted')=1
           AND json_extract(message,'$.to')=? LIMIT 1",
        params![pair.id, provider, thread, pair.owner.address], |row| row.get(0),
    ).optional().ok().flatten()
}

struct HistoryQuery<'a> {
    pair: &'a str,
    owner: &'a str,
    thread: &'a Thread,
    reply: &'a str,
    output_id: &'a str,
    subject: &'a str,
    terms: &'a BTreeSet<String>,
}

fn earlier_messages(db: &Connection, scope: HistoryQuery<'_>) -> rusqlite::Result<Vec<Candidate>> {
    let mut query = db.prepare(
        "SELECT o.id,o.provider_thread,o.message,COALESCE(json_extract(o.thread,'$.parent'),''),
            COALESCE((SELECT n.message FROM ui_email_commands e
              JOIN native_chat_turns n ON (n.chat_id=e.chat AND n.request_id=e.request)
              WHERE e.pair=o.pair AND json_extract(e.thread,'$.parent')=json_extract(o.thread,'$.parent')
              LIMIT 1),'')
         FROM ui_email_output o
         WHERE o.pair=?1 AND o.state='sent' AND o.provider IS NOT NULL
           AND o.provider_thread IS NOT NULL AND json_valid(o.message)
           AND json_extract(o.message,'$.formatted')=1 AND json_extract(o.message,'$.to')=?2
         ORDER BY (o.id=?3 OR json_extract(o.thread,'$.parent')=?4) DESC,
           (o.provider_thread=?5) DESC,
           (lower(json_extract(o.message,'$.subject')) IN (?6, 're: '||?6)) DESC,
           (SELECT count(*) FROM json_each(?7)
             WHERE instr(lower(json_extract(o.message,'$.subject')||' '||
                 substr(json_extract(o.message,'$.body'),1,2600)),value)>0) DESC,
           o.rowid DESC LIMIT ?8",
    )?;
    let ranked_terms = json!(scope.terms.iter().take(12).collect::<Vec<_>>()).to_string();
    let rows = query.query_map(
        params![scope.pair, scope.owner, scope.output_id, scope.reply, scope.thread.id,
            scope.subject, ranked_terms, MAX_CANDIDATES],
        |row| {
            let mail: String = row.get(2)?;
            Ok(Candidate {
                id: row.get(0)?,
                thread: row.get(1)?,
                parent: row.get(3)?,
                message: serde_json::from_str(&mail).unwrap_or(Value::Null),
                owner_request: row.get(4)?,
            })
        },
    )?;
    rows.collect()
}

fn exact_reply(candidate: &Candidate, reply: &str, output_id: &str) -> bool {
    !reply.is_empty() && (candidate.parent == reply || candidate.id == output_id)
}

fn attached_report(db: &Database, candidate: &Candidate) -> Option<String> {
    let session = candidate.message["session_id"].as_str()?;
    let attachment = candidate.message["attachments"].as_array()?.iter().find(|attachment| {
        attachment["filename"].as_str().is_some_and(|name| name.to_lowercase().ends_with(".html"))
            && attachment["bytes"].as_u64().is_some_and(|size| size <= 256 * 1024)
    })?;
    let (_, bytes) = crate::gmail_send::verified_attachment_bytes(db, session, attachment).ok()?;
    let html = std::str::from_utf8(&bytes).ok()?;
    Some(crate::native_auth::gmail_body::report_text_from_html(html))
}

fn excerpt(text: &str, query: &BTreeSet<String>, limit: usize) -> String {
    if text.chars().nth(limit).is_none() {
        return text.to_owned();
    }
    let lines: Vec<_> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    let best = lines.iter().enumerate().max_by_key(|(i, line)| {
        (words(line).intersection(query).count(), std::cmp::Reverse(*i))
    }).map(|(i, _)| i).unwrap_or(0);
    lines.into_iter().skip(best.saturating_sub(2)).take(32)
        .collect::<Vec<_>>().join("\n").chars().take(limit).collect()
}

pub(crate) fn historical_context(db: &Database, chat: &str, request: &str) -> io::Result<Vec<Value>> {
    let (pair, thread, reply, query) = {
        let conn = db.lock().map_err(|_| io::Error::other("Email history is unavailable"))?;
        let row: Option<(String, String, Option<String>, String)> = conn.query_row(
            "SELECT e.pair,e.thread,e.reply_to,n.message FROM ui_email_commands e
             JOIN native_chat_turns n ON (n.chat_id=e.chat AND n.request_id=e.request)
             WHERE e.chat=? AND e.request=? AND e.state IN ('admitting','submitted')",
            params![chat, request], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).optional().map_err(io::Error::other)?;
        let Some((pair, raw, reply, query)) = row else { return Ok(Vec::new()) };
        let Some(owner) = configured(&conn).map_err(|(_, err)| io::Error::other(err))?
            .filter(|current| current.enabled && current.id == pair)
        else { return Ok(Vec::new()) };
        let thread: Thread = serde_json::from_str(&raw)?;
        let reply = reply.or_else(|| thread.references.last().cloned()).unwrap_or_default();
        (owner, thread, reply, query)
    };
    let subject = reply_subject(&thread.subject);
    let terms = words(&query);
    let output_id = local_output_id(&reply).map(str::to_owned)
        .or_else(|| provider_output_id(db, &pair, &reply)).unwrap_or_default();
    let candidates = earlier_messages(
        &*db.lock().map_err(|_| io::Error::other("Email history is unavailable"))?,
        HistoryQuery { pair:&pair.id, owner:&pair.owner.address, thread:&thread,
            reply:&reply, output_id:&output_id, subject:&subject, terms:&terms },
    ).map_err(io::Error::other)?;
    let mut selected = Vec::with_capacity(MAX_CONTEXT_ROWS);
    for (index, candidate) in candidates.iter().enumerate() {
        if selected.len() == MAX_CONTEXT_ROWS - 1 {
            break;
        }
        let relation = if exact_reply(candidate, &reply, &output_id) {
            "direct reply"
        } else if candidate.thread == thread.id {
            "same Gmail thread"
        } else if !subject.is_empty() && reply_subject(candidate.subject()) == subject {
            "matching subject in an earlier thread"
        } else {
            continue;
        };
        selected.push((index, relation));
    }
    let selected_ids: BTreeSet<_> = selected.iter().map(|(i, _)| *i).collect();
    let mut topical: Vec<_> = candidates.iter().enumerate()
        .filter(|(i, _)| !selected_ids.contains(i))
        .map(|(i, candidate)| (i, words(&candidate.searchable()).intersection(&terms).count()))
        .filter(|(_, score)| *score >= terms.len().div_ceil(2).max(1))
        .collect();
    topical.sort_by_key(|(i, score)| (std::cmp::Reverse(*score), *i));
    let available = MAX_CONTEXT_ROWS - selected.len();
    let semantic = semantic_matches(db, &pair.id, &query, &subject, &candidates, &selected_ids, available);
    for i in semantic {
        selected.push((i, "similar earlier conversation"));
    }
    for (i, _) in topical {
        if selected.len() == MAX_CONTEXT_ROWS { break; }
        if !selected.iter().any(|(seen, _)| *seen == i) {
            selected.push((i, "related wording in earlier conversation"));
        }
    }
    let mut remaining = MAX_CONTEXT_CHARS;
    let mut result = Vec::new();
    for (index, relation) in selected {
        let candidate = &candidates[index];
        if remaining < 1000 { break; }
        let context_limit = if relation == "direct reply" { 9000 } else { 2600 };
        let report = attached_report(db, candidate).filter(|text| !text.trim().is_empty());
        let source = report.as_deref().unwrap_or_else(|| candidate.body());
        let owner_request = excerpt(&candidate.owner_request, &terms, 800);
        let text = excerpt(source, &terms, context_limit.min(remaining.saturating_sub(owner_request.chars().count())));
        remaining = remaining.saturating_sub(text.chars().count() + owner_request.chars().count());
        result.push(json!({"relation":relation,"subject":candidate.subject(),"previous_request":owner_request,
            "source":if report.is_some() {"confirmed HTML report attachment"} else {"confirmed sent reply"},
            "excerpt":text}));
    }
    // An inbox can be repaired or re-paired during slow local embedding inference.
    // Recheck the identity before returning data from the previous pairing.
    let still_current = configured(&*db.lock().map_err(|_| io::Error::other("Email history is unavailable"))?)
        .map_err(|(_, err)| io::Error::other(err))?.is_some_and(|current| current.enabled && current.id == pair.id);
    Ok(if still_current { result } else { Vec::new() })
}

fn semantic_matches(
    db: &Database, pair: &str, query: &str, subject: &str, candidates: &[Candidate],
    excluded: &BTreeSet<usize>, limit: usize,
) -> Vec<usize> {
    #[cfg(feature = "zvec")]
    if kageha_memory::semantic::mailbox_enabled() && !query.trim().is_empty() && limit > 0 {
        let Some(dir) = vector_scope(db, pair) else { return Vec::new() };
        let docs: Vec<_> = candidates.iter().enumerate().filter(|(i, _)| !excluded.contains(i)).collect();
        let bodies: Vec<_> = docs.iter().map(|(_, candidate)| candidate.searchable()).collect();
        let query = format!("{query}\n{subject}");
        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
            if let Ok(Ok(indices)) = runtime.block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(7),
                    kageha_memory::semantic::rank_mailbox(&dir, &query, &bodies, limit)).await
            }) {
                return indices.into_iter().filter_map(|i| docs.get(i).map(|(index, _)| *index)).collect();
            }
        }
    }
    let _ = (db, pair, query, subject, candidates, excluded, limit);
    Vec::new()
}

#[cfg(feature = "zvec")]
fn vector_scope(db: &Database, pair: &str) -> Option<std::path::PathBuf> {
    Some(std::path::Path::new(db.lock().ok()?.path()?).parent()?
        .join("components/email-memory/vectors").join(super::hash(pair)))
}

pub(crate) fn memory_scope(db: &Database, chat: &str, turn: &str) -> io::Result<Option<String>> {
    let conn = db.lock().map_err(|_| io::Error::other("Email memory is unavailable"))?;
    let pair: Option<String> = conn.query_row(
        "SELECT pair FROM ui_email_threads WHERE chat=?1
         UNION ALL SELECT json_extract(binding,'$.pair') FROM ui_schedule_runs
          WHERE session=?1 AND turn=?2 AND channel='email' AND json_type(binding,'$.gmail_reply')='object'
         LIMIT 1",
        params![chat, turn], |row| row.get(0),
    ).optional().map_err(io::Error::other)?;
    let Some(pair) = pair else { return Ok(None) };
    if !configured(&conn).map_err(|(_, err)| io::Error::other(err))?
        .is_some_and(|current| current.id == pair)
    {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "The email memory belongs to an earlier mailbox pairing"));
    }
    Ok(Some(format!("mailbox:{}", super::hash(pair))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_and_subject_recall_reach_older_confirmed_mail_in_the_same_pair_only() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE native_chat_turns(chat_id TEXT,request_id TEXT,message TEXT);")
            .unwrap();
        super::super::initialize(&db).unwrap();
        let direct = format!("mail-{}", "a".repeat(64));
        let thread = Thread { id: "fresh-thread".into(), subject: "Re: Fixture notes".into(),
            parent: "<new@example.test>".into(), references: vec![] };
        let send = |id: &str, pair: &str, state: &str, subject: &str, text: &str| {
            db.execute(
                "INSERT INTO ui_email_output(id,pair,message,state,provider,provider_thread)
                 VALUES (?,?,?,?,'provider-id','earlier-thread')",
                params![id, pair, json!({"subject":subject,"to":"owner@example.test",
                    "formatted":true,"body":text}).to_string(), state],
            ).unwrap();
        };
        send(&direct, "paired", "sent", "Re: Old subject", "Exact old reply.");
        send("by-subject", "paired", "sent", "Re: Fixture notes", "Subject context.");
        send("by-keyword", "paired", "sent", "Earlier topic", "Prerogative meaning.");
        send("different-pair", "other", "sent", "Re: Fixture notes", "Private other inbox.");
        send("unsent", "paired", "ready", "Re: Fixture notes", "Unconfirmed draft.");
        for i in 0..MAX_CANDIDATES + 4 {
            send(&format!("later-{i}"), "paired", "sent", "Unrelated", "Later mail.");
        }
        let rfc_id = format!("<{direct}@kageha.local>");
        let output_id = local_output_id(&rfc_id).unwrap();
        let ranked = earlier_messages(&db, HistoryQuery {
            pair:"paired", owner:"owner@example.test", thread:&thread, reply:&rfc_id,
            output_id, subject:&reply_subject(&thread.subject), terms:&words("Please explain prerogative"),
        }).unwrap();
        assert!(exact_reply(&ranked[0], &rfc_id, output_id));
        assert_eq!(ranked[1].id, "by-subject");
        assert_eq!(ranked[2].id, "by-keyword");
        assert!(!ranked.iter().any(|row| matches!(row.id.as_str(), "different-pair" | "unsent")));
    }
}
