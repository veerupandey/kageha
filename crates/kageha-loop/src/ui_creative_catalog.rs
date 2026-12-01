//! Owner-requested additions to the creative tool catalog.
use crate::{ui_remote_skills::repo_part, ui_store, webui::Database};
use kageha_contracts::execution::Control;
use kageha_integrations::{get_public_https, public_https_url, PublicHttpsResponse};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    fmt::Write,
    fs::{self, OpenOptions},
    io,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    time::Duration,
};

pub(crate) const ADD: &str = "creative_catalog_add";
pub(crate) const REFERENCE: &str = "skills/creative-tool-catalog/references/repositories.md";
pub(crate) const READ_ONLY_CHANNEL: &str = "_creative_catalog_read_only_channel";
const KIND: &str = "creative-catalog-repository";
const SHARED_DIRECTORY_MARKER: &str = "creative-catalog.path";

pub(crate) const CATEGORIES: &[(&str, &str)] = &[
    ("illustration", "Sketches, illustration, and effects"),
    ("animation", "Programmatic animation and video"),
    ("3d", "Web 3D and scene authoring"),
    ("editing", "Editing, restoration, and export"),
    ("design", "Design guidance and review"),
];

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn repository(url: &str) -> io::Result<String> {
    let url = public_https_url(url)?;
    if url.domain() == Some("github.com") && url.query().is_none() && url.fragment().is_none() {
        let path = url.path().trim_end_matches('/').trim_start_matches('/');
        if let Some((owner, repo)) = path.split_once('/') {
            let repo = repo.strip_suffix(".git").unwrap_or(repo);
            if repo_part(owner) && repo_part(repo) {
                return Ok(format!("{owner}/{repo}"));
            }
        }
    }
    Err(invalid(
        "Provide a public GitHub repository URL ending in owner/repo",
    ))
}

fn note<'a>(args: &'a Value, field: &str, limit: usize) -> io::Result<&'a str> {
    args[field]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= limit && !s.chars().any(char::is_control))
        .ok_or_else(|| {
            invalid(&format!(
                "Supply {field} as one line of up to {limit} bytes"
            ))
        })
}

fn verified_repo(response: PublicHttpsResponse) -> io::Result<(String, u64, Value)> {
    let invalid_metadata =
        || io::Error::other("GitHub did not confirm a public repository identity");
    if response.url.domain() != Some("api.github.com") {
        return Err(invalid_metadata());
    }
    let value: Value = serde_json::from_slice(&response.bytes)?;
    let canonical = value["html_url"].as_str().ok_or_else(invalid_metadata)?;
    let full_name = repository(canonical)?;
    let id = value["id"]
        .as_u64()
        .filter(|id| *id != 0)
        .ok_or_else(invalid_metadata)?;
    if value["private"] != false || value["full_name"] != full_name {
        return Err(invalid_metadata());
    }
    Ok((full_name, id, value))
}

fn bundled_contains(bundled: &str, name: &str) -> bool {
    bundled.to_ascii_lowercase().contains(&format!(
        "](https://github.com/{})",
        name.to_ascii_lowercase()
    ))
}

pub(crate) fn add(
    db: &Database,
    bundled: &str,
    args: &Value,
    control: &Control<'_>,
) -> io::Result<Value> {
    let requested = repository(
        args["repository"]
            .as_str()
            .ok_or_else(|| invalid("Repository URL required"))?,
    )?;
    let category = args["category"]
        .as_str()
        .filter(|id| CATEGORIES.iter().any(|(key, _)| key == id))
        .ok_or_else(|| invalid("Choose a creative tool category"))?;
    let use_when = note(args, "use_when", 500)?;
    let setup = note(args, "setup", 1000)?;
    let url = format!("https://api.github.com/repos/{requested}");
    let (name, id, metadata) = verified_repo(get_public_https(
        &url,
        "application/vnd.github+json",
        128 * 1024,
        control,
    )?)?;
    let repository_url = format!("https://github.com/{name}");
    let license = metadata["license"]["spdx_id"]
        .as_str()
        .filter(|s| *s != "NOASSERTION" && *s != "NONE" && repo_part(s));
    let entry = json!({"repository":repository_url, "name":name, "category":category,
        "use_when":use_when, "setup":setup, "license":license, "archived":metadata["archived"] == true});
    control.check()?;
    if bundled_contains(bundled, &requested) || bundled_contains(bundled, &name) {
        return Ok(
            json!({"status":"already_listed", "repository":repository_url, "catalog_path":REFERENCE}),
        );
    }
    with_store(db, |store| {
        control.check()?;
        save(store, id, entry)
    })
}

