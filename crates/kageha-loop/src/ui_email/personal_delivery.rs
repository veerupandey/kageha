use super::{delivery, hash, require_pair, Pair, Thread};
use crate::{ui_schedules::personal_request, ui_store as store, webui::Database};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::LazyLock;
use store::{db_error, ApiResult};

const ROUTE: &str = "/internal/gmail-delivery";
const RETRY_WINDOW: f64 = 30.0 * 60.0;
const POLL_INTERVAL: f64 = 5.0;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Channel {
    Imessage,
    Whatsapp,
}

impl Channel {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Imessage => "imessage",
            Self::Whatsapp => "whatsapp",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Imessage => "iMessage",
            Self::Whatsapp => "WhatsApp",
        }
    }

    fn from_row(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Self> {
        match row.get::<_, String>(index)?.as_str() {
            "imessage" => Ok(Self::Imessage),
            "whatsapp" => Ok(Self::Whatsapp),
            value => Err(rusqlite::Error::InvalidParameterName(value.to_owned())),
        }
    }
}

pub(super) fn requested(text: &str) -> Option<Channel> {
    static ASK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?imx)
            (?:^|[.!?;,]\s*|\b(?:and|then)\s+)
            (?:please\s+|(?:can|could|would|will)\s+you\s+)?
            (?:
                (?:
                    (?:send|deliver|share|return|give)\s+(?:me\s+)?
                    (?:
                        (?:(?:the|my|your|a|an)\s+)?(?:(?:final|finished|short)\s+)?
                        (?:results?|summar(?:y|ies)|reports?|brief(?:ing)?|answers?|findings|write[\x20-]?up|outputs?|deliverables?|response|analysis|screenshots?)
                        | it | them | this
                    )(?:\s+to\s+me)?
                    | deliver | respond | reply
                    | (?:i(?:['’]d|\s+would)\s+like|i\s+want)\s+(?:the|my|your|a)\s+
                        (?:results?|summary|report|brief|answer)
                )\s+(?:via|on|over|through|by|using|in|to)\s+(?:my\s+(?:paired\s+)?)?
                    (?P<destination>i[\x20-]?message|whats[\x20-]?app)
                | (?P<verb>i[\x20-]?message|whats[\x20-]?app)\s+me\s+
                    (?:(?:the|your|a)\s+)?(?:results?|summar(?:y|ies)|reports?|brief|answer|findings|it|them)
            )\b")
            .expect("valid phone delivery request pattern")
    });
    let mut destinations = ASK.captures_iter(text).filter_map(|capture| {
        let name = capture
            .name("destination")
            .or_else(|| capture.name("verb"))?
            .as_str();
        Some(if name.starts_with(['i', 'I']) {
            Channel::Imessage
        } else {
            Channel::Whatsapp
        })
    });
    let selected = destinations.next()?;
    destinations
        .all(|channel| channel == selected)
        .then_some(selected)
}

