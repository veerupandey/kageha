use super::hub::{Hub, Shared};
use super::*;
use axum::{body::Bytes, extract::State};
use base64::{engine::general_purpose::STANDARD, Engine};
use hmac::{Hmac, Mac};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::task::JoinSet;
use tokio_postgres::{Client, Config, NoTls};

const INBOUND_MEDIA_LIMIT: usize = 16 * 1024 * 1024;
const INBOUND_QUEUE_LIMIT: i32 = 64;
const INBOUND_PAYLOAD_LIMIT: usize = 128 * 1024;
const INBOUND_ATTEMPTS: i32 = 6;
const INBOUND_TIMEOUT: Duration = Duration::from_secs(40);

#[derive(Serialize, Deserialize)]
struct InboundMessage {
    parts: Vec<InboundPart>,
    reply: Option<String>,
    sent_at: Option<String>,
}

#[derive(Serialize, Deserialize)]
enum InboundPart {
    Text(String),
    Media {
        remote: Option<String>,
        url: Option<String>,
        mime: Option<String>,
        name: Option<String>,
        voice: bool,
    },
    Unsupported,
}

#[derive(Deserialize)]
struct AttachmentMetadata {
    id: String,
    download_url: Option<String>,
    filename: Option<String>,
    content_type: Option<String>,
}

async fn bounded_body(response: &mut reqwest::Response, limit: usize) -> Result<Option<Vec<u8>>> {
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| offline())? {
        if chunk.len() > limit - bytes.len() {
            return Ok(None);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some(bytes))
}

fn allowed_inbound_url(s: &Hub, raw: &str) -> Option<Url> {
    Url::parse(raw).ok().filter(|url| {
        let cdn = url.scheme() == "https"
            && url.host_str() == Some("cdn.linqapp.com")
            && url.port().is_none();
        let fixture = cfg!(debug_assertions)
            && s.linq_api.starts_with("http://127.0.0.1:")
            && url.origin().ascii_serialization() == s.linq_api;
        (cdn || fixture) && url.username().is_empty() && url.password().is_none()
    })
}

async fn download_inbound(s: &Hub, raw: Option<&str>) -> Result<Option<reqwest::Response>> {
    let url = raw.and_then(|raw| allowed_inbound_url(s, raw));
    let Some(url) = url else { return Ok(None) };
    let response = s.http.get(url).send().await.map_err(|_| offline())?;
    match response.status() {
        status if status.is_success() => Ok(Some(response)),
        StatusCode::UNAUTHORIZED
        | StatusCode::FORBIDDEN
        | StatusCode::NOT_FOUND
        | StatusCode::GONE => Ok(None),
        _ => Err(offline()),
    }
}

async fn inbound_attachment(
    s: &Hub,
    url: Option<&str>,
    remote: Option<uuid::Uuid>,
) -> Result<Option<(reqwest::Response, Option<AttachmentMetadata>)>> {
    if let Some(response) = download_inbound(s, url).await? {
        return Ok(Some((response, None)));
    }
    let Some(remote) = remote else {
        return Ok(None);
    };
    // Ephemeral webhook URLs expire. Get a freshly signed URL from the trusted
    // API; a CDN request never carries the API authorization header.
    let mut meta = s
        .http
        .get(format!("{}/attachments/{remote}", s.linq_api))
        .bearer_auth(&s.linq)
        .send()
        .await
        .map_err(|_| offline())?;
    match meta.status() {
        StatusCode::NOT_FOUND | StatusCode::GONE => return Ok(None),
        status if status.is_success() => {}
        _ => return Err(offline()),
    }
    let bytes = bounded_body(&mut meta, 64 * 1024)
        .await?
        .ok_or_else(offline)?;
    let meta: AttachmentMetadata = serde_json::from_slice(&bytes).map_err(|_| offline())?;
    if uuid::Uuid::parse_str(&meta.id).ok() != Some(remote) {
        return Ok(None);
    }
    Ok(download_inbound(s, meta.download_url.as_deref())
        .await?
        .map(|response| (response, Some(meta))))
}

