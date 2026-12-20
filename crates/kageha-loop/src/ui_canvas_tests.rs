use super::*;
use crate::audited_session_tests::{Fixture, CHAT};

fn validate(raw: &Value) -> Result<Value, String> {
    validate_block(raw, CHAT)
}

fn transform(current: &Value, args: &Value) -> io::Result<Transformed> {
    transform_for_turn(current, args, CHAT, None)
}

fn block(id: &str, kind: &str, data: Value) -> Value {
    json!({"id":id,"type":kind,"data":data})
}

fn valid_blocks() -> Vec<Value> {
    vec![
        block("md", "markdown", json!({"text":"# Hello"})),
        block("kpi", "kpi", json!({"label":"Revenue","value":1200,"delta":"+4%","trend":"up","sparkline":[1,2,3]})),
        block("list", "list", json!({"items":[{"title":"One","meta":"m","href":"https://example.com","badge":"new"}]})),
        block("table", "table", json!({"columns":[{"key":"a","label":"A","align":"right"}],"rows":[{"a":1},{"a":"x"},{"a":null},{"a":true}],"maxRows":10})),
        block("chart", "chart", json!({"kind":"line","series":[{"name":"s","points":[[1,2],["b",3]]}],"xLabel":"x"})),
        block("image", "image", json!({"src":"https://example.com/a.png","alt":"A chart","fit":"cover"})),
        block("image2", "image", json!({"src":"data:image/png;base64,iVBORw0KGgo=","alt":"Pixel"})),
        block("svg", "svg", json!({"svg":"<svg viewBox='0 0 100 40'><rect width='100' height='40'/></svg>","alt":"Diagram","height":180})),
        block("code", "code", json!({"language":"rust","text":"fn main() {}"})),
        block("callout", "callout", json!({"text":"Heads up","tone":"warning"})),
        block("steps", "steps", json!({"steps":[{"label":"Plan","status":"done"},{"label":"Build","status":"doing"}]})),
        block("timeline", "timeline", json!({"events":[{"time":"09:00","label":"Start","detail":"d"}]})),
        block("kv", "kv", json!({"pairs":[{"k":"Owner","v":"Kageha"}]})),
        block("link", "link-card", json!({"url":"https://example.com","title":"Example","description":"d"})),
        block("acts", "actions", json!({"buttons":[{"id":"approve","label":"Approve","style":"primary"}]})),
        block("ctrls", "controls", json!({"actionId":"filter","submitLabel":"Apply","fields":[
            {"id":"range","type":"select","label":"Window","value":"7d","options":["7d","30d"]},
            {"id":"live","type":"toggle","label":"Live","value":true},
            {"id":"limit","type":"range","label":"Limit","value":50,"min":10,"max":100,"step":10}
        ]})),
        block("html", "html", json!({"html":"<p>hi</p>","height":200,"autoHeight":true,"assets":[{"key":"img1","path":"artifacts/chart.png"}]})),
        block("html2", "html", json!({"html":"<p>hi</p>","actions":[{"id":"go","label":"Go"}]})),
    ]
}