pub(super) fn pin(db: &Database, turn: &str, channel: Channel) -> ApiResult<Option<String>> {
    let saved = db
        .lock()
        .map_err(db_error)?
        .query_row(
            "SELECT binding FROM ui_email_personal_delivery WHERE turn=?",
            [turn],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error)?;
    if let Some(saved) = saved {
        return Ok(saved);
    }
    Ok(
        personal_request(ROUTE, &json!({"op":"binding","channel":channel.key()}))
            .ok()
            .and_then(|value| {
                value["binding"]
                    .as_str()
                    .filter(|value| {
                        value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
                    .map(str::to_owned)
            }),
    )
}

pub(crate) fn delivery_status(
    db: &Connection,
    turn: &str,
) -> rusqlite::Result<Option<(Channel, String)>> {
    db.query_row(
        "SELECT channel,state FROM ui_email_personal_delivery WHERE turn=?",
        [turn],
        |row| Ok((Channel::from_row(row, 0)?, row.get(1)?)),
    )
    .optional()
}

pub(crate) fn project_delivery(message: &mut Value, delivery: &(Channel, String)) {
    let (channel, state) = delivery;
    message["personal_delivery"] = json!({"channel": channel.key(), "state": state});
    if *channel == Channel::Imessage {
        message["imessage_delivery"] = json!(state);
    }
}

pub(crate) fn pin_artifacts(
    db: &Connection,
    chat: &str,
    turn: &str,
    payload: &mut Value,
) -> rusqlite::Result<()> {
    if !chat.starts_with("gmail-") || delivery_status(db, turn)?.is_none() {
        return Ok(());
    }
    let mut query = db.prepare(
        "SELECT a.path,u.sha256 FROM ui_turn_artifacts a
         JOIN ui_uploads u USING(chat_id,path) WHERE a.chat_id=? AND a.turn_id=?
         AND (a.path LIKE 'workspace/outputs/%' OR a.path LIKE 'artifacts/%')",
    )?;
    let hashes = query
        .query_map(params![chat, turn], |row| {
            Ok((row.get::<_, String>(0)?, Value::String(row.get(1)?)))
        })?
        .collect::<rusqlite::Result<serde_json::Map<String, Value>>>()?;
    payload["turn_artifact_hashes"] = Value::Object(hashes);
    Ok(())
}

pub(super) fn ready(
    db: &Connection,
    pair: &Pair,
    message: &str,
    chat: &str,
    turn: &str,
    thread: &Thread,
    work_status: &str,
) -> ApiResult<()> {
    if work_status != "completed" {
        let Some((channel, _)) = delivery_status(db, turn).map_err(db_error)? else {
            return Err((409, "Personal delivery target is missing".into()));
        };
        notice(
            db,
            pair,
            message,
            chat,
            thread,
            channel,
            &format!(
                "The work did not complete, so there was no result to send on {}.",
                channel.label()
            ),
        )?;
        db.execute(
            "UPDATE ui_email_personal_delivery SET state='failed' WHERE turn=?",
            [turn],
        )
        .map_err(db_error)?;
        db.execute(
            "UPDATE ui_email_commands SET state='done' WHERE pair=? AND message=?",
            params![pair.id, message],
        )
        .map_err(db_error)?;
    } else {
        db.execute("UPDATE ui_email_personal_delivery SET state='pending',deadline=? WHERE turn=? AND state='waiting'",
            params![store::now()+RETRY_WINDOW,turn]).map_err(db_error)?;
        db.execute(
            "UPDATE ui_email_commands SET state='delivering' WHERE pair=? AND message=?",
            params![pair.id, message],
        )
        .map_err(db_error)?;
    }
    Ok(())
}

fn notice(
    db: &Connection,
    pair: &Pair,
    message: &str,
    chat: &str,
    thread: &Thread,
    channel: Channel,
    detail: &str,
) -> ApiResult<()> {
    let id = format!(
        "mail-{}",
        hash(format!("{}-status\0{}\0{message}", channel.key(), pair.id))
    );
    let title = db
        .query_row("SELECT title FROM ui_sessions WHERE id=?", [chat], |row| {
            row.get::<_, String>(0)
        })
        .optional()
        .map_err(db_error)?;
    let task = title
        .filter(|title| !title.is_empty())
        .map(|title| format!("“{title}”"))
        .unwrap_or_else(|| chat.to_owned());
    let body = format!("{detail}\n\nOpen {task} in your Kageha workspace.");
    delivery::queue(
        db,
        pair,
        &id,
        &format!("Kageha {} status", channel.label()),
        &body,
        Some(thread),
        &Value::Null,
    )
}

struct Pending {
    turn: String,
    chat: String,
    request: String,
    message: String,
    thread: String,
    binding: Option<String>,
    deadline: f64,
    channel: Channel,
}

pub(super) fn poll(db: &Database, pair: &Pair) -> ApiResult<()> {
    let pending = {
        let connection = db.lock().map_err(db_error)?;
        let mut query = connection
            .prepare(
                "SELECT d.turn,c.chat,c.request,c.message,c.thread,d.binding,d.deadline,d.channel
             FROM ui_email_personal_delivery d JOIN ui_email_commands c USING(turn)
             WHERE c.pair=? AND c.state='delivering' AND d.state='pending' AND d.poll_after<=?
             ORDER BY d.poll_after,d.deadline LIMIT 4",
            )
            .map_err(db_error)?;
        let rows = query
            .query_map(params![pair.id, store::now()], |row| {
                Ok(Pending {
                    turn: row.get(0)?,
                    chat: row.get(1)?,
                    request: row.get(2)?,
                    message: row.get(3)?,
                    thread: row.get(4)?,
                    binding: row.get(5)?,
                    deadline: row.get(6)?,
                    channel: Channel::from_row(row, 7)?,
                })
            })
            .map_err(db_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_error)?
    };
    for entry in pending {
        let channel = entry.channel;
        let name = channel.label();
        let (state, detail) = match entry.binding.as_deref() {
            None => ("failed", Some(format!("The work is ready. Kageha could not verify a paired {name} destination for this request."))),
            Some(binding) => {
                let response = personal_request(ROUTE, &json!({"op":"track","session":entry.chat,
                    "request":entry.request,"turn":entry.turn,"channel":channel.key(),"binding":binding,"expires":entry.deadline.floor() as i64}));
                match response.as_ref().ok().and_then(|value| value["delivery"].as_str()) {
                    Some("sent") => ("sent", None),
                    Some("delivered") => ("delivered", None),
                    Some("partial") => ("partial", Some(format!("The work is ready. Kageha Personal could confirm only part of the {name} delivery."))),
                    Some("failed") => ("failed", Some(format!("The work is ready, but {name} delivery failed."))),
                    _ if response.as_ref().is_err_and(|(code, _)| *code == 409) =>
                        ("failed", Some(format!("The work is ready, but the paired {name} destination changed or is unavailable."))),
                    receipt if receipt == Some("uncertain") || entry.deadline <= store::now() =>
                        ("uncertain", Some(format!("The work is ready. Kageha Personal couldn’t confirm the {name} send."))),
                    _ => ("pending", None),
                }
            }
        };
        let mut connection = db.lock().map_err(db_error)?;
        let tx = connection.transaction().map_err(db_error)?;
        require_pair(&tx, pair)?;
        tx.execute(
            "UPDATE ui_email_personal_delivery SET state=?,poll_after=? WHERE turn=? AND state='pending'",
            params![state, store::now() + POLL_INTERVAL, entry.turn],
        )
        .map_err(db_error)?;
        if let Some(detail) = detail {
            let thread = serde_json::from_str(&entry.thread).map_err(db_error)?;
            notice(
                &tx,
                pair,
                &entry.message,
                &entry.chat,
                &thread,
                channel,
                &detail,
            )?;
        }
        if state != "pending" {
            tx.execute("UPDATE ui_email_commands SET state='done' WHERE pair=? AND message=? AND state='delivering'",
                params![pair.id,entry.message]).map_err(db_error)?;
        }
        tx.commit().map_err(db_error)?;
    }
    Ok(())
}
