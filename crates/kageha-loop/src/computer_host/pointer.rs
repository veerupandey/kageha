use serde::Serialize;
use serde_json::Value;
use std::collections::VecDeque;

const EVENT_LIMIT: usize = 32;

#[derive(Clone, Copy, Serialize)]
struct Point {
    x: f64,
    y: f64,
}

#[derive(Serialize)]
struct Event {
    sequence: u64,
    kind: &'static str,
    points: Vec<Point>,
    #[serde(skip_serializing_if = "Option::is_none")]
    clicks: Option<u64>,
    #[serde(skip)]
    request: String,
}

#[derive(Default)]
pub(crate) struct PointerHistory {
    window: Option<(String, u64, u64)>,
    scope: u64,
    sequence: u64,
    events: VecDeque<Event>,
}

impl PointerHistory {
    pub(crate) fn record_desktop(&mut self, action: &Value, command: &[String], width: u32, height: u32) {
        let points: Vec<_> = command
            .windows(3)
            .filter(|words| words[0] == "mousemove")
            .filter_map(|words| {
                unit_point(words[1].parse().ok()?, words[2].parse().ok()?, 0.0, 0.0, width.into(), height.into())
            })
            .collect();
        if points.is_empty() {
            return;
        }
        let kind = match action["action"].as_str() {
            Some("click") => "click",
            Some("drag" | "drag_handle") => "drag",
            _ => "move",
        };
        let clicks = (kind == "click").then(|| action["count"].as_u64().unwrap_or(1).clamp(1, 3));
        self.push(kind, points, clicks, "");
    }

    pub(crate) fn desktop_view(&self, epoch: &str, scope: u64) -> Value {
        serde_json::json!({"scope":scope,"desktopEpoch":epoch,"events":self.events})
    }

    pub(super) fn select(&mut self, chat: &str, result: &Value) -> bool {
        let (Some(pid), Some(window)) = (result["pid"].as_u64(), result["window_id"].as_u64())
        else {
            return false;
        };
        if self.matches(chat, pid, window) {
            return false;
        }
        self.clear();
        self.window = Some((chat.to_owned(), pid, window));
        true
    }

    pub(super) fn clear(&mut self) {
        self.window = None;
        self.scope += 1;
        self.events.clear();
    }

    fn matches(&self, chat: &str, pid: u64, window: u64) -> bool {
        self.window
            .as_ref()
            .is_some_and(|(owner, process, target)| {
                owner == chat && *process == pid && *target == window
            })
    }

    pub(super) fn view(&self, chat: &str) -> Option<Value> {
        let (owner, pid, window) = self.window.as_ref()?;
        (owner == chat).then(|| {
            serde_json::json!({
                "scope": self.scope, "pid": pid, "windowId": window, "events": self.events
            })
        })
    }

    pub(super) fn record(
        &mut self,
        chat: &str,
        observation: &Value,
        request: &str,
        steps: &[Value],
        outcome: &Value,
    ) {
        let observed = &observation["result"];
        let (Some(pid), Some(window)) = (observed["pid"].as_u64(), observed["window_id"].as_u64())
        else {
            return;
        };
        if !self.matches(chat, pid, window)
            || outcome["execution_phase"] == "not_dispatched"
            || self.events.iter().any(|event| event.request == request)
        {
            return;
        }

        let result = &outcome["result"];
        if let Some(results) = result["steps"].as_array() {
            for (step, completed) in steps.iter().zip(results) {
                if completed["ok"] != true || completed["method"] != step["method"] {
                    break;
                }
                self.record_step(observed, request, step, &completed["result"]);
            }
        } else if steps.len() == 1 && outcome["status"] == "ok" && result["ok"] == true {
            self.record_step(observed, request, &steps[0], result);
        }
    }

    fn record_step(&mut self, observed: &Value, request: &str, step: &Value, result: &Value) {
        let args = &step["args"];
        let kind = match step["method"].as_str() {
            Some("move") => "move",
            Some("click") => "click",
            Some("drag") => "drag",
            Some("drag_handle") => match args["phase"].as_str() {
                Some("start") => "drag_start",
                Some("move_to") => "drag_move",
                Some("end") => "drag_end",
                _ => return,
            },
            _ => return,
        };
        let points = if let Some(native) = result["pointer_points"].as_array() {
            native
                .iter()
                .take(64)
                .map(|point| normalize_screen(observed, point["x"].as_f64()?, point["y"].as_f64()?))
                .collect::<Option<Vec<_>>>()
        } else {
            self.compatible_points(observed, args, kind)
        };
        let Some(points) = points.filter(|points| !points.is_empty()) else {
            return;
        };
        let clicks = (kind == "click").then(|| args["count"].as_u64().unwrap_or(1).clamp(1, 3));
        self.push(kind, points, clicks, request);
    }

