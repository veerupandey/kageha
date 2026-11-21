//! Search performed by the model provider after the runtime admits a web_search call.
use super::{model_route, CredentialBinding, HttpModel, Provider};
use kageha_core::contracts::{
    credentials::CredentialResolver,
    execution::{Control, ModelUsage, ToolCall},
    request_budget,
};
use serde_json::{json, Value};
use std::{
    collections::{HashSet, VecDeque},
    io,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Backend {
    Gemini,
    OpenAi,
    Anthropic,
}

pub(super) fn gemini_chat_url(url: &str) -> bool {
    matches!(
        url,
        "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
            | "https://generativelanguage.googleapis.com/v1/openai/chat/completions"
    )
}

impl Backend {
    pub fn id(self) -> &'static str {
        match self {
            Self::Gemini => "gemini",
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
        }
    }

    fn route(url: &str, protocol: &str, model: &str) -> Option<Self> {
        let backend = match (url, protocol) {
            (url, "openai_compat")
                if gemini_chat_url(url)
                    && matches!(
                        model,
                        "gemini-4-hydrogen"
                            | "gemini-4-neon"
                            | "gemini-4-argon"
                            | "gemini-4-carbon"
                            | "gemini-3.8-flash"
                            | "gemini-3.1-pro-preview"
                    ) =>
            {
                Self::Gemini
            }
            ("https://api.openai.com/v1/chat/completions", "openai_compat")
            | ("https://api.openai.com/v1/responses", "openai_responses")
                if verified(Self::OpenAi, model) =>
            {
                Self::OpenAi
            }
            ("https://api.anthropic.com/v1/messages", "anthropic_compat")
                if model.starts_with("claude-") =>
            {
                Self::Anthropic
            }
            _ => return None,
        };
        Some(backend)
    }

    fn request(self, provider: &Provider, query: &str) -> (Provider, Value) {
        let mut provider = provider.clone();
        let model = &provider.model;
        let prompt = format!("Search the public web for sources relevant to this query. Cite the sources and keep the findings concise.\n\n{query}");
        let body = match self {
            Self::Gemini => {
                provider.url = format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent");
                provider.protocol = "gemini_grounded_search".into();
                json!({
                    "contents":[{"parts":[{"text":prompt}]}],
                    "tools":[{"google_search":{}}],
                    "generationConfig":{"maxOutputTokens":4096,"thinkingConfig":{"thinkingLevel":"LOW"}}
                })
            }
            Self::OpenAi => {
                provider.url = "https://api.openai.com/v1/responses".into();
                provider.protocol = "openai_responses".into();
                json!({
                    "model":model,"input":prompt,"tools":[{"type":"web_search"}],
                    "tool_choice":"required","store":false,"max_output_tokens":2048
                })
            }
            Self::Anthropic => json!({
                "model":model,"messages":[{"role":"user","content":prompt}],"max_tokens":1024,
                "tools":[{"type":"web_search_20250305","name":"web_search","max_uses":3}]
            }),
        };
        (provider, body)
    }
}

// Seed only model IDs for which a live provider call returned citations. Other
// eligible routes can advertise support after their first successful search.
fn verified(backend: Backend, model: &str) -> bool {
    match backend {
        Backend::Gemini
            if matches!(
                model,
                "gemini-4-hydrogen"
                    | "gemini-4-neon"
                    | "gemini-4-argon"
                    | "gemini-4-carbon"
                    | "gemini-3.8-flash"
                    | "gemini-3.1-pro-preview"
            ) =>
        {
            true
        }
        Backend::OpenAi
            if matches!(
                model,
                "gpt-5.4"
                    | "gpt-5.4-mini"
                    | "gpt-5.5"
                    | "gpt-5.6-sol"
                    | "gpt-5.6-terra"
                    | "gpt-5.6-luna"
                    | "gpt-6.1-sol"
                    | "gpt-6-astra"
                    | "gpt-6.1-terra"
                    | "gpt-6-luna"
                    | "gpt-5.2"
            ) =>
        {
            true
        }
        _ => verified_routes().lock().is_ok_and(|routes| {
            routes
                .iter()
                .any(|(known_backend, name)| *known_backend == backend && name == model)
        }),
    }
}

fn verified_routes() -> &'static Mutex<HashSet<(Backend, String)>> {
    static VERIFIED: OnceLock<Mutex<HashSet<(Backend, String)>>> = OnceLock::new();
    VERIFIED.get_or_init(Default::default)
}

pub fn advertised(url: &str, protocol: &str, model: &str) -> Option<Backend> {
    Backend::route(url, protocol, model).filter(|backend| verified(*backend, model))
}

