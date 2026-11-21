//! Local embedding retrieval. SQLite remains the source of truth for access and deletions.
use serde_json::{json, Value};
use std::{io, sync::OnceLock, time::Duration};
use zvec_rust::*;

pub const MAX_CANDIDATES: usize = 128;

pub fn enabled() -> bool {
    std::env::var("KAGEHA_LOCAL_SEMANTIC_MEMORY").as_deref() == Ok("1")
}

pub fn mailbox_enabled() -> bool {
    match std::env::var("KAGEHA_EMAIL_SEMANTIC_MEMORY").as_deref() {
        Ok("1") => true,
        Ok(_) => false,
        Err(_) => enabled(),
    }
}

fn error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

struct EmbeddingConfig {
    endpoint: reqwest::Url,
    model: String,
    dimensions: Option<usize>,
}

impl EmbeddingConfig {
    fn local(mailbox: bool) -> io::Result<Self> {
        let file = std::env::var_os("KAGEHA_EMBEDDING_CONFIG")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| std::path::PathBuf::from(home).join(".kageha/models.yaml"))
            });
        let mut yaml = Value::Null;
        if let Some(path) = file {
            static YAML_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<(std::path::PathBuf, Option<std::time::SystemTime>, Value)>>> = std::sync::OnceLock::new();
            let modified = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok());
            let cached = YAML_CACHE
                .get_or_init(Default::default)
                .lock()
                .ok()
                .and_then(|guard| {
                    guard
                        .as_ref()
                        .filter(|(p, m, _)| *p == path && *m == modified)
                        .map(|(_, _, v)| v.clone())
                });
            if let Some(v) = cached {
                yaml = v;
            } else {
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        yaml = serde_yaml::from_slice(&bytes).map_err(error)?;
                        if let Ok(mut guard) = YAML_CACHE.get_or_init(Default::default).lock() {
                            *guard = Some((path, modified, yaml.clone()));
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err),
                }
            }
        }
        let configured = |env: &str, value: &Value| {
            let mailbox_env = env.strip_prefix("KAGEHA_")
                .and_then(|key| mailbox.then(|| format!("KAGEHA_EMAIL_{key}")))
                .and_then(|key| std::env::var(key).ok());
            mailbox_env.or_else(|| std::env::var(env).ok())
                .or_else(|| value.as_str().map(str::to_owned))
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
        };
        let settings = &yaml["embedding"];
        let provider = configured("KAGEHA_EMBEDDING_PROVIDER", &settings["provider"]);
        let model = configured("KAGEHA_EMBEDDING_MODEL", &settings["model"]).ok_or_else(|| {
            io::Error::other("Set KAGEHA_EMBEDDING_MODEL or embedding.model in models.yaml")
        })?;
        let base = configured("KAGEHA_EMBEDDING_BASE_URL", &settings["base_url"])
            .or_else(|| {
                provider.as_ref().and_then(|id| {
                    yaml["providers"][id]["base_url"]
                        .as_str()
                        .map(str::to_owned)
                })
            })
            .ok_or_else(|| io::Error::other("Configure a local embedding base URL"))?;
        let mut endpoint = reqwest::Url::parse(&base).map_err(error)?;
        let loopback = match endpoint.host_str() {
            Some(host) => host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback()),
            _ => false,
        };
        if !loopback
            || !matches!(endpoint.scheme(), "http" | "https")
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(io::Error::other(
                "Local embeddings require a loopback URL without credentials",
            ));
        }
        let path = endpoint.path().trim_end_matches('/');
        if !path.ends_with("/embeddings") {
            endpoint.set_path(&format!("{path}/embeddings"));
        }
        let dimensions = configured("KAGEHA_EMBEDDING_DIMENSIONS",
            &settings["dimensions"].as_u64().map(|n| Value::String(n.to_string())).unwrap_or(Value::Null))
            .map(|value| {
                value
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=4096).contains(n))
                    .ok_or_else(|| io::Error::other("Invalid embedding dimensions"))
            })
            .transpose()?;
        Ok(Self {
            endpoint,
            model,
            dimensions,
        })
    }

    fn input(&self, text: &str, query: bool) -> String {
        let limit = if query { 1024 } else { 1536 };
        let text: String = text.chars().take(limit).collect();
        if self.model.contains("nomic-embed-text") {
            let role = if query { "search_query" } else { "search_document" };
            format!("{role}: {text}")
        } else {
            text
        }
    }
}

