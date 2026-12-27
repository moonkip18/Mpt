//! Port of `lib/data/repositories/offline_sync_repository.dart`.

use chrono::{DateTime, Local};
use serde_json::Value;

use crate::localization::tr_msg;
use crate::models::OfflineSessionModel;
use crate::repositories::timer::TimerApi;
use crate::store::Store;

use std::sync::{Arc, Mutex};

const STORAGE_KEY: &str = "desky_offline_study_sessions";

#[derive(Default)]
pub struct SyncResult {
    pub total_synced: i64,
    pub total_failed: i64,
    pub remaining: i64,
}

pub struct OfflineSyncRepository {
    timer_repository: Arc<dyn TimerApi>,
    store: Arc<Mutex<Store>>,
}

impl OfflineSyncRepository {
    pub fn new(timer_repository: Arc<dyn TimerApi>, store: Arc<Mutex<Store>>) -> Self {
        Self { timer_repository, store }
    }

    pub fn get_pending_sessions(&self) -> Vec<OfflineSessionModel> {
        let Ok(store) = self.store.lock() else {
            eprintln!("offline sync: store mutex poisoned while reading the queue");
            return vec![];
        };
        read_sessions(&store)
    }

    /// Re-serialize and flush whatever is on disk (used on orderly shutdown).
    pub fn flush_pending(&self) {
        let Ok(mut store) = self.store.lock() else {
            eprintln!("offline sync: store mutex poisoned while flushing the queue");
            return;
        };
        let current = read_sessions(&store);
        write_sessions(&mut store, &current);
    }

    pub fn enqueue_session(
        &self,
        subject_id: i64,
        subject_title: &str,
        start_at: DateTime<Local>,
        stop_at: DateTime<Local>,
        study_ms: i64,
    ) {
        let new_session = OfflineSessionModel {
            id: format!("{}_{}", Local::now().timestamp_millis(), subject_id),
            subject_id,
            subject_title: subject_title.to_string(),
            start_at: start_at.timestamp_millis(),
            stop_at: stop_at.timestamp_millis(),
            study_ms,
            created_at: Local::now().timestamp_millis(),
            retry_count: 0,
            last_error: None,
        };
        let Ok(mut store) = self.store.lock() else {
            eprintln!("offline sync: store mutex poisoned while enqueuing a session");
            return;
        };
        let mut current = read_sessions(&store);
        current.push(new_session);
        write_sessions(&mut store, &current);
    }

    pub fn remove_session(&self, id: &str) {
        let Ok(mut store) = self.store.lock() else {
            eprintln!("offline sync: store mutex poisoned while removing a session");
            return;
        };
        let mut current = read_sessions(&store);
        current.retain(|s| s.id != id);
        write_sessions(&mut store, &current);
    }

    /// Replays the queue, skipping stops the server already has.
    pub fn sync_all_pending(&self) -> SyncResult {
        let pending = self.get_pending_sessions();
        if pending.is_empty() {
            return SyncResult::default();
        }

        let mut synced: i64 = 0;
        let mut failed: i64 = 0;

        for session in pending {
            let start_at = DateTime::from_timestamp_millis(session.start_at)
                .map(|d| d.with_timezone(&Local))
                .unwrap_or_else(Local::now);
            let stop_at = DateTime::from_timestamp_millis(session.stop_at)
                .map(|d| d.with_timezone(&Local))
                .unwrap_or_else(Local::now);

            // A queued stop can already exist server-side (response lost, or the
            // app died between request and queue write). Server copy wins.
            let already_there = self.timer_repository.has_recorded_session(
                &session.subject_title,
                start_at,
                chrono::Duration::minutes(3),
            );
            if already_there {
                synced += 1;
                // Remove only this id from the fresh on-disk queue, so a stop
                // enqueued meanwhile by the timer thread is never clobbered.
                self.remove_session(&session.id);
                continue;
            }

            match self.timer_repository.stop_study(
                &session.subject_title,
                session.subject_id,
                stop_at,
                session.study_ms,
                start_at,
            ) {
                Ok(Some(_)) => {
                    synced += 1;
                    // Persist after every successful send: a crash mid-sync must
                    // not resurrect sessions the server already accepted.
                    self.remove_session(&session.id);
                }
                Ok(None) => {
                    failed += 1;
                    self.mark_failed(
                        &session.id,
                        session.retry_count + 1,
                        tr_msg(
                            "sync_server_rejected",
                            None,
                            Some("Servidor rejeitou sessão"),
                        ),
                    );
                }
                Err(e) => {
                    failed += 1;
                    self.mark_failed(&session.id, session.retry_count + 1, e.to_string());
                }
            }
        }

        let remaining = self.get_pending_sessions().len() as i64;
        SyncResult {
            total_synced: synced,
            total_failed: failed,
            remaining,
        }
    }

    /// Update one queued session in place (retry count + last error),
    /// leaving every other entry (including newly enqueued ones) untouched.
    fn mark_failed(&self, id: &str, retry_count: i64, error: String) {
        let Ok(mut store) = self.store.lock() else {
            eprintln!("offline sync: store mutex poisoned while updating a session");
            return;
        };
        let mut current = read_sessions(&store);
        if let Some(item) = current.iter_mut().find(|s| s.id == id) {
            *item = item.copy_with(Some(retry_count), Some(Some(error)));
        }
        write_sessions(&mut store, &current);
    }

    pub fn clear_queue(&self) {
        let Ok(mut store) = self.store.lock() else {
            eprintln!("offline sync: store mutex poisoned while clearing the queue");
            return;
        };
        store.prefs_remove(STORAGE_KEY);
        store.flush();
    }

    /// Cheap authenticated probe used to end offline mode automatically:
    /// success means the internet (and YPT) is reachable again.
    pub fn ping(&self) -> bool {
        self.timer_repository
            .fetch_daily_log_dl(None)
            .is_ok()
    }
}

fn read_sessions(store: &Store) -> Vec<OfflineSessionModel> {
    store
        .prefs_get_string_list(STORAGE_KEY)
        .iter()
        .filter_map(|item| serde_json::from_str::<Value>(item).ok())
        .map(|v| OfflineSessionModel::from_json(&v))
        .collect()
}

fn write_sessions(store: &mut Store, sessions: &[OfflineSessionModel]) {
    let encoded: Vec<String> = sessions
        .iter()
        .map(|s| serde_json::to_string(&s.to_json()).unwrap_or_default())
        .collect();
    store.prefs_set_string_list(STORAGE_KEY, &encoded);
    store.flush();
}
