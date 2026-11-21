//! Lightweight in-memory global SSE event bus for the Web UI.
//! Replaces periodic frontend polling with instant invalidation signals.
use crate::{server, ui_session_events::write_sse_feed};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    io::{self, Read},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Condvar, Mutex, OnceLock,
    },
    time::Duration,
};
use crate::http::Request;

const MAX_GLOBAL_STREAMS: usize = 16;
const RING_CAPACITY: usize = 256;

static GLOBAL_STREAMS: AtomicUsize = AtomicUsize::new(0);
static BUS: OnceLock<(Mutex<EventBus>, Condvar)> = OnceLock::new();

#[derive(Clone, Debug)]
struct Envelope {
    seq: u64,
    kind: String,
    session_id: Option<String>,
    data: Value,
}

#[derive(Default)]
struct EventBus {
    seq: u64,
    ring: VecDeque<Envelope>,
}

fn bus() -> &'static (Mutex<EventBus>, Condvar) {
    BUS.get_or_init(|| (Mutex::new(EventBus::default()), Condvar::new()))
}

pub(crate) fn current_seq() -> u64 {
    bus().0.lock().map(|b| b.seq).unwrap_or(0)
}

pub(crate) fn publish(kind: &str, session_id: Option<&str>, data: Value) {
    if let Ok(mut guard) = bus().0.lock() {
        guard.seq = guard.seq.wrapping_add(1).max(1);
        let seq = guard.seq;
        if guard.ring.len() >= RING_CAPACITY {
            guard.ring.pop_front();
        }
        guard.ring.push_back(Envelope {
            seq,
            kind: kind.to_owned(),
            session_id: session_id.map(str::to_owned),
            data,
        });
        bus().1.notify_all();
    }
}

fn format_envelope(env: &Envelope) -> String {
    let mut payload = json!({
        "seq": env.seq,
        "kind": env.kind,
    });
    if let Some(ref sid) = env.session_id {
        payload["session_id"] = json!(sid);
    }
    if !env.data.is_null() {
        payload["data"] = env.data.clone();
    }
    format!("id: {}\nevent: {}\ndata: {}\n\n", env.seq, env.kind, payload)
}

fn collect_after(bus: &EventBus, cursor: u64) -> Vec<Envelope> {
    bus.ring
        .iter()
        .filter(|env| env.seq > cursor)
        .cloned()
        .collect()
}

fn needs_resync(bus: &EventBus, cursor: u64) -> bool {
    cursor > bus.seq || bus.ring.front().is_some_and(|first| cursor < first.seq.saturating_sub(1))
}

fn ready(seq: u64, resync: bool) -> String {
    format!("id: {seq}\nevent: ready\ndata: {}\n\n", json!({"seq":seq,"kind":"ready","resync":resync}))
}

fn replay(bus: &EventBus, cursor: u64) -> String {
    collect_after(bus, cursor).iter().map(format_envelope).collect()
}

fn initial_chunk(bus: &EventBus, after: u64) -> String {
    let resync = needs_resync(bus, after);
    let mut chunk = if resync { String::new() } else { replay(bus, after) };
    chunk.push_str(&ready(bus.seq, resync));
    chunk
}

struct GlobalEventReader {
    cursor: u64,
    bytes: io::Cursor<Vec<u8>>,
}

impl Drop for GlobalEventReader {
    fn drop(&mut self) {
        GLOBAL_STREAMS.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Read for GlobalEventReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        while self.bytes.position() as usize == self.bytes.get_ref().len() && !output.is_empty() {
            let (lock, cvar) = bus();
            let guard = lock
                .lock()
                .map_err(|_| io::Error::other("Global event bus unavailable"))?;
            let (guard, _) = cvar
                .wait_timeout_while(guard, Duration::from_secs(25), |b| b.seq == self.cursor)
                .map_err(|_| io::Error::other("Global event bus unavailable"))?;
            let chunk = if needs_resync(&guard, self.cursor) {
                ready(guard.seq, true)
            } else if guard.seq != self.cursor {
                replay(&guard, self.cursor)
            } else {
                ": heartbeat\n\n".to_owned()
            };
            self.cursor = guard.seq;
            self.bytes = io::Cursor::new(chunk.into_bytes());
        }
        self.bytes.read(output)
    }
}

