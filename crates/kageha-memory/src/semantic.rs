//! Local embedding retrieval. SQLite remains the source of truth for access and deletions.
use serde_json::{json, Value};
use std::{io, path::{Path, PathBuf}, sync::OnceLock, time::Duration};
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
            match std::fs::read(path) {
                Ok(bytes) => yaml = serde_yaml::from_slice(&bytes).map_err(error)?,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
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
/// SQLite owns durable document vectors and only passes authorized candidates to Zvec.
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

    pub(crate) fn rank_batch(
        &self, vectors: Vec<Vec<f32>>, keys: &[String], generation: &str,
        directory: &Path, scratch: &Path,
    ) -> io::Result<Vec<(usize, f64)>> {
        if vectors.is_empty() {
            return Ok(vec![]);
        }
        match self.rank_persistent(&vectors, keys, generation, directory) {
            Ok(scores) => Ok(scores),
            Err(_) => {
                let size = vectors.len();
                VectorIndex::build_in(vectors, Some(scratch))?.search_scored(&self.query, size, 0.35)
            }
        }
    }

    fn rank_persistent(
        &self, vectors: &[Vec<f32>], keys: &[String], generation: &str, directory: &Path,
    ) -> io::Result<Vec<(usize, f64)>> {
        if !hex_key(generation, 32) || !hex_key(&self.profile, 64) ||
            vectors.len() != keys.len() || keys.iter().any(|key| !hex_key(key, 64)) {
            return Err(io::Error::other("Invalid private memory index keys"));
        }
        initialize_vectors()?;
        make_private_scratch(directory)?;
        clean_memory_index(directory, Some(generation), Some(&self.profile))?;
        let path = directory.join(format!("{generation}-{}", self.profile));
        let address = path.to_str().ok_or_else(|| io::Error::other("Invalid memory index path"))?;
        let build = || {
            let schema = CollectionSchema::builder("personal_memory")
                .add_field(FieldSchema::new("record_key", DataType::String, false, 0).map_err(error)?)
                .add_vector_field("embedding", DataType::VectorFp32, self.query.len() as _,
                    IndexParams::flat(MetricType::Cosine).map_err(error)?)
                .build().map_err(error)?;
            Collection::create_and_open(address, &schema, None).map_err(error)
        };
        let native = match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => build()?,
            Ok(metadata) if metadata.is_dir() => match Collection::open(address, None) {
                Ok(native) => native,
                Err(_) => {
                    std::fs::remove_dir_all(&path)?;
                    build()?
                }
            },
            _ => return Err(io::Error::other("Invalid private memory index directory")),
        };
        let search = || -> io::Result<Vec<(usize, f64)>> {
            use std::collections::{HashMap, HashSet};
            let ids: Vec<_> = keys.iter().map(String::as_str).collect();
            let cache = native.fetch_with_options(&ids, Some(&["record_key"]), false).map_err(error)?;
            let cached: HashSet<_> = cache.iter().filter_map(Doc::get_pk).collect();
            let missing = ids.iter().zip(vectors).filter(|(key, _)| !cached.contains(*key))
                .map(|(key, vector)| {
                    let mut doc = vector_doc(key, vector)?;
                    doc.add_string("record_key", key).map_err(error)?;
                    Ok(doc)
                }).collect::<io::Result<Vec<_>>>()?;
            if !missing.is_empty() {
                let result = native.upsert(&missing.iter().collect::<Vec<_>>()).map_err(error)?;
                if result.success_count != missing.len() as u64 || result.error_count != 0 {
                    return Err(io::Error::other("Private memory index could not store the current vectors"));
                }
                native.flush().map_err(error)?;
            }
            // Only opaque, fixed-size hexadecimal keys selected by SQLite are
            // allowed into the native filter. The union of these batches spans
            // the full authorized SQLite history.
            let filter = format!("record_key IN ('{}')", ids.join("','"));
            let mut query = SearchQuery::new("embedding", &self.query, ids.len() as _).map_err(error)?;
            query.set_filter(&filter).map_err(error)?;
            let found = native.query(&query).map_err(error)?;
            let positions: HashMap<_, _> = ids.iter().enumerate().map(|(index, &id)| (id, index)).collect();
            let indices: HashSet<_> = found.iter().filter_map(|doc| {
                positions.get(doc.get_pk()?).copied()
            }).collect();
            if indices.len() != ids.len() {
                return Err(io::Error::other("Private memory index returned inconsistent scope"));
            }
            Ok(score_matches(&self.query, vectors, indices, 0.35))
        };
        let scores = search();
        native.close().map_err(error)?;
        if scores.is_err() {
            // Rebuild a structurally readable but inconsistent index on the
            // next lookup. This request can still use the SQLite vectors.
            let _ = std::fs::remove_dir_all(&path);
        }
        scores
    }
}

