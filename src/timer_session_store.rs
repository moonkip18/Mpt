//! Port of `lib/features/timer/timer_session_store.dart`.
//!
//! In-progress timers survive a restart. A snapshot records the timer mode and
//! original targets as well as wall-clock anchors, so editing Settings later
//! cannot change the shape of a restored block.

use chrono::{DateTime, Duration, Local};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::store::Store;
use crate::settings::TimerMode;

const STORAGE_KEY: &str = "mpt_active_timer_session";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimerSessionSnapshot {
    pub subject_id: i64,
    pub subject_title: String,
    /// UTC epoch millis; absent while resting.
    pub segment_start_at: Option<i64>,
    pub accumulated_ms: i64,
    pub is_resting: bool,
    /// UTC epoch millis; absent while studying.
    pub rest_start_at: Option<i64>,
    pub session_rest_ms: i64,
    pub saved_at: i64,
    /// None = legacy stopwatch snapshot written by a pre-Pomodoro build.
    pub mode: Option<TimerMode>,
    pub focus_target_ms: Option<i64>,
    pub break_target_ms: Option<i64>,
}

impl TimerSessionSnapshot {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "subject_id": self.subject_id,
            "subject_title": self.subject_title,
            "segment_start_at": self.segment_start_at,
            "accumulated_ms": self.accumulated_ms,
            "is_resting": self.is_resting,
            "rest_start_at": self.rest_start_at,
            "session_rest_ms": self.session_rest_ms,
            "saved_at": self.saved_at,
            "mode": self.mode.unwrap_or(TimerMode::Stopwatch).id(),
            "focus_target_ms": self.focus_target_ms,
            "break_target_ms": self.break_target_ms,
        })
    }

    pub fn from_json(json: &Value) -> Self {
        Self {
            subject_id: json.get("subject_id").and_then(Value::as_i64).unwrap_or(-1),
            subject_title: json
                .get("subject_title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            segment_start_at: json.get("segment_start_at").and_then(Value::as_i64),
            accumulated_ms: json.get("accumulated_ms").and_then(Value::as_i64).unwrap_or(0),
            is_resting: json.get("is_resting").and_then(Value::as_bool).unwrap_or(false),
            rest_start_at: json.get("rest_start_at").and_then(Value::as_i64),
            session_rest_ms: json.get("session_rest_ms").and_then(Value::as_i64).unwrap_or(0),
            saved_at: json
                .get("saved_at")
                .and_then(Value::as_i64)
                .unwrap_or_else(|| Local::now().timestamp_millis()),
            // The new build always writes `mode` and strict duration fields.
            // Old stopwatch snapshots omit `mode` and are restored unchanged.
            // An unrecognised or missing mode must remain a Stopwatch session:
            // it must never make focus auto-stop after twenty-five minutes.
            mode: match json.get("mode").and_then(Value::as_str) {
                None => None,
                Some("stopwatch") => Some(TimerMode::Stopwatch),
                Some("pomodoro") => Some(TimerMode::Pomodoro),
                Some(_) => return Self::invalid(),
            },
            focus_target_ms: json.get("focus_target_ms").and_then(Value::as_i64)
                // The example build wrote durations in these fields. Accept them
                // on migration, capped to the current editor's bounds.
                .or_else(|| json.get("pomo_focus_target_ms").and_then(Value::as_i64))
                .filter(|ms| (1..=360 * 60_000).contains(ms)),
            break_target_ms: json.get("break_target_ms").and_then(Value::as_i64)
                .or_else(|| json.get("pomo_rest_target_ms").and_then(Value::as_i64))
                .filter(|ms| (1..=180 * 60_000).contains(ms)),
        }
    }

    /// Used only for a snapshot with an explicitly unknown mode. With no valid
    /// anchor it expires instead of resuming an arbitrary idle clock.
    fn invalid() -> Self {
        // `None` in JSON is the legacy Stopwatch shape, not an invalid mode.
        // Reject unknown strings earlier with an expired snapshot.
        Self {
            subject_id: -1, subject_title: String::new(), segment_start_at: None,
            accumulated_ms: 0, is_resting: false, rest_start_at: None, session_rest_ms: 0,
            saved_at: 0, mode: None, focus_target_ms: None, break_target_ms: None,
        }
    }

    pub fn mode(&self) -> TimerMode {
        self.mode.unwrap_or(TimerMode::Stopwatch)
    }

    pub fn focus_target_ms(&self) -> i64 {
        self.focus_target_ms
            .filter(|ms| *ms > 0)
            .unwrap_or(25 * 60_000)
    }

    pub fn break_target_ms(&self) -> i64 {
        self.break_target_ms
            .filter(|ms| *ms > 0)
            .unwrap_or(5 * 60_000)
    }

    pub fn segment_start(&self) -> Option<DateTime<Local>> {
        self.segment_start_at
            .and_then(DateTime::from_timestamp_millis)
            .map(|d| d.with_timezone(&Local))
    }

    pub fn rest_start(&self) -> Option<DateTime<Local>> {
        self.rest_start_at
            .and_then(DateTime::from_timestamp_millis)
            .map(|d| d.with_timezone(&Local))
    }

    pub fn saved_at_dt(&self) -> Option<DateTime<Local>> {
        DateTime::from_timestamp_millis(self.saved_at).map(|d| d.with_timezone(&Local))
    }
}

pub struct TimerSessionStore {
    // Store is behind a mutex in the app; the store handle itself is passed per call.
}

impl TimerSessionStore {
    pub fn new() -> Self {
        Self {}
    }

    pub fn save(store: &std::sync::Arc<std::sync::Mutex<Store>>, snapshot: &TimerSessionSnapshot) {
        let Ok(mut s) = store.lock() else { return; };
        let encoded = serde_json::to_string(&snapshot.to_json()).unwrap_or_default();
        s.prefs_set_string(STORAGE_KEY, &encoded);
        s.flush();
    }

    /// Loads the snapshot, dropping anything older than 24h (a stale snapshot
    /// must not resurrect a session and inflate reported study time).
    pub fn load(store: &std::sync::Arc<std::sync::Mutex<Store>>) -> Option<TimerSessionSnapshot> {
        let Ok(s) = store.lock() else { return None; };
        let raw = s.prefs_get_string(STORAGE_KEY)?;
        if raw.is_empty() {
            return None;
        }
        drop(s);
        let decoded = serde_json::from_str::<Value>(&raw).ok()?;
        if !decoded.is_object() {
            return None;
        }
        let snapshot = TimerSessionSnapshot::from_json(&decoded);
        let saved_at = snapshot.saved_at_dt()?;
        let age = Local::now().signed_duration_since(saved_at);
        if age < Duration::zero() || age > Duration::hours(24) {
            Self::clear(store);
            return None;
        }
        Some(snapshot)
    }

    pub fn clear(store: &std::sync::Arc<std::sync::Mutex<Store>>) {
        let Ok(mut s) = store.lock() else { return; };
        s.prefs_remove(STORAGE_KEY);
        s.flush();
    }
}