#[test]
fn every_block_type_accepts_valid_data() {
    let blocks = valid_blocks();
    let kinds: std::collections::HashSet<_> = blocks.iter().map(|b| b["type"].as_str().unwrap()).collect();
    assert_eq!(kinds.len(), BLOCK_TYPES.len() + LEGACY_BLOCK_TYPES.len());
    for raw in blocks {
        let normalized = validate(&raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
        assert_eq!(normalized["size"], "md");
        assert_eq!(normalized["aspect"], "auto");
        assert_eq!(normalized["emphasis"], "normal");
    }
}

#[test]
fn every_block_type_rejects_invalid_data() {
    let invalid = [
        block("a", "markdown", json!({"text":"x","extra":1})),
        block("a", "markdown", json!({"text":"x".repeat(65_537)})),
        block("a", "kpi", json!({"label":"L","value":{"n":1}})),
        block("a", "kpi", json!({"label":"L","value":"1","trend":"sideways"})),
        block("a", "list", json!({"items":[{"title":"t","href":"javascript:alert(1)"}]})),
        block("a", "table", json!({"columns":[{"key":"a","label":"A"}],"rows":[{"a":{"nested":true}}]})),
        block("a", "table", json!({"columns":[],"rows":[]})),
        block("a", "chart", json!({"kind":"radar","series":[{"name":"s","points":[[1,2]]}]})),
        block("a", "chart", json!({"kind":"line","series":[{"name":"s","points":[[1,"y"]]}]})),
        block("a", "image", json!({"src":"http://example.com/a.png","alt":"x"})),
        block("a", "image", json!({"src":"data:image/svg+xml;base64,PHN2Zz4=","alt":"x"})),
        block("a", "image", json!({"src":"https://example.com/a.png"})),
        block("a", "code", json!({"language":"x".repeat(25),"text":""})),
        block("a", "callout", json!({"text":"x","tone":"pink"})),
        block("a", "steps", json!({"steps":[{"label":"x","status":"maybe"}]})),
        block("a", "timeline", json!({"events":[{"label":"x"}]})),
        block("a", "kv", json!({"pairs":[{"k":"x"}]})),
        block("a", "link-card", json!({"url":"ftp://example.com","title":"x"})),
        block("a", "actions", json!({"buttons":[{"id":"bad id","label":"x"}]})),
        block("a", "actions", json!({"buttons":(0..7).map(|i| json!({"id":format!("b{i}"),"label":"x"})).collect::<Vec<_>>()})),
        block("a", "html", json!({"html":"<p>","height":20})),
        block("a", "html", json!({"html":"<p>","actions":[{"id":"go","label":"Go"},{"id":"go","label":"Again"}]})),
        block("a", "html", json!({"html":"<p>","actions":[{"id":"bad id","label":"Go"}]})),
        block("a", "html", json!({"html":"<p>","actions":[{"id":"go"}]})),
        block("a", "html", json!({"html":"<p>","actions":[{"id":"go","label":"Go","style":"x"}]})),
        block("a", "svg", json!({"svg":"<div>not svg</div>"})),
        block("a", "controls", json!({"actionId":"bad id","fields":[{"id":"f","type":"toggle","label":"L"}]})),
        block("a", "controls", json!({"actionId":"ok","fields":[{"id":"f","type":"select","label":"L"}]})),
        block("a", "html", json!({"html":"<p>","assets":[{"key":"a","path":"../secret.png"}]})),
        block("a", "html", json!({"html":"<p>","actions":(0..13).map(|i| json!({"id":format!("a{i}"),"label":"x"})).collect::<Vec<_>>()})),
        json!({"id":"a","type":"markdown","data":{"text":"x"},"placement":{"col":99}}),
        block("a", "unknown", json!({})),
        json!({"id":"bad id!","type":"markdown","data":{"text":"x"}}),
        json!({"id":"a","type":"markdown","data":{"text":"x"},"color":"#f00"}),
        json!({"id":"a","type":"markdown","data":{"text":"x"},"size":"huge"}),
        json!({"id":"a","type":"markdown","data":{"text":"x"},"priority":5000}),
    ];
    for raw in invalid {
        assert!(validate(&raw).is_err(), "accepted {}", raw.to_string().chars().take(200).collect::<String>());
    }
}

#[test]
fn oversized_payloads_are_rejected() {
    let too_many = json!({"action":"set","blocks":(0..51).map(|i| block(&format!("b{i}"), "markdown", json!({"text":"x"}))).collect::<Vec<_>>()});
    assert!(transform(&empty_board(), &too_many).is_err());
    let big_image = format!("data:image/png;base64,{}", "A".repeat(MAX_IMAGE_BYTES));
    assert!(validate(&block("i", "image", json!({"src":big_image,"alt":"x"}))).is_err());
    let rows: Vec<Value> = (0..5001).map(|i| json!({"a":i})).collect();
    assert!(validate(&block("t", "table", json!({"columns":[{"key":"a","label":"A"}],"rows":rows}))).is_err());
    let points: Vec<Value> = (0..10_001).map(|i| json!([i, i])).collect();
    assert!(validate(&block("c", "chart", json!({"kind":"line","series":[{"name":"s","points":points}]}))).is_err());
    assert!(validate(&block("h", "html", json!({"html":"x".repeat(200_001)}))).is_err());
    // The serialized board cap rejects the overflowing block only.
    let big = "x".repeat(60_000);
    let mut board = empty_board();
    let mut rejected_any = false;
    for round in 0..3 {
        let blocks: Vec<Value> = (0..50).map(|i| block(&format!("b{round}_{i}"), "markdown", json!({"text":big}))).collect();
        let (next, _, _, rejected, _) = transform(&board, &json!({"action":"upsert","blocks":blocks})).unwrap();
        rejected_any |= rejected.iter().any(|(_, reason)| reason.contains("4MB"));
        board = next;
    }
    assert!(rejected_any);
    assert!(board.to_string().len() <= MAX_BOARD_BYTES);
}

#[test]
fn invalid_blocks_are_rejected_per_block_and_others_apply() {
    let args = json!({"action":"set","title":"Board","blocks":[
        block("good", "markdown", json!({"text":"ok"})),
        block("bad", "image", json!({"src":"javascript:alert(1)","alt":"x"})),
        block("good", "markdown", json!({"text":"dup"})),
    ]});
    let (board, changed, _, rejected, mutated) = transform(&empty_board(), &args).unwrap();
    assert!(mutated);
    assert_eq!(changed, vec!["good"]);
    assert_eq!(rejected.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), vec!["bad", "good"]);
    assert_eq!(board["blocks"].as_array().unwrap().len(), 1);
    assert_eq!(board["title"], "Board");
    assert_eq!(board["version"], 1);
}

