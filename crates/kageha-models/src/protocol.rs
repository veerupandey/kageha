use serde_json::{json, Value};
use kageha_core::contracts::execution::{ModelFailure, ModelFailureKind};
use crate::failure;
use std::io;
// Bound the actual wire encoding. Keep tool receipts and descriptive text even
// when many earlier inline frames can no longer fit in the same provider call.
pub(crate) fn request_bytes(mut body: Value, limit: usize) -> io::Result<Vec<u8>> {
    let bytes = serde_json::to_vec(&body)?;
    if bytes.len() <= limit {
        return Ok(bytes);
    }
    let mut size = bytes.len();
    drop(bytes);
    let (field, text_type) = if body.get("input").is_some() { ("input", "input_text") } else { ("messages", "text") };
    let omitted = json!({"type":text_type,"text":"[Image omitted from this model call to fit the request. Inspect its source separately if needed.]"});
    let marker_size = serde_json::to_vec(&omitted)?.len();
    for message in body.get_mut(field).and_then(Value::as_array_mut).into_iter().flatten() {
        for part in message.get_mut("content").and_then(Value::as_array_mut).into_iter().flatten() {
            let inline = match part["type"].as_str() {
                Some("image_url") => part["image_url"]["url"].as_str().is_some_and(|s| s.starts_with("data:image/")),
                Some("input_image") => part["image_url"].as_str().is_some_and(|s| s.starts_with("data:image/")),
                Some("image") => part["source"]["type"] == "base64",
                _ => false,
            };
            if inline {
                let part_size = serde_json::to_vec(&part)?.len();
                if part_size > marker_size {
                    *part = omitted.clone();
                    size -= part_size - marker_size;
                    if size <= limit {
                        return Ok(serde_json::to_vec(&body)?);
                    }
                }
            }
        }
    }
    Err(failure(ModelFailureKind::ContextLimit, "Model request exceeds limit"))
}

pub(crate) fn responses_request(model: &str, request: &kageha_core::contracts::execution::ModelRequest) -> io::Result<Value> {
    let mut input = Vec::new();
    for message in &request.messages {
        let role = message["role"].as_str().unwrap_or_default();
        if role == "tool" {
            let output = &message["content"];
            input.push(json!({"type":"function_call_output","call_id":message["tool_call_id"],
                "output":output.as_str().map(str::to_owned).unwrap_or_else(|| output.to_string())}));
            continue;
        }
        if !matches!(role, "system" | "developer" | "user" | "assistant") {
            return Err(io::Error::other("Unsupported Responses message role"));
        }
        let content = &message["content"];
        if let Some(text) = content.as_str().filter(|s| !s.is_empty()) {
            input.push(json!({"role":role,"content":text}));
        } else if let Some(parts) = content.as_array() {
            let mut blocks = Vec::new();
            for part in parts {
                let block = match part["type"].as_str() {
                    Some("text") if role == "assistant" => json!({"type":"output_text","text":part["text"],"annotations":[]}),
                    Some("text") => json!({"type":"input_text","text":part["text"]}),
                    Some("image_url") if role != "assistant" => json!({"type":"input_image",
                        "image_url":part["image_url"]["url"],"detail":part["image_url"]["detail"].as_str().unwrap_or("auto")}),
                    _ => return Err(io::Error::other("Unsupported Responses content block")),
                };
                blocks.push(block);
            }
            if !blocks.is_empty() {
                input.push(json!({"role":role,"content":blocks}));
            }
        }
        for call in message["tool_calls"].as_array().into_iter().flatten() {
            input.push(json!({"type":"function_call","call_id":call["id"],"name":call["name"],
                "arguments":call["arguments"].to_string()}));
        }
    }
    let mut body = json!({"model":model,"input":input,"store":false,"reasoning":{"effort":"low"}});
    if !request.tools.is_empty() {
        body["tools"] = json!(request.tools.iter().map(|tool| {
            let function = &tool["function"];
            json!({"type":"function","name":function["name"],"description":function["description"],
                "parameters":function["parameters"],"strict":false})
        }).collect::<Vec<_>>());
    }
    Ok(body)
}