impl InboundMessage {
    fn from_webhook(s: &Hub, data: &Value, event: &Value) -> Result<Self> {
        let bounded = |value: Option<&str>, limit| {
            value.filter(|text| text.len() <= limit).map(str::to_owned)
        };
        let parts = data["parts"].as_array().ok_or_else(invalid)?;
        if parts.len() > 64 {
            return Err(invalid());
        }
        let parts = parts
            .iter()
            .map(|part| match part["type"].as_str() {
                Some("text" | "link") => part["value"]
                    .as_str()
                    .map(|text| InboundPart::Text(text.to_owned()))
                    .unwrap_or(InboundPart::Unsupported),
                Some(kind @ ("media" | "voice_memo" | "voicememo")) => InboundPart::Media {
                    remote: part["id"]
                        .as_str()
                        .and_then(|id| uuid::Uuid::parse_str(id).ok())
                        .map(|id| id.to_string()),
                    url: part["url"]
                        .as_str()
                        .filter(|raw| raw.len() <= 8192)
                        .and_then(|raw| allowed_inbound_url(s, raw))
                        .map(|url| url.to_string()),
                    mime: bounded(part["mime_type"].as_str(), 160),
                    name: bounded(part["filename"].as_str().or(part["file_name"].as_str()), 512),
                    voice: kind != "media",
                },
                _ => InboundPart::Unsupported,
            })
            .collect();
        Ok(Self {
            parts,
            reply: bounded(data["reply_to"]["message_id"].as_str(), 80),
            sent_at: bounded(data["sent_at"].as_str().or(event["occurred_at"].as_str()), 80),
        })
    }
}

async fn enqueue_inbound(
    s: &Hub,
    owner: &str,
    phone: &str,
    chat: &str,
    message: &str,
    incoming: InboundMessage,
) -> Result<()> {
    let payload = serde_json::to_string(&incoming).map_err(|_| invalid())?;
    if payload.len() > INBOUND_PAYLOAD_LIMIT {
        return Err(invalid());
    }
    let media: Vec<_> = incoming.parts.iter().filter_map(|part| match part {
        InboundPart::Media { remote: Some(id), .. } => Some(id.as_str()),
        _ => None,
    }).collect();
    // A unique nullable slot gives each owner a hard pending limit, even with
    // concurrent webhook requests or more than one hub process.
    let offset = message.bytes().map(i32::from).sum::<i32>() % INBOUND_QUEUE_LIMIT;
    let inserted = s.db.query_one(
        "WITH next_slot AS (
            SELECT candidate FROM generate_series(0,$6::integer-1) AS candidate
            WHERE NOT EXISTS (SELECT 1 FROM personal_linq_inbound WHERE owner=$1 AND slot=candidate)
            ORDER BY (candidate+$7::integer)%$6 LIMIT 1
        ), enqueued AS (
            INSERT INTO personal_linq_inbound(owner,message,phone,chat,slot,payload)
            SELECT id,$2,phone,chat,candidate,$5 FROM personal_owners CROSS JOIN next_slot
            WHERE id=$1 AND phone=$3 AND chat=$4 AND active AND NOT suspended
            ON CONFLICT DO NOTHING RETURNING owner
        ), media AS (
            INSERT INTO personal_media(owner,delivery,remote_id,ready)
            SELECT owner,'incoming:'||$2||':'||remote,remote,true
            FROM enqueued CROSS JOIN unnest($8::text[]) AS remote ON CONFLICT DO NOTHING
        ) SELECT EXISTS(SELECT 1 FROM enqueued)",
        &[&owner, &message, &phone, &chat, &payload, &INBOUND_QUEUE_LIMIT, &offset, &media],
    ).await.map_err(|_| offline())?.get::<_, bool>(0);
    if !inserted && s.db.query_opt(
        "SELECT 1 FROM personal_linq_inbound WHERE owner=$1 AND message=$2",
        &[&owner, &message],
    ).await.map_err(|_| offline())?.is_none() {
        // No durable admission: have the carrier retry after the cap or a
        // colliding insert clears. A replay of an admitted ID is always safe.
        return Err(offline());
    }
    Ok(())
}

