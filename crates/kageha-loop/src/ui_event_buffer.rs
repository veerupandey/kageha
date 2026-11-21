//! Streamed text and reasoning chunks reach `ui_events` in batches.
//!
//! A model streams many small chunks a second. Writing each one as its own
//! transaction under the shared connection made every request wait behind the
//! stream. Chunks now queue here and a writer thread stores them together.
//! Every other event, and every live reader, flushes the queue first, so stored
//! order and sequence numbers stay exactly as before.
use crate::{agent_host::DatabaseState, webui::Database};
use rusqlite::Connection;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak},
    time::Duration,
};

type Chunk = (String, String, Value);
#[derive(Default)]
struct Queues {
    rows: HashMap<String, Vec<Chunk>>,
    writers: HashSet<String>,
}
static QUEUES: OnceLock<(Mutex<Queues>, Condvar)> = OnceLock::new();
/// How long the writer gathers chunks before one transaction stores them.
const GATHER: Duration = Duration::from_millis(4);

fn queues() -> &'static (Mutex<Queues>, Condvar) {
    QUEUES.get_or_init(Default::default)
}
fn guard() -> MutexGuard<'static, Queues> {
    queues().0.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Whether an event is a streamed text or reasoning chunk.
pub(crate) fn is_chunk(event: &str, payload: &Value) -> bool {
    event == "event" && payload["kind"] == "stream_item"
}

/// The queue key of a file database; in-memory databases do not batch.
pub(crate) fn key(db: &Connection) -> Option<String> {
    db.path().filter(|path| !path.is_empty()).map(str::to_owned)
}

/// Queues a chunk for the writer. Gives the payload back when this database
/// cannot batch, so the caller stores it directly.
pub(crate) fn push(database: &Database, chat: &str, turn: &str, payload: Value) -> Result<(), Value> {
    let Some(key) = database.events_key.clone() else { return Err(payload) };
    let mut queued = guard();
    queued.rows.entry(key.clone()).or_default().push((chat.to_owned(), turn.to_owned(), payload));
    if queued.writers.insert(key.clone()) {
        spawn_writer(Arc::downgrade(database), key);
    }
    queues().1.notify_all();
    Ok(())
}

/// Stores every queued chunk of this database, in order, on `db`.
pub(crate) fn flush(db: &Connection) -> rusqlite::Result<()> {
    let Some(key) = key(db) else { return Ok(()) };
    let rows = guard().rows.get_mut(&key).map(std::mem::take).unwrap_or_default();
    for (chat, turn, payload) in rows {
        crate::webui::insert_event(db, &chat, &turn, "event", payload)?;
    }
    Ok(())
}