pub(crate) fn responses_response(response: &Value) -> io::Result<Value> {
    let output = response["output"].as_array()
        .ok_or_else(|| failure(ModelFailureKind::InvalidResponse, "Responses output missing"))?;
    if response["status"] == "incomplete" && response["incomplete_details"]["reason"] == "max_output_tokens" {
        let mut error = ModelFailure::new(ModelFailureKind::OutputLimit, "Model output limit reached before the response completed");
        error.partial_tool_calls = output.iter().any(|item| item["type"] == "function_call");
        return Err(io::Error::other(error));
    }
    if response["status"] != "completed" {
        return Err(failure(ModelFailureKind::InvalidResponse, "Responses call did not complete"));
    }
    let mut text = String::new();
    let mut calls = Vec::new();
    for item in output {
        match item["type"].as_str() {
            Some("message") if item["role"] == "assistant" => {
                for block in item["content"].as_array().into_iter().flatten() {
                    let value = match block["type"].as_str() {
                        Some("output_text") => block["text"].as_str(),
                        Some("refusal") => block["refusal"].as_str(),
                        _ => None,
                    };
                    if let Some(value) = value {
                        text.push_str(value);
                    }
                }
            }
            Some("function_call") => {
                let args = item["arguments"].as_str()
                    .ok_or_else(|| failure(ModelFailureKind::InvalidResponse, "Invalid Responses tool arguments"))?;
                let arguments = serde_json::from_str::<Value>(args).unwrap_or_else(|_| json!(args));
                calls.push(json!({"id":item["call_id"],"name":item["name"],"arguments":arguments}));
            }
            _ => {}
        }
    }
    if (text.trim().is_empty() && calls.is_empty()) || text.len() > 262_144 || calls.len() > 16 {
        return Err(failure(ModelFailureKind::InvalidResponse, "Responses output was empty or exceeded turn limits"));
    }
    Ok(json!({"message":{"role":"assistant","content":text,"tool_calls":calls}}))
}

fn blocks(content: &Value) -> io::Result<Value> {
    if let Some(text) = content.as_str() {
        return Ok(json!([{"type":"text","text":text}]));
    }
    let mut result = Vec::new();
    for block in content.as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => result.push(json!({"type":"text","text":block["text"]})),
            Some("image_url") => {
                let value = block["image_url"]["url"].as_str().unwrap_or("");
                let (mime, data) = value
                    .strip_prefix("data:")
                    .and_then(|v| v.split_once(";base64,"))
                    .ok_or_else(|| {
                        io::Error::other("Anthropic images require a pinned base64 image")
                    })?;
                result.push(json!({"type":"image","source":{"type":"base64","media_type":mime,"data":data}}));
            }
            _ => return Err(io::Error::other("Unsupported provider content block")),
        }
    }
    Ok(json!(result))
}
fn is_ephemeral_system(text: &str) -> bool {
    text.starts_with("[meter] ") || text.starts_with("Working context error:")
}

fn mark_cacheable_block(block: &mut Value) -> bool {
    let Some(obj) = block.as_object_mut() else {
        return false;
    };
    if obj.get("type").and_then(Value::as_str) == Some("text")
        && obj.get("text").and_then(Value::as_str).unwrap_or("").is_empty()
    {
        return false;
    }
    obj.insert("cache_control".into(), json!({"type": "ephemeral"}));
    true
}

