//! Loopback OpenAI-compatible embedding client and vector math for knowledge retrieval.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io, sync::OnceLock, time::Duration};

pub const DEFAULT_WINDOW_CHARS: usize = 1200;
pub const DEFAULT_WINDOW_OVERLAP_CHARS: usize = 200;
pub const MAX_WINDOWS_PER_CHUNK: usize = 16;

#[derive(Clone, Debug)]
pub struct EmbeddingConfig {
    pub endpoint: reqwest::Url,
    pub model: String,
    pub dimensions: Option<usize>,
    pub window_chars: usize,
    pub window_overlap_chars: usize,
}

fn err(e: impl std::fmt::Display) -> io::Error { io::Error::other(e.to_string()) }

impl EmbeddingConfig {
    pub fn from_env_or_models_yaml() -> io::Result<Option<Self>> {
        let yaml = std::env::var_os("KAGEHA_EMBEDDING_CONFIG")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".kageha/models.yaml")))
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_yaml::from_slice::<Value>(&b).ok())
            .unwrap_or(Value::Null);
        let get = |env: &str, v: &Value| {
            std::env::var(env).ok().or_else(|| v.as_str().map(str::to_owned))
                .map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
        };
        let s = &yaml["embedding"];
        let Some(model) = get("KAGEHA_EMBEDDING_MODEL", &s["model"]) else { return Ok(None); };
        let prov = get("KAGEHA_EMBEDDING_PROVIDER", &s["provider"]);
        let Some(base) = get("KAGEHA_EMBEDDING_BASE_URL", &s["base_url"])
            .or_else(|| prov.as_deref().and_then(|id| yaml["providers"][id]["base_url"].as_str().map(str::to_owned)))
        else { return Ok(None); };
        let dim_val = s["dimensions"].as_u64().map(|n| Value::String(n.to_string())).unwrap_or(Value::Null);
        let dims = get("KAGEHA_EMBEDDING_DIMENSIONS", &dim_val)
            .map(|v| v.parse::<usize>().ok().filter(|n| (1..=4096).contains(n)).ok_or_else(|| io::Error::other("Invalid embedding dimensions")))
            .transpose()?;
        Self::new(&base, model, dims).map(Some)
    }

    pub fn new(base_url: &str, model: String, dimensions: Option<usize>) -> io::Result<Self> {
        let mut endpoint = reqwest::Url::parse(base_url).map_err(err)?;
        let loopback = endpoint.host_str()
            .and_then(|h| h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
        if !loopback || !matches!(endpoint.scheme(), "http" | "https")
            || !endpoint.username().is_empty() || endpoint.password().is_some()
            || endpoint.query().is_some() || endpoint.fragment().is_some()
        {
            return Err(io::Error::other("Local embeddings require a loopback URL without credentials"));
        }
        let path = endpoint.path().trim_end_matches('/');
        if !path.ends_with("/embeddings") { endpoint.set_path(&format!("{path}/embeddings")); }
        Ok(Self { endpoint, model, dimensions, window_chars: DEFAULT_WINDOW_CHARS, window_overlap_chars: DEFAULT_WINDOW_OVERLAP_CHARS })
    }

    pub fn profile_fingerprint(&self) -> String {
        let raw = serde_json::to_vec(&json!(["kb-embed-v1", self.endpoint.as_str(), self.model, self.dimensions, self.window_chars, self.window_overlap_chars])).unwrap_or_default();
        format!("{:x}", Sha256::digest(raw))
    }

    pub fn format_input(&self, text: &str, query: bool) -> String {
        let clipped: String = text.chars().take(if query { 1024 } else { self.window_chars }).collect();
        if self.model.contains("nomic-embed-text") {
            format!("{}: {clipped}", if query { "search_query" } else { "search_document" })
        } else { clipped }
    }

    pub fn slice_windows(&self, text: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        let (win, step) = (self.window_chars.max(128), self.window_chars.max(128).saturating_sub(self.window_overlap_chars).max(64));
        let (mut out, mut start) = (Vec::new(), 0);
        while start < chars.len() && out.len() < MAX_WINDOWS_PER_CHUNK {
            let end = (start + win).min(chars.len());
            let slice: String = chars[start..end].iter().collect();
            if !slice.trim().is_empty() { out.push(slice); }
            if end == chars.len() { break; }
            start += step;
        }
        out
    }

    pub async fn embed(&self, texts: &[String], query: bool) -> io::Result<Vec<Vec<f32>>> {
        if texts.is_empty() { return Ok(Vec::new()); }
        static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
        let client = CLIENT.get_or_init(|| reqwest::Client::builder().timeout(Duration::from_secs(10)).no_proxy().redirect(reqwest::redirect::Policy::none()).build().expect("local embedding HTTP client"));
        let formatted: Vec<String> = texts.iter().map(|t| self.format_input(t, query)).collect();
        let mut vectors = Vec::with_capacity(formatted.len());
        for batch in formatted.chunks(16) {
            let data: Value = client.post(self.endpoint.clone()).json(&json!({"model": self.model, "input": batch}))
                .send().await.map_err(err)?.error_for_status().map_err(err)?.json().await.map_err(err)?;
            let mut rows: Vec<_> = data["data"].as_array().filter(|r| r.len() == batch.len())
                .ok_or_else(|| io::Error::other("Unexpected local embedding response"))?.iter().collect();
            rows.sort_by_key(|r| r["index"].as_u64());
            for (i, row) in rows.into_iter().enumerate() {
                if row["index"].as_u64() != Some(i as u64) { return Err(io::Error::other("Invalid embedding index")); }
                let vec: Vec<f32> = serde_json::from_value(row["embedding"].clone()).map_err(err)?;
                if vec.is_empty() || vec.len() > 4096 || self.dimensions.is_some_and(|d| vec.len() != d)
                    || !vec.iter().all(|v| v.is_finite()) || vec.iter().all(|v| *v == 0.0)
                { return Err(io::Error::other("Invalid local embedding vector")); }
                vectors.push(vec);
            }
        }
        Ok(vectors)
    }

    pub fn embed_sync(&self, texts: &[String], query: bool) -> io::Result<Vec<Vec<f32>>> {
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        if tokio::runtime::Handle::try_current().is_ok() {
            let (cfg, owned) = (self.clone(), texts.to_vec());
            std::thread::spawn(move || tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(err)?.block_on(cfg.embed(&owned, query)))
                .join().map_err(|_| io::Error::other("embedding worker panicked"))?
        } else {
            RT.get_or_init(|| tokio::runtime::Builder::new_current_thread().enable_all().build().expect("embedding sync runtime"))
                .block_on(self.embed(texts, query))
        }
    }
}

