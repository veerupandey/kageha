use super::hub::{Hub, Shared};
use super::*;
use axum::{body::Body, extract::State};

const NATIVE_VIDEO_LIMIT: u64 = 16 * 1024 * 1024;

fn chat(v: &Value) -> Result<String> {
    let n = v["chat"].as_i64().filter(|n| *n > 0).ok_or_else(invalid)?;
    Ok(format!("mac:{n}"))
}

fn message_id(s: &str) -> Result<String> {
    uuid::Uuid::parse_str(s)
        .map(|id| id.to_string())
        .map_err(|_| invalid())
}

async fn owner(s: &Hub, phone: &str, chat: &str) -> Result<Option<String>> {
    let row = s.db.query_opt(
        "SELECT id FROM personal_owners WHERE phone=$1 AND chat=$2 AND active AND NOT suspended",
        &[&phone, &chat],
    ).await.map_err(|_| offline())?;
    Ok(row.map(|r| r.get::<_, String>(0)).filter(|id| {
        s.config
            .slots
            .get(id)
            .is_some_and(|slot| slot.phone == phone)
    }))
}

async fn receive(s: &Hub, v: &Value) -> Result<Value> {
    let phone = field(v, "phone", 16)?;
    let chat = chat(v)?;
    let id = message_id(field(v, "id", 80)?)?;
    if !s.config.slots.values().any(|slot| slot.phone == phone) {
        return Ok(json!({"ok":true}));
    }
    let text = v["text"]
        .as_str()
        .filter(|t| t.len() <= 16000)
        .ok_or_else(invalid)?;
    let files = v["files"]
        .as_array()
        .filter(|f| f.len() <= 8)
        .ok_or_else(invalid)?;
    if let Some(proof) = text.trim().strip_prefix("Sign in to my Kageha desk ") {
        if files.is_empty() && proof.len() == 32 && proof.bytes().all(|b| b.is_ascii_hexdigit()) {
            s.db.execute("UPDATE personal_challenges c SET verified_chat=$1 FROM personal_owners o
                WHERE c.proof=$2 AND c.owner=o.id AND o.phone=$3 AND NOT o.suspended
                AND c.expires>now() AND (o.active OR o.expires>now())
                AND (c.verified_chat IS NULL OR c.verified_chat=$1) AND (o.chat IS NULL OR o.chat=$1)
                AND NOT EXISTS (SELECT 1 FROM personal_owners other WHERE other.chat=$1 AND other.id<>o.id)",
                &[&chat,&digest(proof),&phone]).await.map_err(|_| offline())?;
        }
        return Ok(json!({"ok":true}));
    }
    if let Some(owner) = owner(s, phone, &chat).await? {
        let reply = v["reply"].as_str().and_then(|guid| message_id(guid).ok());
        if !text.trim().is_empty() || !files.is_empty() {
            s.gateway(
                &owner,
                "inbox",
                &json!({"id":id,"sender":phone,"text":text,"files":files,"reply":reply}),
            )
            .await?;
        }
    }
    Ok(json!({"ok":true}))
}

async fn outbox(s: &Hub, owner: &str) -> Result<Vec<Value>> {
    let v = s
        .gateway(owner, "outbox", &json!({}))
        .await?
        .json::<Value>()
        .await
        .map_err(|_| offline())?;
    v["messages"].as_array().cloned().ok_or_else(offline)
}

fn native_attachment(row: &Value) -> Option<(&str, &str, u64)> {
    let name = row["filename"].as_str().filter(|name| {
        !name.is_empty()
            && name.len() <= 240
            && !matches!(*name, "." | "..")
            && !name
                .chars()
                .any(|c| c.is_control() || matches!(c, '/' | '\\'))
    })?;
    let mime = row["mime"].as_str()?;
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    let limit = match (mime, ext.as_str()) {
        ("video/mp4", "mp4") | ("video/quicktime", "mov") | ("video/x-m4v" | "video/mp4", "m4v") => NATIVE_VIDEO_LIMIT,
        ("image/jpeg", "jpg") if name == "scheduled-screenshot.jpg" &&
            row["id"].as_str().is_some_and(|id| id.starts_with("file:") &&
                id.ends_with(":artifacts/scheduled-screenshot.jpg")) => 3 * 1024 * 1024,
        _ => return None,
    };
    let size = row["size"].as_u64().filter(|n| (1..=limit).contains(n))?;
    Some((name, mime, size))
}

