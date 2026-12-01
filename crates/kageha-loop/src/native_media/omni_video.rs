//! Private, single-request image-to-video generation through Gemini Interactions.
use super::{
    validate_gemini, ImageReference, GEMINI_API, KIND, MAX_IMAGE_REFERENCES,
    MAX_IMAGE_REFERENCE_BYTES,
};
use crate::{
    native_io, ui_credentials, ui_settings,
    ui_store::{self as store, db_error, ApiResult},
    webui::Database,
};
use kageha_contracts::execution::Control;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io,
    time::{Duration, Instant},
};

pub(crate) const MODEL: &str = "gemini-omni-1.2-flash";
const PROVIDER: &str = "gemini";
const CREDENTIAL: &str = "media:gemini";
const MIME: &str = "video/mp4";
const MAX_VIDEO_BYTES: usize = 24 * 1024 * 1024;
const MAX_ENCODED_VIDEO_BYTES: usize = 4 * MAX_VIDEO_BYTES.div_ceil(3);
const MAX_RESPONSE_BYTES: usize = MAX_ENCODED_VIDEO_BYTES + 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy)]
pub(crate) enum AspectRatio {
    Portrait,
    Landscape,
}

impl AspectRatio {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Portrait => "9:16",
            Self::Landscape => "16:9",
        }
    }
}

pub(crate) struct VideoParams<'a> {
    pub(crate) prompt: &'a str,
    pub(crate) references: &'a [ImageReference],
    pub(crate) duration_seconds: u8,
    pub(crate) aspect_ratio: AspectRatio,
}

#[derive(Debug, Serialize)]
pub(crate) struct ProviderReceipt {
    provider: &'static str,
    model: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    interaction_id: Option<String>,
    content_type: &'static str,
    sha256: String,
    bytes: usize,
}

#[derive(Debug)]
pub(crate) struct GeneratedVideo {
    pub(crate) bytes: Vec<u8>,
    pub(crate) receipt: ProviderReceipt,
}

fn require_managed_gemini(connection: &rusqlite::Connection) -> ApiResult<()> {
    let row = store::get(connection, KIND, PROVIDER)
        .map_err(db_error)?
        .filter(|row| {
            row["id"] == PROVIDER && row["protocol"] == "gemini" && row["enabled"] != false
        })
        .ok_or((409, "Connect the Gemini media provider first".into()))?;
    validate_gemini(&row)?;
    if !ui_credentials::managed(connection, CREDENTIAL)?
        || !ui_credentials::usable_or_anonymous(connection, CREDENTIAL)
    {
        return Err((
            403,
            "The managed Gemini media credential is unavailable".into(),
        ));
    }
    Ok(())
}

// This establishes local credential readiness. Model entitlement is learned from Google.
pub(crate) fn ready(db: &Database) -> bool {
    db.lock()
        .is_ok_and(|connection| require_managed_gemini(&connection).is_ok())
}

fn request_body(params: &VideoParams<'_>) -> ApiResult<Vec<u8>> {
    super::validate_image_prompt(params.prompt)?;
    if !(3..=15).contains(&params.duration_seconds) {
        return Err((
            400,
            "Choose a video duration from 3 to 15 whole seconds".into(),
        ));
    }
    if !(1..=MAX_IMAGE_REFERENCES).contains(&params.references.len()) {
        return Err((
            400,
            format!("Use 1 to {MAX_IMAGE_REFERENCES} verified image references"),
        ));
    }
    let mut remaining = MAX_IMAGE_REFERENCE_BYTES;
    let mut input = Vec::with_capacity(params.references.len() + 1);
    for reference in params.references {
        let mime = reference.format.to_mime_type();
        if !matches!(mime, "image/png" | "image/jpeg" | "image/webp")
            || reference.bytes.is_empty()
            || reference.bytes.len() > remaining
        {
            return Err((
                400,
                "Use verified PNG, JPEG, or WebP references totaling at most 14 MiB".into(),
            ));
        }
        remaining -= reference.bytes.len();
        input.push(json!({"type":"image","mime_type":mime,"data":data_encoding::BASE64.encode(&reference.bytes)}));
    }
    input.push(json!({"type":"text","text":params.prompt}));
    // https://aistudio.google.com/docs/omni#best-practices
    serde_json::to_vec(&json!({
        "model": MODEL,
        "input": input,
        "store": false,
        "background": false,
        "stream": false,
        "response_format": {
            "type": "video",
            "aspect_ratio": params.aspect_ratio.as_str(),
            "resolution": "720p",
            "duration": format!("{}s", params.duration_seconds),
        },
    }))
    .map_err(|_| (500, "Could not encode the video request".into()))
}