pub fn encode_vector(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

pub fn decode_vector(bytes: &[u8], dim: usize) -> Option<Vec<f32>> {
    if dim == 0 || bytes.len() != dim * 4 { return None; }
    let v: Vec<f32> = bytes.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
    (v.iter().all(|x| x.is_finite()) && v.iter().any(|x| *x != 0.0)).then_some(v)
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() { return 0.0; }
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for (&x, &y) in a.iter().zip(b) {
        let (x, y) = (x as f64, y as f64);
        dot += x * y; na += x * x; nb += y * y;
    }
    let d = (na * nb).sqrt();
    if d == 0.0 { 0.0 } else { dot / d }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_cover_long_chunks_without_silent_truncation() {
        let cfg = EmbeddingConfig::new("http://127.0.0.1:11434/v1", "nomic-embed-text".into(), None).unwrap();
        let windows = cfg.slice_windows(&format!("{} tail_marker", "a ".repeat(2000)));
        assert!(windows.len() >= 4 && windows.last().unwrap().contains("tail_marker"));
    }
    #[test]
    fn rejects_non_loopback_and_credentialed_embedding_urls() {
        assert!(EmbeddingConfig::new("https://example.com/v1", "m".into(), None).is_err());
        assert!(EmbeddingConfig::new("http://user:pass@127.0.0.1:11434/v1", "m".into(), None).is_err());
        assert!(EmbeddingConfig::new("http://127.0.0.1:11434/v1", "m".into(), None).is_ok());
    }
    #[test]
    fn encodes_decodes_and_scores_vectors() {
        let (a, b) = (vec![1.0f32, 0.0, 0.0], vec![0.8f32, 0.6, 0.0]);
        assert_eq!(decode_vector(&encode_vector(&a), 3).unwrap(), a);
        assert!((cosine_similarity(&a, &b) - 0.8).abs() < 1e-6);
    }
}
