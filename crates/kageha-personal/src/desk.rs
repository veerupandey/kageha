// Runs inside a single owner's private instance. The gateway is the only caller.
use super::*;
use axum::{extract::State, routing::post, Router};
use rusqlite::{params, Connection, OptionalExtension};
use std::sync::{Arc, Mutex};
type Desk = Arc<(Mutex<Connection>, String)>;

fn open(path: &str) -> std::result::Result<Connection, Failure> {
    let c = Connection::open(path)?;
    c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;
    CREATE TABLE IF NOT EXISTS errands(id INTEGER PRIMARY KEY, task INTEGER NOT NULL, kind TEXT NOT NULL,
        request TEXT NOT NULL, state TEXT NOT NULL, revision INTEGER NOT NULL, confirmation TEXT, session TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS submissions(errand INTEGER PRIMARY KEY REFERENCES errands(id),kind TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS proofs(source TEXT NOT NULL, quote TEXT NOT NULL, errand INTEGER NOT NULL, PRIMARY KEY(source,quote));
    CREATE TABLE IF NOT EXISTS history(id INTEGER PRIMARY KEY,errand INTEGER NOT NULL REFERENCES errands(id),
        revision INTEGER NOT NULL,kind TEXT NOT NULL,note TEXT NOT NULL,source TEXT,at INTEGER DEFAULT(unixepoch()),notify INTEGER NOT NULL,
        UNIQUE(errand,revision));
    CREATE TABLE IF NOT EXISTS receipts(key TEXT PRIMARY KEY, response TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS preferences(id INTEGER PRIMARY KEY, value TEXT NOT NULL UNIQUE);
    CREATE TABLE IF NOT EXISTS settings(id INTEGER PRIMARY KEY CHECK(id=1), muted INTEGER NOT NULL DEFAULT 0);
    INSERT OR IGNORE INTO settings(id) VALUES(1);")?;
    Ok(c)
}
fn records(c: &Connection, id: i64) -> rusqlite::Result<Vec<Value>> {
    let mut s=c.prepare("SELECT id,task,kind,request,state,revision,confirmation,session,(SELECT max(revision) FROM history WHERE errand=errands.id AND kind='submit'),
        (SELECT CASE WHEN kind='book' AND errands.confirmation IS NOT NULL AND errands.state='reconciling' THEN 'reschedule' ELSE kind END FROM submissions WHERE errand=errands.id)
        FROM errands WHERE ?1=0 OR id=?1 ORDER BY id DESC LIMIT 100")?;
    let rows=s.query_map([id],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"task":r.get::<_,i64>(1)?,"kind":r.get::<_,String>(2)?,
        "request":r.get::<_,String>(3)?,"state":r.get::<_,String>(4)?,"revision":r.get::<_,i64>(5)?,"confirmation":r.get::<_,Option<String>>(6)?,"session":r.get::<_,String>(7)?,"submission_revision":r.get::<_,Option<i64>>(8)?,"submission_kind":r.get::<_,Option<String>>(9)?})))?;
    rows.collect()
}
fn history(c: &Connection, id: i64, after: i64) -> rusqlite::Result<Vec<Value>> {
    let mut s=c.prepare("SELECT id,errand,revision,kind,note,source,at FROM history WHERE (?1=0 AND notify=1 OR errand=?1) AND id>?2 ORDER BY id LIMIT 200")?;
    let rows=s.query_map(params![id,after],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"errand":r.get::<_,i64>(1)?,"revision":r.get::<_,i64>(2)?,
        "kind":r.get::<_,String>(3)?,"note":r.get::<_,String>(4)?,"source":r.get::<_,Option<String>>(5)?,"at":r.get::<_,i64>(6)?})))?;
    rows.collect()
}
fn storage(_: rusqlite::Error) -> Fault {
    offline()
}
fn apply(c: &mut Connection, v: &Value) -> Result<Value> {
    let op = field(v, "op", 32)?;
    let id = v["errand"].as_i64().unwrap_or(0);
    if op == "list" {
        let mut s = c
            .prepare("SELECT id,value FROM preferences ORDER BY id")
            .map_err(storage)?;
        let prefs = s
            .query_map([], |r| {
                Ok(json!({"id":r.get::<_,i64>(0)?,"value":r.get::<_,String>(1)?}))
            })
            .map_err(storage)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(storage)?;
        let muted: bool = c
            .query_row("SELECT muted FROM settings WHERE id=1", [], |r| r.get(0))
            .map_err(storage)?;
        return Ok(
            json!({"errands":records(c,id).map_err(storage)?,"preferences":prefs,"muted":muted}),
        );
    }
    if op == "history" || op == "notifications" {
        if op == "history" && id <= 0 {
            return Err(invalid());
        }
        let after = v["after"].as_i64().unwrap_or(0);
        if op == "history" {
            return Ok(json!({"events":history(c,id,after).map_err(storage)?}));
        }
        let mut query = c
            .prepare(
                "SELECT e.id, e.session, h.revision, unixepoch()-h.at
            FROM errands e JOIN history h ON h.errand=e.id
            WHERE e.state='reconciling' AND h.kind='submit'
              AND h.revision=(SELECT max(revision) FROM history WHERE errand=e.id AND kind='submit')
              AND h.at<=unixepoch()-120",
            )
            .map_err(storage)?;
        let unresolved = query
            .query_map([], |row| {
                Ok(json!({
                    "errand":row.get::<_,i64>(0)?, "session":row.get::<_,String>(1)?,
                    "revision":row.get::<_,i64>(2)?, "age":row.get::<_,i64>(3)?
                }))
            })
            .map_err(storage)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(storage)?;
        return Ok(json!({"events":history(c,0,after).map_err(storage)?, "unresolved":unresolved}));
    }
    let key = field(v, "key", 240)?;
    let tx = c.transaction().map_err(storage)?;
    if let Some(old) = tx
        .query_row("SELECT response FROM receipts WHERE key=?", [key], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .map_err(storage)?
    {
        return serde_json::from_str(&old).map_err(|_| offline());
    }
    let response = match op {
        "remember" => {
            tx.execute(
                "INSERT OR IGNORE INTO preferences(value) VALUES(?)",
                [field(v, "note", 400)?],
            )
            .map_err(storage)?;
            json!({"saved":true})
        }
        "forget" => {
            tx.execute(
                "DELETE FROM preferences WHERE id=?",
                [v["preference"].as_i64().ok_or_else(invalid)?],
            )
            .map_err(storage)?;
            json!({"removed":true})
        }
        "mute" => {
            tx.execute(
                "UPDATE settings SET muted=? WHERE id=1",
                [v["muted"].as_bool().ok_or_else(invalid)?],
            )
            .map_err(storage)?;
            json!({"saved":true})
        }
        _ => {
            let note = field(v, "note", 6000)?;
            let mut source = v["source"].as_str();
            let (id, rev, state) = if op == "open" {
                let kind = field(v, "kind", 32)?;
                if !matches!(kind, "dinner" | "appointment") {
                    return Err(invalid());
                }
                tx.execute("INSERT INTO errands(task,kind,request,state,revision,session) VALUES(?,?,?,'researching',1,?)",
                    params![v["task"].as_i64().ok_or_else(invalid)?,kind,note,field(v,"session",120)?]).map_err(storage)?;
                (tx.last_insert_rowid(), 1, "researching".to_string())
            } else {
                let (rev, prior, session, confirmation): (i64, String, String, Option<String>) = tx
                    .query_row(
                        "SELECT revision,state,session,confirmation FROM errands WHERE id=?",
                        [id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()
                    .map_err(storage)?
                    .ok_or_else(invalid)?;
                let booked = confirmation.is_some();
                if Some(rev) != v["revision"].as_i64() {
                    return Err(conflict());
                }
                let owner = v["owner"].as_bool() == Some(true);
                if !owner && v["session"].as_str() != Some(&session) {
                    return Err(denied());
                }
                if op == "submit" {
                    if prior != "cancel_requested" {
                        let approved: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM history a JOIN history d ON d.errand=a.errand AND d.revision=a.revision-1
                             WHERE a.errand=?1 AND a.revision=?2 AND a.kind='approve' AND d.kind='decision' AND d.note=?3)",
                            params![id,rev,note], |r| r.get(0)).map_err(storage)?;
                        if !approved { return Err(conflict()); }
                    }
                    let effect = if prior == "cancel_requested" {
                        "cancel"
                    } else if booked {
                        "reschedule"
                    } else {
                        "book"
                    };
                    tx.execute(
                        "INSERT OR REPLACE INTO submissions VALUES(?,?)",
                        params![id, effect],
                    )
                    .map_err(storage)?;
                }
                let state = match (op, prior.as_str()) {
                    ("verify_existing", "confirmed") if owner && booked => {
                        let quote = field(v, "quote", 1000)?;
                        source = Some(field(v, "source", 300)?);
                        if quote != note || !source.unwrap_or("").starts_with("gmail:") { return Err(invalid()); }
                        "confirmed"
                    }
                    ("observe", _) => prior.as_str(),
                    (
                        "decision",
                        "researching" | "amending" | "needs_decision" | "cancel_requested",
                    ) => "needs_decision",
                    ("submit", "researching" | "amending" | "cancel_requested") => "reconciling",
                    ("checkout_changed", "reconciling") if !booked && !owner => {
                        source = Some(field(v, "source", 300)?);
                        if !source.is_some_and(|value| {
                            value.strip_prefix("browser-review:")
                                .or_else(|| value.strip_prefix("browser-receipt:"))
                                .is_some_and(|id| !id.is_empty())
                        }) {
                            return Err(invalid());
                        }
                        let latest_is_booking: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM submissions s JOIN history h ON h.errand=s.errand
                             WHERE s.errand=? AND s.kind='book' AND h.revision=? AND h.kind='submit')",
                            params![id,rev], |row| row.get(0),
                        ).map_err(storage)?;
                        if !latest_is_booking { return Err(conflict()); }
                        tx.execute("DELETE FROM submissions WHERE errand=?", [id]).map_err(storage)?;
                        "amending"
                    }
                    ("confirm" | "cancelled" | "unavailable", "reconciling") => {
                        let quote = field(v, "quote", 1000)?;
                        if quote.len() < 6 || !field(v, "evidence", 18000)?.contains(quote) {
                            return Err(invalid());
                        }
                        let effect: String = tx
                            .query_row("SELECT kind FROM submissions WHERE errand=?", [id], |r| {
                                r.get(0)
                            })
                            .map_err(storage)?;
                        if op != "unavailable" && (op == "cancelled") != (effect == "cancel") {
                            return Err(conflict());
                        }
                        if op == "confirm" && confirmation.as_deref() == Some(quote) {
                            return Err(conflict());
                        }
                        source = Some(field(v, "source", 300)?);
                        if tx
                            .execute(
                                "INSERT OR IGNORE INTO proofs VALUES(?,?,?)",
                                params![source, quote, id],
                            )
                            .map_err(storage)?
                            != 1
                        {
                            return Err(conflict());
                        }

                        if op == "unavailable" {
                            "needs_decision"
                        } else if op == "confirm" {
                            "confirmed"
                        } else {
                            "cancelled"
                        }
                    }
                    (
                        "change",
                        "confirmed" | "researching" | "needs_decision" | "paused" | "amending",
                    ) if owner => "amending",
                    ("approve", "needs_decision") if owner => {
                        let pending = tx
                            .query_row(
                                "SELECT kind FROM history WHERE errand=? AND kind IN ('change','cancel') ORDER BY revision DESC LIMIT 1",
                                [id],
                                |r| r.get::<_, String>(0),
                            )
                            .optional()
                            .map_err(storage)?;
                        if booked && pending.as_deref() == Some("cancel") {
                            "cancel_requested"
                        } else {
                            "amending"
                        }
                    }
                    ("pause", "researching" | "amending" | "needs_decision") if owner => "paused",
                    ("resume", "paused") if owner => "researching",
                    (
                        "cancel",
                        "confirmed" | "researching" | "amending" | "needs_decision" | "paused",
                    ) if owner => {
                        if booked {
                            "cancel_requested"
                        } else {
                            "cancelled"
                        }
                    }
                    _ => return Err(conflict()),
                }
                .to_owned();
                tx.execute("UPDATE errands SET state=?,revision=revision+1, confirmation=CASE WHEN ? IN ('confirm','verify_existing') THEN ? WHEN ?='cancelled' THEN NULL ELSE confirmation END WHERE id=?",
                    params![state,op,v["quote"].as_str(),op,id]).map_err(storage)?;
                (id, rev + 1, state)
            };
            let notify = matches!(op, "decision" | "confirm" | "cancelled" | "unavailable" | "checkout_changed");
            tx.execute(
                "INSERT INTO history(errand,revision,kind,note,source,notify) VALUES(?,?,?,?,?,?)",
                params![id, rev, op, note, source, notify],
            )
            .map_err(storage)?;
            json!({"errand":id,"revision":rev,"state":state})
        }
    };
    tx.execute(
        "INSERT INTO receipts VALUES(?,?)",
        params![key, response.to_string()],
    )
    .map_err(storage)?;
    tx.commit().map_err(storage)?;
    Ok(response)
}
async fn handle(State(d): State<Desk>, h: HeaderMap, Json(v): Json<Value>) -> Result<Json<Value>> {
    bearer(&h, &d.1)?;
    let mut c = d.0.lock().map_err(|_| offline())?;
    apply(&mut c, &v).map(Json)
}
pub async fn serve() -> std::result::Result<(), Failure> {
    let token = env::var("PERSONAL_INSTANCE_TOKEN")?;
    if token.len() < 32 {
        return Err("Instance token must be at least 32 bytes".into());
    }
    let d = Arc::new((Mutex::new(open(&env::var("PERSONAL_ERRANDS_DB")?)?), token));
    let port = env::var("PERSONAL_INSTANCE_PORT")
        .unwrap_or_else(|_| "8892".into())
        .parse::<u16>()?;
    axum::serve(
        tokio::net::TcpListener::bind(("127.0.0.1", port)).await?,
        Router::new().route("/desk", post(handle)).with_state(d),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_change_requires_a_new_owner_decision_and_preserves_submission_history() {
        let mut db = open(":memory:").unwrap();
        let first = "Orto, four guests, $70 deposit";
        let current = "Orto, four guests, $95 deposit";
        apply(&mut db, &json!({"op":"open","key":"open","note":"Book Orto for four","kind":"dinner","task":1,"session":"owner"})).unwrap();
        apply(&mut db, &json!({"op":"decision","key":"proposal","note":first,"errand":1,"revision":1,"session":"owner"})).unwrap();
        apply(&mut db, &json!({"op":"approve","key":"yes","note":"Yes","errand":1,"revision":2,"owner":true})).unwrap();
        apply(&mut db, &json!({"op":"submit","key":"initial","note":first,"errand":1,"revision":3,"session":"owner"})).unwrap();
        let stop = json!({"op":"checkout_changed","key":"stop","note":"The checkout changed.","errand":1,"revision":4,"session":"owner","source":"browser-receipt:exact-request"});
        assert_eq!(apply(&mut db,&stop).unwrap()["state"],"amending");
        assert_eq!(apply(&mut db,&stop).unwrap()["revision"],5);
        assert_eq!(records(&db,1).unwrap()[0]["submission_kind"],Value::Null);
        assert!(apply(&mut db, &json!({"op":"submit","key":"retry","note":first,"errand":1,"revision":5,"session":"owner"})).is_err());
        assert_eq!(apply(&mut db,&json!({"op":"notifications"})).unwrap()["events"].as_array().unwrap().len(),2);
        apply(&mut db, &json!({"op":"decision","key":"updated","note":current,"errand":1,"revision":5,"session":"owner"})).unwrap();
        apply(&mut db, &json!({"op":"approve","key":"new-yes","note":"Yes","errand":1,"revision":6,"owner":true})).unwrap();
        assert_eq!(apply(&mut db, &json!({"op":"submit","key":"updated-booking","note":current,"errand":1,"revision":7,"session":"owner"})).unwrap()["state"],"reconciling");
        assert_eq!(history(&db,1,0).unwrap().iter().filter(|row| row["kind"]=="submit").count(),2);
    }

    #[test]
    fn pending_submission_survives_restart_and_can_only_be_reconciled() {
        let path = std::env::temp_dir().join(format!("personal-{}.db", uuid::Uuid::new_v4()));
        let file = path.to_str().unwrap();
        let mut db = open(file).unwrap();
        apply(&mut db, &json!({"op":"open","key":"owner-request","note":"Book the table","kind":"dinner","task":1,"session":"owner"})).unwrap();
        let proposal = "Table for four at Orto on November 20 at 7 PM Vancouver time. No fee.";
        let mut submit = json!({"op":"submit","key":"first","note":proposal,"errand":1,"revision":1,"session":"owner"});
        assert!(apply(&mut db, &submit).is_err());
        apply(&mut db, &json!({"op":"decision","key":"proposal","note":proposal,"errand":1,"revision":1,"session":"owner"})).unwrap();
        apply(&mut db, &json!({"op":"approve","key":"yes","note":"Yes","errand":1,"revision":2,"owner":true})).unwrap();
        submit["revision"] = json!(3);
        let mut changed = submit.clone();
        changed["note"] = json!("8 PM instead");
        assert!(apply(&mut db,&changed).is_err());
        let receipt = apply(&mut db, &submit).unwrap();
        db.execute(
            "UPDATE history SET at=unixepoch()-130 WHERE kind='submit'",
            [],
        )
        .unwrap();
        drop(db);
        let mut db = open(file).unwrap();
        assert_eq!(apply(&mut db, &submit).unwrap(), receipt);
        let pending = apply(&mut db, &json!({"op":"notifications"})).unwrap();
        assert_eq!(pending["unresolved"][0]["revision"], 4);
        for op in ["submit", "change"] {
            assert!(apply(&mut db, &json!({"op":op,"key":"retry","note":"another attempt","errand":1,"revision":4,"owner":true,"session":"owner"})).is_err());
        }
        let proof = json!({"op":"confirm","key":"vendor","note":"Reservation confirmed","errand":1,"revision":4,"session":"owner","source":"receipt","evidence":"Reservation confirmed","quote":"Reservation confirmed"});
        assert_eq!(apply(&mut db, &proof).unwrap()["state"], "confirmed");
        assert_eq!(
            apply(&mut db, &json!({"op":"notifications"})).unwrap()["unresolved"],
            json!([])
        );
        let update = json!({"op":"verify_existing","key":"revision-email","owner":true,"note":"Orto, 8 PM for four","quote":"Orto, 8 PM for four","errand":1,"revision":5,"source":"gmail:revision"});
        let verified = apply(&mut db, &update).unwrap();
        assert_eq!(verified["state"], "confirmed");
        assert_eq!(apply(&mut db, &update).unwrap(), verified);
        assert_eq!(records(&db, 1).unwrap()[0]["confirmation"], update["quote"]);
        let events = history(&db, 1, 0).unwrap();
        assert_eq!(events.iter().filter(|e| e["kind"] == "submit").count(), 1);
        assert_eq!(events.iter().filter(|e| e["kind"] == "verify_existing").count(), 1);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
