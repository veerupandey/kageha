use crate::{failure, ModelActivity, ModelActivityObserver};
use kageha_core::contracts::execution::{ModelFailure, ModelFailureKind};
use serde_json::{json, Value};
use std::{collections::BTreeMap, io};

pub(crate) fn reasoning_text(value: &Value) -> Option<&str> {
    ["reasoning_content", "reasoning"]
        .iter()
        .find_map(|field| value[*field].as_str().filter(|text| !text.is_empty()))
}

// Gemini's Chat Completions endpoint can put thoughts in the same content
// field as the answer. Some chunks have a Google flag, while others use
// explicit delimiters, including delimiters split across transport frames.
#[derive(Default)]
struct GeminiThoughts {
    inside: bool,
    saw_answer: bool,
    pending: String,
    pending_marked: bool,
}

impl GeminiThoughts {
    fn push(&mut self, text: &str, marked: bool, mut emit: impl FnMut(bool, &str)) {
        if self.saw_answer && !self.inside && !marked && self.pending.is_empty() {
            emit(false, text);
            return;
        }
        let mut marker = if self.inside { "</thought>" } else { "<thought>" };
        let mut prefix = std::mem::take(&mut self.pending);
        let text = if prefix.is_empty() {
            std::borrow::Cow::Borrowed(text)
        } else {
            let prefix_len = prefix.len();
            prefix.push_str(text);
            if prefix.starts_with(marker) || marker.starts_with(&prefix) {
                std::borrow::Cow::Owned(prefix)
            } else {
                let thought = self.inside || self.pending_marked;
                emit(thought, &prefix[..prefix_len]);
                self.saw_answer |= !thought;
                std::borrow::Cow::Borrowed(text)
            }
        };
        let mut rest = text.as_ref();
        let mut marked = marked;
        while let Some((before, after)) = rest.split_once(marker) {
            // Unflagged envelopes start before visible answer text. Once the
            // answer starts, ordinary examples of the tag stay in the answer.
            if !self.inside && !marked && (self.saw_answer || !before.trim().is_empty()) {
                self.saw_answer = true;
                emit(false, rest);
                return;
            }
            emit(self.inside || marked, before);
            self.inside = !self.inside;
            if !self.inside {
                // A closing delimiter explicitly switches back to the answer.
                marked = false;
            }
            marker = if self.inside { "</thought>" } else { "<thought>" };
            rest = after;
        }
        let partial = (1..marker.len()).rev().find(|&len| rest.ends_with(&marker[..len]));
        let mut end = rest.len() - partial.unwrap_or(0);
        let thought = self.inside || marked;
        if !thought && (self.saw_answer || !rest[..end].trim().is_empty()) {
            self.saw_answer = true;
            end = rest.len();
        }
        emit(thought, &rest[..end]);
        self.pending.push_str(&rest[end..]);
        self.pending_marked = marked;
    }

    fn finish(self, emit: impl FnOnce(bool, &str)) {
        emit(self.inside || self.pending_marked, &self.pending);
    }
}

fn gemini_thought(value: &Value) -> bool {
    value["extra_content"]["google"]["thought"] == true
}

pub(crate) fn normalize_gemini_message(message: &mut Value) -> String {
    let Some(content) = message["content"].as_str() else {
        return String::new();
    };
    let mut parser = GeminiThoughts::default();
    let (mut reasoning, mut answer) = (String::new(), String::new());
    let mut emit = |thought: bool, text: &str| {
        if thought { &mut reasoning } else { &mut answer }.push_str(text);
    };
    parser.push(content, gemini_thought(message), &mut emit);
    parser.finish(emit);
    if answer != content {
        message["content"] = json!(answer);
    }
    reasoning
}

pub(crate) fn summary_text(parts: &Value) -> String {
    parts.as_array().into_iter().flatten()
        .filter_map(|part| part.as_str().or_else(|| {
            (part["type"] == "summary_text").then(|| part["text"].as_str()).flatten()
        }))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>().join("\n\n")
}

pub(crate) fn responses_summary(response: &Value) -> String {
    response["output"].as_array().into_iter().flatten()
        .filter(|item| item["type"] == "reasoning")
        .map(|item| summary_text(&item["summary"]))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>().join("\n\n")
}