fn open_shared(application: &Connection) -> io::Result<Option<Connection>> {
    let Some(state) = application.path().and_then(|path| Path::new(path).parent()) else {
        return Ok(None);
    };
    let setting = match fs::read_to_string(state.join(SHARED_DIRECTORY_MARKER)) {
        Ok(setting) => setting,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let directory = Path::new(setting.trim());
    if !directory.is_absolute() {
        return Err(invalid(
            "Use an absolute directory for the shared creative catalog",
        ));
    }
    let metadata = fs::metadata(directory)?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(invalid(
            "The shared creative catalog directory must be private",
        ));
    }
    let path = directory.join("catalog.sqlite");
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)?;
    let shared = Connection::open(path).map_err(io::Error::other)?;
    shared
        .busy_timeout(Duration::from_secs(5))
        .map_err(io::Error::other)?;
    ui_store::initialize(&shared).map_err(io::Error::other)?;
    Ok(Some(shared))
}

fn with_store<T>(
    db: &Database,
    operation: impl FnOnce(&Connection) -> io::Result<T>,
) -> io::Result<T> {
    let application = db
        .lock()
        .map_err(|_| io::Error::other("Catalog storage unavailable"))?;
    match open_shared(&application)? {
        Some(shared) => {
            drop(application);
            operation(&shared)
        }
        None => operation(&application),
    }
}

fn save(db: &Connection, id: u64, entry: Value) -> io::Result<Value> {
    let id = id.to_string();
    let tx =
        Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(io::Error::other)?;
    let (status, entry) = match ui_store::get(&tx, KIND, &id).map_err(io::Error::other)? {
        Some(existing) => ("already_listed", existing),
        None => (
            "added",
            ui_store::put(&tx, KIND, &id, entry).map_err(io::Error::other)?,
        ),
    };
    tx.commit().map_err(io::Error::other)?;
    Ok(json!({"status":status, "entry":entry, "catalog_path":REFERENCE}))
}

pub(crate) fn append(db: &Database, bundled: String) -> io::Result<String> {
    let entries = with_store(db, |store| {
        ui_store::list(store, KIND).map_err(io::Error::other)
    })?;
    Ok(render(bundled, entries))
}