const MEMORY_SCRATCH_PREFIX: &str = "recall-";

fn hex_key(key: &str, len: usize) -> bool {
    key.len() == len && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn memory_index_directory(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_os_string();
    name.push(".zvec");
    PathBuf::from(name)
}

pub(crate) fn clean_memory_index(
    directory: &Path, keep_generation: Option<&str>, keep_profile: Option<&str>,
) -> io::Result<()> {
    match private_scratch(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    }
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some((generation, profile)) = name.to_str().and_then(|name| name.split_once('-')) else { continue };
        let current = Some(generation) == keep_generation && keep_profile.is_none_or(|keep| profile == keep);
        if !current && hex_key(generation, 32) && hex_key(profile, 64) && entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

fn private_scratch(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other("Memory recall scratch requires a private directory"));
    }
    Ok(())
}

fn make_private_scratch(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        result => result?,
    }
    private_scratch(path)
}

/// Clear scratch collections left by a previous process before this database
/// serves requests. The caller holds the database's exclusive ownership lock.
pub(crate) fn memory_scratch(database: &Path) -> io::Result<PathBuf> {
    let mut name = database.as_os_str().to_os_string();
    name.push(".zvec-scratch");
    let path = PathBuf::from(name);
    match private_scratch(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(path),
        result => result?,
    }
    for entry in std::fs::read_dir(&path)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(MEMORY_SCRATCH_PREFIX) &&
            entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(path)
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
    collection: Collection,
    _dir: tempfile::TempDir,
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
        Self::build_in(vectors, None)
    }

    fn build_in(vectors: Vec<Vec<f32>>, scratch: Option<&Path>) -> io::Result<Self> {
        initialize_vectors()?;
        let dimensions = vectors.first().map(Vec::len).unwrap_or(0);
        if dimensions == 0 || vectors.iter().any(|vector| vector.len() != dimensions) {
            return Err(io::Error::other("Inconsistent embedding dimensions"));
        }
        let schema = vector_schema(dimensions)?;
        let dir = if let Some(scratch) = scratch {
            use std::os::unix::fs::DirBuilderExt;
            match std::fs::DirBuilder::new().mode(0o700).create(scratch) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                result => result?,
            }
            private_scratch(scratch)?;
            tempfile::Builder::new().prefix(MEMORY_SCRATCH_PREFIX).tempdir_in(scratch)?
        } else {
            tempfile::tempdir()?
        };
        let path = dir.path().join("collection");
        let path = path
            .to_str()
            .ok_or_else(|| io::Error::other("Invalid index path"))?;
        let collection = Collection::create_and_open(path, &schema, None).map_err(error)?;
        let documents = vectors
            .iter()
            .enumerate()
            .map(|(index, vector)| vector_doc(&index.to_string(), vector))
            .collect::<io::Result<Vec<_>>>()?;
        collection
            .insert(&documents.iter().collect::<Vec<_>>())
            .map_err(error)?;
        Ok(Self {
            collection,
            _dir: dir,
            vectors,
        })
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
        let query = SearchQuery::new("embedding", vector, limit.min(self.vectors.len()) as _)
            .map_err(error)?;
        let results = self.collection.query(&query).map_err(error)?;
        let indices = results.iter().filter_map(|doc| doc.get_pk()?.parse().ok());
        Ok(score_matches(vector, &self.vectors, indices, threshold))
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
        let dot: f64 = query.iter().zip(candidate)
            .map(|(&left, &right)| f64::from(left) * f64::from(right)).sum();
        let score = dot / (query_norm * norm(candidate));
        (score >= threshold).then_some((index, score))
    }).collect()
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
