//! Port of `lib/data/repositories/offline_sync_repository.dart`.

use chrono::{DateTime, Local};
use serde_json::Value;

use crate::localization::tr_msg;
use crate::models::OfflineSessionModel;
use crate::offline_sync::OfflineCmd;
use crate::repositories::timer::TimerApi;
use crate::store::Store;

use std::sync::{Arc, Mutex, OnceLock};

const STORAGE_KEY: &str = "desky_offline_study_sessions";

/// A session that failed this many times is kept in the queue but skipped by
/// sync passes, so a permanently rejected entry stops hammering the server.
pub const MAX_RETRY_COUNT: i64 = 10;

#[derive(Default)]
pub struct SyncResult {
    pub total_synced: i64,
    pub total_failed: i64,
    pub remaining: i64,
}

pub struct OfflineSyncRepository {
    timer_repository: Arc<dyn TimerApi>,
    store: Arc<Mutex<Store>>,
    /// Attached by the app so an enqueue from the timer thread also refreshes
    /// the offline worker's shared queue state (which drives `wants_offline`,
    /// auto-replay and offline stats).
    notifier: OnceLock<std::sync::mpsc::Sender<OfflineCmd>>,
}

impl OfflineSyncRepository {
    pub fn new(timer_repository: Arc<dyn TimerApi>, store: Arc<Mutex<Store>>) -> Self {
        Self { timer_repository, store, notifier: OnceLock::new() }
    }