/// Server-owned mapping from a tool call to the successful model attempt that issued it.
#[derive(Default)]
pub struct Routes {
    calls: Mutex<VecDeque<(String, String, Call)>>,
}

impl Routes {
    pub(super) fn record(&self, model: &HttpModel, index: usize, tools: &[ToolCall]) {
        let provider = &model.providers[index];
        let backend = Backend::route(&provider.url, &provider.protocol, &provider.model);
        let binding = model.references.get(index).and_then(Option::as_ref);
        for tool in tools.iter().filter(|tool| tool.name == "web_search") {
            let Some(query) = tool.arguments["query"]
                .as_str()
                .map(str::trim)
                .filter(|query| (2..=400).contains(&query.chars().count()))
            else {
                continue;
            };
            let Ok(mut calls) = self.calls.lock() else {
                return;
            };
            calls.retain(|(id, _, _)| id != &tool.id);
            if let Some(backend) = backend {
                let call = Call {
                    backend,
                    provider: provider.clone(),
                    binding: binding.cloned(),
                    resolver: model.resolver.clone(),
                };
                calls.push_back((tool.id.clone(), query.to_owned(), call));
                if calls.len() > 128 {
                    calls.pop_front();
                }
            }
        }
    }

    pub fn for_call(&self, tool: &ToolCall) -> Option<Call> {
        if tool.name != "web_search" {
            return None;
        }
        let query = tool.arguments["query"].as_str()?.trim();
        self.calls
            .lock()
            .ok()?
            .iter()
            .find_map(|(id, recorded_query, call)| {
                (id == &tool.id && query == recorded_query).then(|| call.clone())
            })
    }
}

impl HttpModel {
    pub fn with_native_search_routes(mut self, routes: Arc<Routes>) -> Self {
        self.search_routes = Some(routes);
        self
    }
}

#[derive(Clone)]
pub struct Call {
    backend: Backend,
    provider: Provider,
    binding: Option<CredentialBinding>,
    resolver: Option<Arc<dyn CredentialResolver>>,
}

#[derive(Debug, PartialEq)]
pub struct Source {
    pub url: String,
    pub title: String,
    pub snippet: String,
}

impl Call {
    pub fn backend(&self) -> Backend {
        self.backend
    }

    pub fn route_key(&self) -> String {
        model_route(&self.provider, self.binding.as_ref())
    }

    pub fn execute(&self, query: &str, control: &Control<'_>) -> io::Result<Vec<Source>> {
        control.check()?;
        let mut model = HttpModel::new(vec![self.provider.clone()])?;
        let mut binding = self.binding.clone();
        if let Some(binding) = &mut binding {
            binding.allow_empty = false;
            model.resolver = self.resolver.clone();
        } else if self.provider.key.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Search credential unavailable",
            ));
        }
        let (provider, body) = self.backend.request(&self.provider, query);
        let end = Instant::now() + Duration::from_secs(45);
        let deadline = Control {
            cancelled: control.cancelled,
            deadline: Some(control.deadline.map_or(end, |outer| outer.min(end))),
        };
        let response = model.request_json(&provider, binding.as_ref(), body, &deadline)?;
        let _ = request_budget::record_usage(&usage(self.backend, &response));
        let sources = parse_sources(self.backend, &response);
        if !sources.is_empty() && !verified(self.backend, &self.provider.model) {
            if let Ok(mut routes) = verified_routes().lock() {
                routes.insert((self.backend, self.provider.model.clone()));
            }
        }
        Ok(sources)
    }
}