async fn deliver_inbound(s: &Hub, job: &InboundJob, incoming: &InboundMessage) -> Result<()> {
    let mut texts = Vec::new();
    let mut files = Vec::new();
    let mut remaining = INBOUND_MEDIA_LIMIT;
    for part in &incoming.parts {
        let InboundPart::Media { remote, url, mime, name, voice } = part else {
            texts.push(match part {
                InboundPart::Text(text) => text.clone(),
                _ => "[Unsupported message part.]".into(),
            });
            continue;
        };
        if files.len() == 8 {
            texts.push("[An attachment exceeded the eight-file limit.]".into());
            continue;
        }
        let parsed = remote.as_deref().and_then(|id| uuid::Uuid::parse_str(id).ok());
        let attachment = inbound_attachment(s, url.as_deref(), parsed).await;
        let (mut response, metadata) = match attachment {
            Ok(Some(result)) => result,
            Err(error) if job.attempts < INBOUND_ATTEMPTS => return Err(error),
            _ => {
                texts.push("[An attachment could not be imported.]".into());
                continue;
            }
        };
        let bytes = match bounded_body(&mut response, remaining).await {
            Ok(Some(bytes)) if !bytes.is_empty() => bytes,
            Ok(None) => {
                texts.push("[An attachment exceeded the 16 MiB limit.]".into());
                continue;
            }
            Err(error) if job.attempts < INBOUND_ATTEMPTS => return Err(error),
            _ => {
                texts.push("[An attachment could not be imported.]".into());
                continue;
            }
        };
        remaining -= bytes.len();
        let mime = mime.as_deref()
            .or_else(|| metadata.as_ref().and_then(|meta| meta.content_type.as_deref()))
            .or_else(|| response.headers().get("content-type").and_then(|v| v.to_str().ok()));
        let name = name.as_deref()
            .or_else(|| metadata.as_ref().and_then(|meta| meta.filename.as_deref()))
            .unwrap_or(if *voice { "voice-note" } else { "attachment" });
        files.push(json!({"name":name,"mime":mime,"data":STANDARD.encode(bytes)}));
    }
    let text = texts.join("\n");
    if !text.trim().is_empty() || !files.is_empty() {
        if !job.route_active(s).await? {
            return Err(denied());
        }
        s.gateway(&job.owner, "inbox", &json!({"id":job.message,"sender":job.phone,
            "text":text,"files":files,"reply":incoming.reply,"sentAt":incoming.sent_at})).await?;
    }
    Ok(())
}

fn signed(headers: &HeaderMap, body: &[u8], key: &[u8], now: u64) -> Result<()> {
    let header = |k: &str| {
        headers
            .get(k)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(denied)
    };
    let id = header("webhook-id")?;
    let time = header("webhook-timestamp")?;
    if time.parse::<u64>().map_err(|_| denied())?.abs_diff(now) > 300 {
        return Err(denied());
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| denied())?;
    mac.update(format!("{id}.{time}.").as_bytes());
    mac.update(body);
    if header("webhook-signature")?
        .split_whitespace()
        .filter_map(|s| STANDARD.decode(s.strip_prefix("v1,")?).ok())
        .any(|sig| mac.clone().verify_slice(&sig).is_ok())
    {
        Ok(())
    } else {
        Err(denied())
    }
}