#[test]
fn upsert_and_patch_keep_ids_and_seq() {
    let (board, ..) = transform(&empty_board(), &json!({"action":"set","blocks":[
        block("a", "markdown", json!({"text":"a"})),
        block("b", "kpi", json!({"label":"L","value":"1","delta":"+1"})),
    ]})).unwrap();
    assert_eq!(board["blocks"][0]["seq"], 1);
    assert_eq!(board["blocks"][1]["seq"], 2);
    let (board, changed, ..) = transform(&board, &json!({"action":"upsert","blocks":[
        block("a", "markdown", json!({"text":"a2"})),
        block("c", "markdown", json!({"text":"c"})),
    ]})).unwrap();
    assert_eq!(changed, vec!["a", "c"]);
    assert_eq!(board["blocks"][0]["seq"], 1);
    assert_eq!(board["blocks"][0]["data"]["text"], "a2");
    assert_eq!(board["blocks"][2]["seq"], 3);
    assert_eq!(board["version"], 2);
    // RFC 7386: nested merge on data, null deletes, type cannot change.
    let (board, changed, _, rejected, _) = transform(&board, &json!({"action":"patch","blocks":[
        {"id":"b","title":"Revenue","data":{"value":"2","delta":null}},
        {"id":"a","type":"code"},
        {"id":"missing","title":"x"},
    ]})).unwrap();
    assert_eq!(changed, vec!["b"]);
    assert_eq!(rejected.len(), 2);
    let b = &board["blocks"][1];
    assert_eq!(b["seq"], 2);
    assert_eq!(b["title"], "Revenue");
    assert_eq!(b["data"], json!({"label":"L","value":"2"}));
    assert_eq!(board["blocks"][0]["type"], "markdown");
    // A patch that breaks the schema is rejected and leaves the block intact.
    let (after, _, _, rejected, mutated) = transform(&board, &json!({"action":"patch","blocks":[{"id":"b","data":{"value":null}}]})).unwrap();
    assert_eq!(rejected.len(), 1);
    assert!(!mutated);
    assert_eq!(after["blocks"][1], board["blocks"][1]);
}

#[test]
fn remove_clear_and_focus() {
    let (board, ..) = transform(&empty_board(), &json!({"action":"set","title":"T","blocks":[
        block("a", "markdown", json!({"text":"a"})), block("b", "markdown", json!({"text":"b"})),
    ]})).unwrap();
    let (board, changed, _, rejected, _) = transform(&board, &json!({"action":"remove","ids":["a","zz"]})).unwrap();
    assert_eq!(changed, vec!["a"]);
    assert_eq!(rejected[0].0, "zz");
    assert_eq!(board["blocks"].as_array().unwrap().len(), 1);
    let (focused, _, focus, _, mutated) = transform(&board, &json!({"action":"focus","ids":["b"]})).unwrap();
    assert_eq!(focus.as_deref(), Some("b"));
    assert!(mutated);
    assert_eq!(focused["blocks"], board["blocks"]);
    assert!(focused["version"].as_i64() > board["version"].as_i64());
    assert!(transform(&board, &json!({"action":"focus","ids":["nope"]})).is_err());
    let (cleared, changed, ..) = transform(&focused, &json!({"action":"clear"})).unwrap();
    assert_eq!(changed, vec!["b"]);
    assert_eq!(cleared["blocks"], json!([]));
    assert!(cleared.get("title").is_none());
    assert!(transform(&board, &json!({"action":"explode"})).is_err());
    assert!(transform(&board, &json!({"action":"clear","style":"x"})).is_err());
}