    fn push(&mut self, kind: &'static str, points: Vec<Point>, clicks: Option<u64>, request: &str) {
        self.sequence += 1;
        if self.events.len() == EVENT_LIMIT {
            self.events.pop_front();
        }
        self.events.push_back(Event {
            sequence: self.sequence,
            kind,
            points,
            clicks,
            request: request.to_owned(),
        });
    }

    fn compatible_points(&self, observed: &Value, args: &Value, kind: &str) -> Option<Vec<Point>> {
        let pixel = |x, y| {
            let width = observed["screenshot_width"].as_f64()?;
            let height = observed["screenshot_height"].as_f64()?;
            unit_point(x, y, 0.0, 0.0, width, height)
        };
        if kind == "drag" {
            if let Some(path) = args["path"].as_array() {
                return path
                    .iter()
                    .take(64)
                    .map(|p| pixel(p["x"].as_f64()?, p["y"].as_f64()?))
                    .collect();
            }
            return Some(vec![
                pixel(args["from_x"].as_f64()?, args["from_y"].as_f64()?)?,
                pixel(args["to_x"].as_f64()?, args["to_y"].as_f64()?)?,
            ]);
        }
        if let Some(token) = args["element_token"].as_str() {
            // Older helpers cannot report the actual substring bounds used for a click.
            if args.get("substring").is_some() || args.get("location").is_some() {
                return None;
            }
            let bounds = &observed["elements"]
                .as_array()?
                .iter()
                .find(|element| element["element_token"] == token)?["bounds"];
            return Some(vec![normalize_screen(
                observed,
                bounds["x"].as_f64()? + bounds["width"].as_f64()? * 0.5,
                bounds["y"].as_f64()? + bounds["height"].as_f64()? * 0.5,
            )?]);
        }
        if kind == "drag_end" && args.get("x").is_none() {
            let previous = self.events.back()?;
            return matches!(previous.kind, "drag_start" | "drag_move").then(|| {
                vec![*previous
                    .points
                    .last()
                    .expect("stored pointer event has points")]
            });
        }
        Some(vec![pixel(args["x"].as_f64()?, args["y"].as_f64()?)?])
    }
}

fn normalize_screen(observed: &Value, x: f64, y: f64) -> Option<Point> {
    let bounds = &observed["bounds"];
    unit_point(
        x,
        y,
        bounds["x"].as_f64()?,
        bounds["y"].as_f64()?,
        bounds["width"].as_f64()?,
        bounds["height"].as_f64()?,
    )
}

fn unit_point(x: f64, y: f64, left: f64, top: f64, width: f64, height: f64) -> Option<Point> {
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let x = (x - left) / width;
    let y = (y - top) / height;
    ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then_some(Point { x, y })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tracks_dispatched_paths_and_only_completed_batch_steps_for_the_selected_chat() {
        let mut pointer = PointerHistory::default();
        let observation = json!({"result": {"pid": 3, "window_id": 4,
            "bounds": {"x": -100, "y": 40, "width": 400, "height": 200},
            "screenshot_width": 800, "screenshot_height": 400}});
        pointer.select("chat", &observation["result"]);
        let steps = [
            json!({"method": "move", "args": {"x": 80, "y": 80}}),
            json!({"method": "drag", "args": {}}),
            json!({"method": "click", "args": {"x": 20, "y": 30}}),
        ];
        let outcome = json!({"status": "unknown", "execution_phase": "dispatch_started", "result": {"steps": [
            {"method":"move", "ok":true, "result":{"ok":true}},
            {"method":"drag", "ok":true, "result":{"pointer_points":[{"x":0,"y":90},{"x":100,"y":140},{"x":200,"y":190}]}},
            {"method":"click", "ok":false}
        ]}});
        pointer.record("chat", &observation, "request", &steps, &outcome);
        pointer.record("chat", &observation, "request", &steps, &outcome);
        assert!(pointer.view("another chat").is_none());
        let view = pointer.view("chat").unwrap();
        assert_eq!(view["events"].as_array().unwrap().len(), 2);
        assert_eq!(view["events"][0]["points"], json!([{"x":0.1,"y":0.2}]));
        assert_eq!(
            view["events"][1]["points"],
            json!([{"x":0.25,"y":0.25},{"x":0.5,"y":0.5},{"x":0.75,"y":0.75}])
        );
        assert!(!pointer.select("chat", &observation["result"]));
        assert!(pointer.select("chat", &json!({"pid":3,"window_id":5})));
        pointer.record("chat", &observation, "old-window", &steps, &outcome);
        assert_eq!(pointer.view("chat").unwrap()["events"], json!([]));
    }
}