pub async fn webhook(
    State(s): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode> {
    if s.config.mac_relay {
        return Err(denied());
    }
    signed(
        &headers,
        &body,
        &s.signing,
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| offline())?
            .as_secs(),
    )?;
    let event: Value = serde_json::from_slice(&body).map_err(|_| invalid())?;
    if event["webhook_version"] != "2026-02-03" {
        return Err(invalid());
    }
    let d = &event["data"];
    let chat = &d["chat"];
    if chat["is_group"] != false || chat["owner_handle"]["handle"] != s.config.line {
        return Ok(StatusCode::OK);
    }
    let chat_id = uuid::Uuid::parse_str(field(chat, "id", 64)?)
        .map_err(|_| invalid())?
        .to_string();
    let message = field(d, "id", 80)?;
    if event["event_type"] == "message.received" {
        if d["direction"] != "inbound"
            || d["sender_handle"]["is_me"] != false
            || d["service"] != "iMessage"
        {
            return Ok(StatusCode::OK);
        }
        let phone = field(&d["sender_handle"], "handle", 20)?;
        if s.config.imessage_signin {
            if let Some(proof) = d["parts"]
                .as_array()
                .filter(|parts| parts.len() == 1 && parts[0]["type"] == "text")
                .and_then(|parts| parts[0]["value"].as_str())
                .and_then(|text| text.trim().strip_prefix("Sign in to my Kageha desk "))
            {
                if proof.len() == 32 && proof.bytes().all(|b| b.is_ascii_hexdigit()) {
                    s.db.execute("UPDATE personal_challenges c SET verified_chat=$1 FROM personal_owners o
                        WHERE c.proof=$2 AND c.owner=o.id AND o.phone=$3 AND NOT o.suspended
                        AND c.expires>now() AND (o.active OR o.expires>now())
                        AND (c.verified_chat IS NULL OR c.verified_chat=$1) AND (o.chat IS NULL OR o.chat=$1)",
                        &[&chat_id,&digest(proof),&phone]).await.map_err(|_|offline())?;
                }
                return Ok(StatusCode::OK);
            }
        }
        let row=s.db.query_opt("UPDATE personal_owners SET chat=$2 WHERE phone=$1 AND active AND NOT suspended AND (chat IS NULL OR chat=$2) RETURNING id",&[&phone,&chat_id]).await.map_err(|_|offline())?;
        let Some(row) = row else {
            return Ok(StatusCode::OK);
        };
        let owner = row.get::<_, &str>(0);
        if s.config
            .slots
            .get(owner)
            .is_none_or(|slot| slot.phone != phone)
        {
            return Err(denied());
        }
        let incoming = InboundMessage::from_webhook(&s, d, &event)?;
        if !incoming.parts.is_empty() {
            enqueue_inbound(&s, owner, phone, &chat_id, message, incoming).await?;
        }
    } else if let Some(state) = match event["event_type"].as_str() {
        Some("message.delivered" | "message.read") => Some("delivered"),
        Some("message.failed") => Some("failed"),
        _ => None,
    } {
        if d["direction"] != "outbound" {
            return Ok(StatusCode::OK);
        }
        if let Some(row) =
            s.db.query_opt(
                "SELECT id,phone FROM personal_owners WHERE chat=$1 AND active AND NOT suspended",
                &[&chat_id],
            )
            .await
            .map_err(|_| offline())?
        {
            let id: &str = row.get(0);
            if s.config
                .slots
                .get(id)
                .is_some_and(|slot| slot.phone == row.get::<_, &str>(1))
            {
                s.gateway(id, "receipt", &json!({"receipt":message,"state":state}))
                    .await?;
            }
        }
    }
    Ok(StatusCode::OK)
}

struct InboundJob {
    owner: String,
    message: String,
    phone: String,
    chat: String,
    payload: String,
    attempts: i32,
    claim: String,
}