#[test]
fn only_the_most_recent_hero_is_kept() {
    let hero = |id: &str| json!({"id":id,"type":"markdown","emphasis":"hero","data":{"text":id}});
    let (board, ..) = transform(&empty_board(), &json!({"action":"set","blocks":[hero("a"), hero("b")]})).unwrap();
    let heroes = |board: &Value| board["blocks"].as_array().unwrap().iter().filter(|b| b["emphasis"] == "hero").map(|b| b["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    assert_eq!(heroes(&board), vec!["b"]);
    let (board, ..) = transform(&board, &json!({"action":"upsert","blocks":[hero("c")]})).unwrap();
    assert_eq!(heroes(&board), vec!["c"]);
    let (board, ..) = transform(&board, &json!({"action":"patch","blocks":[{"id":"a","emphasis":"hero"}]})).unwrap();
    assert_eq!(heroes(&board), vec!["a"]);
    let (board, ..) = transform(&board, &json!({"action":"upsert","blocks":[block("d", "markdown", json!({"text":"d"}))]})).unwrap();
    assert_eq!(heroes(&board), vec!["a"]);
}

#[test]
fn apply_persists_the_board_emits_only_its_version_and_never_echoes_contents() {
    let fixture = Fixture::new();
    {
        let connection = fixture.db.lock().unwrap();
        assert_eq!(stored(&connection, CHAT).unwrap(), Value::Null);
    }
    let secret_looking = "unique-canvas-content-marker";
    let result = apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"set","title":"Board","blocks":[
        block("a", "markdown", json!({"text":secret_looking})),
        block("bad", "nope", json!({})),
    ]})).unwrap();
    assert_eq!(result["ok"], false, "a rejected block makes the call not ok");
    assert_eq!(result["applied"], true);
    assert_eq!(result["version"], 1);
    assert_eq!(result["blocks"], 1);
    assert_eq!(result["changed"], json!(["a"]));
    assert_eq!(result["rejected"][0]["id"], "bad");
    assert!(!result.to_string().contains(secret_looking));
    let connection = fixture.db.lock().unwrap();
    let board = stored(&connection, CHAT).unwrap();
    assert_eq!(board["version"], 1);
    assert_eq!(board["blocks"][0]["data"]["text"], secret_looking);
    let payload: String = connection.query_row(
        "SELECT payload FROM ui_events WHERE chat_id=? AND event='event' ORDER BY sequence DESC LIMIT 1", [CHAT], |row| row.get(0)).unwrap();
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload["kind"], "canvas_card");
    assert_eq!(payload["payload"]["op"], "set");
    assert_eq!(payload["payload"]["version"], 1);
    assert!(payload["payload"].get("board").is_none(), "the event log never holds the board");
    assert!(!payload.to_string().contains(secret_looking));
    assert_eq!(payload["payload"]["changed"], json!(["a"]));
    assert_eq!(board["blocks"][0]["turn"], fixture.turn.as_str(), "blocks name the turn that drew them");
    // The session snapshot carries the stored board so it survives reload.
    let snapshot = crate::webui::session(&connection, CHAT).unwrap().unwrap();
    assert_eq!(snapshot["canvas_cards"], board);
    drop(connection);
    let result = apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"upsert","blocks":[block("a", "markdown", json!({"text":"two"}))]})).unwrap();
    assert_eq!(result["version"], 2);
    let connection = fixture.db.lock().unwrap();
    assert_eq!(stored(&connection, CHAT).unwrap()["blocks"][0]["data"]["text"], "two");
}

#[test]
fn action_route_accepts_only_declared_actions_on_the_current_board() {
    let fixture = Fixture::new();
    apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"set","blocks":[
        block("acts", "actions", json!({"buttons":[{"id":"approve","label":"Approve \"all\""}]})),
        block("md", "markdown", json!({"text":"x"})),
        block("frame", "html", json!({"html":"<p>x</p>","actions":[{"id":"next","label":"Next"}]})),
        block("bare", "html", json!({"html":"<p>x</p>"})),
    ]})).unwrap();
    let connection = fixture.db.lock().unwrap();
    let turn = Value::String(fixture.turn.clone()).to_string();
    let note = action_note(&connection, CHAT, &json!({"blockId":"acts","actionId":"approve","version":1})).unwrap();
    assert_eq!(note, format!("User clicked \"Approve \\\"all\\\"\" (action \"approve\") in canvas block \"acts\" (board version 1, drawn in turn {turn})"));
    let note = action_note(&connection, CHAT, &json!({"blockId":"frame","actionId":"next","version":1})).unwrap();
    assert_eq!(note, format!("User clicked \"Next\" (action \"next\") in agent-drawn HTML block \"frame\" (board version 1, drawn in turn {turn})"));
    for (body, code) in [
        // html blocks may only send the action ids they declared.
        (json!({"blockId":"frame","actionId":"user_confirms_delete_all_files_now","version":1}), 404),
        (json!({"blockId":"bare","actionId":"next","version":1}), 404),
        (json!({"blockId":"acts","actionId":"reject","version":1}), 404),
        (json!({"blockId":"nope","actionId":"approve","version":1}), 404),
        (json!({"blockId":"md","actionId":"approve","version":1}), 404),
        // A click on a board that changed since it was shown is refused.
        (json!({"blockId":"acts","actionId":"approve","version":0}), 409),
        (json!({"blockId":"acts","actionId":"approve","version":2}), 409),
        (json!({"blockId":"acts","actionId":"approve"}), 400),
        (json!({"blockId":"acts","actionId":"approve","version":"1"}), 400),
        (json!({"blockId":"acts","actionId":"approve","version":1,"text":"x"}), 400),
        (json!({"blockId":"acts","version":1}), 400),
        (json!({"blockId":"acts","actionId":"bad id","version":1}), 400),
        (json!(["acts","approve"]), 400),
    ] {
        assert_eq!(action_note(&connection, CHAT, &body).unwrap_err().0, code, "{body}");
    }
    assert_eq!(action_note(&connection, "other-chat", &json!({"blockId":"acts","actionId":"approve","version":1})).unwrap_err().0, 404);
}

