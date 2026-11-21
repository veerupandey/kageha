use super::{conversation_id, native_telegram, CHANNELS, KIND};
use crate::ui_store as store;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    let installed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='ui_channel_gateway_inboxes' AND type='table')",
        [],
        |row| row.get(0),
    )?;
    if installed {
        return Ok(());
    }
    db.execute_batch(
        "CREATE TABLE ui_channel_gateway_inboxes(
            channel TEXT PRIMARY KEY, namespace TEXT, offset INTEGER NOT NULL CHECK (offset>=0)
         );",
    )?;
    for (id, _) in CHANNELS {
        let config = store::get(db, KIND, id)?;
        if config.as_ref().is_some_and(|config| endpoint(config).is_some()) {
            let offset = store::get(db, "channel-offset", id)?
                .and_then(|row| row["offset"].as_i64())
                .filter(|offset| *offset >= 0)
                .unwrap_or(0);
            // Existing chats keep their session IDs and links through migration.
            db.execute(
                "INSERT INTO ui_channel_gateway_inboxes VALUES (?1,NULL,?2)",
                params![id, offset],
            )?;
        } else if id == "telegram" && config.as_ref().is_some_and(native_telegram) {
            // A native bot can still adopt a cursor from before bot-scoped inboxes.
            continue;
        }
        db.execute("DELETE FROM ui_documents WHERE kind='channel-offset' AND id=?", [id])?;
        db.execute("DELETE FROM ui_document_history WHERE kind='channel-offset' AND id=?", [id])?;
    }
    Ok(())
}

fn endpoint(config: &Value) -> Option<&str> {
    if native_telegram(config) {
        return None;
    }
    config["base_url"].as_str().map(|url| url.trim_end_matches('/')).filter(|url| !url.is_empty())
}

pub(super) fn update_settings(
    db: &Connection,
    id: &str,
    before: &Value,
    after: &Value,
    supplied_token: &str,
) -> rusqlite::Result<()> {
    let previous = endpoint(before);
    let next = endpoint(after);
    let credential_changed = !supplied_token.is_empty() && before["secret"] != supplied_token;
    if previous != next || (next.is_some() && credential_changed) {
        forget(db, id)?;
    } else if next.is_some() && before["enabled"] != after["enabled"] {
        db.execute("DELETE FROM ui_channel_state WHERE id=?", [id])?;
    }
    Ok(())
}

pub(super) fn forget(db: &Connection, id: &str) -> rusqlite::Result<()> {
    db.execute("DELETE FROM ui_channel_gateway_inboxes WHERE channel=?", [id])?;
    db.execute("DELETE FROM ui_channel_state WHERE id=?", [id])?;
    Ok(())
}

pub(super) struct GatewayInbox {
    namespace: Option<String>,
    pub offset: i64,
}

impl GatewayInbox {
    pub(super) fn open(db: &Connection, id: &str) -> rusqlite::Result<Self> {
        let existing = db.query_row(
            "SELECT namespace,offset FROM ui_channel_gateway_inboxes WHERE channel=?",
            [id],
            |row| Ok(Self { namespace: row.get(0)?, offset: row.get(1)? }),
        ).optional()?;
        if let Some(inbox) = existing {
            return Ok(inbox);
        }
        let namespace = uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO ui_channel_gateway_inboxes VALUES (?, ?, 0)", params![id, namespace])?;
        Ok(Self { namespace: Some(namespace), offset: 0 })
    }

    pub(super) fn chat(&self, id: &str, peer: &str) -> String {
        conversation_id(id, self.namespace.as_deref(), peer)
    }

    pub(super) fn advance(&self, db: &Connection, id: &str, update: u64) -> store::ApiResult<()> {
        let next = i64::try_from(update).ok().and_then(|number| number.checked_add(1))
            .ok_or((502, "Invalid gateway update ID".into()))?;
        let changed = db.execute(
            "UPDATE ui_channel_gateway_inboxes SET offset=MAX(offset,?2) WHERE channel=?1 AND namespace IS ?3",
            params![id, next, self.namespace],
        ).map_err(store::db_error)?;
        if changed != 1 {
            return Err((409, "Gateway connection changed during polling".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webui;
    use serde_json::json;

    #[test]
    fn migrates_the_gateway_cursor_and_keeps_existing_session_links() {
        let db = Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        let config = json!({"id":"telegram","protocol":"gateway","base_url":"https://gateway.test","enabled":true});
        store::put(&db, KIND, "telegram", config).unwrap();
        store::put(&db, "channel-offset", "telegram", json!({"offset":17})).unwrap();
        store::put(&db, "channel-offset", "telegram", json!({"offset":18})).unwrap();
        super::super::initialize(&db).unwrap();

        let inbox = GatewayInbox::open(&db, "telegram").unwrap();
        assert_eq!(inbox.offset, 18);
        assert_eq!(inbox.chat("telegram", "123"), format!("ch-{}", &webui::turn_id("telegram", "123")[..24]));
        assert!(store::get(&db, "channel-offset", "telegram").unwrap().is_none());
        let revisions: u32 = db.query_row(
            "SELECT count(*) FROM ui_document_history WHERE kind='channel-offset'",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(revisions, 0);
        inbox.advance(&db, "telegram", 20).unwrap();
        inbox.advance(&db, "telegram", 19).unwrap();
        super::super::initialize(&db).unwrap();
        assert_eq!(GatewayInbox::open(&db, "telegram").unwrap().offset, 21);
    }

    #[test]
    fn changing_credentials_fences_the_previous_gateway_at_the_same_endpoint() {
        let db = Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        super::super::initialize(&db).unwrap();
        let config = json!({"id":"phone","protocol":"gateway","base_url":"https://gateway.test","secret":"first"});
        let first = GatewayInbox::open(&db, "phone").unwrap();
        first.advance(&db, "phone", 20).unwrap();
        update_settings(&db, "phone", &config, &config, "first").unwrap();
        assert_eq!(GatewayInbox::open(&db, "phone").unwrap().offset, 21);

        update_settings(&db, "phone", &config, &config, "second").unwrap();
        let replacement = GatewayInbox::open(&db, "phone").unwrap();
        assert_eq!(replacement.offset, 0);
        assert_ne!(first.chat("phone", "123"), replacement.chat("phone", "123"));
        assert_eq!(first.advance(&db, "phone", 23).unwrap_err().0, 409);
    }

    #[test]
    fn disabling_a_gateway_clears_its_health_without_resetting_the_inbox() {
        let db = Connection::open_in_memory().unwrap();
        store::initialize(&db).unwrap();
        super::super::initialize(&db).unwrap();
        let enabled = json!({"id":"phone","protocol":"gateway","base_url":"https://gateway.test","enabled":true});
        let mut disabled = enabled.clone();
        disabled["enabled"] = json!(false);
        let inbox = GatewayInbox::open(&db, "phone").unwrap();
        inbox.advance(&db, "phone", 20).unwrap();
        db.execute(
            "INSERT INTO ui_channel_state(id,connected,error,observed) VALUES ('phone',1,'',1)", [],
        ).unwrap();

        update_settings(&db, "phone", &enabled, &disabled, "").unwrap();

        assert!(super::super::channel_observation(&db, "phone").unwrap().is_none());
        let saved = GatewayInbox::open(&db, "phone").unwrap();
        assert_eq!(saved.offset, 21);
        assert_eq!(saved.chat("phone", "123"), inbox.chat("phone", "123"));
    }
}
