//! Stateful WebSocket framing only. Tool authority and interruption belong to the host.
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::io;
use tokio_rustls::{client::TlsStream, rustls::{ClientConfig, RootCertStore, pki_types::ServerName}, TlsConnector};
use tokio_tungstenite::{client_async, tungstenite::{client::IntoClientRequest, Message}, WebSocketStream};

pub enum Event {
    Ready,
    Audio(String),
    Transcript { role: &'static str, text: String, final_turn: bool, item: Option<String> },
    Committed(String),
    Calls(Vec<Value>),
    Interrupted,
    CancelledCalls(Vec<Value>),
    SpeechStarted,
    Finished,
}

pub trait LiveTransport: Send + Sync {
    fn endpoint(&self) -> String;
    fn authorization(&self, key: &str) -> (&'static str, String);
    fn setup(&self, instructions: &str, functions: &[Value]) -> Value;
    fn audio(&self, pcm: &str) -> Value;
    fn text(&self, text: &str) -> Vec<Value>;
    fn cancel(&self) -> Option<Value> { None }
    fn image(&self, jpeg: &str, bounds: &Value) -> Value;
    fn results(&self, outputs: &[Value]) -> Vec<Value>;
    fn events(&self, message: &Value) -> io::Result<Vec<Event>>;
}

pub struct GeminiLive(String);
pub struct OpenAiRealtime(String);

impl GeminiLive {
    pub fn new(model: Option<String>) -> io::Result<Self> {
        live_model(model, "KAGEHA_GEMINI_LIVE_MODEL", "gemini-4-live").map(Self)
    }
}
impl OpenAiRealtime {
    pub fn new(model: Option<String>) -> io::Result<Self> {
        live_model(model, "KAGEHA_OPENAI_REALTIME_MODEL", "gpt-realtime-2.1").map(Self)
    }
}
type Socket = WebSocketStream<TlsStream<tokio::net::TcpStream>>;
pub struct Connection(pub Box<dyn LiveTransport>, Socket);

impl Connection {
    pub async fn open(adapter: Box<dyn LiveTransport>, key: &str, instructions: &str, functions: &[Value]) -> io::Result<Self> {
        let mut request = adapter.endpoint().into_client_request().map_err(io::Error::other)?;
        let (header, value) = adapter.authorization(key);
        request.headers_mut().insert(header, value.parse().map_err(io::Error::other)?);
        let uri = request.uri();
        let host = uri.host().filter(|_| uri.scheme_str() == Some("wss")).ok_or_else(|| io::Error::other("Expected wss endpoint"))?;
        let name = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
        let tcp = connect_with_retry(host, uri.port_u16().unwrap_or(443)).await?;
        tcp.set_nodelay(true)?;
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = ClientConfig::builder().with_root_certificates(roots).with_no_client_auth();
        let tls = TlsConnector::from(std::sync::Arc::new(config)).connect(name, tcp).await?;
        let (socket, _) = client_async(request, tls).await.map_err(|_| io::Error::other("Live connection failed. Check provider credentials."))?;
        let setup = adapter.setup(instructions, functions);
        let mut connection = Self(adapter, socket);
        connection.send(setup).await?;
        Ok(connection)
    }
    pub async fn ping(&mut self) -> io::Result<()> {
        self.1.send(Message::Ping(Default::default())).await.map_err(io::Error::other)
    }
    pub async fn send(&mut self, message: Value) -> io::Result<()> {
        self.1.send(Message::Text(message.to_string().into())).await.map_err(io::Error::other)
    }
    pub async fn send_all(&mut self, messages: Vec<Value>) -> io::Result<()> {
        for message in messages { self.send(message).await?; }
        Ok(())
    }
    pub async fn receive(&mut self) -> io::Result<Vec<Event>> {
        let data = self.1.next().await.ok_or_else(|| io::Error::other("Provider WebSocket EOF"))?.map_err(io::Error::other)?;
        if let Message::Close(frame) = data {
            let detail = frame.map(|f| format!(" ({}: {})", f.code, f.reason)).unwrap_or_default();
            return Err(io::Error::other(format!("Provider ended the session{detail}")));
        }
        // Tungstenite replies to Ping automatically. Control frames carry no model events.
        if !data.is_text() && !data.is_binary() { return Ok(vec![]); }
        let value: Value = serde_json::from_slice(&data.into_data())?;
        // A response can finish between local voice detection and response.cancel.
        if value["error"]["code"] == "response_cancel_not_active" { return Ok(vec![]); }
        if let Some(err) = value.get("error").or_else(|| value.get("goAway")) {
            return Err(io::Error::other(format!("Provider rejected or ended the live session: {err}")));
        }
        self.0.events(&value)
    }
}

async fn connect_with_retry(host: &str, port: u16) -> io::Result<tokio::net::TcpStream> {
    for delay_ms in [0u64, 250, 600] {
        if delay_ms > 0 { tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await; }
        match tokio::net::TcpStream::connect((host, port)).await {
            Ok(tcp) => return Ok(tcp),
            Err(err) if delay_ms == 600 => return Err(io::Error::new(err.kind(), format!("Could not connect to {host}: {err}"))),
            Err(_) => {}
        }
    }
    unreachable!()
}

// Validate both overrides before interpolating a model into a URL or resource name.
fn live_model(selected: Option<String>, env: &str, default: &str) -> io::Result<String> {
    let id = selected.filter(|s| !s.is_empty()).or_else(|| std::env::var(env).ok())
        .filter(|s| !s.is_empty()).unwrap_or_else(|| default.into());
    if id.len() > 256 || id.starts_with('.') || id.contains("..")
        || !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid live model ID"));
    }
    Ok(id)
}

impl LiveTransport for GeminiLive {
    fn endpoint(&self) -> String {
        "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent".into()
    }
    fn authorization(&self, key: &str) -> (&'static str, String) { ("x-goog-api-key", key.into()) }
    fn setup(&self, instructions: &str, functions: &[Value]) -> Value {
        let declarations = functions.iter().map(|f| json!({"name":f["name"],"description":f["description"],
            "parametersJsonSchema":f["parameters"]})).collect::<Vec<_>>();
        json!({"setup":{"model":format!("models/{}", self.0),
            "inputAudioTranscription":{},"outputAudioTranscription":{},
            "contextWindowCompression":{"slidingWindow":{}},
            "generationConfig":{"responseModalities":["AUDIO"]},"systemInstruction":{"parts":[{"text":instructions}]},
            "tools":[{"functionDeclarations":declarations}]}})
    }
    fn audio(&self, pcm: &str) -> Value {
        json!({"realtimeInput":{"audio":{"data":pcm,"mimeType":"audio/pcm;rate=24000"}}})
    }
    fn text(&self, text: &str) -> Vec<Value> {
        vec![json!({"realtimeInput":{"text":text}})]
    }
    fn image(&self, jpeg: &str, _: &Value) -> Value {
        json!({"realtimeInput":{"video":{"data":jpeg,"mimeType":"image/jpeg"}}})
    }
    fn results(&self, outputs: &[Value]) -> Vec<Value> {
        vec![json!({"toolResponse":{"functionResponses":outputs}})]
    }
    fn events(&self, v: &Value) -> io::Result<Vec<Event>> {
        let mut events = Vec::new();
        if v.get("setupComplete").is_some() { events.push(Event::Ready); }
        let content = &v["serverContent"];
        let interrupted = content["interrupted"] == true;
        let turn_complete = content["turnComplete"] == true;
        if interrupted {
            events.push(Event::Interrupted);
        } else if let Some(ids) = v["toolCallCancellation"]["ids"].as_array() {
            events.push(Event::CancelledCalls(ids.clone()));
        }
        for (role, field) in [("user", "inputTranscription"), ("assistant", "outputTranscription")] {
            if role == "assistant" && interrupted { continue; }
            let segment = &content[field];
            let final_turn = turn_complete
                || (role == "user" && (segment["finished"] == true || content.get("modelTurn").is_some() || v.get("toolCall").is_some()));
            if segment["text"].is_string() || final_turn {
                events.push(Event::Transcript { role, item: None, text: segment["text"].as_str().unwrap_or("").into(), final_turn });
            }
        }
        if interrupted { return Ok(events); }
        for data in content["modelTurn"]["parts"].as_array().into_iter().flatten()
            .filter(|p| p["inlineData"]["mimeType"].as_str().unwrap_or("audio/").starts_with("audio/"))
            .filter_map(|p| p["inlineData"]["data"].as_str().filter(|d| !d.is_empty()))
        { events.push(Event::Audio(data.into())); }
        if let Some(calls) = v["toolCall"]["functionCalls"].as_array() {
            events.push(Event::Calls(calls.iter().map(|c| json!({"id":c["id"],"name":c["name"],"arguments":c["args"]})).collect()));
        }
        if turn_complete { events.push(Event::Finished); }
        Ok(events)
    }
}

impl LiveTransport for OpenAiRealtime {
    fn endpoint(&self) -> String {
        format!("wss://api.openai.com/v1/realtime?model={}", self.0)
    }
    fn authorization(&self, key: &str) -> (&'static str, String) { ("authorization", format!("Bearer {key}")) }
    fn setup(&self, instructions: &str, functions: &[Value]) -> Value {
        let tools = functions.iter().cloned().map(|mut f| { f["type"] = json!("function"); f }).collect::<Vec<_>>();
        json!({"type":"session.update","session":{"type":"realtime","instructions":instructions,"tools":tools,
            "output_modalities":["audio"],"audio":{"input":{"transcription":{"model":"gpt-4o-mini-transcribe"},
            "turn_detection":{"type":"server_vad","interrupt_response":false,"create_response":false}}}}})
    }
    fn audio(&self, pcm: &str) -> Value { json!({"type":"input_audio_buffer.append","audio":pcm}) }
    fn text(&self, text: &str) -> Vec<Value> {
        vec![json!({"type":"conversation.item.create","item":{"type":"message","role":"user",
            "content":[{"type":"input_text","text":text}]}}),json!({"type":"response.create"})]
    }
    fn cancel(&self) -> Option<Value> { Some(json!({"type":"response.cancel"})) }
    fn image(&self, jpeg: &str, bounds: &Value) -> Value {
        json!({"type":"conversation.item.create","item":{"type":"message","role":"user","content":[
            {"type":"input_text","text":format!("Screen context {bounds}")},
            {"type":"input_image","image_url":format!("data:image/jpeg;base64,{jpeg}")}]}})
    }
    fn results(&self, outputs: &[Value]) -> Vec<Value> {
        let resume = outputs.iter().any(|o| o["response"]["cancelled"] != true);
        outputs.iter().map(|o| json!({"type":"conversation.item.create","item":{"type":"function_call_output",
            "call_id":o["id"],"output":o["response"].to_string()}})).chain(resume.then(|| json!({"type":"response.create"}))).collect()
    }
    fn events(&self, v: &Value) -> io::Result<Vec<Event>> {
        let mut events = Vec::new();
        match v["type"].as_str().unwrap_or_default() {
            "session.updated" => events.push(Event::Ready),
            "conversation.item.input_audio_transcription.completed" | "response.output_audio_transcript.done"
            | "response.output_audio_transcript.delta" => {
                let final_turn = v["type"] != "response.output_audio_transcript.delta";
                let role = if v["type"] == "conversation.item.input_audio_transcription.completed" { "user" } else { "assistant" };
                let text = v[if final_turn { "transcript" } else { "delta" }].as_str().unwrap_or("").into();
                let item = v["item_id"].as_str().map(str::to_owned);
                events.push(Event::Transcript { role, text, final_turn, item });
            }
            "input_audio_buffer.committed" => events.push(Event::Committed(v["item_id"].as_str().unwrap_or("").into())),
            "response.output_audio.delta" => if let Some(delta) = v["delta"].as_str() { events.push(Event::Audio(delta.into())); },
            "input_audio_buffer.speech_started" => events.push(Event::SpeechStarted),
            "response.done" if v["response"]["status"] == "failed" => return Err(io::Error::other("Realtime response failed")),
            "response.done" => {
                let completed = v["response"]["status"] == "completed";
                if !completed { events.push(Event::Interrupted); }
                let mut calls = Vec::new();
                for item in v["response"]["output"].as_array().into_iter().flatten().filter(|i| i["type"] == "function_call") {
                    let args = if completed { serde_json::from_str(item["arguments"].as_str().unwrap_or("{}"))? } else { json!({}) };
                    calls.push(json!({"id":item["call_id"],"name":item["name"],"arguments":args}));
                }
                if !calls.is_empty() { events.push(Event::Calls(calls)); }
                events.push(Event::Finished);
            }
            _ => {}
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_model_ids_are_freeform_single_segments() {
        let custom = Some("custom_live-5.2".to_owned());
        assert!(OpenAiRealtime::new(custom.clone()).unwrap().endpoint().ends_with("?model=custom_live-5.2"));
        assert_eq!(GeminiLive::new(custom).unwrap().setup("", &[])["setup"]["model"], "models/custom_live-5.2");
        for bad in ["../live", ".", "a..b", "a&key=x", "a%2Fb", "a?b", "a#b", r"a\b", "a b"] {
            assert!(OpenAiRealtime::new(Some(bad.into())).is_err());
        }
    }

    #[test]
    fn live_text_transcript_and_cancel_keep_one_conversation() {
        let (google, realtime) = (GeminiLive("test".into()), OpenAiRealtime("test".into()));
        assert_eq!(google.text("go")[0]["realtimeInput"]["text"], "go");
        assert_eq!(realtime.text("go")[1]["type"], "response.create");
        assert_eq!(realtime.cancel().unwrap()["type"], "response.cancel");
        let cancelled = realtime.results(&[json!({"id":"x","response":{"cancelled":true}})]);
        assert_eq!(cancelled.len(), 1);
        assert_eq!(cancelled[0]["item"]["call_id"], "x");
        let events = google.events(&json!({"toolCallCancellation":{"ids":["old"]}})).unwrap();
        assert!(matches!(&events[0], Event::CancelledCalls(ids) if ids[0] == "old"));
        let events = google.events(&json!({"serverContent":{"inputTranscription":{"text":"go"},"turnComplete":true}})).unwrap();
        assert!(matches!(&events[0], Event::Transcript { role:"user", text, final_turn:true, .. } if text == "go"));
        let events = realtime.events(&json!({"type":"response.output_audio_transcript.delta","delta":"ok"})).unwrap();
        assert!(matches!(&events[0], Event::Transcript { role:"assistant", text, final_turn:false, .. } if text == "ok"));
    }

    #[test]
    fn adapters_preserve_tool_ids_and_full_catalog() {
        let (google, realtime) = (GeminiLive("test".into()), OpenAiRealtime("test".into()));
        let functions = [json!({"name":"shell","description":"Run","parameters":{"type":"object"}})];
        let gemini = google.setup("test", &functions);
        assert_eq!(gemini["setup"]["tools"][0]["functionDeclarations"][0]["name"], "shell");
        let openai = realtime.setup("test", &functions);
        assert_eq!(openai["session"]["tools"][0]["name"], "shell");
        let gemini = google.events(&json!({"toolCall":{"functionCalls":[{"name":"shell","args":{},"id":"one"}]}})).unwrap();
        let openai = realtime.events(&json!({"type":"response.done","response":{"status":"completed","output":[
            {"type":"function_call","name":"shell","arguments":"{}","call_id":"one"}]}})).unwrap();
        for events in [gemini, openai] {
            let Some(Event::Calls(batch)) = events.iter().find(|e| matches!(e, Event::Calls(_))) else { panic!("missing tool call") };
            assert_eq!(batch[0], json!({"name":"shell","arguments":{},"id":"one"}));
        }
    }

    #[test]
    fn gemini_setup_enables_compression_and_events_finalize_on_turn_complete() {
        let google = GeminiLive("gemini-4-live".into());
        assert_eq!(google.setup("be brief", &[])["setup"]["contextWindowCompression"], json!({"slidingWindow":{}}));
        let mid = google.events(&json!({"serverContent":{"outputTranscription":{"text":"Part 1.","finished":true}}})).unwrap();
        assert!(matches!(&mid[0], Event::Transcript { role:"assistant", text, final_turn:false, .. } if text == "Part 1."));
        assert!(!mid.iter().any(|e| matches!(e, Event::Finished)));
        let non_audio = google.events(&json!({"serverContent":{"modelTurn":{"parts":[
            {"inlineData":{"mimeType":"audio/pcm;rate=24000","data":""}},
            {"inlineData":{"mimeType":"image/png","data":"AAAA"}},
            {"inlineData":{"mimeType":"audio/pcm;rate=24000","data":"AQID"}}
        ]}}})).unwrap();
        let audio: Vec<_> = non_audio.iter().filter_map(|e| match e { Event::Audio(d) => Some(d.as_str()), _ => None }).collect();
        assert_eq!(audio, vec!["AQID"]);
        let done = google.events(&json!({"serverContent":{"outputTranscription":{"text":" Done."},"turnComplete":true}})).unwrap();
        assert!(done.iter().any(|e| matches!(e, Event::Transcript { role:"assistant", text, final_turn:true, .. } if text == " Done.")));
        assert!(matches!(done.last(), Some(Event::Finished)));
    }
}