async fn embed(config: &EmbeddingConfig, text: &[String]) -> io::Result<Vec<Vec<f32>>> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    let client = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("local HTTP client")
    });
    let mut vectors = Vec::with_capacity(text.len());
    for batch in text.chunks(16) {
        let response = client
            .post(config.endpoint.clone())
            .json(&json!({"model":config.model,"input":batch}))
            .send()
            .await
            .map_err(error)?
            .error_for_status()
            .map_err(error)?;
        let data: Value = response.json().await.map_err(error)?;
        let mut indexed: Vec<_> = data["data"]
            .as_array()
            .filter(|data| data.len() == batch.len())
            .ok_or_else(|| io::Error::other("Unexpected local embedding response"))?
            .iter()
            .collect();
        indexed.sort_by_key(|row| row["index"].as_u64());
        for (index, row) in indexed.into_iter().enumerate() {
            if row["index"].as_u64() != Some(index as u64) {
                return Err(io::Error::other("Invalid embedding index"));
            }
            let vector: Vec<f32> =
                serde_json::from_value(row["embedding"].clone()).map_err(error)?;
            if vector.is_empty()
                || vector.len() > 4096
                || config
                    .dimensions
                    .is_some_and(|dimensions| vector.len() != dimensions)
                || !vector.iter().all(|value| value.is_finite())
                || vector.iter().all(|value| *value == 0.0)
            {
                return Err(io::Error::other("Invalid local embedding vector"));
            }
            vectors.push(vector);
        }
    }
    Ok(vectors)
}

pub async fn rank(query: &str, candidates: &[String], limit: usize) -> io::Result<Vec<usize>> {
    rank_with_config(query, candidates, limit, false).await
}

pub async fn rank_mail_notes(query: &str, candidates: &[String], limit: usize) -> io::Result<Vec<usize>> {
    // Notes can be deleted independently of mail history. Rank only the current
    // records so deleting a note leaves no persistent derivative index entry.
    rank_with_config(query, candidates, limit, true).await
}

async fn rank_with_config(
    query: &str, candidates: &[String], limit: usize, mailbox: bool,
) -> io::Result<Vec<usize>> {
    if candidates.is_empty() || limit == 0 {
        return Ok(vec![]);
    }
    if candidates.len() > MAX_CANDIDATES {
        return Err(io::Error::other("Semantic candidate limit exceeded"));
    }
    let config = EmbeddingConfig::local(mailbox)?;
    let mut input = Vec::with_capacity(candidates.len() + 1);
    input.push(config.input(query, true));
    input.extend(candidates.iter().map(|body| config.input(body, false)));
    let embeddings = embed(&config, &input).await?;
    tokio::task::spawn_blocking(move || {
        VectorIndex::build(embeddings[1..].to_vec())?.search_with_threshold(
            &embeddings[0], limit, if mailbox { 0.50 } else { 0.35 },
        )
    })
        .await
        .map_err(error)?
}

/// One recall query against the configured loopback embedding model.
/// SQLite owns durable document vectors and passes only authorized candidates for scoring.
pub(crate) struct MemoryRecall {
    config: EmbeddingConfig,
    query: Vec<f32>,
    pub(crate) profile: String,
}

impl MemoryRecall {
    pub(crate) async fn open(query: &str) -> io::Result<Self> {
        Self::from_config(EmbeddingConfig::local(false)?, query).await
    }

    async fn from_config(config: EmbeddingConfig, query: &str) -> io::Result<Self> {
        use sha2::{Digest, Sha256};
        let query = embed(&config, &[config.input(query, true)]).await?.remove(0);
        let profile = format!("{:x}", Sha256::digest(serde_json::to_vec(&json!([
            "sqlite-memory-v1", config.endpoint.as_str(), config.model, config.dimensions, query.len()
        ]))?));
        Ok(Self { config, query, profile })
    }

    #[cfg(test)]
    pub(crate) async fn fixture(endpoint: reqwest::Url, query: &str) -> io::Result<Self> {
        Self::from_config(EmbeddingConfig {
            endpoint, model: "nomic-embed-text-fixture".into(), dimensions: Some(2),
        }, query).await
    }

