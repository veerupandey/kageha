//! Credential-vault secret scanning and token scrubbing for memory notes, team logs,
//! and turn-failure diagnostics.
use crate::{agent_host::DatabaseState, webui::Database};
use kageha_workspace::secrets::{SecretSource, REDACTED};
use serde_json::Value;
use std::{
    io,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

/// Longest time a source reuses the values it read.
pub(crate) const CACHE_FOR: Duration = Duration::from_secs(60);

/// The Host's credential vault as a [`SecretSource`]. Shares the per-database
/// generation-keyed cache on [`DatabaseState`] and never holds the DB lock during vault IPC.
pub(crate) struct VaultSecrets {
    db: Weak<DatabaseState>,
}

pub(crate) struct CachedVault {
    generation: u64,
    read: Instant,
    values: Vec<Zeroizing<String>>,
}

impl VaultSecrets {
    pub(crate) fn new(db: &Database) -> Self {
        Self { db: Arc::downgrade(db) }
    }
}

impl SecretSource for VaultSecrets {
    fn values(&self) -> io::Result<Vec<Zeroizing<String>>> {
        let db = self.db.upgrade().ok_or_else(|| io::Error::other("The host database is closed"))?;
        let unavailable =
            |(_, message): (u16, String)| io::Error::other(format!("The credential vault could not be read: {message}"));
        for _ in 0..3 {
            let snapshot = {
                let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
                let generation = crate::ui_credentials::vault_generation(&connection).map_err(unavailable)?;
                let cache = db.vault_cache.lock().unwrap_or_else(|poison| poison.into_inner());
                if let Some(cached) = cache.as_ref().filter(|c| c.generation == generation && c.read.elapsed() < CACHE_FOR) {
                    return Ok(cached.values.clone());
                }
                drop(cache);
                crate::ui_credentials::vault_snapshot(&connection).map_err(unavailable)?
            };
            let values = crate::ui_credentials::resolve_vault_values(&snapshot).map_err(unavailable)?;
            let connection = db.lock().map_err(|_| io::Error::other("database unavailable"))?;
            let current_gen = crate::ui_credentials::vault_generation(&connection).map_err(unavailable)?;
            if current_gen == snapshot.generation {
                let mut cache = db.vault_cache.lock().unwrap_or_else(|poison| poison.into_inner());
                *cache = Some(CachedVault { generation: snapshot.generation, read: Instant::now(), values: values.clone() });
                return Ok(values);
            }
        }
        Err(io::Error::other("The credential vault changed while scanning; retry"))
    }
}

/// The text of the last user message: a string, or the `text` parts of a list.
pub(crate) fn request_text(messages: &[Value]) -> String {
    let Some(content) = messages.iter().rev().find(|m| m["role"] == "user").map(|m| &m["content"]) else {
        return String::new();
    };
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn secret_name(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    kageha_workspace::shell::is_secret_name(word)
        || ["token", "secret", "password", "passwd", "api_key", "apikey", "api-key", "access_key", "private_key", "authorization", "credential", "cookie"]
            .iter()
            .any(|needle| lower.contains(needle))
}

fn token_like(word: &str) -> bool {
    const PREFIXES: &[&str] = &["sk-", "sk_", "pk_live_", "rk_live_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_",
        "glpat-", "xoxb-", "xoxp-", "xoxa-", "xoxs-", "AKIA", "ASIA", "AIza", "ya29.", "npm_", "hf_", "eyJ"];
    let word = word.trim_matches(['.', '=', '-']);
    if word.len() >= 16 && PREFIXES.iter().any(|prefix| word.starts_with(prefix)) {
        return true;
    }
    if word.len() < 32 {
        return false;
    }
    let (lower, upper, digit) = word.chars().fold((false, false, false), |(l, u, d), c| {
        (l || c.is_ascii_lowercase(), u || c.is_ascii_uppercase(), d || c.is_ascii_digit())
    });
    if word.contains('/') {
        return word.len() >= 40 && !word.contains('.') && lower && upper && digit;
    }
    digit && (lower || upper)
}

/// Replaces token-like values in `text` with `[redacted]`.
pub(crate) fn scrub(text: &str) -> String {
    let word_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '/' | '=' | '~');
    let mut out = String::with_capacity(text.len());
    let mut pending = false;
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let is_word = word_char(first);
        let end = rest.find(|c: char| word_char(c) != is_word).unwrap_or(rest.len());
        let (segment, tail) = rest.split_at(end);
        rest = tail;
        if !is_word {
            if pending && (segment.len() > 6 || !segment.chars().all(|c| matches!(c, ':' | '"' | '\'' | ' ' | '\t'))) {
                pending = false;
            }
            out.push_str(segment);
            continue;
        }
        if pending {
            if matches!(segment.to_ascii_lowercase().as_str(), "bearer" | "basic" | "token") {
                out.push_str(segment);
                continue;
            }
            out.push_str(REDACTED);
            pending = false;
            continue;
        }
        if let Some((name, value)) = segment.split_once('=') {
            if secret_name(name) {
                out.push_str(name);
                out.push('=');
                if !value.is_empty() {
                    out.push_str(REDACTED);
                } else {
                    pending = true;
                }
                continue;
            }
        }
        if token_like(segment) {
            out.push_str(REDACTED);
            continue;
        }
        out.push_str(segment);
        pending = segment.eq_ignore_ascii_case("bearer") || secret_name(segment);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_vault_has_no_values_and_a_closed_database_is_an_error() {
        let fixture = crate::audited_session_tests::Fixture::new();
        let source = VaultSecrets::new(&fixture.db);
        assert!(source.values().unwrap().is_empty());
        let closed = VaultSecrets { db: Weak::new() };
        assert!(closed.values().is_err());
    }
}