pub async fn attachment(
    State(s): State<Shared>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Response> {
    bearer(&headers, s.mac_token.as_deref().ok_or_else(denied)?)?;
    let delivery = field(&v, "id", 4096)?;
    let chat = chat(&v)?;
    let phone = field(&v, "phone", 16)?;
    let owner = owner(&s, phone, &chat).await?.ok_or_else(denied)?;
    let claimed =
        s.db.query_opt(
            "SELECT 1 FROM personal_mac_sends WHERE owner=$1 AND delivery=$2 AND state='claimed'
         AND claimed_at>=now()-interval '2 minutes'",
            &[&owner, &delivery],
        )
        .await
        .map_err(|_| offline())?;
    if claimed.is_none() {
        return Err(denied());
    }
    let unavailable = || {
        Fault(
            StatusCode::NOT_FOUND,
            "This attachment is unavailable.",
        )
    };
    let rows = outbox(&s, &owner).await?;
    let row = rows
        .iter()
        .find(|row| row["id"] == delivery)
        .ok_or_else(unavailable)?;
    let (_, mime, size) = native_attachment(row).ok_or_else(unavailable)?;
    let mut response = s
        .gateway(&owner, "delivery-video", &json!({"id":delivery}))
        .await?;
    if response
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        != Some(mime)
        || response
            .content_length()
            .is_some_and(|length| length != size)
    {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| offline())? {
        if chunk.len() > size as usize - bytes.len() {
            return Err(unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() as u64 != size {
        return Err(unavailable());
    }
    Ok((
        [
            ("content-type", mime),
            ("x-content-type-options", "nosniff"),
        ],
        Body::from(bytes),
    )
        .into_response())
}

async fn poll(s: &Hub) -> Result<Value> {
    s.db.execute(
        "UPDATE personal_mac_sends SET state='uncertain' WHERE state='claimed' AND claimed_at<now()-interval '2 minutes'",
        &[],
    ).await.map_err(|_| offline())?;
    let mut messages = Vec::new();
    let owners = s.db.query(
        "SELECT id,phone,chat FROM personal_owners WHERE active AND NOT suspended AND chat LIKE 'mac:%' ORDER BY id",
        &[],
    ).await.map_err(|_| offline())?;
    for row in owners {
        let id: &str = row.get(0);
        let phone: &str = row.get(1);
        let binding: &str = row.get(2);
        let Some(chat) = binding
            .strip_prefix("mac:")
            .and_then(|n| n.parse::<i64>().ok())
            .filter(|n| *n > 0)
        else {
            continue;
        };
        if s.config
            .slots
            .get(id)
            .is_none_or(|slot| slot.phone != phone)
        {
            continue;
        }
        let Ok(rows) = outbox(s, id).await else {
            continue;
        };
        for item in rows {
            let delivery = field(&item, "id", 4096)?;
            let stored =
                s.db.query_opt(
                    "SELECT state,receipt FROM personal_mac_sends WHERE owner=$1 AND delivery=$2",
                    &[&id, &delivery],
                )
                .await
                .map_err(|_| offline())?;
            match stored {
                None => {
                    let mut message =
                        json!({"id":delivery,"phone":phone,"chat":chat,"text":item["text"]});
                    if let Some((name, mime, size)) = native_attachment(&item) {
                        message["attachment"] = json!({"name":name,"mime":mime,"size":size});
                    }
                    messages.push(message);
                }
                Some(prior) => {
                    let state: &str = prior.get(0);
                    let receipt: Option<&str> = prior.get(1);
                    if state != "claimed"
                        && s.gateway(
                            id,
                            "receipt",
                            &json!({"id":delivery,"state":state,"receipt":receipt}),
                        )
                        .await
                        .is_err()
                    {
                        eprintln!("Mac relay receipt pending for slot {id}");
                    }
                }
            }
        }
    }
    let phones: Vec<&str> = s
        .config
        .slots
        .values()
        .map(|slot| slot.phone.as_str())
        .collect();
    Ok(json!({"line":s.config.line,"phones":phones,"messages":messages}))
}

pub async fn relay(
    State(s): State<Shared>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    bearer(&headers, s.mac_token.as_deref().ok_or_else(denied)?)?;
    match field(&v, "op", 24)? {
        "receive" => return receive(&s, &v).await.map(Json),
        "poll" => return poll(&s).await.map(Json),
        "claim" | "receipt" => {}
        _ => return Err(invalid()),
    }
    let delivery = field(&v, "id", 4096)?;
    let chat = chat(&v)?;
    let phone = field(&v, "phone", 16)?;
    let id = owner(&s, phone, &chat).await?.ok_or_else(denied)?;
    if v["op"] == "claim" {
        if !outbox(&s, &id)
            .await?
            .iter()
            .any(|row| row["id"] == delivery)
        {
            return Ok(Json(json!({"send":false})));
        }
        let inserted = s.db.execute(
            "INSERT INTO personal_mac_sends(owner,delivery) SELECT id,$2 FROM personal_owners WHERE id=$1 AND chat=$3 AND phone=$4 AND active AND NOT suspended ON CONFLICT DO NOTHING",
            &[&id, &delivery, &chat, &phone],
        ).await.map_err(|_| offline())?;
        return Ok(Json(json!({"send":inserted == 1})));
    }
    let (state, receipt) = match field(&v, "state", 24)? {
        "sent" => ("sent", Some(message_id(field(&v, "receipt", 80)?)?)),
        "uncertain" => ("uncertain", None),
        _ => return Err(invalid()),
    };
    s.db.execute(
        "UPDATE personal_mac_sends SET state=$3,receipt=$4 WHERE owner=$1 AND delivery=$2 AND state='claimed'",
        &[&id, &delivery, &state, &receipt],
    ).await.map_err(|_| offline())?;
    Ok(Json(json!({"ok":true})))
}