    pub(crate) fn decode(&self, bytes: &[u8]) -> Option<Vec<f32>> {
        if bytes.len() != self.query.len() * 4 {
            return None;
        }
        let vector: Vec<_> = bytes.chunks_exact(4)
            .map(|chunk| f32::from_le_bytes(chunk.try_into().expect("four bytes")))
            .collect();
        (vector.iter().all(|value| value.is_finite()) && vector.iter().any(|value| *value != 0.0))
            .then_some(vector)
    }

    pub(crate) async fn documents(&self, texts: &[&str]) -> io::Result<Vec<Vec<f32>>> {
        let texts: Vec<_> = texts.iter().map(|text| self.config.input(text, false)).collect();
        let vectors = embed(&self.config, &texts).await?;
        if vectors.iter().any(|vector| vector.len() != self.query.len()) {
            return Err(io::Error::other("Inconsistent memory embedding dimensions"));
        }
        Ok(vectors)
    }

    pub(crate) fn rank_batch(&self, vectors: &[Vec<f32>]) -> Vec<(usize, f64)> {
        score_matches(&self.query, vectors, 0..vectors.len(), 0.35)
    }
}

// Chat excerpts use ephemeral ranking. The catalog has its own bounded RAM cache.
pub async fn rank_catalog(
    query: &str,
    candidates: &[String],
    limit: usize,
) -> io::Result<Vec<usize>> {
    use sha2::{Digest, Sha256};
    use std::sync::{Arc, Mutex};
    type Cache = std::collections::VecDeque<([u8; 32], Arc<VectorIndex>)>;
    static CACHE: Mutex<Cache> = Mutex::new(std::collections::VecDeque::new());
    if candidates.is_empty() || candidates.len() > MAX_CANDIDATES || limit == 0 {
        return Ok(vec![]);
    }
    let config = EmbeddingConfig::local(false)?;
    let documents: Vec<String> = candidates.iter().map(|body| config.input(body, false)).collect();
    let key: [u8; 32] = Sha256::digest(
        serde_json::to_vec(&json!([
            config.endpoint.as_str(),
            config.model,
            config.dimensions,
            documents
        ]))
        .map_err(error)?,
    )
    .into();
    let cached = CACHE
        .lock()
        .map_err(error)?
        .iter()
        .find(|(id, _)| *id == key)
        .map(|(_, index)| Arc::clone(index));
    let query = embed(&config, &[config.input(query, true)])
        .await?
        .remove(0);
    let index = if let Some(index) = cached {
        index
    } else {
        let vectors = embed(&config, &documents).await?;
        let index = Arc::new(
            tokio::task::spawn_blocking(move || VectorIndex::build(vectors))
                .await
                .map_err(error)??,
        );
        let mut cache = CACHE.lock().map_err(error)?;
        if let Some((_, existing)) = cache.iter().find(|(id, _)| *id == key) {
            Arc::clone(existing)
        } else {
            cache.push_front((key, Arc::clone(&index)));
            cache.truncate(4);
            index
        }
    };
    tokio::task::spawn_blocking(move || index.search(&query, limit))
        .await
        .map_err(error)?
}