fn render(mut bundled: String, mut entries: Vec<Value>) -> String {
    entries.retain(|entry| !bundled_contains(&bundled, entry["name"].as_str().unwrap_or_default()));
    if entries.is_empty() {
        return bundled;
    }
    entries.sort_by_cached_key(|entry| {
        entry["name"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase()
    });
    bundled.push_str("\n\n## Repositories added from chat\n");
    for (category, label) in CATEGORIES {
        let mut entries = entries
            .iter()
            .filter(|entry| entry["category"] == *category)
            .peekable();
        if entries.peek().is_none() {
            continue;
        }
        let _ = writeln!(bundled, "\n### {label}\n");
        for entry in entries {
            // Database entries were validated as one-line notes and a canonical GitHub URL.
            let name = markdown(entry["name"].as_str().unwrap_or_default());
            let repository = entry["repository"].as_str().unwrap_or_default();
            let use_when = markdown(entry["use_when"].as_str().unwrap_or_default());
            let setup = markdown(entry["setup"].as_str().unwrap_or_default());
            let _ = writeln!(
                bundled,
                "- [{name}]({repository}) — {use_when} Setup: {setup}"
            );
            if let Some(license) = entry["license"].as_str() {
                let _ = writeln!(bundled, "  License: `{license}`.");
            }
            if entry["archived"] == true {
                bundled.push_str("  GitHub marks this repository archived.\n");
            }
        }
    }
    bundled
}

fn markdown(text: &str) -> String {
    let mut escaped = String::new();
    for ch in text.chars() {
        if matches!(ch, '\\' | '[' | ']' | '<' | '>' | '`' | '*' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_metadata_must_be_public_and_match_the_repository() {
        assert_eq!(
            repository("https://github.com/old/Tool.git").unwrap(),
            "old/Tool"
        );
        for url in [
            "https://github.com/o/r/tree/main",
            "https://github.com/o/r?key=secret",
            "https://other.test/o/r",
        ] {
            assert!(repository(url).is_err(), "{url}");
        }
        let data = json!({"id": 123, "private": false, "full_name": "new/Tool", "html_url": "https://github.com/new/Tool"});
        let response = |data: Value| PublicHttpsResponse {
            url: "https://api.github.com/repositories/123".parse().unwrap(),
            content_type: "application/json".into(),
            bytes: serde_json::to_vec(&data).unwrap(),
        };
        let (canonical, id, _) = verified_repo(response(data.clone())).unwrap();
        assert_eq!((canonical.as_str(), id), ("new/Tool", 123));
        let mut data = data;
        data["private"] = json!(true);
        assert!(verified_repo(response(data)).is_err());
    }

    #[test]
    fn additions_are_idempotent_and_survive_reopening_the_store() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("catalog.sqlite");
        let db = rusqlite::Connection::open(&path).unwrap();
        ui_store::initialize(&db).unwrap();
        let entry = json!({"repository":"https://github.com/new/Tool", "name":"new/Tool",
            "category":"animation", "use_when":"Animate titles.", "setup":"Read the [README]."});
        assert_eq!(save(&db, 123, entry).unwrap()["status"], "added");
        drop(db);
        let db = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            save(&db, 123, json!({})).unwrap()["entry"]["use_when"],
            "Animate titles."
        );
        let entries = ui_store::list(&db, KIND).unwrap();
        assert_eq!(entries.len(), 1);
        let rendered = render("# Catalog\n".into(), entries.clone());
        assert!(rendered.contains("### Programmatic animation and video"));
        assert!(rendered.contains(r"Read the \[README\]."));
        let bundled = "[Tool](https://github.com/NEW/tool)";
        assert_eq!(render(bundled.into(), entries), bundled);
    }

    #[test]
    fn shared_catalog_is_opt_in_for_each_profile() {
        let temp = tempfile::tempdir().unwrap();
        let shared = temp.path().join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o700)).unwrap();
        let profile = |name| {
            let dir = temp.path().join(name);
            fs::create_dir(&dir).unwrap();
            let app = Connection::open(dir.join("native-chats.sqlite")).unwrap();
            (dir, app)
        };
        let (main_path, main) = profile("main");
        let (personal_path, personal) = profile("personal");
        assert!(open_shared(&personal).unwrap().is_none());
        fs::write(
            main_path.join(SHARED_DIRECTORY_MARKER),
            shared.to_str().unwrap(),
        )
        .unwrap();
        fs::write(
            personal_path.join(SHARED_DIRECTORY_MARKER),
            shared.to_str().unwrap(),
        )
        .unwrap();
        save(
            &open_shared(&main).unwrap().unwrap(),
            1,
            json!({"name":"example/repo"}),
        )
        .unwrap();
        let saved = ui_store::get(&open_shared(&personal).unwrap().unwrap(), KIND, "1").unwrap();
        assert_eq!(saved.unwrap()["name"], "example/repo");
        assert!(open_shared(&profile("unrelated").1).unwrap().is_none());
    }
}