fn spawn_writer(database: Weak<DatabaseState>, key: String) {
    let spawned = std::thread::Builder::new()
        .name("kageha-event-batches".into())
        .spawn({
            let key = key.clone();
            move || loop {
                {
                    let mut queued = guard();
                    while queued.rows.get(&key).map_or(true, Vec::is_empty) {
                        let (next, wait) = queues()
                            .1
                            .wait_timeout(queued, Duration::from_secs(30))
                            .unwrap_or_else(|poison| poison.into_inner());
                        queued = next;
                        if wait.timed_out() && database.strong_count() == 0 {
                            queued.writers.remove(&key);
                            return;
                        }
                    }
                }
                std::thread::sleep(GATHER);
                let Some(database) = database.upgrade() else {
                    let mut queued = guard();
                    queued.writers.remove(&key);
                    queued.rows.remove(&key);
                    return;
                };
                let stored = (|| {
                    let mut connection = database.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
                    let tx = connection.transaction()?;
                    flush(&tx)?;
                    tx.commit()
                })();
                drop(database);
                match stored {
                    Ok(()) => crate::ui_session_events::notify(),
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
        });
    if spawned.is_err() {
        guard().writers.remove(&key);
    }
}

/// Stores queued chunks now, if any, so a reader on another connection sees them.
pub(crate) fn flush_now(database: &Database) -> std::io::Result<()> {
    let Some(key) = &database.events_key else { return Ok(()) };
    if guard().rows.get(key).map_or(true, Vec::is_empty) {
        return Ok(());
    }
    let mut connection = database.lock().map_err(|_| std::io::Error::other("database unavailable"))?;
    let tx = connection.transaction().map_err(std::io::Error::other)?;
    flush(&tx).map_err(std::io::Error::other)?;
    tx.commit().map_err(std::io::Error::other)
}

/// Stores queued chunks only if `chat` actually has pending chunks in the buffer.
pub(crate) fn flush_for_chat(database: &Database, chat: &str) -> std::io::Result<()> {
    let Some(key) = &database.events_key else { return Ok(()) };
    let has_chat = guard()
        .rows
        .get(key)
        .is_some_and(|rows| rows.iter().any(|(row_chat, _, _)| row_chat == chat));
    if !has_chat {
        return Ok(());
    }
    flush_now(database)
}

/// A live stream's view of the database: its own read-only connection when the
/// database is a file, so streaming never waits behind the shared writer.
pub(crate) enum Reading<'a> {
    Own(&'a Connection),
    Shared(MutexGuard<'a, Connection>),
}
impl std::ops::Deref for Reading<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        match self {
            Reading::Own(connection) => connection,
            Reading::Shared(guard) => guard,
        }
    }
}

/// Flushes queued chunks for `chat` (if any), then returns a connection for reading.
pub(crate) fn reading_chat<'a>(database: &'a Database, chat: &str, own: &'a mut Option<Connection>) -> std::io::Result<Reading<'a>> {
    flush_for_chat(database, chat)?;
    open_reader(database, own)
}

fn open_reader<'a>(database: &'a Database, own: &'a mut Option<Connection>) -> std::io::Result<Reading<'a>> {
    if own.is_none() {
        if let Some(path) = &database.events_key {
            *own = Connection::open(path).ok().filter(|connection| {
                connection.busy_timeout(Duration::from_secs(5)).is_ok()
                    && connection.execute_batch("PRAGMA query_only=1;").is_ok()
            });
        }
    }
    match own {
        Some(connection) => Ok(Reading::Own(connection)),
        None => database.lock().map(Reading::Shared).map_err(|_| std::io::Error::other("database unavailable")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn chunks_wait_for_the_writer_and_other_events_keep_their_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.sqlite");
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch("PRAGMA journal_mode=WAL;CREATE TABLE native_chat_turns(sequence INTEGER PRIMARY KEY AUTOINCREMENT,chat_id TEXT NOT NULL,request_id TEXT NOT NULL,message TEXT NOT NULL,answer TEXT,status TEXT NOT NULL,UNIQUE(chat_id,request_id));CREATE TABLE ui_runtime_runs(id TEXT PRIMARY KEY,spec TEXT NOT NULL,state TEXT NOT NULL,projected_revision INTEGER NOT NULL DEFAULT 0);").unwrap();
        crate::webui::initialize(&connection).unwrap();
        let database = crate::agent_host::DatabaseState::open(connection).unwrap();
        for text in ["Hel", "lo"] {
            crate::webui::emit(&database, "chat", "turn", "event", json!({
                "kind":"stream_item","payload":{"item_id":"reply","channel":"text","state":"delta","text":text}
            })).unwrap();
        }
        crate::webui::emit(&database, "chat", "turn", "status", json!({"label":"Done"})).unwrap();
        let db = database.lock().unwrap();
        let events: Vec<(String, String)> = db
            .prepare("SELECT event,payload FROM ui_events WHERE chat_id='chat' ORDER BY sequence").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
            .collect::<Result<_, _>>().unwrap();
        assert_eq!(events.len(), 3);
        assert!(events[0].1.contains("Hel") && events[1].1.contains("lo"));
        assert_eq!(events[2].0, "status");
    }
}