/// Persist document vectors privately per mailbox. Only the caller's current,
/// authorized SQLite candidates take part in ranking. The index stores no mail text.
pub async fn rank_mailbox(
    directory: &std::path::Path,
    query: &str,
    candidates: &[String],
    limit: usize,
) -> io::Result<Vec<usize>> {
    use fs2::FileExt;
    use sha2::{Digest, Sha256};
    use std::{collections::HashMap, fs, os::unix::fs::{DirBuilderExt, OpenOptionsExt}};

    if candidates.is_empty() || candidates.len() > MAX_CANDIDATES || limit == 0 {
        return Ok(Vec::new());
    }
    let config = EmbeddingConfig::local(true)?;
    let query = embed(&config, &[config.input(query, true)]).await?.remove(0);
    let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&json!([
        "email-context-v1", config.endpoint.as_str(), config.model, query.len()
    ]))?));
    fs::DirBuilder::new().recursive(true).mode(0o700).create(directory)?;
    let lock = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).mode(0o600)
        .open(directory.join("index.lock"))?;
    FileExt::try_lock_exclusive(&lock)?;
    let path = directory.join(fingerprint);
    let native_path = path.to_str().ok_or_else(|| io::Error::other("Invalid mailbox index path"))?;
    initialize_vectors()?;
    let collection = if path.exists() {
        Collection::open(native_path, None).map_err(error)?
    } else {
        Collection::create_and_open(native_path, &vector_schema(query.len())?, None).map_err(error)?
    };
    let documents: Vec<_> = candidates.iter()
        .map(|text| config.input(text, false))
        .map(|text| (format!("{:x}", Sha256::digest(text.as_bytes())), text))
        .collect();
    let ids: std::collections::BTreeSet<_> = documents.iter().map(|(id, _)| id.as_str()).collect();
    let mut cached = HashMap::new();
    for doc in collection.fetch(&ids.into_iter().collect::<Vec<_>>()).map_err(error)? {
        if let (Some(id), Some(vector)) = (doc.get_pk(), doc.get_vector_f32("embedding").map_err(error)?) {
            cached.insert(id.to_owned(), vector);
        }
    }
    let mut requested = std::collections::BTreeSet::new();
    let missing: Vec<_> = documents.iter()
        .filter(|(id, _)| !cached.contains_key(id) && requested.insert(id))
        .collect();
    if !missing.is_empty() {
        let input: Vec<_> = missing.iter().map(|(_, text)| text.clone()).collect();
        let vectors = embed(&config, &input).await?;
        let mut updates = Vec::with_capacity(missing.len());
        for ((id, _), vector) in missing.into_iter().zip(vectors) {
            updates.push(vector_doc(id, &vector)?);
            cached.insert(id.clone(), vector);
        }
        collection.upsert(&updates.iter().collect::<Vec<_>>()).map_err(error)?;
        collection.flush().map_err(error)?;
    }
    let ranked = documents.iter().map(|(id, _)| {
        cached.get(id).cloned().ok_or_else(|| io::Error::other("Missing mailbox embedding"))
    }).collect::<io::Result<Vec<_>>>()?;
    drop(collection);
    drop(lock);
    tokio::task::spawn_blocking(move || VectorIndex::build(ranked)?.search_with_threshold(&query, limit, 0.50))
        .await.map_err(error)?
}

struct VectorIndex {
    vectors: Vec<Vec<f32>>,
}

fn initialize_vectors() -> io::Result<()> {
    static INITIALIZED: OnceLock<std::result::Result<(), String>> = OnceLock::new();
    INITIALIZED.get_or_init(|| initialize(None).map_err(|e| e.to_string()))
        .as_ref().map_err(error)?;
    Ok(())
}

fn vector_schema(dimensions: usize) -> io::Result<CollectionSchema> {
    CollectionSchema::builder("memory")
        .add_vector_field(
            "embedding", DataType::VectorFp32, dimensions as _,
            IndexParams::flat(MetricType::Cosine).map_err(error)?,
        )
        .build().map_err(error)
}

fn vector_doc(id: &str, vector: &[f32]) -> io::Result<Doc> {
    let mut doc = Doc::new().map_err(error)?;
    doc.set_pk(id);
    doc.add_vector_f32("embedding", vector).map_err(error)?;
    Ok(doc)
}

impl VectorIndex {
    fn build(vectors: Vec<Vec<f32>>) -> io::Result<Self> {
        let dimensions = vectors.first().map(Vec::len).unwrap_or(0);
        if dimensions == 0 || vectors.iter().any(|vector| vector.len() != dimensions) {
            return Err(io::Error::other("Inconsistent embedding dimensions"));
        }
        Ok(Self { vectors })
    }

    fn search(&self, vector: &[f32], limit: usize) -> io::Result<Vec<usize>> {
        self.search_with_threshold(vector, limit, 0.35)
    }

    fn search_with_threshold(&self, vector: &[f32], limit: usize, threshold: f64) -> io::Result<Vec<usize>> {
        Ok(self.search_scored(vector, limit, threshold)?
            .into_iter().map(|(index, _)| index).collect())
    }

    fn search_scored(&self, vector: &[f32], limit: usize, threshold: f64) -> io::Result<Vec<(usize, f64)>> {
        if vector.len() != self.vectors[0].len() {
            return Err(io::Error::other("Query and index dimensions differ"));
        }
        let mut scores = score_matches(vector, &self.vectors, 0..self.vectors.len(), threshold);
        scores.sort_unstable_by(|(a, a_score), (b, b_score)| {
            b_score.total_cmp(a_score).then_with(|| a.cmp(b))
        });
        scores.truncate(limit);
        Ok(scores)
    }
}