pub(crate) fn stream(request: Request, after: u64) -> io::Result<()> {
    if GLOBAL_STREAMS
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < MAX_GLOBAL_STREAMS).then_some(n + 1)
        })
        .is_err()
    {
        server::response(
            request,
            503,
            json!({"error":"Global event stream capacity reached; reconnect with backoff"}),
        );
        return Ok(());
    }
    let mut reader = GlobalEventReader {
        cursor: 0,
        bytes: io::Cursor::new(Vec::new()),
    };
    {
        let guard = bus()
            .0
            .lock()
            .map_err(|_| io::Error::other("Global event bus unavailable"))?;
        reader.cursor = guard.seq;
        reader.bytes = io::Cursor::new(initial_chunk(&guard, after).into_bytes());
    }
    let mut writer = request.into_stream_writer(
        200,
        &[
            ("Content-Type", "text/event-stream"),
            ("Cache-Control", "no-cache, no-store"),
            ("X-Accel-Buffering", "no"),
        ],
    );
    match write_sse_feed(&mut reader, &mut writer) {
        Err(error) if server::client_disconnected(&error) => Ok(()),
        result => result,
    }
}

#[cfg(test)]
pub(crate) fn reader_at_head() -> impl Read {
    GLOBAL_STREAMS.fetch_add(1, Ordering::AcqRel);
    GlobalEventReader {
        cursor: current_seq(),
        bytes: io::Cursor::new(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_increments_seq_and_formats_sse_envelope() {
        let before = current_seq();
        publish("sessions_changed", Some("abc123"), json!({"action":"created"}));
        let after = current_seq();
        assert!(after > before);
        let guard = bus().0.lock().unwrap();
        let events = collect_after(&guard, before);
        assert!(events.iter().any(|e| {
            e.kind == "sessions_changed"
                && e.session_id.as_deref() == Some("abc123")
                && e.data["action"] == "created"
        }));
        let formatted = format_envelope(events.iter().find(|e| e.session_id.as_deref() == Some("abc123")).unwrap());
        assert!(formatted.contains("event: sessions_changed\n"));
        assert!(formatted.contains("\"session_id\":\"abc123\""));
    }

    #[test]
    fn reconnect_replays_before_ready_and_signals_a_reset_for_invalid_cursors() {
        let local = EventBus {
            seq: 5,
            ring: (3..=5).map(|seq| Envelope {
                seq,
                kind: "session_updated".into(),
                session_id: None,
                data: Value::Null,
            }).collect(),
        };
        let chunk = initial_chunk(&local, 2);
        let frames: Vec<_> = chunk.split("\n\n").filter(|frame| !frame.is_empty()).collect();
        assert_eq!(frames.len(), 4);
        for (index, frame) in frames[..3].iter().enumerate() {
            assert!(frame.starts_with(&format!("id: {}\nevent: session_updated", index + 3)));
        }
        assert!(frames[3].contains("event: ready"));
        for cursor in [1, 6] {
            let reset = initial_chunk(&local, cursor);
            assert!(reset.contains("\"resync\":true"));
            assert!(!reset.contains("event: session_updated"));
        }
    }

    #[test]
    fn ring_buffer_caps_at_capacity() {
        let mut local = EventBus::default();
        for i in 1..=(RING_CAPACITY as u64 + 25) {
            local.seq = i;
            if local.ring.len() >= RING_CAPACITY {
                local.ring.pop_front();
            }
            local.ring.push_back(Envelope {
                seq: i,
                kind: "tick".into(),
                session_id: None,
                data: Value::Null,
            });
        }
        assert_eq!(local.ring.len(), RING_CAPACITY);
        assert_eq!(local.ring.front().unwrap().seq, 26);
        assert_eq!(local.ring.back().unwrap().seq, RING_CAPACITY as u64 + 25);
    }
}
