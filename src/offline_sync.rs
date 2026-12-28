//! Port of `lib/features/timer/offline_sync_notifier.dart`.

use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use crate::localization::tr_msg;
use crate::repositories::offline_sync::{OfflineSyncRepository, SyncResult, MAX_RETRY_COUNT};
use crate::state::Shared;

#[derive(Debug)]
pub enum OfflineCmd {
    LoadPending,
    Enqueue {
        subject_id: i64,
        subject_title: String,
        start_at: i64,
        stop_at: i64,
        study_ms: i64,
    },
    SyncNow,
    /// User toggled offline mode from the strip.
    SetOffline(bool),
    /// Periodic: while offline, try the API and auto-exit the mode when the
    /// net is back, then replay the queue (previous days included).
    Probe,
    /// Signed out: clear the queue and offline state so the next account never
    /// inherits sessions from the previous one.
    Reset,
    Shutdown,
}

/// How often the offline thread retries the API while offline or while a queue
/// is waiting. On success queued sessions go up automatically.
const PROBE_INTERVAL: StdDuration = StdDuration::from_secs(30);

pub fn spawn_offline_thread(
    shared: Arc<Mutex<Shared>>,
    repo: Arc<OfflineSyncRepository>,
) -> Sender<OfflineCmd> {
    let (tx, rx) = std::sync::mpsc::channel();
    let worker_tx = tx.clone();
    std::thread::spawn(move || {
        let mut ctrl = OfflineController::new(shared, repo, worker_tx);
        ctrl.load_pending();
        ctrl.run(rx);
    });
    tx
}

struct OfflineController {
    shared: Arc<Mutex<Shared>>,
    repo: Arc<OfflineSyncRepository>,
    tx: Sender<OfflineCmd>,
}

impl OfflineController {
    fn new(shared: Arc<Mutex<Shared>>, repo: Arc<OfflineSyncRepository>, tx: Sender<OfflineCmd>) -> Self {
        Self { shared, repo, tx }
    }

    fn run(&mut self, rx: Receiver<OfflineCmd>) {
        let mut next_probe = Instant::now() + PROBE_INTERVAL;
        loop {
            match rx.recv_timeout(PROBE_INTERVAL) {
                Ok(OfflineCmd::Shutdown) => {
                    // Persist the queue before leaving so a stop enqueued
                    // right before shutdown is never lost.
                    self.repo.flush_pending();
                    break;
                }
                Ok(OfflineCmd::LoadPending) => {
                    self.load_pending();
                    // A queue that just appeared from a failed stop needs to be
                    // replayed even if no one re-enters the study screen.
                    let should_sync = {
                        let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                        guard.offline.has_pending() && !guard.offline.offline_mode
                    };
                    if should_sync {
                        self.sync_now();
                    }
                }
                Ok(OfflineCmd::Enqueue { subject_id, subject_title, start_at, stop_at, study_ms }) => {
                    let start = chrono::DateTime::from_timestamp_millis(start_at)
                        .map(|d| d.with_timezone(&chrono::Local))
                        .unwrap_or_else(chrono::Local::now);
                    let stop = chrono::DateTime::from_timestamp_millis(stop_at)
                        .map(|d| d.with_timezone(&chrono::Local))
                        .unwrap_or_else(chrono::Local::now);
                    self.repo.enqueue_session(subject_id, &subject_title, start, stop, study_ms);
                    self.load_pending();
                }
                Ok(OfflineCmd::SyncNow) => self.sync_now(),
                Ok(OfflineCmd::SetOffline(on)) => self.set_offline(on),
                Ok(OfflineCmd::Probe) => self.probe(),
                Ok(OfflineCmd::Reset) => self.reset(),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            // A pending queue alone (a stop queued when the connection dropped)
            // must also be probed, not just an explicit offline-mode toggle.
            let wants_offline = self.shared.lock().unwrap_or_else(|e| e.into_inner()).offline.wants_offline();
            if wants_offline && Instant::now() >= next_probe {
                self.probe();
                next_probe = Instant::now() + PROBE_INTERVAL;
            }
        }
    }

    fn reset(&self) {
        self.repo.clear_queue();
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.offline = crate::state::OfflineSyncState::default();
    }

    fn set_offline(&self, on: bool) {
        {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.offline.offline_mode = on;
            if on {
                guard.offline.last_sync_message = None;
            }
        }
        if on {
            self.with_timer_state(|t| {
                t.notice = Some("Offline mode on — sessions are saved here and sent to YPT when the internet returns.".into());
            });
        } else {
            self.with_timer_state(|t| {
                t.notice = Some("Back online — sending saved sessions to YPT.".into());
            });
            self.sync_now();
            self.load_pending();
        }
    }

    fn with_timer_state<F: FnOnce(&mut crate::state::TimerState)>(&self, f: F) {
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard.timer);
    }

    /// One cheap authenticated call. Success means the net is back: drop the
    /// inferred mode, replay the queue, refresh what the server knows.
    fn probe(&self) {
        if !self.repo.ping() {
            return;
        }
        let was_user_mode = self.shared.lock().unwrap_or_else(|e| e.into_inner()).offline.offline_mode;
        if was_user_mode {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.offline.offline_mode = false;
        }
        self.load_pending();
        if self.shared.lock().unwrap_or_else(|e| e.into_inner()).offline.has_pending() {
            self.sync_if_retries_left();
        }
    }

    /// Automatic replay with a retry cap: once every queued session has
    /// failed `MAX_RETRY_COUNT` times, stop hammering the server on every
    /// probe. `sync_all_pending` also skips capped entries on explicit syncs.
    fn sync_if_retries_left(&self) {
        let pending = self.shared.lock().unwrap_or_else(|e| e.into_inner()).offline.pending_sessions.clone();
        if !pending.is_empty() && pending.iter().all(|s| s.retry_count >= MAX_RETRY_COUNT) {
            return;
        }
        self.sync_now();
    }

    fn load_pending(&self) {
        let pending = self.repo.get_pending_sessions();
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.offline.pending_sessions = pending;
    }

    fn sync_now(&self) {
        // The user explicitly asked to stay offline: refreshing the queue is
        // fine, but do not send anything to YPT or burn retry counts.
        if self.shared.lock().unwrap_or_else(|e| e.into_inner()).offline.offline_mode {
            self.load_pending();
            return;
        }
        {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.offline.is_syncing = true;
        }

        // Network work happens off the UI lock (it already runs on this worker).
        let result: SyncResult = self.repo.sync_all_pending();
        let pending = self.repo.get_pending_sessions();

        let msg = if result.total_synced > 0 && result.total_failed == 0 {
            tr_msg(
                "sessions_synced_success",
                Some(vec![&result.total_synced.to_string()]),
                Some(&format!("{} sessions synced successfully!", result.total_synced)),
            )
        } else if result.total_failed > 0 {
            tr_msg(
                "sessions_sync_failed",
                Some(vec![&result.total_synced.to_string(), &result.total_failed.to_string()]),
                Some(&format!(
                    "{} synced, {} failed.",
                    result.total_synced, result.total_failed
                )),
            )
        } else {
            tr_msg("no_pending_sessions", None, None)
        };

        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.offline.pending_sessions = pending;
        guard.offline.is_syncing = false;
        guard.offline.last_sync_message = Some(msg);
    }
}

/// Convenience used by the auth flow: replay any queued stops right after login.
pub fn kick_sync(tx: &Sender<OfflineCmd>) {
    let _ = tx.send(OfflineCmd::SyncNow);
    let _ = tx.send(OfflineCmd::LoadPending);
}