pub fn anthropic_request(model: &str, messages: &[Value], tools: &[Value]) -> io::Result<Value> {
    let mut system = Vec::new();
    let mut ephemeral = Vec::new();
    let mut converted: Vec<Value> = Vec::new();
    for message in messages {
        match message["role"].as_str() {
            Some("system") => {
                let text = message["content"].as_str().unwrap_or("");
                if is_ephemeral_system(text) {
                    if !text.is_empty() {
                        ephemeral.push(text.to_owned());
                    }
                } else if !text.is_empty() {
                    system.push(text.to_owned());
                }
            }
            Some("user" | "assistant") => {
                let mut content = blocks(&message["content"])?.as_array().unwrap().clone();
                for call in message["tool_calls"].as_array().into_iter().flatten() {
                    content.push(json!({"type":"tool_use","id":call["id"],"name":call["name"],"input":call["arguments"]}));
                }
                if content.is_empty() {
                    continue;
                }
                converted.push(json!({"role":message["role"],"content":content}));
            }
            Some("tool") => {
                let block = json!({"type":"tool_result","tool_use_id":message["tool_call_id"],"content":message["content"].as_str().unwrap_or(""),"is_error":message["is_error"].as_bool().unwrap_or(false)});
                if let Some(last) = converted.last_mut().filter(|v| v["role"] == "user") {
                    last["content"].as_array_mut().unwrap().push(block);
                } else {
                    converted.push(json!({"role":"user","content":[block]}));
                }
            }
            _ => return Err(io::Error::other("Invalid conversation role")),
        }
    }
    // Mark the tail of the stable conversation prefix as cacheable BEFORE appending
    // ephemeral per-step messages like `[meter]` so steps 2..N hit prompt cache.
    if let Some(last_msg) = converted.last_mut() {
        if let Some(blocks) = last_msg["content"].as_array_mut() {
            for block in blocks.iter_mut().rev() {
                if mark_cacheable_block(block) {
                    break;
                }
            }
        }
    }
    if !ephemeral.is_empty() {
        let ephem_blocks: Vec<Value> = ephemeral
            .into_iter()
            .map(|text| json!({"type": "text", "text": text}))
            .collect();
        if let Some(last) = converted.last_mut().filter(|v| v["role"] == "user") {
            last["content"].as_array_mut().unwrap().extend(ephem_blocks);
        } else {
            converted.push(json!({"role": "user", "content": ephem_blocks}));
        }
    }
    let mut specs: Vec<Value> = tools
        .iter()
        .map(|t| json!({"name":t["function"]["name"],"description":t["function"]["description"],"input_schema":t["function"]["parameters"]}))
        .collect();
    if let Some(last_tool) = specs.last_mut().and_then(Value::as_object_mut) {
        last_tool.insert("cache_control".into(), json!({"type": "ephemeral"}));
    }
    let system_text = system.join("\n\n");
    let system_value = if system_text.is_empty() {
        json!([])
    } else {
        json!([{"type": "text", "text": system_text, "cache_control": {"type": "ephemeral"}}])
    };
    Ok(
        json!({"model":model,"max_tokens":8192,"system":system_value,"messages":converted,"tools":specs}),
    )
}
pub fn anthropic_response(response: &Value) -> io::Result<Value> {
    let truncated = response["stop_reason"] == "max_tokens";
    if truncated
        && response["content"]
            .as_array()
            .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_use"))
    {
        let mut error = ModelFailure::new(
            ModelFailureKind::OutputLimit,
            "Model output limit reached before the response completed",
        );
        error.partial_tool_calls = true;
        return Err(io::Error::other(error));
    }
    if response["role"] != "assistant" {
        return Err(io::Error::other(
            "Provider did not return an assistant response",
        ));
    }
    let mut text = Vec::new();
    let mut calls = Vec::new();
    for block in response["content"]
        .as_array()
        .ok_or_else(|| failure(ModelFailureKind::InvalidResponse,"Assistant content missing"))?
    {
        match block["type"].as_str() {
            Some("text") => text.push(block["text"].as_str().unwrap_or("")),
            Some("tool_use") => {
                // Input that is not an object stays in the call; the runtime
                // answers it with `invalid_tool_call` (Requirement 10.4).
                if block["id"].as_str().is_none() || block["name"].as_str().is_none() {
                    return Err(failure(ModelFailureKind::InvalidResponse,"Invalid tool call"));
                }
                calls.push(
                    json!({"id":block["id"],"name":block["name"],"arguments":block["input"]}),
                );
            }
            _ => {}
        }
    }
    let content = text.join("\n");
    if content.len() > 262144 || calls.len() > 16 {
        return Err(failure(ModelFailureKind::InvalidResponse,"Provider response exceeds turn limits"));
    }
    let mut msg = json!({"role":"assistant","content":content,"tool_calls":calls});
    if truncated {
        msg["truncated"] = json!(true);
    }
    Ok(json!({"message":msg}))
}
/// Reads provider-reported token usage from an OpenAI-format
/// (`prompt_tokens`, `prompt_tokens_details.cached_tokens`) or Anthropic-format
/// (`input_tokens`, `cache_read_input_tokens`) `usage` object.
pub fn model_usage(response: &Value) -> Option<kageha_core::contracts::execution::ModelUsage> {
    let usage = response.get("usage").filter(|v| v.is_object())
        .or_else(|| response.get("usageMetadata").filter(|v| v.is_object()))?;
    let first = |fields: &[&str]| fields.iter().find_map(|field| usage[*field].as_u64());
    Some(kageha_core::contracts::execution::ModelUsage {
        input_tokens: first(&["prompt_tokens", "input_tokens", "promptTokenCount"]),
        output_tokens: first(&["completion_tokens", "output_tokens"]).or_else(||
            usage["candidatesTokenCount"].as_u64().map(|n| n.saturating_add(usage["thoughtsTokenCount"].as_u64().unwrap_or(0)))),
        cached_tokens: usage["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .or_else(|| usage["input_tokens_details"]["cached_tokens"].as_u64())
            .or_else(|| first(&["cache_read_input_tokens", "cachedContentTokenCount", "prompt_cache_hit_tokens"])),
    })
}

pub(crate) fn anthropic_usage(response: &Value) -> Option<kageha_core::contracts::execution::ModelUsage> {
    let mut usage = model_usage(response)?;
    // The Messages API reports ordinary input, cache writes and cache reads separately.
    let writes = response["usage"]["cache_creation_input_tokens"].as_u64().unwrap_or(0);
    usage.input_tokens = usage.input_tokens.map(|input|
        input.saturating_add(writes).saturating_add(usage.cached_tokens.unwrap_or(0)));
    Some(usage)
}
#[cfg(test)]
mod tests {
    use super::*;
    use kageha_core::contracts::execution::{ModelRequest, ModelUsage, Role};

    #[test]
    fn responses_replays_tool_history_and_converts_vision_input() {
        let request = ModelRequest {
            role: Role::Executor,
            messages: vec![
                json!({"role":"system","content":"Use tools for evidence."}),
                json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}}]}),
                json!({"role":"assistant","content":null,"tool_calls":[{"id":"call_one","name":"lookup","arguments":{"name":"pine"}}]}),
                json!({"role":"tool","tool_call_id":"call_one","content":"Tree found"}),
            ],
            tools: vec![json!({"type":"function","function":{"name":"lookup","description":"Look up a tree","parameters":{"type":"object"}}})],
        };
        let body = responses_request("gpt-6.1-terra", &request).unwrap();
        assert_eq!(body["store"], false);
        assert_eq!(body["input"][1]["content"][0]["type"], "input_image");
        assert_eq!(body["input"][2]["arguments"], "{\"name\":\"pine\"}");
        assert_eq!(body["input"][3], json!({"type":"function_call_output","call_id":"call_one","output":"Tree found"}));
        assert_eq!(body["tools"][0]["name"], "lookup");
        let output = responses_response(&json!({"status":"completed","output":[
            {"type":"function_call","call_id":"call_two","name":"lookup","arguments":"{\"name\":\"fir\"}"},
            {"type":"reasoning","summary":[]}
        ]})).unwrap();
        assert_eq!(output["message"]["tool_calls"][0]["arguments"], json!({"name":"fir"}));
    }
    #[test]
    fn older_anthropic_frames_yield_space_without_losing_receipts_or_newer_frames() {
        let older = json!({"type":"image","source":{"type":"base64","data":"A".repeat(800)}});
        let recent = json!({"type":"image","source":{"type":"base64","data":"B".repeat(800)}});
        let receipt = json!({"type":"tool_result","tool_use_id":"extract","content":"Read frames."});
        let body = json!({"messages":[{"role":"user","content":[older,receipt,recent]}]});
        let output = request_bytes(body, 1300).unwrap();
        assert!(output.len() <= 1300);
        let result:Value = serde_json::from_slice(&output).unwrap();
        let parts = &result["messages"][0]["content"];
        assert_eq!(parts[0]["type"],"text");
        assert_eq!(parts[1],receipt);
        assert_eq!(parts[2],recent);
        assert!(request_bytes(json!({"messages":[{"role":"user","content":"x".repeat(2000)}]}),1300).is_err());
    }

    #[test]
    fn cache_counts_include_native_gemini_and_compatible_usage() {
        let usage = model_usage(&json!({"usageMetadata":{"promptTokenCount":200,"cachedContentTokenCount":125,"candidatesTokenCount":10,"thoughtsTokenCount":2}})).unwrap();
        assert_eq!(usage, ModelUsage { input_tokens: Some(200), output_tokens: Some(12), cached_tokens: Some(125) });
        assert_eq!(model_usage(&json!({"usage":{"prompt_tokens":120,"prompt_cache_hit_tokens":0}})).unwrap().cached_tokens, Some(0));
    }

    #[test]
    fn reads_cached_tokens_in_openai_and_anthropic_formats() {
        let openai = json!({"usage":{"prompt_tokens":1200,"completion_tokens":40,
            "prompt_tokens_details":{"cached_tokens":1024}}});
        assert_eq!(model_usage(&openai), Some(ModelUsage {
            input_tokens: Some(1200), output_tokens: Some(40), cached_tokens: Some(1024) }));
        let anthropic = json!({"usage":{"input_tokens":30,"output_tokens":12,
            "cache_creation_input_tokens":0,"cache_read_input_tokens":2048}});
        assert_eq!(model_usage(&anthropic), Some(ModelUsage {
            input_tokens: Some(30), output_tokens: Some(12), cached_tokens: Some(2048) }));
        assert_eq!(anthropic_usage(&anthropic).unwrap().input_tokens, Some(2078));
        let unreported = json!({"usage":{"prompt_tokens":5,"completion_tokens":1}});
        assert_eq!(model_usage(&unreported).unwrap().cached_tokens, None);
        assert_eq!(model_usage(&json!({"usage":null})), None);
        assert_eq!(model_usage(&json!({})), None);
    }
    #[test]
    fn tool_results_keep_ids_and_order() {
        let body=anthropic_request("fixture",&[json!({"role":"system","content":"rules"}),json!({"role":"user","content":"work"}),json!({"role":"assistant","content":null,"tool_calls":[{"id":"a","name":"read","arguments":{"path":"notes"}},{"id":"b","name":"read","arguments":{}}]}),json!({"role":"tool","tool_call_id":"a","content":"first"}),json!({"role":"tool","tool_call_id":"b","content":"second"})],&[]).unwrap();
        assert_eq!(body["system"][0]["text"], "rules");
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "a");
        assert_eq!(body["messages"][2]["content"][1]["tool_use_id"], "b");
        assert_eq!(body["messages"][2]["content"][1]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn anthropic_prompt_caching_isolates_mutable_meter_and_marks_breakpoints() {
        let tools = [json!({"type":"function","function":{"name":"read_file","description":"Read","parameters":{"type":"object"}}})];
        let body = anthropic_request(
            "claude-sonnet-5",
            &[
                json!({"role":"system","content":"stable host rules"}),
                json!({"role":"user","content":"solve it"}),
                json!({"role":"system","content":"[meter] turn 2 | context 1200 tokens | 0.15 min"}),
            ],
            &tools,
        )
        .unwrap();
        // System prompt must stay byte-stable without the mutable meter.
        assert_eq!(body["system"][0]["text"], "stable host rules");
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        // Tools breakpoint on last tool.
        assert_eq!(body["tools"][0]["cache_control"]["type"], "ephemeral");
        // Stable user content gets cache_control BEFORE the trailing ephemeral meter block.
        let blocks = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["text"], "solve it");
        assert_eq!(blocks[0]["cache_control"]["type"], "ephemeral");
        assert_eq!(blocks[1]["text"], "[meter] turn 2 | context 1200 tokens | 0.15 min");
        assert!(blocks[1].get("cache_control").is_none());
    }
}