pub(crate) struct ChatStream<'a> {
    observer: Option<&'a ModelActivityObserver>,
    visible: Option<&'a crate::VisibleOutput<'a>>,
    id: String,
    pending: Vec<u8>,
    text: String,
    shown: usize,
    reasoning: String,
    reasoning_offset: usize,
    offset: usize,
    calls: BTreeMap<usize, Value>,
    gemini: Option<GeminiThoughts>,
    summary: bool,
    responses_summary_part: Option<(String, u64)>,
    finish: Option<String>,
    anthropic_blocks: Option<BTreeMap<usize, Value>>,
    anthropic_input: BTreeMap<usize, String>,
    responses: bool,
    response: Option<Value>,
    responses_tool_started: bool,
    suppress: bool,
    /// Provider `usage` object, merged across frames; attached to the final response.
    usage: serde_json::Map<String, Value>,
    pub(crate) ended: bool,
}

impl<'a> ChatStream<'a> {
    pub(crate) fn new(observer: Option<&'a ModelActivityObserver>, id: String) -> Self {
        Self {
            observer,
            visible: None,
            id,
            pending: Vec::new(),
            text: String::new(),
            shown: 0,
            reasoning: String::new(),
            reasoning_offset: 0,
            offset: 0,
            calls: BTreeMap::new(),
            gemini: None,
            summary: false,
            responses_summary_part: None,
            finish: None,
            anthropic_blocks: None,
            anthropic_input: BTreeMap::new(),
            responses: false,
            response: None,
            responses_tool_started: false,
            suppress: false,
            usage: serde_json::Map::new(),
            ended: false,
        }
    }

    pub(crate) fn with_visible_output(mut self, visible: Option<&'a crate::VisibleOutput<'a>>) -> Self {
        self.visible = visible;
        self
    }