impl InboundJob {
    async fn claim(s: &Hub, owner: &str) -> Result<Option<Self>> {
        let claim = uuid::Uuid::new_v4().to_string();
        let lease_seconds = INBOUND_TIMEOUT.as_secs() as i32 + 15;
        let row = s.db.query_opt(
            "WITH oldest AS (
                SELECT message FROM personal_linq_inbound WHERE owner=$1 AND payload IS NOT NULL
                ORDER BY sequence LIMIT 1
            )
            UPDATE personal_linq_inbound q SET claim=$2,attempts=attempts+1,
                claimed_until=now()+make_interval(secs=>$3::integer)
            FROM oldest WHERE q.owner=$1 AND q.message=oldest.message AND q.payload IS NOT NULL
                AND q.retry_at<=now() AND (q.claimed_until IS NULL OR q.claimed_until<=now())
            RETURNING q.message,q.phone,q.chat,q.payload,q.attempts",
            &[&owner, &claim, &lease_seconds],
        ).await.map_err(|_| offline())?;
        Ok(row.map(|row| Self {
            owner: owner.to_owned(),
            message: row.get(0),
            phone: row.get(1),
            chat: row.get(2),
            payload: row.get(3),
            attempts: row.get(4),
            claim,
        }))
    }

    async fn route_active(&self, s: &Hub) -> Result<bool> {
        if s.config.slots.get(&self.owner).is_none_or(|slot| slot.phone != self.phone) {
            return Ok(false);
        }
        Ok(s.db.query_opt(
            "SELECT 1 FROM personal_owners o JOIN personal_linq_inbound q ON q.owner=o.id
            WHERE o.id=$1 AND o.phone=$2 AND o.chat=$3 AND o.active AND NOT o.suspended
                AND q.message=$4 AND q.claim=$5 AND q.claimed_until>now()",
            &[&self.owner, &self.phone, &self.chat, &self.message, &self.claim],
        ).await.map_err(|_| offline())?.is_some())
    }

    async fn run(&self, s: &Hub) -> Result<()> {
        if !self.route_active(s).await? {
            return Err(denied());
        }
        let incoming: InboundMessage = serde_json::from_str(&self.payload).map_err(|_| invalid())?;
        tokio::time::timeout(INBOUND_TIMEOUT, deliver_inbound(s, self, &incoming))
            .await
            .map_err(|_| offline())?
    }

    async fn settle(&self, s: &Hub, result: Result<()>) -> Result<()> {
        if self.attempts < INBOUND_ATTEMPTS && result.as_ref().is_err_and(|err| err.0.is_server_error() || err.0 == StatusCode::TOO_MANY_REQUESTS) {
            let seconds = [3, 8, 20, 50, 120][(self.attempts - 1) as usize];
            s.db.execute(
                "UPDATE personal_linq_inbound SET claim=NULL,claimed_until=NULL,
                    retry_at=now()+make_interval(secs=>$4::integer)
                WHERE owner=$1 AND message=$2 AND claim=$3",
                &[&self.owner, &self.message, &self.claim, &seconds],
            ).await.map_err(|_| offline())?;
        } else {
            s.db.execute(
                "UPDATE personal_linq_inbound SET claim=NULL,claimed_until=NULL,
                    payload=NULL,slot=NULL,phone='',chat='',finished_at=now(),failed=$4
                WHERE owner=$1 AND message=$2 AND claim=$3",
                &[&self.owner, &self.message, &self.claim, &result.is_err()],
            ).await.map_err(|_| offline())?;
        }
        Ok(())
    }
}