fn is_mp4(mut bytes: &[u8]) -> bool {
    if bytes.get(4..8) != Some(b"ftyp") {
        return false;
    }
    let mut has_movie = false;
    let mut has_media = false;
    while !bytes.is_empty() {
        let Some(header) = bytes.get(..8) else {
            return false;
        };
        let tag = &header[4..8];
        let small = u32::from_be_bytes(header[..4].try_into().unwrap());
        let (header_len, size) = match small {
            0 => (8, bytes.len()),
            1 => {
                let Some(extended) = bytes.get(8..16) else {
                    return false;
                };
                let Ok(size) = usize::try_from(u64::from_be_bytes(extended.try_into().unwrap()))
                else {
                    return false;
                };
                (16, size)
            }
            _ => (8, small as usize),
        };
        if size < header_len || size > bytes.len() {
            return false;
        }
        if tag == b"ftyp" && size < header_len + 8 {
            return false;
        }
        has_movie |= tag == b"moov" && size > header_len;
        has_media |= tag == b"mdat" && size > header_len;
        bytes = &bytes[size..];
    }
    has_movie && has_media
}

fn read_response(body: &[u8]) -> ApiResult<GeneratedVideo> {
    let invalid = || (502, "Gemini did not return one complete inline MP4".into());
    let reply: Value = serde_json::from_slice(body).map_err(|_| invalid())?;
    if reply["object"] != "interaction" || reply["status"] != "completed" || reply["model"] != MODEL
    {
        return Err(invalid());
    }
    let mut outputs = reply["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|step| step["type"] == "model_output")
        .flat_map(|step| step["content"].as_array().into_iter().flatten())
        .filter(|item| item["type"] == "video");
    let output = outputs.next().ok_or_else(invalid)?;
    if outputs.next().is_some() || output["mime_type"] != MIME || !output["uri"].is_null() {
        return Err(invalid());
    }
    let data = output["data"]
        .as_str()
        .filter(|data| !data.is_empty())
        .ok_or_else(invalid)?;
    if data.len() > MAX_ENCODED_VIDEO_BYTES {
        return Err((
            413,
            "The generated video exceeds the available size limit".into(),
        ));
    }
    let bytes = data_encoding::BASE64
        .decode(data.as_bytes())
        .map_err(|_| invalid())?;
    if !is_mp4(&bytes) {
        return Err(invalid());
    }
    let interaction_id = reply["id"]
        .as_str()
        .filter(|id| {
            (1..=256).contains(&id.len())
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
        .map(str::to_owned);
    let receipt = ProviderReceipt {
        provider: PROVIDER,
        model: MODEL,
        interaction_id,
        content_type: MIME,
        sha256: format!("{:x}", Sha256::digest(&bytes)),
        bytes: bytes.len(),
    };
    Ok(GeneratedVideo { bytes, receipt })
}

fn check(control: &Control<'_>) -> ApiResult<()> {
    control.check().map_err(|error| {
        if error.kind() == io::ErrorKind::Interrupted {
            (499, "Video generation was stopped".into())
        } else {
            (408, "The video generation deadline elapsed".into())
        }
    })
}

fn provider_error(status: u16) -> (u16, String) {
    let (status, message) = match status {
        400 => (400, "Gemini rejected this video generation request"),
        401 | 403 => (403, "The connected Google project does not currently have access to Gemini Omni video generation"),
        402 => (402, "The connected Google project’s prepaid credits are depleted"),
        404 => (404, "Gemini Omni video generation is unavailable for the connected Google project"),
        429 => (429, "Google reported a video quota or rate limit for this project"),
        _ => (502, "Gemini did not confirm video generation. Check the original request before trying again."),
    };
    (status, message.into())
}

pub(crate) fn generate(
    db: &Database,
    params: VideoParams<'_>,
    control: &Control<'_>,
) -> ApiResult<GeneratedVideo> {
    check(control)?;
    let body = request_body(&params)?;
    let key = {
        let connection = db.lock().map_err(db_error)?;
        require_managed_gemini(&connection)?;
        let key = ui_settings::secret(&connection, CREDENTIAL)?;
        if key.is_empty() || key.len() > 8192 || key.chars().any(char::is_control) {
            return Err((
                403,
                "The managed Gemini media credential is unavailable".into(),
            ));
        }
        key
    };
    check(control)?;
    let timeout = control.deadline.map_or(TIMEOUT, |deadline| {
        TIMEOUT.min(deadline.saturating_duration_since(Instant::now()))
    });
    if timeout.is_zero() {
        return Err((408, "The video generation deadline elapsed".into()));
    }
    let response = native_io::http(
        &format!("{GEMINI_API}/interactions"),
        "POST",
        &[("Content-Type".into(), "application/json".into()), ("x-goog-api-key".into(), key)],
        body,
        control.cancelled,
        timeout,
        MAX_RESPONSE_BYTES,
    ).map_err(|_| (502, "Could not confirm the dispatched Gemini video request. Check its original outcome before trying again.".into()))?;
    check(control)?;
    if !(200..300).contains(&response.status) {
        return Err(provider_error(response.status));
    }
    read_response(&response.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_image(bytes: &[u8], format: image::ImageFormat) -> ImageReference {
        ImageReference {
            sha256: format!("{:x}", Sha256::digest(bytes)),
            bytes: bytes.to_vec(),
            format,
        }
    }

    #[test]
    fn only_the_exact_enabled_managed_gemini_credential_is_locally_ready() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        store::initialize(&connection).unwrap();
        ui_credentials::initialize(&connection).unwrap();
        let mut provider = json!({"id": PROVIDER, "protocol": "gemini", "base_url": GEMINI_API,
            "models": {"image": "gemini-3.1-flash-image"}});
        store::put(&connection, KIND, PROVIDER, provider.clone()).unwrap();
        let db = crate::agent_host::DatabaseState::open(connection).unwrap();
        assert!(!ready(&db));
        {
            let connection = db.lock().unwrap();
            super::super::seed_key(&connection, PROVIDER, "synthetic-managed-test-key").unwrap();
        }
        assert!(ready(&db));
        {
            let connection = db.lock().unwrap();
            provider["base_url"] = json!("https://another.example/v1beta");
            store::put(&connection, KIND, PROVIDER, provider.clone()).unwrap();
        }
        assert!(!ready(&db));
        {
            let connection = db.lock().unwrap();
            provider["base_url"] = json!(GEMINI_API);
            store::put(&connection, KIND, PROVIDER, provider).unwrap();
            ui_credentials::delete(&connection, CREDENTIAL).unwrap();
        }
        assert!(!ready(&db));
    }

    fn mp4_boxes() -> Vec<u8> {
        let mut bytes = Vec::new();
        for (tag, payload) in [
            (b"ftyp", &b"isom\0\0\0\0"[..]),
            (b"moov", b"metadata"),
            (b"mdat", b"video bytes"),
        ] {
            bytes.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            bytes.extend_from_slice(tag);
            bytes.extend_from_slice(payload);
        }
        bytes
    }

    #[test]
    fn request_uses_private_inline_generation_and_retains_reference_order() {
        let references = [
            fixture_image(b"scene", image::ImageFormat::Png),
            fixture_image(b"tin", image::ImageFormat::Jpeg),
        ];
        let request = request_body(&VideoParams {
            prompt: "A whisk rotates",
            references: &references,
            duration_seconds: 4,
            aspect_ratio: AspectRatio::Portrait,
        })
        .unwrap();
        let body: Value = serde_json::from_slice(&request).unwrap();
        assert_eq!(
            body,
            json!({"model":MODEL,"input":[
                {"type":"image","mime_type":"image/png","data":"c2NlbmU="},
                {"type":"image","mime_type":"image/jpeg","data":"dGlu"},
                {"type":"text","text":"A whisk rotates"}],
                "store":false,"background":false,"stream":false,
                "response_format":{"type":"video","aspect_ratio":"9:16","resolution":"720p","duration":"4s"}
            })
        );
    }

    #[test]
    fn request_rejects_invalid_length_and_unpinnable_references() {
        let mut params = VideoParams {
            prompt: "Make a video",
            references: &[],
            duration_seconds: 4,
            aspect_ratio: AspectRatio::Landscape,
        };
        assert_eq!(request_body(&params).unwrap_err().0, 400);
        let images = [fixture_image(b"scene", image::ImageFormat::Gif)];
        params.references = &images;
        assert_eq!(request_body(&params).unwrap_err().0, 400);
        let images = [fixture_image(b"scene", image::ImageFormat::Png)];
        params.references = &images;
        params.duration_seconds = 16;
        assert_eq!(request_body(&params).unwrap_err().0, 400);
        params.duration_seconds = 4;
        params.prompt = " ";
        assert_eq!(request_body(&params).unwrap_err().0, 400);
    }

    #[test]
    fn response_requires_the_authoritative_completed_model_output() {
        let bytes = mp4_boxes();
        let data = data_encoding::BASE64.encode(&bytes);
        let item = json!({"type":"video","mime_type":MIME,"data":data});
        let mut body = json!({"object":"interaction","status":"completed","model":MODEL,"id":"v1_sample",
            "steps":[{"type":"user_input","content":[item.clone()]},{"type":"model_output","content":[item.clone()]}]});
        let receipt = read_response(&serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(receipt.bytes, bytes);
        assert_eq!(receipt.receipt.interaction_id.as_deref(), Some("v1_sample"));
        assert_eq!(
            receipt.receipt.sha256,
            format!("{:x}", Sha256::digest(bytes))
        );

        body.as_object_mut().unwrap().remove("id");
        assert!(read_response(&serde_json::to_vec(&body).unwrap())
            .unwrap()
            .receipt
            .interaction_id
            .is_none());
        body["steps"][1]["content"] = json!([]);
        body["output_video"] = item.clone();
        assert!(read_response(&serde_json::to_vec(&body).unwrap()).is_err());
        body["steps"][1]["content"] = json!([item.clone(), item.clone()]);
        assert!(read_response(&serde_json::to_vec(&body).unwrap()).is_err());
        body["steps"][1]["content"] = json!([item]);
        body["steps"][1]["content"][0]["data"] =
            json!(data_encoding::BASE64.encode(b"not a video"));
        assert!(read_response(&serde_json::to_vec(&body).unwrap()).is_err());
    }

    #[test]
    fn response_does_not_follow_urls_or_accept_an_incomplete_video() {
        let body = json!({"object":"interaction","status":"completed","model":MODEL,
            "steps":[{"type":"model_output","content":[{"type":"video","mime_type":MIME,"uri":"https://other.example/video.mp4"}]}]});
        assert!(read_response(&serde_json::to_vec(&body).unwrap()).is_err());
        let mut bytes = mp4_boxes();
        bytes.pop();
        assert!(!is_mp4(&bytes));
        assert_eq!(provider_error(403).0, 403);
        assert_eq!(provider_error(402).0, 402);
        assert_eq!(provider_error(429).0, 429);
        assert_eq!(provider_error(500).0, 502);
    }
}