    /// Later frames override earlier fields (Anthropic `message_delta` carries
    /// the final counts after `message_start`).
    fn merge_usage(&mut self, usage: &Value) {
        if let Some(fields) = usage.as_object() {
            for (key, value) in fields.iter().filter(|(_, value)| !value.is_null()) {
                if let (Some(Value::Object(previous)), Some(details)) = (self.usage.get_mut(key), value.as_object()) {
                    previous.extend(details.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())));
                } else {
                    self.usage.insert(key.clone(), value.clone());
                }
            }
        }
    }

    pub(crate) fn anthropic(mut self) -> Self {
        self.anthropic_blocks = Some(BTreeMap::new());
        self.summary = true;
        self
    }

    pub(crate) fn gemini(mut self) -> Self {
        self.gemini = Some(GeminiThoughts::default());
        self.summary = true;
        self
    }

    fn push_gemini_call(&mut self, call: &Value) -> io::Result<()> {
        // Gemini sends complete function calls with a stable ID and no index.
        let id = call["id"].as_str().filter(|id| !id.is_empty())
            .filter(|_| call["function"]["name"].is_string() && call["function"]["arguments"].is_string())
            .ok_or_else(|| failure(ModelFailureKind::InvalidResponse, "Invalid Gemini tool call"))?;
        if let Some(existing) = self.calls.values().find(|entry| entry["id"] == id) {
            if existing == call {
                return Ok(());
            }
            return Err(failure(ModelFailureKind::InvalidResponse, "Conflicting Gemini tool call"));
        }
        let index = self.calls.last_key_value().map_or(0, |(index, _)| index + 1);
        if index >= 16 {
            return Err(failure(ModelFailureKind::InvalidResponse, "Invalid streamed tool index"));
        }
        self.calls.insert(index, call.clone());
        Ok(())
    }

    pub(crate) fn responses(mut self) -> Self {
        self.responses = true;
        self.summary = true;
        self
    }

    pub(crate) fn as_summary(mut self) -> Self {
        self.summary = true;
        self
    }

    fn publish_gemini_content(&mut self, text: &str, marked: bool) {
        if let Some(mut parser) = self.gemini.take() {
            parser.push(text, marked, |thought, chunk| self.publish_gemini_chunk(thought, chunk));
            self.gemini = Some(parser);
        } else {
            self.text.push_str(text);
            self.publish();
        }
    }

    fn publish_gemini_chunk(&mut self, thought: bool, chunk: &str) {
        if thought {
            self.publish_reasoning(chunk);
        } else if !chunk.is_empty() {
            self.text.push_str(chunk);
            self.publish();
        }
    }

    fn push_responses(&mut self, mut frame: Value) {
        match frame["type"].as_str() {
            Some("response.output_text.delta") => {
                if let Some(text) = frame["delta"].as_str() {
                    self.text.push_str(text);
                    self.publish();
                }
            }
            Some("response.reasoning_summary_text.delta") => {
                if let (Some(id), Some(index), Some(text)) =
                    (frame["item_id"].as_str(), frame["summary_index"].as_u64(), frame["delta"].as_str())
                {
                    let part = (id.to_owned(), index);
                    if self.responses_summary_part.as_ref() != Some(&part)
                        && self.responses_summary_part.replace(part).is_some()
                    {
                        self.publish_reasoning("\n\n");
                    }
                    self.publish_reasoning(text);
                }
            }
            Some("response.output_item.added") if frame["item"]["type"] == "function_call" => {
                self.responses_tool_started = true;
                self.discard();
                self.suppress = true;
            }
            Some("response.completed" | "response.incomplete" | "response.failed") => {
                self.response = frame.get_mut("response").map(Value::take);
                self.ended = true;
            }
            _ => {}
        }
    }

    fn push_anthropic(&mut self, frame: &Value) -> io::Result<()> {
        let kind = frame["type"].as_str().unwrap_or_default();
        match kind {
            "message_start" => self.merge_usage(&frame["message"]["usage"]),
            "message_delta" => {
                self.finish = frame["delta"]["stop_reason"].as_str().map(str::to_owned);
                self.merge_usage(&frame["usage"]);
            }
            "message_stop" => self.ended = true,
            "content_block_start" | "content_block_delta" => {
                let index = frame["index"]
                    .as_u64()
                    .filter(|i| *i < 256)
                    .ok_or_else(|| failure(ModelFailureKind::InvalidResponse,"Invalid Messages stream block index"))?
                    as usize;
                let blocks = self.anthropic_blocks.as_mut().unwrap();
                if kind == "content_block_start" {
                    let block = &frame["content_block"];
                    // Keep only the fields consumed by the ordinary response adapter.
                    match block["type"].as_str() {
                        Some("text" | "tool_use") => {
                            blocks.insert(index, block.clone());
                            if block["type"] == "tool_use" {
                                self.discard();
                                self.suppress = true;
                            } else if let Some(text) = block["text"].as_str() {
                                self.text.push_str(text);
                                self.publish();
                            }
                        }
                        Some("thinking") => {
                            if let Some(text) = block["thinking"].as_str() {
                                self.publish_reasoning(text);
                            }
                        }
                        _ => {}
                    }
                } else {
                    let delta = &frame["delta"];
                    match delta["type"].as_str() {
                        Some("thinking_delta") => {
                            if let Some(text) = delta["thinking"].as_str() {
                                self.publish_reasoning(text);
                            }
                        }
                        Some("text_delta") => {
                            if let (Some(block), Some(text)) =
                                (blocks.get_mut(&index), delta["text"].as_str())
                            {
                                if let Some(Value::String(existing)) = block.get_mut("text") {
                                    existing.push_str(text);
                                } else {
                                    block["text"] = json!(text);
                                }
                                self.text.push_str(text);
                                self.publish();
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(fragment) = delta["partial_json"].as_str() {
                                self.anthropic_input
                                    .entry(index)
                                    .or_default()
                                    .push_str(fragment);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.pending.extend_from_slice(bytes);
        let end = self.pending.iter().rposition(|&byte| byte == b'\n');
        let Some(end) = end else { return Ok(()) };
        let lines: Vec<_> = self.pending.drain(..=end).collect();
        for line in lines.split(|&byte| byte == b'\n') {
            let Some(data) = line.strip_prefix(b"data:") else {
                continue;
            };
            let data = data.trim_ascii();
            if data == b"[DONE]" {
                self.ended = true;
                break;
            }
            let frame: Value = serde_json::from_slice(data)
                .map_err(|_| failure(ModelFailureKind::InvalidResponse,"Invalid model stream event"))?;
            if frame.get("error").is_some() {
                return Err(crate::provider_failure(400, data, None));
            }
            if self.responses {
                self.push_responses(frame);
                if self.ended {
                    break;
                }
                continue;
            }
            if self.anthropic_blocks.is_some() {
                self.push_anthropic(&frame)?;
                if self.ended {
                    break;
                }
                continue;
            }
            // With `stream_options.include_usage`, usage arrives in a final chunk with no choices.
            self.merge_usage(&frame["usageMetadata"]);
            self.merge_usage(&frame["usage"]);
            let choice = &frame["choices"][0];
            let delta = &choice["delta"];
            let reasoning = reasoning_text(delta);
            if let Some(text) = reasoning {
                self.publish_reasoning(text);
            }
            if let Some(text) = delta["content"].as_str() {
                let marked = self.gemini.is_some() && gemini_thought(delta);
                // Some bridges supply both the structured field and the same
                // marked content. Keep a single copy in the reasoning stream.
                if !(marked && reasoning == Some(text)) {
                    self.publish_gemini_content(text, marked);
                }
            }
            if let Some(calls) = delta["tool_calls"].as_array() {
                for call in calls {
                    if self.gemini.is_some() && call["index"].is_null() {
                        self.push_gemini_call(call)?;
                        continue;
                    }
                    let index = call["index"]
                        .as_u64()
                        .filter(|index| *index < 16)
                        .ok_or_else(|| failure(ModelFailureKind::InvalidResponse,"Invalid streamed tool index"))?
                        as usize;
                    let entry = self
                        .calls
                        .entry(index)
                        .or_insert_with(|| json!({"id":"","function":{"name":"","arguments":""}}));
                    if let Some(id) = call["id"].as_str() {
                        entry["id"] = json!(id);
                    }
                    for key in ["name", "arguments"] {
                        if let Some(fragment) = call["function"][key].as_str() {
                            if let Some(Value::String(existing)) = entry["function"].get_mut(key) {
                                existing.push_str(fragment);
                            } else {
                                entry["function"][key] = json!(fragment);
                            }
                        }
                    }
                    if let Some(extra) = call.get("extra_content") {
                        entry["extra_content"] = extra.clone();
                    }
                }
            }
            if let Some(reason) = choice["finish_reason"].as_str() {
                self.finish = Some(reason.to_owned());
            }
        }
        Ok(())
    }

    pub(crate) fn publish_reasoning(&mut self, text: &str) {
        let Some(observer) = self.observer else {
            return;
        };
        let remaining = (64 * 1024usize).saturating_sub(self.reasoning.len());
        let mut end = remaining.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == 0 {
            return;
        }
        let chunk = &text[..end];
        observer(ModelActivity::ReasoningDelta {
            id: format!("{}-reasoning", self.id),
            offset: self.reasoning_offset,
            summary: self.summary,
            text: chunk.to_owned(),
        });
        self.reasoning.push_str(chunk);
        self.reasoning_offset += chunk.encode_utf16().count();
    }

    fn publish(&mut self) {
        // Hold a trailing '<' so a control marker split across chunks stays private.
        if self.text[self.shown..].contains("<|") {
            self.discard();
            self.suppress = true;
        }
        if self.suppress {
            return;
        }
        let end = self.text.trim_end_matches('<').len();
        if end <= self.shown {
            return;
        }
        let chunk = &self.text[self.shown..end];
        if let Some(visible) = self.visible {
            visible.mark(chunk);
        }
        if let Some(observer) = self.observer {
            observer(ModelActivity::Text {
                id: self.id.clone(),
                offset: self.offset,
                text: chunk.to_owned(),
            });
        }
        self.shown = end;
        self.offset += chunk.encode_utf16().count();
    }

    fn discard(&mut self) {
        if self.shown > 0 {
            if let Some(observer) = self.observer {
                observer(ModelActivity::DiscardText {
                    id: self.id.clone(),
                });
            }
            self.shown = 0;
        }
    }

    pub(crate) fn complete_reasoning(&mut self) {
        self.complete_reasoning_with("");
    }

    pub(crate) fn complete_reasoning_with(&mut self, authoritative: &str) {
        let Some(observer) = self.observer else { return };
        let mut text = std::mem::take(&mut self.reasoning);
        self.reasoning_offset = 0;
        if !authoritative.trim().is_empty() {
            let mut end = authoritative.len().min(64 * 1024);
            while !authoritative.is_char_boundary(end) {
                end -= 1;
            }
            text = authoritative[..end].to_owned();
        }
        if !text.trim().is_empty() {
            observer(ModelActivity::CompleteReasoning {
                id: format!("{}-reasoning", self.id),
                text,
                summary: self.summary,
            });
        } else if !text.is_empty() {
            observer(ModelActivity::DiscardReasoning { id: format!("{}-reasoning", self.id) });
        }
    }

    pub(crate) fn has_partial_tool_calls(&self) -> bool {
        self.responses_tool_started || !self.calls.is_empty() || !self.anthropic_input.is_empty()
            || self.anthropic_blocks.as_ref().is_some_and(|blocks|
                blocks.values().any(|block| block["type"] == "tool_use"))
    }

    fn interrupted(&self, message: &str) -> io::Error {
        let mut error = ModelFailure::new(ModelFailureKind::InterruptedStream, message);
        error.partial_tool_calls = self.has_partial_tool_calls();
        io::Error::other(error)
    }

    pub(crate) fn finish(mut self) -> io::Result<Value> {
        if !self.pending.is_empty() {
            self.push(b"\n")?;
        }
        if self.responses {
            let response = self.response.take()
                .ok_or_else(|| self.interrupted("Responses stream ended before completion"))?;
            let normalized = crate::protocol::responses_response(&response)?;
            self.complete_reasoning_with(&responses_summary(&response));
            let has_tool_calls = normalized["message"]["tool_calls"]
                .as_array()
                .is_some_and(|items| !items.is_empty());
            if !has_tool_calls {
                self.shown = 0;
            }
            return Ok(response);
        }
        let finish = self
            .finish
            .take()
            .ok_or_else(|| self.interrupted("Model stream ended before completion"))?;
        if self.anthropic_blocks.is_some() && !self.ended {
            return Err(self.interrupted("Messages stream ended before message_stop"));
        }
        let calls = std::mem::take(&mut self.calls)
            .into_values()
            .collect::<Vec<_>>();
        if let Some(mut blocks) = self.anthropic_blocks.take() {
            for (index, input) in &self.anthropic_input {
                let block = blocks
                    .get_mut(index)
                    .filter(|block| block["type"] == "tool_use")
                    .ok_or_else(|| failure(ModelFailureKind::InvalidResponse,"Messages stream tool block missing"))?;
                // Invalid JSON is kept as its raw text for the runtime's
                // `invalid_tool_call` reply (Requirement 10.4).
                block["input"] = serde_json::from_str(input).unwrap_or_else(|_| json!(input));
            }
            let mut response = json!({"role":"assistant","stop_reason":finish,
                "content":blocks.into_values().collect::<Vec<_>>()});
            let normalized = crate::protocol::anthropic_response(&response)?;
            self.attach_usage(&mut response);
            self.complete_reasoning();
            let has_tool_calls = normalized["message"]["tool_calls"]
                .as_array()
                .is_some_and(|items| !items.is_empty());
            if !has_tool_calls {
                self.shown = 0;
            }
            return Ok(response);
        }
        if let Some(parser) = self.gemini.take() {
            parser.finish(|thought, chunk| self.publish_gemini_chunk(thought, chunk));
        }
        self.complete_reasoning();
        if calls.is_empty() {
            self.shown = 0;
        }
        let mut response = json!({"choices":[{"finish_reason":finish,"message":{
            "role":"assistant","content":self.text,"tool_calls":calls
        }}]});
        self.attach_usage(&mut response);
        Ok(response)
    }

    fn attach_usage(&mut self, response: &mut Value) {
        if !self.usage.is_empty() {
            response["usage"] = Value::Object(std::mem::take(&mut self.usage));
        }
    }
}

impl Drop for ChatStream<'_> {
    fn drop(&mut self) {
        self.discard();
        if let Some(observer) = self.observer.filter(|_| !self.reasoning.is_empty()) {
            observer(ModelActivity::DiscardReasoning {
                id: format!("{}-reasoning", self.id),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn responses_stream_requires_a_terminal_response_after_tool_activity() {
        let mut stream = ChatStream::new(None, "answer".into()).responses();
        let tool = b"data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\"}}\n\n";
        stream.push(tool).unwrap();
        let error = stream.finish().unwrap_err();
        assert!(kageha_core::contracts::execution::model_failure(&error).unwrap().partial_tool_calls);

        let mut stream = ChatStream::new(None, "answer".into()).responses();
        stream.push(tool).unwrap();
        stream.push(b"data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"function_call\",\"call_id\":\"call_one\",\"name\":\"lookup\",\"arguments\":\"{}\"}]}}\n\n").unwrap();
        let result = crate::protocol::responses_response(&stream.finish().unwrap()).unwrap();
        assert_eq!(result["message"]["tool_calls"][0]["id"], "call_one");
    }

    #[test]
    fn streams_text_and_assembles_split_tool_arguments_privately() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = events.clone();
        let observer: ModelActivityObserver =
            Arc::new(move |activity| output.lock().unwrap().push(activity));
        let mut stream = ChatStream::new(Some(&observer), "answer".into());
        let first = b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi \",\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"search\",\"arguments\":\"{\"}}]}}]}\r\n\r\n";
        stream.push(&first[..12]).unwrap();
        assert!(events.lock().unwrap().is_empty());
        stream.push(&first[12..]).unwrap();
        assert!(
            matches!(events.lock().unwrap().as_slice(), [ModelActivity::Text { text, offset: 0, .. }] if text == "Hi ")
        );
        stream.push(b"data: {\"choices\":[{\"delta\":{\"content\":\"there\",\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n").unwrap();
        let reply = stream.finish().unwrap();
        assert_eq!(
            reply["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
            "{}"
        );
        assert!(matches!(
            events.lock().unwrap().as_slice(),
            [
                ModelActivity::Text { .. },
                ModelActivity::Text { offset: 3, .. },
                ModelActivity::DiscardText { .. }
            ]
        ));
    }

    #[test]
    fn gemini_neon_keeps_in_band_thoughts_out_of_streamed_and_final_text() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = events.clone();
        let observer: ModelActivityObserver =
            Arc::new(move |event| output.lock().unwrap().push(event));
        let mut stream = ChatStream::new(Some(&observer), "neon".into()).gemini();
        stream.push(br#"data: {"choices":[{"delta":{"content":"<thou","extra_content":{"google":{"thought":true}}}}]}
data: {"choices":[{"delta":{"content":"ght>First spot "}}]}
data: {"choices":[{"delta":{"content":"check</th"}}]}
data: {"choices":[{"delta":{"content":"ought><thought>Second check</thought>"}}]}
data: {"choices":[{"delta":{"content":"Third check.","extra_content":{"google":{"thought":true}}}}]}
data: {"choices":[{"delta":{"content":"The answer."},"finish_reason":"stop"}]}
"#).unwrap();
        let response = stream.finish().unwrap();
        assert_eq!(response["choices"][0]["message"]["content"], "The answer.");
        let events = events.lock().unwrap();
        let answer = events.iter().filter_map(|event| match event {
            ModelActivity::Text { text, .. } => Some(text.as_str()),
            _ => None,
        }).collect::<String>();
        assert_eq!(answer, "The answer.");
        assert!(events.iter().any(|event| matches!(event,
            ModelActivity::CompleteReasoning { text, summary: true, .. } if text == "First spot checkSecond checkThird check."
        )));
    }

    #[test]
    fn normalizes_gemini_buffered_answers_without_touching_tool_calls() {
        let mut message = json!({"content":"<thought>Check.</thought>Answer", "tool_calls":[{"id":"tool"}]});
        assert_eq!(normalize_gemini_message(&mut message), "Check.");
        assert_eq!(message["content"], "Answer");
        assert_eq!(message["tool_calls"][0]["id"], "tool");

        let mut example = json!({"content":"For example: `<thought>text</thought>`"});
        assert_eq!(normalize_gemini_message(&mut example), "");
        assert_eq!(example["content"], "For example: `<thought>text</thought>`");
    }

    #[test]
    fn responses_stream_reconciles_the_summary_from_the_completed_response() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = events.clone();
        let observer: ModelActivityObserver =
            Arc::new(move |event| output.lock().unwrap().push(event));
        let mut stream = ChatStream::new(Some(&observer), "response".into()).responses();
        stream.push(br#"data: {"type":"response.reasoning_summary_text.delta","item_id":"rs_1","summary_index":0,"delta":"Draft"}
data: {"type":"response.reasoning_summary_text.delta","item_id":"rs_1","summary_index":1,"delta":"Further"}
data: {"type":"response.output_text.delta","delta":"Answer"}
data: {"type":"response.completed","response":{"status":"completed","output":[{"type":"reasoning","summary":[{"type":"summary_text","text":"Final summary"},{"type":"summary_text","text":"Further"}],"encrypted_content":"opaque"},{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Answer"}]}]}}
"#).unwrap();
        assert!(stream.finish().is_ok());
        let events = events.lock().unwrap();
        assert!(matches!(events.first(), Some(ModelActivity::ReasoningDelta { text, summary: true, .. }) if text == "Draft"));
        assert!(events.iter().any(|event| matches!(event,
            ModelActivity::CompleteReasoning { text, summary: true, .. } if text == "Final summary\n\nFurther"
        )));
    }

    #[test]
    fn gemini_accepts_complete_unindexed_calls_and_keeps_thought_signatures() {
        let frame = br#"data: {"choices":[{"delta":{"tool_calls":[{"id":"one","function":{"name":"web_search","arguments":"{}"},"extra_content":{"google":{"thought_signature":"opaque"}}},{"id":"two","function":{"name":"read_file","arguments":"{}"}}]},"finish_reason":"stop"}]}"#;
        let mut stream = ChatStream::new(None, "reply".into()).gemini();
        stream.push(frame).unwrap();
        let reply = crate::openai_response(&stream.finish().unwrap(), "route").unwrap();
        assert_eq!(reply["message"]["tool_calls"][0]["id"], "one");
        assert_eq!(reply["message"]["tool_calls"][1]["id"], "two");
        assert_eq!(reply["message"]["continuation"]["tool_signatures"]["one"], "opaque");
        let mut generic = ChatStream::new(None, "reply".into());
        generic.push(frame).unwrap();
        assert!(generic.finish().is_err());
    }

    #[test]
    fn visible_timing_starts_with_text_and_reports_once() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let observer: ModelActivityObserver = Arc::new(move |event| captured.lock().unwrap().push(event));
        let timing = crate::VisibleOutput::new(Some(&observer), "fixture");
        let mut stream = ChatStream::new(Some(&observer), "test".into()).with_visible_output(Some(&timing));
        timing.start();
        stream.push(b"data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Private\",\"content\":\" \"}}]}\n").unwrap();
        assert!(!events.lock().unwrap().iter().any(|event| matches!(event, ModelActivity::FirstVisibleOutput { .. })));
        stream.push(b"data: {\"choices\":[{\"delta\":{\"content\":\"Answer\"}}]}\ndata: {\"choices\":[{\"delta\":{\"content\":\" continued\"},\"finish_reason\":\"stop\"}]}\n").unwrap();
        stream.finish().unwrap();
        let saved = events.lock().unwrap();
        let timings: Vec<_> = saved.iter().filter(|event| matches!(event, ModelActivity::FirstVisibleOutput { model, .. } if model == "fixture")).collect();
        assert_eq!(timings.len(), 1);
    }

    #[test]
    fn streams_reasoning_separately_from_the_answer() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = events.clone();
        let observer: ModelActivityObserver =
            Arc::new(move |activity| output.lock().unwrap().push(activity));
        let mut stream = ChatStream::new(Some(&observer), "answer".into());
        stream.push("data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"🧩\",\"reasoning\":\"🧩\"}}]}\n".as_bytes()).unwrap();
        assert!(matches!(events.lock().unwrap().as_slice(),
            [ModelActivity::ReasoningDelta { id, offset: 0, text, .. }] if id == "answer-reasoning" && text == "🧩"));
        stream.push(b"data: {\"choices\":[{\"delta\":{\"reasoning\":\" Check\",\"content\":\"Answer\"},\"finish_reason\":\"stop\"}]}\n").unwrap();
        let reply = stream.finish().unwrap();
        assert_eq!(reply["choices"][0]["message"]["content"], "Answer");
        assert!(matches!(events.lock().unwrap().as_slice(),
            [ModelActivity::ReasoningDelta { .. }, ModelActivity::ReasoningDelta { offset: 2, .. },
             ModelActivity::Text { .. }, ModelActivity::CompleteReasoning { text, .. }] if text == "🧩 Check"));
    }

    #[test]
    fn interrupted_stream_discards_visible_text_on_drop() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = events.clone();
        let observer: ModelActivityObserver =
            Arc::new(move |activity| output.lock().unwrap().push(activity));
        {
            let mut stream = ChatStream::new(Some(&observer), "aborted".into());
            stream.push(b"data: {\"choices\":[{\"delta\":{\"content\":\"Partial\"}}]}\n").unwrap();
            assert!(stream.finish().is_err());
        }
        assert!(events.lock().unwrap().iter().any(|event| matches!(event, ModelActivity::DiscardText { id } if id == "aborted")));
    }

    #[test]
    fn messages_text_is_visible_before_message_stop() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = events.clone();
        let observer: ModelActivityObserver =
            Arc::new(move |activity| output.lock().unwrap().push(activity));
        let mut stream = ChatStream::new(Some(&observer), "ack".into()).anthropic();
        stream.push(br#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Checking"}}
"#).unwrap();
        assert!(matches!(events.lock().unwrap().as_slice(),
            [ModelActivity::Text { offset: 0, text, .. }] if text == "Checking"));
    }

    #[test]
    fn streams_messages_thinking_and_preserves_tool_input() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = events.clone();
        let observer: ModelActivityObserver =
            Arc::new(move |activity| output.lock().unwrap().push(activity));
        let mut stream = ChatStream::new(Some(&observer), "messages".into()).anthropic();
        stream.push(br#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Checking."}}
"#).unwrap();
        assert!(matches!(events.lock().unwrap().as_slice(),
            [ModelActivity::ReasoningDelta { offset: 0, text, .. }] if text == "Checking."));
        stream.push(br#"data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"call","name":"lookup","input":{}}}
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"a\":"}}
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"1}"}}
data: {"type":"message_delta","delta":{"stop_reason":"tool_use"}}
data: {"type":"message_stop"}
"#).unwrap();
        let reply = crate::protocol::anthropic_response(&stream.finish().unwrap()).unwrap();
        assert_eq!(
            reply["message"]["tool_calls"][0]["arguments"],
            json!({"a":1})
        );
        assert_eq!(reply["message"]["content"], "");
    }

    #[test]
    fn split_details_preserve_zero_and_missing_usage_stays_unknown() {
        let mut stream = ChatStream::new(None, "usage".into());
        let mut reply = json!({});
        stream.attach_usage(&mut reply);
        assert!(crate::protocol::model_usage(&reply).is_none());
        stream.merge_usage(&json!({"prompt_tokens":123,"prompt_tokens_details":{"cached_tokens":0}}));
        stream.merge_usage(&json!({"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":null,"audio_tokens":10}}));
        stream.attach_usage(&mut reply);
        let usage = crate::protocol::model_usage(&reply).unwrap();
        assert_eq!(usage.cached_tokens, Some(0));
        assert_eq!(usage.input_tokens, Some(123));
        assert_eq!(usage.output_tokens, Some(5));
    }

    #[test]
    fn openai_stream_keeps_usage_from_the_final_chunk() {
        let mut stream = ChatStream::new(None, "usage".into());
        stream.push(br#"data: {"choices":[{"delta":{"content":"Done"},"finish_reason":"stop"}],"usage":null}
data: {"choices":[],"usage":{"prompt_tokens":900,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":768}}}
data: [DONE]
"#).unwrap();
        let reply = stream.finish().unwrap();
        assert_eq!(reply["choices"][0]["message"]["content"], "Done");
        let usage = crate::protocol::model_usage(&reply).unwrap();
        assert_eq!(usage.cached_tokens, Some(768));
        assert_eq!(usage.input_tokens, Some(900));
    }

    #[test]
    fn anthropic_stream_merges_usage_from_message_start_and_delta() {
        let mut stream = ChatStream::new(None, "usage".into()).anthropic();
        stream.push(br#"data: {"type":"message_start","message":{"role":"assistant","usage":{"input_tokens":20,"cache_read_input_tokens":4096,"output_tokens":1}}}
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":7}}
data: {"type":"message_stop"}
"#).unwrap();
        let reply = stream.finish().unwrap();
        let usage = crate::protocol::model_usage(&reply).unwrap();
        assert_eq!(usage.cached_tokens, Some(4096));
        assert_eq!(usage.input_tokens, Some(20));
        assert_eq!(usage.output_tokens, Some(7));
        assert_eq!(
            crate::protocol::anthropic_response(&reply).unwrap()["message"]["content"],
            "Hi"
        );
    }

    #[test]
    fn interrupted_stream_reports_pending_tool_arguments_without_exposing_them() {
        let mut stream=ChatStream::new(None,"partial".into());
        stream.push(br#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call","function":{"name":"write","arguments":"{"}}]}}]}
"#).unwrap();
        let error=stream.finish().unwrap_err();
        let typed=kageha_core::contracts::execution::model_failure(&error).unwrap();
        assert_eq!(typed.kind,ModelFailureKind::InterruptedStream);
        assert!(typed.partial_tool_calls);
        assert!(!error.to_string().contains("arguments"));
    }

    #[test]
    fn rejects_truncated_stream_and_discards_partial_text() {
        let mut stream = ChatStream::new(None, "answer".into());
        stream
            .push(b"data: {\"choices\":[{\"delta\":{\"content\":\"Unfinished\"}}]}\n\n")
            .unwrap();
        let error=stream.finish().unwrap_err();
        let typed=kageha_core::contracts::execution::model_failure(&error).unwrap();
        assert_eq!(typed.kind,ModelFailureKind::InterruptedStream);
        assert!(!typed.partial_tool_calls);
    }
}