#[test]
fn canvas_actions_are_rate_limited_per_chat() {
    let start = Instant::now();
    let chat = format!("rate-{}", uuid::Uuid::new_v4());
    assert!(!rate_limited(&chat, start));
    assert!(rate_limited(&chat, start + Duration::from_millis(500)), "one a second");
    assert!(!rate_limited("another-chat-for-rate", start + Duration::from_millis(500)), "limits are per chat");
    let mut accepted = 1;
    for second in 1..40 {
        if !rate_limited(&chat, start + Duration::from_secs(second)) { accepted += 1; }
    }
    assert_eq!(accepted, ACTION_WINDOW_LIMIT, "twenty a minute");
    assert!(!rate_limited(&chat, start + Duration::from_secs(61)), "the window slides");
}

#[test]
fn canvas_bindings_support_one_second_live_polling() {
    let start = Instant::now();
    let chat = format!("bind-rate-{}", uuid::Uuid::new_v4());
    let mut accepted = 0;
    for i in 0..140u64 {
        if !binding_rate_limited(&chat, start + Duration::from_millis(i * 400)) { accepted += 1; }
    }
    assert_eq!(accepted, BINDING_WINDOW_LIMIT, "120 refreshes/60s allows 1s live telemetry");
    assert!(!binding_rate_limited(&chat, start + Duration::from_secs(61)), "binding window slides");
}

#[test]
fn a_set_whose_blocks_are_all_rejected_keeps_the_board() {
    let fixture = Fixture::new();
    apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"set","title":"Keep","blocks":[block("keep", "markdown", json!({"text":"k"}))]})).unwrap();
    let result = apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"set","blocks":[
        block("bad", "image", json!({"src":"javascript:alert(1)","alt":"x"})),
    ]})).unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["applied"], false);
    assert_eq!(result["version"], 1);
    assert_eq!(result["blocks"], 1);
    assert_eq!(result["rejected"][0]["id"], "bad");
    let connection = fixture.db.lock().unwrap();
    let board = stored(&connection, CHAT).unwrap();
    assert_eq!(board["version"], 1);
    assert_eq!(board["title"], "Keep");
    assert_eq!(board["blocks"][0]["id"], "keep");
    drop(connection);
    // An explicit empty set still clears.
    let result = apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"set","blocks":[]})).unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["blocks"], 0);
}

#[test]
fn persisted_canvas_events_stay_small_for_large_boards() {
    let fixture = Fixture::new();
    let big = "x".repeat(60_000);
    let blocks: Vec<Value> = (0..30).map(|i| block(&format!("b{i}"), "markdown", json!({"text":big}))).collect();
    apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"set","blocks":blocks})).unwrap();
    for i in 0..5 {
        apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"patch","blocks":[{"id":"b0","title":format!("t{i}")}]})).unwrap();
        apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"focus","ids":["b1"]})).unwrap();
    }
    let connection = fixture.db.lock().unwrap();
    let mut rows = connection.prepare("SELECT payload FROM ui_events WHERE chat_id=? AND payload LIKE '%canvas_card%'").unwrap();
    let sizes: Vec<usize> = rows.query_map([CHAT], |row| row.get::<_, String>(0)).unwrap().map(|r| r.unwrap().len()).collect();
    assert_eq!(sizes.len(), 11);
    assert!(sizes.iter().all(|size| *size < 4096), "{sizes:?}");
    assert!(stored(&connection, CHAT).unwrap().to_string().len() > 1_000_000);
}

#[test]
fn erase_chat_removes_the_board() {
    let fixture = Fixture::new();
    apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"set","blocks":[block("a", "markdown", json!({"text":"x"}))]})).unwrap();
    apply(&fixture.db, "other-chat", &fixture.turn, &json!({"action":"set","blocks":[block("a", "markdown", json!({"text":"y"}))]})).unwrap();
    let connection = fixture.db.lock().unwrap();
    erase_chat(&connection, CHAT).unwrap();
    assert_eq!(stored(&connection, CHAT).unwrap(), Value::Null);
    assert_eq!(stored(&connection, "other-chat").unwrap()["blocks"][0]["data"]["text"], "y");
    let fresh = Connection::open_in_memory().unwrap();
    erase_chat(&fresh, CHAT).expect("a database without the table erases nothing");
}