fn usage(backend: Backend, response: &Value) -> ModelUsage {
    if backend != Backend::Gemini {
        return super::protocol::model_usage(response).unwrap_or_default();
    }
    let usage = &response["usageMetadata"];
    ModelUsage {
        input_tokens: usage["promptTokenCount"].as_u64(),
        output_tokens: usage["candidatesTokenCount"]
            .as_u64()
            .map(|count| count.saturating_add(usage["thoughtsTokenCount"].as_u64().unwrap_or(0))),
        cached_tokens: usage["cachedContentTokenCount"].as_u64(),
    }
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn source(url: &Value, title: &Value, snippet: &str) -> Option<Source> {
    let url = reqwest::Url::parse(url.as_str()?).ok()?;
    if !matches!(url.scheme(), "https" | "http")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    Some(Source {
        url: url.into(),
        title: title.as_str().unwrap_or("").to_owned(),
        snippet: snippet.chars().take(500).collect(),
    })
}

fn parse_sources(backend: Backend, response: &Value) -> Vec<Source> {
    match backend {
        Backend::Gemini => items(&response["candidates"])
            .flat_map(|candidate| {
                let grounding = &candidate["groundingMetadata"];
                items(&grounding["groundingChunks"]).enumerate().filter_map(
                    move |(index, chunk)| {
                        let web = &chunk["web"];
                        let snippet = items(&grounding["groundingSupports"])
                            .find_map(|support| {
                                items(&support["groundingChunkIndices"])
                                    .any(|item| item.as_u64() == Some(index as u64))
                                    .then(|| support["segment"]["text"].as_str())
                                    .flatten()
                            })
                            .unwrap_or("");
                        source(&web["uri"], &web["title"], snippet)
                    },
                )
            })
            .collect(),
        Backend::OpenAi => items(&response["output"])
            .filter(|item| item["type"] == "message")
            .flat_map(|item| items(&item["content"]))
            .flat_map(|block| {
                items(&block["annotations"]).filter_map(move |citation| {
                    if citation["type"] != "url_citation" {
                        return None;
                    }
                    let text = block["text"].as_str().unwrap_or("");
                    let start = citation["start_index"]
                        .as_u64()
                        .unwrap_or(0)
                        .min(text.len() as u64);
                    let end = citation["end_index"].as_u64().unwrap_or(start);
                    let snippet = text
                        .chars()
                        .skip(start as usize)
                        .take(end.saturating_sub(start).min(500) as usize)
                        .collect::<String>();
                    source(&citation["url"], &citation["title"], &snippet)
                })
            })
            .collect(),
        Backend::Anthropic => items(&response["content"])
            .flat_map(|block| items(&block["citations"]))
            .filter(|citation| citation["type"] == "web_search_result_location")
            .filter_map(|citation| {
                source(
                    &citation["url"],
                    &citation["title"],
                    citation["cited_text"].as_str().unwrap_or(""),
                )
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_the_issuing_attempt_and_rejects_a_different_query() {
        let first = Provider {
            url: "https://api.openai.com/v1/chat/completions".into(),
            protocol: "openai_compat".into(),
            model: "gpt-5.4".into(),
            key: String::new(),
            reasoning_effort: None,
        };
        let fallback = Provider {
            url: "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions".into(),
            model: "gemini-4-neon".into(),
            ..first.clone()
        };
        let gateway = Provider {
            url: "https://gateway.example/v1/chat/completions".into(),
            ..fallback.clone()
        };
        let model = HttpModel::new(vec![first, fallback, gateway]).unwrap();
        let routes = Routes::default();
        let mut tool = ToolCall {
            id: "search-one".into(),
            name: "web_search".into(),
            arguments: json!({"query":"official UEFA result"}),
        };
        assert!(routes.for_call(&tool).is_none());
        routes.record(&model, 1, std::slice::from_ref(&tool));
        assert_eq!(routes.for_call(&tool).unwrap().backend(), Backend::Gemini);
        tool.arguments["query"] = json!("another query");
        assert!(routes.for_call(&tool).is_none());
        routes.record(&model, 2, std::slice::from_ref(&tool));
        assert!(routes.for_call(&tool).is_none());
    }

    #[test]
    fn parses_only_provider_returned_web_citations() {
        let gemini = json!({"candidates":[{"groundingMetadata":{
            "groundingChunks":[{"web":{"uri":"https://example.com","title":"Example"}},
                {"web":{"uri":"javascript:bad"}}],
            "groundingSupports":[{"groundingChunkIndices":[0],"segment":{"text":"Supported claim"}}]
        }}]});
        let openai = json!({"output":[{"type":"web_search_call"},{"type":"message","content":[{
            "type":"output_text","text":"Supported claim",
            "annotations":[{"type":"url_citation","url":"https://example.com","title":"Example","start_index":0,"end_index":15}]
        }]}]});
        let anthropic = json!({"content":[{"type":"text","text":"Supported claim","citations":[{
            "type":"web_search_result_location","url":"https://example.com","title":"Example","cited_text":"Supported claim"
        }]}]});
        for (backend, data) in [
            (Backend::Gemini, gemini),
            (Backend::OpenAi, openai),
            (Backend::Anthropic, anthropic),
        ] {
            assert_eq!(
                parse_sources(backend, &data),
                vec![Source {
                    url: "https://example.com/".into(),
                    title: "Example".into(),
                    snippet: "Supported claim".into()
                }]
            );
            assert!(parse_sources(backend, &json!({"text":"https://example.com/"})).is_empty());
        }
    }
}
