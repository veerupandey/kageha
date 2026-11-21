//! Owner-scoped image recall. Candidate bytes and derived descriptions stay inside
//! the local retrieval path. Copying a chosen version still requires normal approval.
use super::{agent_source, pinned, visible};
use crate::webui::Database;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    io,
    sync::atomic::AtomicBool,
    time::Duration,
};

const CANDIDATES: usize = 32;
const METADATA_ROWS: usize = 256;
const METADATA_SLOTS: usize = 12;
const PIXEL_CANDIDATES: usize = 8;
const RESULTS: usize = 5;
const MAX_IMAGE_BYTES: u64 = 2 * 1024 * 1024;

struct Candidate {
    chat: String,
    path: String,
    name: String,
    version: String,
    title: Option<String>,
    caption: Option<String>,
    description: Option<String>,
    size: u64,
    updated: f64,
}

impl Candidate {
    fn descriptive_text(&self) -> String {
        [
            self.name.as_str(),
            self.title.as_deref().unwrap_or_default(),
            self.caption.as_deref().unwrap_or_default(),
            self.description.as_deref().unwrap_or_default(),
        ]
        .join("\n")
    }
}

fn terms(text: &str) -> BTreeSet<String> {
    const COMMON: &str = "the and for from with that this when where which photo picture image earlier prior previous \
        recall remember show find sent shared uploaded reuse bring attach looking look like used yesterday last week \
        already there was were you can could would please your mine here not has had saved chat conversation";
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter_map(|word| {
            let word = word.to_lowercase();
            (word.chars().count() >= 3
                && !COMMON.split_ascii_whitespace().any(|common| common == word))
            .then_some(word)
        })
        .collect()
}

fn exact_file_query(query: &str) -> bool {
    query.split_whitespace().any(|part| {
        let word = part.trim_matches(|ch: char| {
            matches!(
                ch,
                '"' | '\'' | '`' | '“' | '”' | '(' | ')' | ',' | '.' | '?' | '!'
            )
        });
        crate::ui_vision::IMAGE_EXTENSIONS.iter().any(|ext| {
            word.rsplit_once('.')
                .is_some_and(|(_, last)| last.eq_ignore_ascii_case(ext))
        }) || word.to_ascii_lowercase().ends_with(".heif")
    })
}