    pub fn attach_notifier(&self, tx: std::sync::mpsc::Sender<OfflineCmd>) {
        let _ = self.notifier.set(tx);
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
        drop(store);
        // Tell the offline worker to reload the queue into shared state so a
        // stop that failed on the network immediately flips `wants_offline`
        // and starts the automatic replay/probe cycle.
        if let Some(tx) = self.notifier.get() {
            let _ = tx.send(OfflineCmd::LoadPending);
        }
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
            if session.retry_count >= MAX_RETRY_COUNT {
                // Permanently failing session: keep it queued but stop retrying.
                failed += 1;
                continue;
            }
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
                    let network_dead = e.starts_with("connection timed out")
                        || e.starts_with("connection error");
                    self.mark_failed(&session.id, session.retry_count + 1, e);
                    if network_dead {
                        // Every further session would hit the same dead network
                        // and burn another full timeout; leave the rest untouched.
                        break;
                    }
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
        self.timer_repository.ping()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repositories::timer::{TimerApi, TimerStartResult};
    use chrono::Duration;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeTimer {
        outcomes: Mutex<VecDeque<Result<Option<Value>, String>>>,
        stop_calls: AtomicUsize,
        already_there: bool,
    }

    impl FakeTimer {
        fn new(outcomes: Vec<Result<Option<Value>, String>>) -> Self {
            Self {
                outcomes: Mutex::new(outcomes.into()),
                stop_calls: AtomicUsize::new(0),
                already_there: false,
            }
        }
    }

    impl TimerApi for FakeTimer {
        fn start_study(
            &self,
            _: &str,
            _: i64,
            _: DateTime<Local>,
        ) -> TimerStartResult {
            TimerStartResult::default()
        }

        fn stop_study(
            &self,
            _: &str,
            _: i64,
            _: DateTime<Local>,
            _: i64,
            _: DateTime<Local>,
        ) -> Result<Option<Value>, String> {
            self.stop_calls.fetch_add(1, Ordering::SeqCst);
            let mut guard = self.outcomes.lock().unwrap();
            guard
                .pop_front()
                .unwrap_or_else(|| Ok(Some(serde_json::json!({ "s": true }))))
        }

        fn record_rest(&self, _: DateTime<Local>, _: DateTime<Local>, _: i64) -> bool {
            true
        }

        fn fetch_daily_log_dl(
            &self,
            _: Option<DateTime<Local>>,
        ) -> Result<Option<Value>, String> {
            Ok(None)
        }

        fn has_recorded_session(
            &self,
            _: &str,
            _: DateTime<Local>,
            _: Duration,
        ) -> bool {
            self.already_there
        }
    }

    fn queue_two(repo: &OfflineSyncRepository) {
        let start = Local::now() - chrono::Duration::minutes(10);
        let stop = Local::now();
        repo.enqueue_session(1, "Math", start, stop, 600_000);
        repo.enqueue_session(2, "Bio", start, stop, 600_000);
    }

    #[test]
    fn successful_sync_removes_sessions_and_persists_each_step() {
        let store = Arc::new(Mutex::new(Store::in_memory()));
        let timer = Arc::new(FakeTimer::new(vec![]));
        let api: Arc<dyn TimerApi> = timer.clone();
        let repo = OfflineSyncRepository::new(api, store.clone());
        queue_two(&repo);
        assert_eq!(repo.get_pending_sessions().len(), 2);

        let result = repo.sync_all_pending();
        assert_eq!(result.total_synced, 2);
        assert_eq!(result.total_failed, 0);
        assert_eq!(result.remaining, 0);
        assert_eq!(timer.stop_calls.load(Ordering::SeqCst), 2);
        assert!(repo.get_pending_sessions().is_empty());
        // Persisted state matches the in-memory result.
        assert!(store.lock().unwrap().prefs_get_string_list(STORAGE_KEY).is_empty());
    }

    #[test]
    fn failed_session_stays_queued_with_retry_count() {
        let store = Arc::new(Mutex::new(Store::in_memory()));
        let timer = Arc::new(FakeTimer::new(vec![
            Ok(Some(serde_json::json!({ "s": true }))),
            Err("decode error: bad".to_string()),
        ]));
        let api: Arc<dyn TimerApi> = timer.clone();
        let repo = OfflineSyncRepository::new(api, store.clone());
        queue_two(&repo);

        let result = repo.sync_all_pending();
        assert_eq!(result.total_synced, 1);
        assert_eq!(result.total_failed, 1);
        assert_eq!(result.remaining, 1);
        let pending = repo.get_pending_sessions();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].subject_title, "Bio");
        assert_eq!(pending[0].retry_count, 1);
        assert_eq!(pending[0].last_error.as_deref(), Some("decode error: bad"));
        assert_eq!(store.lock().unwrap().prefs_get_string_list(STORAGE_KEY).len(), 1);
    }

    #[test]
    fn dead_network_stops_the_pass_early() {
        let store = Arc::new(Mutex::new(Store::in_memory()));
        let timer = Arc::new(FakeTimer::new(vec![Err("connection timed out".to_string())]));
        let api: Arc<dyn TimerApi> = timer.clone();
        let repo = OfflineSyncRepository::new(api, store.clone());
        queue_two(&repo);

        let result = repo.sync_all_pending();
        assert_eq!(result.total_synced, 0);
        assert_eq!(result.total_failed, 1);
        assert_eq!(timer.stop_calls.load(Ordering::SeqCst), 1);
        let pending = repo.get_pending_sessions();
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].retry_count, 1);
        assert_eq!(pending[1].retry_count, 0);
    }

    #[test]
    fn retry_cap_skips_session_without_network_call() {
        let store = Arc::new(Mutex::new(Store::in_memory()));
        let timer = Arc::new(FakeTimer::new(vec![]));
        let api: Arc<dyn TimerApi> = timer.clone();
        let repo = OfflineSyncRepository::new(api, store);
        let start = Local::now() - chrono::Duration::minutes(10);
        repo.enqueue_session(1, "Math", start, Local::now(), 600_000);
        let id = repo.get_pending_sessions()[0].id.clone();
        repo.mark_failed(&id, MAX_RETRY_COUNT, "always rejected".to_string());

        let result = repo.sync_all_pending();
        assert_eq!(result.total_synced, 0);
        assert_eq!(result.total_failed, 1);
        assert_eq!(result.remaining, 1);
        assert_eq!(timer.stop_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn already_recorded_session_is_removed_without_posting() {
        let store = Arc::new(Mutex::new(Store::in_memory()));
        let mut fake = FakeTimer::new(vec![]);
        fake.already_there = true;
        let timer = Arc::new(fake);
        let api: Arc<dyn TimerApi> = timer.clone();
        let repo = OfflineSyncRepository::new(api, store);
        let start = Local::now() - chrono::Duration::minutes(10);
        repo.enqueue_session(1, "Math", start, Local::now(), 600_000);

        let result = repo.sync_all_pending();
        assert_eq!(result.total_synced, 1);
        assert_eq!(result.remaining, 0);
        assert_eq!(timer.stop_calls.load(Ordering::SeqCst), 0);
    }
}