pub async fn dispatch_inbound(s: Shared) {
    for owner in s.config.slots.keys().cloned() {
        let state = s.clone();
        tokio::spawn(async move {
            loop {
                match InboundJob::claim(&state, &owner).await {
                    Ok(Some(job)) => {
                        let result = if job.attempts <= INBOUND_ATTEMPTS {
                            job.run(&state).await
                        } else {
                            Err(offline())
                        };
                        if job.settle(&state, result).await.is_ok() {
                            continue;
                        }
                    }
                    Ok(None) => {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        continue;
                    }
                    Err(_) => {}
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });
    }
    loop {
        // Completed rows retain only the routing key for deduplication. Bound
        // retention while staying beyond the carrier's 30-minute retry window.
        let _ = s.db.execute(
            "DELETE FROM personal_linq_inbound WHERE (owner,message) IN (
                SELECT owner,message FROM personal_linq_inbound
                WHERE finished_at<now()-interval '2 days' LIMIT 500
            )", &[],
        ).await;
        tokio::time::sleep(Duration::from_secs(300)).await;
    }
}

// Reserve the delivery once. Interrupted uploads fall back to the authenticated
// file link. A replayed send uses the original provider idempotency key.
async fn media(s: &Shared, owner: &str, row: &Value) -> Result<Option<String>> {
    let id = field(row, "id", 4096)?;
    let prior =
        s.db.query_opt(
            "SELECT remote_id,ready FROM personal_media WHERE owner=$1 AND delivery=$2",
            &[&owner, &id],
        )
        .await
        .map_err(|_| offline())?;
    if let Some(prior) = prior {
        return Ok(if prior.get::<_, bool>(1) {
            prior.get(0)
        } else {
            None
        });
    }
    if s.db
        .execute(
            "INSERT INTO personal_media(owner,delivery) VALUES($1,$2) ON CONFLICT DO NOTHING",
            &[&owner, &id],
        )
        .await
        .map_err(|_| offline())?
        != 1
    {
        return Err(offline());
    }
    let link = field(row, "text", 16000)?
        .lines()
        .last()
        .and_then(|line| line.rsplit('/').next())
        .ok_or_else(invalid)?;
    let file = s
        .gateway(owner, "file", &json!({"id":link}))
        .await?
        .bytes()
        .await
        .map_err(|_| offline())?;
    let content_type=match row["mime"].as_str().ok_or_else(invalid)? {
        "audio/wave"|"audio/wav" => "audio/x-wav",
        "audio/mp4" => "audio/x-m4a",
        "audio/aiff" => "audio/x-aiff",
        mime => mime,
    };
    let meta = s
        .http
        .post(format!("{}/attachments", s.linq_api))
        .bearer_auth(&s.linq)
        .json(
            &json!({"filename":row["filename"],"content_type":content_type,"size_bytes":file.len()}),
        )
        .send()
        .await
        .map_err(|_| offline())?
        .error_for_status()
        .map_err(|_| offline())?
        .json::<Value>()
        .await
        .map_err(|_| offline())?;
    let remote = field(&meta, "attachment_id", 80).or_else(|_| field(&meta, "id", 80))?;
    uuid::Uuid::parse_str(remote).map_err(|_| invalid())?;
    s.db.execute(
        "UPDATE personal_media SET remote_id=$3 WHERE owner=$1 AND delivery=$2",
        &[&owner, &id, &remote],
    )
    .await
    .map_err(|_| offline())?;
    let url = reqwest::Url::parse(field(&meta, "upload_url", 8192)?).map_err(|_| invalid())?;
    let fixture = cfg!(debug_assertions)
        && s.linq_api.starts_with("http://127.0.0.1:")
        && url.origin().ascii_serialization() == s.linq_api;
    if !fixture && url.scheme() != "https" {
        return Err(invalid());
    }
    let mut put = s.http.put(url);
    if let Some(headers) = meta["required_headers"].as_object() {
        for (key, value) in headers {
            put = put.header(key, value.as_str().ok_or_else(invalid)?);
        }
    }
    put.body(file)
        .send()
        .await
        .map_err(|_| offline())?
        .error_for_status()
        .map_err(|_| offline())?;
    s.db.execute(
        "UPDATE personal_media SET ready=true WHERE owner=$1 AND delivery=$2",
        &[&owner, &id],
    )
    .await
    .map_err(|_| offline())?;
    Ok(Some(remote.to_owned()))
}
fn tapback_payload(reaction: &Value) -> Result<(String, Value)> {
    let target = uuid::Uuid::parse_str(field(reaction, "message", 64)?)
        .map_err(|_| invalid())?
        .to_string();
    let body = match (reaction["type"].as_str(), reaction["custom_emoji"].as_str()) {
        (Some(kind @ ("like" | "love")), None) => json!({"operation":"add","type":kind}),
        (Some("custom"), Some(emoji @ ("👀" | "😮"))) => {
            json!({"operation":"add","type":"custom","custom_emoji":emoji})
        }
        _ => return Err(invalid()),
    };
    Ok((target, body))
}

fn tapback_observed(message: &Value, target: &str, payload: &Value) -> bool {
    message["id"] == target
        && message["parts"]
            .get(0)
            .and_then(|part| part["reactions"].as_array())
            .is_some_and(|reactions| {
                reactions.iter().any(|r| {
                    r["is_me"] == true
                        && r["type"] == payload["type"]
                        && r["custom_emoji"] == payload["custom_emoji"]
                })
            })
}

async fn deliver_tapback(s: &Shared, owner: &str, id: &str, listed: &Value) -> Result<()> {
    let reconciling = listed["reconcile"] == true;
    let claim;
    let reaction = if reconciling {
        listed
    } else {
        claim = s
            .gateway(owner, "tapback", &json!({"id":id,"op":"claim"}))
            .await?
            .json::<Value>()
            .await
            .map_err(|_| offline())?;
        if claim["claimed"] != true {
            return Ok(());
        }
        &claim["reaction"]
    };
    let (target, body) = tapback_payload(reaction)?;
    let endpoint = format!("{}/messages/{target}", s.linq_api);
    let timeout = std::time::Duration::from_secs(5);
    let status = if reconciling {
        // A lost response or a hub restart leaves a durable claim. Query the
        // original message, and never repeat an ambiguous reaction request.
        match s
            .http
            .get(&endpoint)
            .bearer_auth(&s.linq)
            .timeout(timeout)
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => {
                match response.json::<Value>().await {
                    Ok(value)
                        if tapback_observed(
                            value
                                .get("message")
                                .filter(|message| message.is_object())
                                .unwrap_or(&value),
                            &target,
                            &body,
                        ) =>
                    {
                        "accepted"
                    }
                    _ => "recheck",
                }
            }
            _ => "recheck",
        }
    } else {
        match s
            .http
            .post(format!("{endpoint}/reactions"))
            .bearer_auth(&s.linq)
            .timeout(timeout)
            .json(&body)
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => "accepted",
            Ok(response)
                if matches!(
                    response.status().as_u16(),
                    400 | 401 | 403 | 404 | 405 | 422
                ) =>
            {
                "rejected"
            }
            _ => "recheck",
        }
    };
    s.gateway(owner, "tapback", &json!({"id":id,"op":status}))
        .await?;
    Ok(())
}

