//! The application database is the sole authority for pause, including after restart.
use crate::webui::Database;
use rusqlite::Connection;
use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub(crate) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS ui_runtime_pause(
            id INTEGER PRIMARY KEY CHECK(id=1),
            paused INTEGER NOT NULL CHECK(paused IN (0,1))
        );",
    )
}

pub(crate) fn paused(db: &Connection) -> bool {
    // An empty database starts unpaused. Other read failures must stop admission.
    match db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ui_runtime_pause WHERE id=1 AND paused=1)",
        [],
        |row| row.get(0),
    ) {
        Ok(value) => value,
        Err(rusqlite::Error::SqliteFailure(_, Some(message)))
            if message == "no such table: ui_runtime_pause" => false,
        Err(_) => true,
    }
}

pub(crate) fn set(db: &Connection, paused: bool) -> io::Result<()> {
    initialize(db).map_err(io::Error::other)?;
    db.execute(
        "INSERT INTO ui_runtime_pause(id,paused) VALUES(1,?)
         ON CONFLICT(id) DO UPDATE SET paused=excluded.paused",
        [paused],
    )
    .map_err(io::Error::other)?;
    Ok(())
}

/// Only at a dispatch boundary. Release the connection on every poll so resume,
/// cancellation and receipt writers can always make progress.
pub(crate) fn wait(db: &Database, cancel: &AtomicBool) -> io::Result<()> {
    loop {
        let held = {
            let connection = db.lock().map_err(|_| io::Error::other("Pause state unavailable"))?;
            paused(&connection)
        };
        if cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Execution cancelled"));
        }
        if !held {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_survives_reopen_and_is_local_to_one_app() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sqlite");
        let db = Connection::open(&path).unwrap();
        assert!(!paused(&db));
        set(&db, true).unwrap();
        drop(db);
        let db = Connection::open(&path).unwrap();
        initialize(&db).unwrap();
        assert!(paused(&db));
        assert!(!paused(&Connection::open_in_memory().unwrap()));
        set(&db, false).unwrap();
        assert!(!paused(&Connection::open(&path).unwrap()));
    }
}