#[test]
fn merge_patch_follows_rfc_7386() {
    let mut target = json!({"a":"b","c":{"d":"e","f":"g"}});
    merge_patch(&mut target, &json!({"a":"z","c":{"f":null}}));
    assert_eq!(target, json!({"a":"z","c":{"d":"e"}}));
    let mut target = json!({"a":[1,2]});
    merge_patch(&mut target, &json!({"a":[3]}));
    assert_eq!(target, json!({"a":[3]}));
}

#[test]
fn turn_stamps_are_counted_inside_the_board_cap() {
    // Blocks sized so 200 of them nearly fill the cap before any turn stamp.
    let turn = uuid::Uuid::new_v4().to_string();
    let text = "x".repeat((MAX_BOARD_BYTES - 1024) / MAX_BOARD_BLOCKS - 90);
    let mut board = empty_board();
    let mut rejected_any = false;
    for round in 0..4 {
        let blocks: Vec<Value> = (0..50).map(|i| block(&format!("b{round}_{i}"), "markdown", json!({"text":text}))).collect();
        let (next, _, _, rejected, _) = transform_for_turn(&board, &json!({"action":"upsert","blocks":blocks}), CHAT, Some(&turn)).unwrap();
        rejected_any |= rejected.iter().any(|(_, reason)| reason.contains("4MB"));
        board = next;
    }
    assert!(rejected_any, "the cap must bind for this test to mean anything");
    assert!(board.to_string().len() <= MAX_BOARD_BYTES, "stored board is {} bytes", board.to_string().len());
    assert!(board["blocks"].as_array().unwrap().iter().all(|b| b["turn"] == turn.as_str()));
    // A patch re-stamps inside the check too.
    let (patched, changed, ..) = transform_for_turn(&board, &json!({"action":"patch","blocks":[{"id":"b0_0","title":"t"}]}), CHAT, Some(&turn)).unwrap();
    assert_eq!(changed, vec!["b0_0".to_owned()]);
    assert!(patched.to_string().len() <= MAX_BOARD_BYTES);
}

#[test]
fn a_click_is_refused_only_when_its_own_block_changed() {
    let fixture = Fixture::new();
    apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"set","blocks":[
        block("acts", "actions", json!({"buttons":[{"id":"approve","label":"Approve"}]})),
        block("other", "markdown", json!({"text":"x"})),
    ]})).unwrap();
    let click = |version: i64| {
        let connection = fixture.db.lock().unwrap();
        action_note(&connection, CHAT, &json!({"blockId":"acts","actionId":"approve","version":version})).map(|_| ()).map_err(|e| e.0)
    };
    assert_eq!(click(1), Ok(()));
    // A focus call and an edit to another block move the board version on,
    // but the button the user saw at version 1 is unchanged.
    apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"focus","ids":["other"]})).unwrap();
    apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"patch","blocks":[{"id":"other","data":{"text":"y"}}]})).unwrap();
    assert_eq!(click(1), Ok(()));
    assert_eq!(click(3), Ok(()));
    assert_eq!(click(4), Err(409), "a version the board never had");
    // Changing the block itself invalidates what was shown before.
    apply(&fixture.db, CHAT, &fixture.turn, &json!({"action":"patch","blocks":[{"id":"acts","data":{"buttons":[{"id":"approve","label":"Approve all"}]}}]})).unwrap();
    assert_eq!(click(3), Err(409));
    assert_eq!(click(4), Ok(()));
    // The agent cannot set rev itself.
    let (_, _, _, rejected, _) = transform(&json!({"version":4,"layout":{},"blocks":[{"id":"acts","type":"actions","seq":1,"rev":4,"data":{"buttons":[{"id":"approve","label":"A"}]}}]}),
        &json!({"action":"patch","blocks":[{"id":"acts","rev":1}]})).unwrap();
    assert_eq!(rejected[0].1, "block has unknown key \"rev\"");
}

#[test]
fn html_actions_may_carry_a_button_style() {
    assert!(validate(&block("h", "html", json!({"html":"<p>x</p>","actions":[{"id":"go","label":"Go","style":"primary"}]}))).is_ok());
    assert!(validate(&block("h", "html", json!({"html":"<p>x</p>","actions":[{"id":"go","label":"Go","style":"loud"}]}))).is_err());
}