fn score_matches(
    query: &[f32], vectors: &[Vec<f32>], indices: impl IntoIterator<Item = usize>, threshold: f64,
) -> Vec<(usize, f64)> {
    let norm = |values: &[f32]| {
        values.iter().map(|&value| f64::from(value).powi(2)).sum::<f64>().sqrt()
    };
    let query_norm = norm(query);
    indices.into_iter().filter_map(|index| {
        let candidate = vectors.get(index)?;
        if candidate.len() != query.len() { return None; }
        let dot: f64 = query.iter().zip(candidate)
            .map(|(&left, &right)| f64::from(left) * f64::from(right)).sum();
        let score = dot / (query_norm * norm(candidate));
        (score >= threshold).then_some((index, score))
    }).collect()
}

#[cfg(test)]
mod scoring_tests {
    use super::*;

    #[test]
    fn direct_cosine_ranking_preserves_thresholds_limits_and_stable_ties() {
        let index = VectorIndex::build(vec![vec![0.0, 1.0], vec![0.8, 0.6],
            vec![1.0, 0.0], vec![1.0, 0.0], vec![0.4, 0.9165]]).unwrap();
        assert_eq!(index.search(&[1.0, 0.0], 3).unwrap(), [2, 3, 1]);
        assert_eq!(index.search_with_threshold(&[1.0, 0.0], 5, 0.50).unwrap(), [2, 3, 1]);
        assert_eq!(index.search(&[1.0, 0.0], 5).unwrap(), [2, 3, 1, 4]);
        assert!(index.search(&[1.0], 1).is_err());
        assert!(VectorIndex::build(vec![vec![1.0], vec![1.0, 0.0]]).is_err());
        assert!(score_matches(&[1.0, 0.0], &[vec![0.0, 0.0], vec![f32::NAN, 1.0]], 0..2, 0.35).is_empty());
    }
}

#[cfg(test)]
mod native_collection_tests {
    use super::*;

    #[test]
    fn persistent_zvec_reopens_filters_upserts_and_deletes_exact_keys() {
        initialize_vectors().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let index = directory.path().join("private-memory");
        let path = index.to_str().unwrap();
        let schema = CollectionSchema::builder("memory")
            .add_field(FieldSchema::new("record_key", DataType::String, false, 0).unwrap())
            .add_vector_field("embedding", DataType::VectorFp32, 2,
                IndexParams::flat(MetricType::Cosine).unwrap())
            .build().unwrap();
        let doc = |key: &str, vector: &[f32]| {
            let mut doc = vector_doc(key, vector).unwrap();
            doc.add_string("record_key", key).unwrap();
            doc
        };
        let native = Collection::create_and_open(path, &schema, None).unwrap();
        let first = native.upsert(&[
            &doc("authorized-new", &[0.8, 0.6]),
            &doc("authorized-old", &[0.6, 0.8]),
            &doc("unauthorized", &[1.0, 0.0]),
        ]).unwrap();
        assert_eq!((first.success_count, first.error_count), (3, 0));
        native.flush().unwrap();
        native.close().unwrap();

        let native = Collection::open(path, None).unwrap();
        let mut scoped = SearchQuery::new("embedding", &[1.0, 0.0], 2).unwrap();
        scoped.set_filter("record_key IN ('authorized-new','authorized-old')").unwrap();
        let visible = native.query(&scoped).unwrap();
        assert_eq!(visible.iter().map(|row| row.get_pk().unwrap()).collect::<Vec<_>>(),
            ["authorized-new", "authorized-old"]);
        let updated = native.upsert(&[&doc("authorized-new", &[0.0, 1.0])]).unwrap();
        assert_eq!((updated.success_count, updated.error_count), (1, 0));
        let removed = native.delete(&["authorized-old"]).unwrap();
        assert_eq!((removed.success_count, removed.error_count), (1, 0));
        native.flush().unwrap();
        native.optimize().unwrap();
        native.close().unwrap();

        let mut options = CollectionOptions::new().unwrap();
        options.set_read_only(true).unwrap();
        let native = Collection::open(path, Some(&options)).unwrap();
        assert!(native.fetch(&["authorized-old"]).unwrap().is_empty());
        let current = native.fetch(&["authorized-new"]).unwrap();
        assert_eq!(current[0].get_vector_f32("embedding").unwrap().unwrap(), [0.0, 1.0]);
        assert_eq!(native.query(&scoped).unwrap().len(), 1);
    }
}
