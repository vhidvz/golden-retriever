//! `buddy_state`: his name, life stage, needs, current activity and the local time of day.
//!
//! Exactly those five keys and nothing else: no workflow, perception or habit data reaches a
//! model (OQ-14). The tool only reads the simulation; it changes nothing.

use buddy_ai::{ToolError, ToolHandler, ToolSpec};
use serde_json::{Map, Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Reads the live simulation through the same lock every command uses.
pub struct BuddyState {
    life: Arc<crate::life::Life>,
}

impl BuddyState {
    pub fn new(life: Arc<crate::life::Life>) -> Self {
        BuddyState { life }
    }
}

impl ToolHandler for BuddyState {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "buddy_state".into(),
            description: "His own current state: name, life stage, needs (0-100), current activity, and the local time of day.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }

    fn call<'a>(&'a self, _args: &'a Map<String, Value>) -> Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let status = self.life.status();
            let needs = json!({
                "fatigue": percent(status.needs.fatigue),
                "hunger": percent(status.needs.hunger),
                "thirst": percent(status.needs.thirst),
                "boredom": percent(status.needs.boredom),
                "social": percent(status.needs.social),
                "itch": percent(status.needs.itch),
                "stiffness": percent(status.needs.stiffness),
            });
            // Exactly the five keys of D-018: no workflow, perception or habit data.
            let state = json!({
                "name": status.state.name,
                "stage": word(&status.state.stage),
                "needs": needs,
                "activity": word(&status.state.activity),
                "local_time": clock(crate::life::local_hour()),
            });
            serde_json::to_string(&state).map_err(|e| ToolError::Failed(format!("his state could not be written: {e}")))
        })
    }
}

/// A need as the model reads it: a whole percentage, 0 to 100.
fn percent(value: f64) -> u8 {
    (value * 100.0).round().clamp(0.0, 100.0) as u8
}

/// The serde name of an activity or stage, which is also the interface's own key.
fn word<T: serde::Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(text)) => text,
        _ => String::new(),
    }
}

/// The local hour as `HH:MM`; the same clock that decides whether he is sleepy.
fn clock(hour: f64) -> String {
    let minutes = (hour.rem_euclid(24.0) * 60.0).round() as u32 % (24 * 60);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::life::Life;
    use serde_json::Value;
    use std::path::PathBuf;

    /// A unique directory under the system temp dir, removed when the test ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-tool-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn buddy_state_reports_only_his_state() {
        let dir = TempDir::new();
        let life = Arc::new(Life::open(&dir.0.join("buddy.db"), dir.0.display().to_string()).unwrap());
        let tool = BuddyState::new(life);
        assert_eq!(tool.spec().name, "buddy_state");

        let text = tool.call(&Map::new()).await.expect("his state");
        let value: Value = serde_json::from_str(&text).expect("valid JSON");
        let object = value.as_object().expect("one JSON object");

        // Exactly the five keys: no workflow, perception or habit data.
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["activity", "local_time", "name", "needs", "stage"], "the five keys and nothing else");

        assert!(object["name"].as_str().is_some_and(|name| !name.is_empty()), "a name: {value}");
        assert!(object["stage"].as_str().is_some_and(|stage| !stage.is_empty()), "a stage: {value}");
        assert!(object["activity"].as_str().is_some_and(|activity| !activity.is_empty()), "an activity: {value}");

        let needs = object["needs"].as_object().expect("needs is an object");
        assert_eq!(needs.len(), 7, "one integer per need: {value}");
        for (need, amount) in needs {
            let amount = amount.as_i64().unwrap_or_else(|| panic!("{need} is an integer: {amount}"));
            assert!((0..=100).contains(&amount), "{need} is 0..=100: {amount}");
        }

        let clock = object["local_time"].as_str().expect("a local time");
        let (hour, minute) = clock.split_once(':').expect("HH:MM");
        assert_eq!((hour.len(), minute.len()), (2, 2), "HH:MM: {clock}");
        assert!(hour.parse::<u32>().unwrap() < 24 && minute.parse::<u32>().unwrap() < 60, "a real clock time: {clock}");
    }
}