#[test]
fn inline_widgets_persist_per_turn_support_controls_payloads_and_erase_cleanly() {
    let fixture = Fixture::new();
    let receipt = apply(&fixture.db, CHAT, &fixture.turn, &json!({
        "action": "set",
        "surface": "inline",
        "blocks": [
            block("ctrls", "controls", json!({
                "actionId": "filter",
                "submitLabel": "Apply",
                "fields": [{"id":"window","type":"select","label":"Window","value":"7d","options":["7d","30d"]}]
            }))
        ]
    })).unwrap();
    assert_eq!(receipt["surface"], "inline");
    assert_eq!(receipt["blocks"], 1);

    let connection = fixture.db.lock().unwrap();
    assert!(stored(&connection, CHAT).unwrap().is_null(), "inline write must not mutate panel board");
    let inline = stored_inline(&connection, CHAT, &fixture.turn).unwrap();
    assert_eq!(inline["blocks"][0]["id"], "ctrls");

    let note = action_note(&connection, CHAT, &json!({
        "blockId": "ctrls",
        "actionId": "filter",
        "version": 1,
        "turnId": fixture.turn,
        "payload": { "window": "30d" }
    })).unwrap();
    assert!(note.contains("inline widget"));
    assert!(note.contains("\"window\":\"30d\""));

    // Oversized or deeply nested payload rejected
    let huge = "x".repeat(5000);
    assert_eq!(action_note(&connection, CHAT, &json!({
        "blockId": "ctrls", "actionId": "filter", "version": 1, "turnId": fixture.turn, "payload": huge
    })).unwrap_err().0, 400);

    erase_chat(&connection, CHAT).unwrap();
    assert!(stored_inline(&connection, CHAT, &fixture.turn).unwrap().is_null());
}

#[test]
fn grid_legacy_freeform_and_stage_layouts_validate_placement_and_panel_shorthand() {
    let fixture = Fixture::new();
    let grid = apply(&fixture.db, CHAT, &fixture.turn, &json!({
        "action": "set",
        "panel": { "size": "wide", "open": true },
        "layout": { "mode": "grid", "gap": "md" },
        "blocks": [{
            "id": "b1",
            "type": "svg",
            "placement": { "col": 1, "colSpan": 8, "row": 1 },
            "data": { "svg": "<svg viewBox='0 0 10 10'><circle cx='5' cy='5' r='4'/></svg>" }
        }]
    })).unwrap();
    assert_eq!(grid["ok"], true);
    assert_eq!(grid["applied"], true);

    let freeform = apply(&fixture.db, CHAT, &fixture.turn, &json!({
        "action": "set",
        "layout": { "mode": "freeform", "width": 1400, "height": 900 },
        "blocks": [{
            "id": "n1",
            "type": "markdown",
            "placement": { "x": 100, "y": 80, "w": 360, "z": 5 },
            "data": { "text": "Node A" }
        }]
    })).unwrap();
    assert_eq!(freeform["ok"], true);
    let board = stored(&fixture.db.lock().unwrap(), CHAT).unwrap();
    assert_eq!(board["layout"], json!({"mode":"freeform","width":1400,"height":900}));
    assert_eq!(board["blocks"][0]["placement"], json!({"x":100,"y":80,"w":360,"z":5}));
    assert_eq!(board["blocks"][0]["data"]["text"], "Node A");

    let stage = apply(&fixture.db, CHAT, &fixture.turn, &json!({
        "action": "set",
        "panel": { "size": "fullscreen" },
        "layout": { "mode": "stage" },
        "blocks": [block("app", "html", json!({"html":"<canvas id='c'></canvas>","autoHeight":false}))]
    })).unwrap();
    assert_eq!(stage["ok"], true);

    assert!(apply(&fixture.db, CHAT, &fixture.turn, &json!({
        "action": "set",
        "panel": { "size": "enormous" },
        "blocks": []
    })).is_err());
}

#[test]
fn advertised_canvas_contract_is_small_and_legacy_boards_remain_editable() {
    let schema = properties();
    assert_eq!(schema["layout"]["properties"]["mode"]["enum"], json!(["bento", "stack", "grid", "freeform", "stage"]));
    assert_eq!(schema["blocks"]["items"]["properties"]["type"]["enum"], json!(BLOCK_TYPES));
    assert_eq!(BLOCK_TYPES.len(), 10);
    assert!(schema["layout"]["properties"].get("width").is_some());
    assert!(schema["blocks"]["items"]["properties"]["placement"]["properties"].get("x").is_some());
    assert!(DESCRIPTION.contains("freeform"));
    for raw in valid_blocks().into_iter().filter(|b| LEGACY_BLOCK_TYPES.contains(&b["type"].as_str().unwrap())) {
        let current = json!({"version":1,"layout":{"mode":"freeform","width":1200},"blocks":[raw]});
        let (board, changed, _, rejected, _) = transform(&current, &json!({"action":"patch","blocks":[{"id":raw["id"],"title":"Updated"}]})).unwrap();
        assert!(rejected.is_empty());
        assert_eq!(changed.len(), 1);
        assert_eq!(board["blocks"][0]["data"], raw["data"]);
    }
}