fn candidates(
    db: &Database,
    chat: &str,
    wanted: &BTreeSet<String>,
) -> io::Result<(Vec<Candidate>, bool)> {
    let connection = db
        .lock()
        .map_err(|_| io::Error::other("Database unavailable"))?;
    if !visible(&connection, chat)? {
        return Ok((vec![], false));
    }
    let project = crate::ui_projects::projection(&connection, chat)?["project_id"].clone();
    let mut sources = connection.prepare("SELECT id FROM ui_sessions s WHERE s.id<>? AND NOT EXISTS
        (SELECT 1 FROM ui_internal_sessions i WHERE i.id=s.id) ORDER BY s.updated_at DESC, s.id LIMIT 1001")
        .map_err(io::Error::other)?;
    let mut scoped = Vec::new();
    let mut truncated = false;
    for (index, source) in sources
        .query_map([chat], |row| row.get::<_, String>(0))
        .map_err(io::Error::other)?
        .enumerate()
    {
        if index == 1000 {
            truncated = true;
            break;
        }
        let source = source.map_err(io::Error::other)?;
        if agent_source(&connection, &source, &project)? {
            scoped.push(source);
        }
    }
    let mut query = connection.prepare("SELECT u.chat_id,u.path,u.filename,u.sha256,s.title,u.size,s.updated_at,
        (SELECT substr(t.message,1,360) FROM ui_turn_uploads m JOIN native_chat_turns t
         ON t.chat_id=m.chat_id AND t.request_id=m.request_id JOIN json_each(m.paths) p ON p.value=u.path
         WHERE m.chat_id=u.chat_id ORDER BY m.rowid DESC LIMIT 1)
        FROM ui_uploads u JOIN ui_sessions s ON s.id=u.chat_id JOIN json_each(?1) ids ON ids.value=u.chat_id
        WHERE u.mime IN ('image/png','image/jpeg','image/gif','image/webp') AND (u.path LIKE 'inputs/%' OR
            u.path LIKE 'artifacts/%' OR u.path LIKE 'workspace/artifacts/%' OR u.path LIKE 'workspace/outputs/%')
        ORDER BY s.updated_at DESC,u.chat_id,u.rowid DESC LIMIT ?2").map_err(io::Error::other)?;
    let captions = connection
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='ui_image_descriptions'",
            [],
            |_| Ok(()),
        )
        .optional()
        .map_err(io::Error::other)?
        .is_some();
    let mut candidates = Vec::new();
    for (index, row) in query
        .query_map(
            params![json!(scoped).to_string(), METADATA_ROWS + 1],
            |row| {
                Ok(Candidate {
                    chat: row.get(0)?,
                    path: row.get(1)?,
                    name: row.get(2)?,
                    version: row.get(3)?,
                    title: row.get(4)?,
                    size: row.get(5)?,
                    updated: row.get(6)?,
                    caption: row.get(7)?,
                    description: None,
                })
            },
        )
        .map_err(io::Error::other)?
        .enumerate()
    {
        if index == METADATA_ROWS {
            truncated = true;
            break;
        }
        let mut row = row.map_err(io::Error::other)?;
        if captions {
            let text: Option<String> = connection.query_row("SELECT substr(text,1,3600) FROM ui_image_descriptions
                WHERE sha256=? AND question='' AND instr(text,'Description:')>0 ORDER BY rowid DESC LIMIT 1",
                [&row.version], |row| row.get(0)).optional().map_err(io::Error::other)?;
            // The default cache may contain verbatim OCR. Use only the labelled visual summary.
            row.description = text
                .as_deref()
                .and_then(|text| {
                    let mut lines = text.lines();
                    let description = lines
                        .find_map(|line| line.trim().strip_prefix("Description:"))?
                        .trim();
                    if description.is_empty() {
                        lines.find(|line| !line.trim().is_empty())
                    } else {
                        Some(description)
                    }
                })
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(|text| text.chars().take(300).collect());
        }
        candidates.push(row);
    }
    drop(query);
    drop(sources);
    drop(connection);

    // Admit the best descriptive matches from the wider metadata window first. Fill
    // the other slots with recent images, including ones whose pixels are the only cue.
    // Pick a source before deduplicating bytes so an opaque copy cannot hide its caption.
    let minimum = wanted.len().min(2);
    let mut related: Vec<_> = candidates
        .iter()
        .enumerate()
        .filter_map(|(index, candidate)| {
            let overlap = terms(&candidate.descriptive_text())
                .intersection(wanted)
                .count();
            (overlap >= minimum).then_some((index, overlap))
        })
        .collect();
    related.sort_by_key(|(_, overlap)| std::cmp::Reverse(*overlap));
    let mut selected = HashSet::new();
    let mut hashes = HashSet::new();
    for (index, _) in related {
        if selected.len() == METADATA_SLOTS {
            break;
        }
        if hashes.insert(candidates[index].version.as_str()) {
            selected.insert(index);
        }
    }
    for (index, candidate) in candidates.iter().enumerate() {
        if hashes.contains(candidate.version.as_str()) {
            continue;
        }
        if selected.len() == CANDIDATES {
            truncated = true;
            break;
        }
        hashes.insert(candidate.version.as_str());
        selected.insert(index);
    }
    Ok((
        candidates
            .into_iter()
            .enumerate()
            .filter_map(|(index, candidate)| selected.contains(&index).then_some(candidate))
            .collect(),
        truncated,
    ))
}

fn still_visible(db: &Database, chat: &str, row: &Candidate) -> io::Result<bool> {
    let connection = db
        .lock()
        .map_err(|_| io::Error::other("Database unavailable"))?;
    let project = crate::ui_projects::projection(&connection, chat)?["project_id"].clone();
    Ok(visible(&connection, chat)? && visible(&connection, &row.chat)? && agent_source(&connection, &row.chat, &project)?
        && connection.query_row("SELECT EXISTS(SELECT 1 FROM ui_uploads WHERE chat_id=? AND path=? AND sha256=? AND size=?)",
            params![row.chat,row.path,row.version,row.size], |row| row.get::<_, bool>(0)).map_err(io::Error::other)?)
}

fn visual_labels(db: &Database, chat: &str, row: &Candidate) -> Option<String> {
    if !(1..=MAX_IMAGE_BYTES).contains(&row.size) || !still_visible(db, chat, row).ok()? {
        return None;
    }
    let (path, metadata) = pinned(db, &row.chat, &row.path).ok()?;
    if metadata["sha256"] != row.version || metadata["bytes"].as_u64()? != row.size {
        return None;
    }
    let snapshot = kageha_workspace::file_snapshot(
        &path,
        Some(&row.version),
        &kageha_core::contracts::execution::Control {
            cancelled: &AtomicBool::new(false),
            deadline: None,
        },
    )
    .ok()?;
    let (width, height) = image::ImageReader::new(io::Cursor::new(&snapshot.bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if u64::from(width) * u64::from(height) > 8 * 1024 * 1024 {
        return None;
    }
    classify(&snapshot.bytes)
}

#[cfg(kageha_image_classifier)]
fn classify(bytes: &[u8]) -> Option<String> {
    unsafe extern "C" {
        fn kageha_classify_recall_image(
            input: *const u8,
            size: usize,
            output: *mut u8,
            capacity: usize,
        ) -> usize;
    }
    let mut labels = [0u8; 1024];
    // Swift receives borrowed byte buffers for this synchronous call and writes only up to capacity.
    let written = unsafe {
        kageha_classify_recall_image(
            bytes.as_ptr(),
            bytes.len(),
            labels.as_mut_ptr(),
            labels.len(),
        )
    };
    let labels = std::str::from_utf8(labels.get(..written)?).ok()?.trim();
    (!labels.is_empty()).then(|| labels.to_owned())
}

#[cfg(not(kageha_image_classifier))]
fn classify(_bytes: &[u8]) -> Option<String> {
    None
}

fn recall(
    db: &Database,
    chat: &str,
    query: &str,
    pixel_labels: impl Fn(&Database, &str, &Candidate) -> Option<String>,
    semantic: impl Fn(&str, &[String]) -> Vec<usize>,
) -> io::Result<Option<Value>> {
    let wanted = terms(query);
    if wanted.is_empty() || exact_file_query(query) {
        return Ok(None);
    }
    let (candidates, mut truncated) = candidates(db, chat, &wanted)?;
    if candidates.is_empty() {
        return Ok(truncated.then(incomplete_recall));
    }
    let mut metadata: Vec<_> = candidates.iter().map(Candidate::descriptive_text).collect();
    let mut pixel_order: Vec<_> = (0..candidates.len()).collect();
    pixel_order.sort_by_key(|index| {
        std::cmp::Reverse(terms(&metadata[*index]).intersection(&wanted).count())
    });
    let mut visual = Vec::new();
    for index in pixel_order.into_iter().take(PIXEL_CANDIDATES) {
        if let Some(labels) = pixel_labels(db, chat, &candidates[index]) {
            let matches = terms(&labels).intersection(&wanted).count();
            if matches > 0 {
                visual.push((index, matches));
            }
            metadata[index].push('\n');
            metadata[index].push_str(&labels);
        }
    }
    visual.sort_by_key(|(_, matches)| std::cmp::Reverse(*matches));
    let mut files = Vec::new();
    let (method, ranked): (_, Vec<_>) = if let Some((_, best)) = visual.first() {
        truncated |= candidates.len() > PIXEL_CANDIDATES;
        (
            "local_visual_label",
            visual
                .iter()
                .take_while(|(_, score)| score == best)
                .map(|(index, _)| *index)
                .collect(),
        )
    } else {
        let mut current = Vec::new();
        for (index, text) in metadata.iter().enumerate() {
            if still_visible(db, chat, &candidates[index])? {
                current.push((index, text));
            }
        }
        let ranked = semantic(
            query,
            &current
                .iter()
                .map(|(_, text)| text.as_str().to_owned())
                .collect::<Vec<_>>(),
        );
        if ranked.is_empty() {
            let minimum = if wanted.len() == 1 {
                1
            } else {
                2.max((wanted.len() * 2).div_ceil(3))
            };
            let mut related: Vec<_> = current
                .iter()
                .filter_map(|(index, text)| {
                    let matches = terms(text).intersection(&wanted).count();
                    (matches >= minimum).then_some((*index, matches))
                })
                .collect();
            related.sort_by_key(|(_, matches)| std::cmp::Reverse(*matches));
            (
                "descriptive_metadata",
                related.into_iter().map(|(index, _)| index).collect(),
            )
        } else {
            (
                "semantic_media",
                ranked
                    .into_iter()
                    .filter_map(|index| current.get(index).map(|(index, _)| *index))
                    .collect(),
            )
        }
    };
    truncated |= ranked.len() > RESULTS;
    let mut seen = HashSet::new();
    for index in ranked
        .into_iter()
        .filter(|index| seen.insert(*index))
        .take(RESULTS)
    {
        let Some(row) = candidates.get(index) else {
            continue;
        };
        if !still_visible(db, chat, row)? {
            continue;
        }
        files.push(
            json!({"filename":row.name,"version":row.version,"kind":"image","latest_chat":row.title,
            "updated_at":row.updated,"scope":"past","match":method}),
        );
    }
    if files.is_empty() {
        return Ok(truncated.then(incomplete_recall));
    }
    let mut result = json!({"files":files,"ranking":method,"truncated":truncated,
        "next_step":"These are earlier-image leads. Use the exact filename and version with attach_past_files after identifying the requested image. The file-copy tool handles approval."});
    if files.len() > 1 {
        let display = |file: &Value| {
            let clean = |text: &str| {
                text.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(70)
                    .collect::<String>()
            };
            let version: String = file["version"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(8)
                .collect();
            format!(
                "{} ({}, version {version})",
                clean(file["filename"].as_str().unwrap_or("Image")),
                clean(file["latest_chat"].as_str().unwrap_or("Earlier chat"))
            )
        };
        result["clarification_question"] = json!(format!(
            "Which earlier image should I use? {}",
            files.iter().map(display).collect::<Vec<_>>().join(" or ")
        ));
    }
    Ok(Some(result))
}

fn incomplete_recall() -> Value {
    json!({"files":[],"truncated":true,
        "next_step":"This search covered a limited set of earlier images. Try a distinctive caption, chat title, or filename before concluding that the image is unavailable."})
}

pub(super) fn find(db: &Database, chat: &str, query: &str) -> Option<Value> {
    if std::env::var("KAGEHA_LOCAL_SEMANTIC_MEDIA").as_deref() != Ok("1") {
        return None;
    }
    recall(
        db,
        chat,
        query,
        |db, chat, image| {
            if cfg!(kageha_image_classifier) {
                visual_labels(db, chat, image)
            } else {
                None
            }
        },
        |query, bodies| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .and_then(|runtime| {
                    runtime.block_on(async {
                        tokio::time::timeout(
                            Duration::from_secs(4),
                            kageha_workspace::memory::semantic::rank(query, bodies, RESULTS),
                        )
                        .await
                        .ok()?
                        .ok()
                    })
                })
                .unwrap_or_default()
        },
    )
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_uploads::{self, UploadOrigin};

    fn fixture(directory: &std::path::Path) -> Database {
        let db = crate::agent_host::DatabaseState::open(
            rusqlite::Connection::open(directory.join("chats.sqlite")).unwrap(),
        )
        .unwrap();
        {
            let connection = db.lock().unwrap();
            ui_uploads::initialize(&connection).unwrap();
            crate::ui_legacy::initialize(&connection).unwrap();
            connection.execute_batch("CREATE TABLE ui_sessions(id TEXT PRIMARY KEY,title TEXT,created_at REAL,updated_at REAL);
                CREATE TABLE native_chat_turns(chat_id TEXT,request_id TEXT,message TEXT,PRIMARY KEY(chat_id,request_id));
                CREATE TABLE ui_image_descriptions(sha256 TEXT, model TEXT, question TEXT, text TEXT);
                INSERT INTO ui_sessions VALUES('target','Current chat',1,1),('source','Tea project',1,2),
                 ('second','Alternate album',1,3),('other','Other project',1,4),('hidden','Internal',1,5),('worker','Worker',1,6);
                INSERT INTO ui_internal_sessions VALUES('hidden');").unwrap();
            crate::ui_store::put(
                &connection,
                "session-persona",
                "worker",
                json!({"id":"specialist"}),
            )
            .unwrap();
            crate::ui_projects::assign(&connection, "other", "Other project").unwrap();
        }
        db
    }

    #[test]
    fn natural_image_proof_preserves_scope_versions_and_metadata_boundary() {
        let directory = tempfile::tempdir().unwrap();
        let db = fixture(directory.path());
        let asset =
            ui_uploads::save(&db, "source", "a93.png", b"tested asset", UploadOrigin::New).unwrap();
        let _second = ui_uploads::save(
            &db,
            "second",
            "b04.png",
            b"another image",
            UploadOrigin::New,
        )
        .unwrap();
        use sha2::{Digest, Sha256};
        let asset_hash = format!("{:x}", Sha256::digest(b"tested asset"));
        let second_hash = format!("{:x}", Sha256::digest(b"another image"));
        for (chat, name) in [
            ("other", "private-project.png"),
            ("hidden", "internal.png"),
            ("worker", "worker.png"),
        ] {
            ui_uploads::save(&db, chat, name, name.as_bytes(), UploadOrigin::New).unwrap();
        }
        {
            let connection = db.lock().unwrap();
            connection
                .execute(
                    "INSERT INTO native_chat_turns VALUES('source','one','The mug on a saucer')",
                    [],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ui_turn_uploads VALUES('source','one',?)",
                    [json!([asset["path"]]).to_string()],
                )
                .unwrap();
            connection.execute("INSERT INTO ui_image_descriptions VALUES(?,'vision','','Private OCR text\nDescription:\nA ceramic vessel for tea')",
                [asset_hash.as_str()]).unwrap();
        }
        let matching = recall(
            &db,
            "target",
            "Could you find the mug from earlier?",
            |_, _, candidate| {
                assert!(matches!(candidate.chat.as_str(), "source" | "second"));
                (candidate.chat == "source").then(|| "mug\nutensil".into())
            },
            |_, _| panic!("a strong local visual match should avoid embeddings"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(matching["ranking"], "local_visual_label");
        assert_eq!(matching["files"].as_array().unwrap().len(), 1);
        assert_eq!(matching["files"][0]["version"], asset_hash);
        for value in [
            &matching["files"][0]["path"],
            &matching["files"][0]["caption"],
            &matching["files"][0]["description"],
        ] {
            assert!(value.is_null());
        }

        let fallback =
            recall(
                &db,
                "target",
                "Where is the ceramic vessel from earlier?",
                |_, _, _| None,
                |_, bodies| {
                    assert_eq!(bodies.len(), 2);
                    assert!(
                        bodies
                            .iter()
                            .any(|body| body.contains("The mug on a saucer")
                                && body.contains("A ceramic vessel for tea"))
                    );
                    assert!(bodies.iter().all(|body| !body.contains("Private OCR text")
                        && !body.contains("private-project")));
                    vec![]
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(fallback["ranking"], "descriptive_metadata");
        assert_eq!(fallback["files"][0]["version"], asset_hash);

        let tied = recall(
            &db,
            "target",
            "Could you find the mug from earlier?",
            |_, _, _| Some("mug".into()),
            |_, _| vec![],
        )
        .unwrap()
        .unwrap();
        assert_eq!(tied["files"].as_array().unwrap().len(), 2);
        assert!(
            tied["files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|file| file["version"] == second_hash)
        );
        let question = tied["clarification_question"].as_str().unwrap();
        assert!(question.contains("Tea project") && question.contains("Alternate album"));

        assert!(
            recall(
                &db,
                "target",
                "Find unexpected.png",
                |_, _, _| panic!("don't substitute a different file"),
                |_, _| vec![]
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(
            db.lock()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM ui_uploads WHERE chat_id='target'",
                    [],
                    |row| row.get::<_, u64>(0)
                )
                .unwrap(),
            0
        );
    }

    #[test]
    fn older_descriptive_caption_survives_newer_images_and_an_opaque_duplicate() {
        use sha2::{Digest, Sha256};

        let directory = tempfile::tempdir().unwrap();
        let db = fixture(directory.path());
        let original = b"original mug image bytes";
        let version = format!("{:x}", Sha256::digest(original));
        let caption = "The cobalt ceramic mug beside folded linen.";
        let source =
            ui_uploads::save(&db, "source", "a93.png", original, UploadOrigin::New).unwrap();
        for number in 0..40 {
            ui_uploads::save(
                &db,
                "second",
                &format!("recent-{number}.png"),
                format!("unrelated image {number}").as_bytes(),
                UploadOrigin::New,
            )
            .unwrap();
        }
        ui_uploads::save(&db, "second", "new-copy.png", original, UploadOrigin::New).unwrap();
        let outside = ui_uploads::save(
            &db,
            "other",
            "outside-project.png",
            b"private lookalike",
            UploadOrigin::New,
        )
        .unwrap();
        let ocr = ui_uploads::save(
            &db,
            "second",
            "ocr-only.png",
            b"different image with OCR",
            UploadOrigin::New,
        )
        .unwrap();
        {
            let connection = db.lock().unwrap();
            for (chat, asset) in [("source", source), ("other", outside)] {
                connection
                    .execute(
                        "INSERT INTO native_chat_turns VALUES(?,'old-caption',?)",
                        params![chat, caption],
                    )
                    .unwrap();
                connection
                    .execute(
                        "INSERT INTO ui_turn_uploads VALUES(?,'old-caption',?)",
                        params![chat, json!([asset["path"]]).to_string()],
                    )
                    .unwrap();
            }
            let ocr_version: String = connection
                .query_row(
                    "SELECT sha256 FROM ui_uploads WHERE chat_id='second' AND path=?",
                    [ocr["path"].as_str().unwrap()],
                    |row| row.get(0),
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO ui_image_descriptions VALUES(?,'vision','',?)",
                    params![
                        ocr_version,
                        format!("{caption}\nDescription: An unrelated landscape.")
                    ],
                )
                .unwrap();
        }
        let pixels = std::cell::Cell::new(0);
        let recalled = recall(
            &db,
            "target",
            "Could you find the image I took of the cobalt ceramic mug beside folded linen?",
            |_, _, candidate| {
                pixels.set(pixels.get() + 1);
                assert_ne!(candidate.chat, "other");
                None
            },
            |_, bodies| {
                assert_eq!(bodies.len(), CANDIDATES);
                assert!(
                    !bodies
                        .iter()
                        .any(|body| body.contains("outside-project.png"))
                );
                assert!(!bodies.iter().any(|body| body.contains("new-copy.png")));
                assert!(
                    bodies
                        .iter()
                        .any(|body| body.contains("a93.png") && body.contains(caption))
                );
                assert!(
                    bodies
                        .iter()
                        .filter(|body| body.contains("ocr-only.png"))
                        .all(|body| !body.contains(caption))
                );
                vec![]
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(pixels.get(), PIXEL_CANDIDATES);
        assert_eq!(recalled["ranking"], "descriptive_metadata");
        assert_eq!(recalled["truncated"], true);
        assert_eq!(recalled["files"].as_array().unwrap().len(), 1);
        let file = &recalled["files"][0];
        assert_eq!(file["filename"], "a93.png");
        assert_eq!(file["version"], version);
        assert_eq!(file["latest_chat"], "Tea project");
        assert_eq!(file["scope"], "past");
        assert!(file["path"].is_null() && file["caption"].is_null());
        let missed = recall(
            &db,
            "target",
            "Find the orange telescope from earlier",
            |_, _, _| None,
            |_, _| vec![],
        )
        .unwrap()
        .unwrap();
        assert_eq!(missed["files"], json!([]));
        assert_eq!(missed["truncated"], true);
        assert_eq!(
            db.lock()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM ui_uploads WHERE chat_id='target'",
                    [],
                    |row| row.get::<_, u64>(0)
                )
                .unwrap(),
            0
        );
    }
}