async fn delivery_allowed(s: &Shared, owner: &str, id: &str) -> Result<bool> {
    let status = s.gateway(owner, "allow-delivery", &json!({"id": id})).await?
        .json::<Value>().await.map_err(|_| offline())?;
    Ok(status["allowed"] == true)
}

async fn drain(s: &Shared, owner: &str, chat: &str, acknowledgements: bool) -> Result<()> {
    let rows = s
        .gateway(owner, "outbox", &json!({"acknowledgements": acknowledgements, "tapbacks": acknowledgements}))
        .await?
        .json::<Value>()
        .await
        .map_err(|_| offline())?;
    for row in rows["messages"].as_array().ok_or_else(offline)? {
        let id = field(row, "id", 4096)?;
        // Older gateways return both lanes. Keep the send claim unique across versions.
        if id.starts_with("task-ack:") != acknowledgements { continue; }
        if acknowledgements && row["reaction"].is_object() {
            deliver_tapback(s, owner, id, &row["reaction"]).await?;
            continue;
        }
        let prior = s.db.query_opt(
            "SELECT receipt FROM personal_linq_sends WHERE owner=$1 AND delivery=$2 AND receipt IS NOT NULL",
            &[&owner,&id],
        ).await.map_err(|_| offline())?;
        if let Some(prior) = prior {
            let receipt: String = prior.get(0);
            s.gateway(owner,"receipt",&json!({"id":id,"state":"sent","receipt":receipt})).await?;
            continue;
        }
        let mut body = json!({"message":{"idempotency_key":digest(&format!("{owner}/{chat}/{id}")),"parts":[{"type":"text","value":row["text"]}]}});
        if let Some(reply) = row["reply"]
            .as_str()
            .filter(|r| uuid::Uuid::parse_str(r).is_ok())
        {
            body["message"]["reply_to"] = json!({"message_id":reply});
        }
        if row["filename"].is_string() {
            if !delivery_allowed(s, owner, id).await? {
                continue;
            }
            if let Some(remote) = media(s, owner, row).await? {
                body["message"]["parts"] = json!([{"type":"media","attachment_id":remote}]);
            }
        }
        // Outbox entries can be cancelled while media is being prepared.
        if !delivery_allowed(s, owner, id).await? {
            continue;
        }
        // A retry must carry the same recipient and payload as the original key.
        let phone = &s.config.slots[owner].phone;
        let payload_digest = digest(&body.to_string());
        let pinned = s.db.execute(
            "INSERT INTO personal_linq_sends(owner,delivery,chat,payload_digest)
             SELECT id,$2,chat,$5 FROM personal_owners WHERE id=$1 AND chat=$3 AND phone=$4 AND active AND NOT suspended
             ON CONFLICT(owner,delivery) DO UPDATE SET payload_digest=EXCLUDED.payload_digest
             WHERE personal_linq_sends.chat=EXCLUDED.chat AND personal_linq_sends.payload_digest=EXCLUDED.payload_digest",
            &[&owner,&id,&chat,phone,&payload_digest],
        ).await.map_err(|_| offline())?;
        if pinned != 1 {
            continue;
        }
        let res = s
            .http
            .post(format!("{}/chats/{chat}/messages", s.linq_api))
            .bearer_auth(&s.linq)
            .json(&body)
            .send()
            .await
            .map_err(|_| offline())?;
        if matches!(res.status().as_u16(), 408 | 409 | 429) || res.status().is_server_error() {
            return Err(offline());
        }
        let receipt = if res.status().is_success() {
            let sent = res.json::<Value>().await.map_err(|_| offline())?;
            let receipt = field(&sent["message"],"id",80)?;
            let recorded = s.db.execute(
                "UPDATE personal_linq_sends SET receipt=$4 WHERE owner=$1 AND delivery=$2 AND chat=$3
                 AND (receipt IS NULL OR receipt=$4)",
                &[&owner,&id,&chat,&receipt],
            ).await.map_err(|_| offline())?;
            if recorded != 1 {
                return Err(offline());
            }
            json!({"id":id,"state":"sent","receipt":receipt})
        } else {
            json!({"id":id,"state":"failed"})
        };
        s.gateway(owner, "receipt", &receipt).await?;
    }
    Ok(())
}
async fn dispatch_connected(s: &Shared, locks: &Client, jobs: &mut JoinSet<String>) -> Result<()> {
    let mut inflight = HashSet::new();
    loop {
        while let Some(done) = jobs.try_join_next() {
            let key = done.map_err(|_| offline())?;
            let unlocked: bool = locks.query_one("SELECT pg_advisory_unlock(hashtextextended($1,0))", &[&key])
                .await.map_err(|_| offline())?.get(0);
            if !unlocked {
                return Err(offline());
            }
            inflight.remove(&key);
        }
        let owners = locks.query("SELECT id,chat,phone FROM personal_owners WHERE active AND NOT suspended AND chat IS NOT NULL", &[])
            .await.map_err(|_| offline())?;
        for row in owners {
            let id: String = row.get(0);
            let chat: String = row.get(1);
            if uuid::Uuid::parse_str(&chat).is_err() || s.config.slots.get(&id).is_none_or(|slot| slot.phone != row.get::<_, &str>(2)) {
                continue;
            }
            for acknowledgements in [true, false] {
                let key = format!("kageha-personal-linq-outbound:{id}:{acknowledgements}");
                if inflight.contains(&key) {
                    continue;
                }
                let acquired: bool = locks.query_one("SELECT pg_try_advisory_lock(hashtextextended($1,0))", &[&key])
                    .await.map_err(|_| offline())?.get(0);
                if !acquired {
                    continue;
                }
                inflight.insert(key.clone());
                let state = s.clone();
                let chat = chat.clone();
                let owner = id.clone();
                jobs.spawn(async move {
                    if drain(&state, &owner, &chat, acknowledgements).await.is_err() {
                        eprintln!("Personal delivery temporarily unavailable for slot {owner}");
                        tokio::time::sleep(Duration::from_secs(4)).await;
                    }
                    key
                });
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

pub async fn dispatch(s: Shared, mut pg: Config) {
    pg.application_name("kageha-personal-linq-outbound")
        .connect_timeout(Duration::from_secs(4));
    loop {
        if let Ok((locks, connection)) = pg.connect(NoTls).await {
            // This connection owns the lane locks. Cancel this hub's sends if it
            // closes so the next dispatcher can resume with the same send keys.
            let mut jobs = JoinSet::new();
            tokio::select! {
                _ = connection => {},
                _ = dispatch_connected(&s,&locks,&mut jobs) => {},
            }
            jobs.shutdown().await;
        }
        eprintln!("Personal outbound dispatcher reconnecting");
        tokio::time::sleep(Duration::from_secs(4)).await;
    }
}