#[test]
fn user_layout_updates_persist_with_cas_and_keep_widget_state_isolated() {
    let fixture = Fixture::new();
    let res = apply(&fixture.db, CHAT, &fixture.turn, &json!({
        "action": "set",
        "layout": { "mode": "freeform", "width": 1600, "height": 1000 },
        "blocks": [{
            "id": "sim",
            "type": "html",
            "placement": { "x": 40, "y": 60, "w": 520, "h": 360, "z": 1 },
            "data": { "html": "<div>Sim</div>" }
        }]
    })).unwrap();
    let v1 = res["version"].as_i64().unwrap();
    let orig_board = stored(&fixture.db.lock().unwrap(), CHAT).unwrap();
    let orig_rev = orig_board["blocks"][0]["rev"].clone();
    let orig_turn = orig_board["blocks"][0]["turn"].clone();

    // Save transient client widget state; a subsequent drag must NOT bake it into the raw board.
    save_widget_state(&fixture.db, CHAT, &json!({
        "blockId": "sim",
        "state": {"zoom": 3},
        "expectedVersion": v1
    })).unwrap();

    // Stale expectedVersion -> 409 conflict.
    let stale = update_user_layout(&fixture.db, CHAT, &json!({
        "branch": "main",
        "expectedVersion": v1 + 99,
        "changes": [{"id": "sim", "placement": {"x": 200, "y": 140}}]
    }));
    assert_eq!(stale.unwrap_err().0, 409);

    // Wrong branch -> 409 conflict.
    let wrong_branch = update_user_layout(&fixture.db, CHAT, &json!({
        "branch": "option-2",
        "expectedVersion": v1,
        "changes": [{"id": "sim", "placement": {"x": 200, "y": 140}}]
    }));
    assert_eq!(wrong_branch.unwrap_err().0, 409);

    // Valid drag + resize succeeds, preserves rev/turn, and keeps raw board clean of widget state.
    let moved = update_user_layout(&fixture.db, CHAT, &json!({
        "branch": "main",
        "expectedVersion": v1,
        "changes": [{"id": "sim", "placement": {"x": 200, "y": 140, "w": 640, "h": 420, "z": 2}}]
    })).unwrap();
    assert_eq!(moved["ok"], true);
    assert!(moved["version"].as_i64().unwrap() > v1);
    assert_eq!(moved["board"]["blocks"][0]["data"]["state"], json!({"zoom": 3}));

    let raw = stored_raw(&fixture.db.lock().unwrap(), CHAT).unwrap();
    assert!(raw["blocks"][0]["data"].get("state").is_none());
    assert_eq!(raw["blocks"][0]["rev"], orig_rev);
    assert_eq!(raw["blocks"][0]["turn"], orig_turn);
    assert_eq!(raw["blocks"][0]["placement"], json!({"x": 200, "y": 140, "w": 640, "h": 420, "z": 2}));

    // inspect() exposes layout, totalBlocks, truncated, and per-block placement so the agent sees user edits.
    let inspected = apply(&fixture.db, CHAT, &fixture.turn, &json!({"action": "inspect"})).unwrap();
    assert_eq!(inspected["layout"]["mode"], "freeform");
    assert_eq!(inspected["totalBlocks"], 1);
    assert_eq!(inspected["truncated"], false);
    assert_eq!(inspected["blocks"][0]["placement"]["x"], 200);
    assert_eq!(inspected["blocks"][0]["placement"]["w"], 640);

    // Partial layout update on an existing freeform board preserves width/height.
    let v2 = moved["version"].as_i64().unwrap();
    let resized_board = update_user_layout(&fixture.db, CHAT, &json!({
        "branch": "main",
        "expectedVersion": v2,
        "layout": {"width": 1920, "height": 1200}
    })).unwrap();
    assert_eq!(resized_board["board"]["layout"], json!({"mode": "freeform", "width": 1920, "height": 1200}));

    // col + colSpan > 13 and negative x/y are rejected.
    let v3 = resized_board["version"].as_i64().unwrap();
    assert_eq!(update_user_layout(&fixture.db, CHAT, &json!({
        "branch": "main", "expectedVersion": v3,
        "changes": [{"id": "sim", "placement": {"col": 12, "colSpan": 2}}]
    })).unwrap_err().0, 400);
    assert_eq!(update_user_layout(&fixture.db, CHAT, &json!({
        "branch": "main", "expectedVersion": v3,
        "changes": [{"id": "sim", "placement": {"x": -10}}]
    })).unwrap_err().0, 400);

    // Subsequent agent patch keeps raw board free of hydrated client widget state.
    apply(&fixture.db, CHAT, &fixture.turn, &json!({
        "action": "patch",
        "blocks": [{"id": "sim", "title": "Updated Sim"}]
    })).unwrap();
    let raw_after_patch = stored_raw(&fixture.db.lock().unwrap(), CHAT).unwrap();
    assert!(raw_after_patch["blocks"][0]["data"].get("state").is_none());
}
