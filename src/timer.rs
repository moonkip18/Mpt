//! Port of `lib/features/timer/timer_notifier.dart`.
//!
//! The Dart `TimerNotifier` is an async state machine driven by timers; here a
//! dedicated worker thread owns the controller, receives `TimerCmd` messages
//! from the UI, and runs the periodic polls (30s stats, 20s day rollover).

use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Local};
use serde_json::Value;

use crate::daily_stats::DailyStats;
use crate::alarm;
use crate::localization::tr_msg;
use crate::models::SubjectModel;
use crate::repositories::offline_sync::OfflineSyncRepository;
use crate::repositories::timer::{TimerApi, TimerStartResult};
use crate::settings::{AlarmSound, SettingsState, TimerMode};
use crate::state::{Shared, TimerState};
use crate::timer_session_store::{TimerSessionSnapshot, TimerSessionStore};
use crate::utils::study_date::get_study_date_string;

const OFFLINE_NOTICE: &str = "Saved offline — will sync to YPT automatically.";
const START_EMPTY_NOTICE: &str =
    "YPT did not accept the start. The timer still runs locally and will sync on stop.";

#[derive(Debug)]
pub enum TimerCmd {
    Start,
    /// Pomodoro never pauses; Start from paused Stopwatch still resumes.
    Pause,
    Stop,
    EndFocus,
    EndBreak,
    /// Local snapshot handshake when closing during a break (no YPT call).
    StepOutForBreak,
    DismissChime,
    ApplyTimerSettings(SettingsState),
    SelectSubject(i64),
    CreateSubject(String),
    RefreshStats,
    ApplySettings { day_reset_hour: i64, language: String, timezone: String },
    ClearNotice,
    ProbeRemote,
    Shutdown,
}

/// Clear only transient state; the snapshot written by this teardown is
/// restored under the next account at its original elapsed mark.
pub struct TimerDeps {
    pub timer: Arc<dyn TimerApi>,
    pub subjects: Arc<dyn crate::repositories::subject::SubjectsApi>,
    pub offline: Arc<OfflineSyncRepository>,
    pub session_store: Arc<Mutex<crate::store::Store>>,
    /// Tests leave this None: no sound, notifications, or repaint context.
    pub wake: Option<AlarmWake>,
}

pub struct AlarmWake {
    pub ctx: egui::Context,
    pub settings: Arc<Mutex<SettingsState>>,
}

/// Spawn the timer worker; returns the command sender for the UI.
pub fn spawn_timer_thread(
    shared: Arc<Mutex<Shared>>,
    deps: Arc<TimerDeps>,
    settings: SettingsState,
    clock: Option<fn() -> DateTime<Local>>,
) -> Sender<TimerCmd> {
    let (tx, rx) = std::sync::mpsc::channel();
    let worker_tx = tx.clone();
    std::thread::spawn(move || {
        let mut ctrl = TimerController::new(shared, deps, settings, clock, worker_tx);
        ctrl.bootstrap();
        ctrl.run(rx);
    });
    tx
}

struct TimerController {
    shared: Arc<Mutex<Shared>>,
    deps: Arc<TimerDeps>,
    settings: SettingsState,
    clock: fn() -> DateTime<Local>,
    tx: Sender<TimerCmd>,
    syncing: bool,
    booted: bool,
    /// The ceiling of the current Pod is committed once. Retries never resend it.
    overrun_posted: bool,
    /// The app was closed past the end of a focus block. Signal on boot, but
    /// never extend its study entry to the later relaunch time.
    completed_offline: bool,
}

impl TimerController {
    fn new(
        shared: Arc<Mutex<Shared>>,
        deps: Arc<TimerDeps>,
        settings: SettingsState,
        clock: Option<fn() -> DateTime<Local>>,
        tx: Sender<TimerCmd>,
    ) -> Self {
        Self {
            shared,
            deps,
            settings,
            clock: clock.unwrap_or(Local::now as fn() -> DateTime<Local>),
            tx,
            syncing: false,
            booted: false,
            overrun_posted: false,
            completed_offline: false,
        }
    }

    fn now(&self) -> DateTime<Local> {
        (self.clock)()
    }

    fn live_timer_defaults(&self) -> SettingsState {
        if let Some(live) = self.deps.wake.as_ref().and_then(|wake| wake.settings.try_lock().ok().map(|s| s.clone())) {
            return live;
        }
        SettingsState::from_store(&self.deps.session_store.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn study_date(&self) -> String {
        get_study_date_string(self.now(), self.settings.day_reset_hour as u32)
    }

    fn with_state<F: FnOnce(&mut TimerState)>(&self, f: F) {
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard.timer);
    }

    // ------------------------------------------------------------- bootstrap

    fn bootstrap(&mut self) {
        self.load_subjects();
        self.refresh_stats();
        if let Some(snapshot) = TimerSessionStore::load(&self.deps.session_store) {
            let restored = self.restore(snapshot);
            if self.completed_offline {
                self.completed_offline = false;
                self.ring_alarm();
            }
            if !restored {
                self.probe_remote_activity();
            }
        } else {
            self.probe_remote_activity();
        }
        self.booted = true;
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer_booted = true;
    }

    fn run(&mut self, rx: Receiver<TimerCmd>) {
        let mut next_stats = Instant::now() + StdDuration::from_secs(30);
        let mut next_day = Instant::now() + StdDuration::from_secs(20);
        let mut next_remote = Instant::now() + StdDuration::from_secs(60);
        loop {
            match rx.recv_timeout(StdDuration::from_millis(250)) {
                Ok(TimerCmd::Shutdown) => break,
                Ok(cmd) => self.handle(cmd),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            self.tick();
            // A Pod has an exact deadline; wait on it or the next background
            // poll instead of burning a frame-rate wakeup on this worker. The
            // worker also resolves a failed post so the shared clock can't
            // remain stuck at a frozen target while the alarm sounds.
            if let Some(delay) = self.pomodoro_wake_delay().or_else(|| self.wake_signal_delay()) {
                let now = Instant::now();
                let wait = delay.min(next_stats.saturating_duration_since(now))
                    .min(next_day.saturating_duration_since(now))
                    .min(next_remote.saturating_duration_since(now))
                    .min(StdDuration::from_millis(200));
                match rx.recv_timeout(wait) {
                    Ok(TimerCmd::Shutdown) => break,
                    Ok(cmd) => self.handle(cmd),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
                self.tick();
                self.persist_pending_focus();
            }
            let now = Instant::now();
            // Server truth is polled, never inferred from clock drift.
            if now >= next_stats {
                let running = self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.is_running;
                if !running && self.booted {
                    self.refresh_stats();
                }
                let interval = if self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.remote_active {
                    StdDuration::from_secs(20)
                } else {
                    StdDuration::from_secs(30)
                };
                next_stats = Instant::now() + interval;
            }
            if now >= next_day {
                self.check_day_rollover();
                next_day = Instant::now() + StdDuration::from_secs(20);
            }
            // Is the phone still studying? Clear the badge first so a session
            // that ended does not leave it on screen forever.
            if now >= next_remote {
                let running = self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.is_running;
                if !running {
                    self.with_state(|s| s.remote_active = false);
                    self.probe_remote_activity();
                }
                next_remote = Instant::now() + StdDuration::from_secs(60);
            }
        }
    }

    /// Port of `_tick`: folds the live segment (or rest) into the elapsed
    /// counters so the shared state the UI reads always matches the clock.
    fn tick(&mut self) {
        self.tick_at(self.now());
    }

    /// Called only after restore or timer commands; deliberately not from the
    /// background loop, because it must not resurrect an entry the user stopped.
    fn persist_pending_focus(&mut self) {
        let pending = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let t = &guard.timer;
            t.is_pomodoro() && t.is_running && !t.busy && t.has_session()
        };
        if pending {
            self.save_snapshot();
        }
    }

    fn wake_signal_delay(&self) -> Option<StdDuration> {
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let t = &mut guard.timer;
        if !t.is_pomodoro() || t.busy {
            return None;
        }
        if t.is_running {
            if t.session_elapsed_ms < t.focus_target_ms {
                return None;
            }
            if self.overrun_posted {
                return None;
            }
            // A late wakeup may have happened after the boot sync. Retry
            // through the offline queue; the start + subject guard keeps the
            // retry idempotent if the first response was lost.
            Some(StdDuration::from_millis(250))
        } else {
            t.is_resting.then_some(StdDuration::from_millis(250))
        }
    }

    fn tick_at(&mut self, now: DateTime<Local>) {
        let (mode, running, resting) = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let t = &mut guard.timer;
            let (mode, running, resting) = (t.mode, t.is_running, t.is_resting);
            if mode != TimerMode::Pomodoro {
                self.tick_stopwatch(t, now);
                return;
            }
            let delta = if running {
                t.segment_start_at.map(|s| (now - s).num_milliseconds()).unwrap_or(-1)
            } else if resting {
                t.rest_start_at.map(|s| (now - s).num_milliseconds()).unwrap_or(-1)
            } else {
                -1
            };
            if delta < 0 {
                return;
            }
            if running {
                let raw = t.accumulated_ms + delta;
                if raw < t.focus_target_ms {
                    t.session_elapsed_ms = raw;
                    t.focus_ceiling_ms = t.focus_target_ms;
                    return;
                }
                // Commit only up to the ceiling. Keep the segment anchor so
                // completion uses the exact scheduled end, not the wake time.
                t.session_elapsed_ms = raw.min(t.focus_target_ms);
            } else if resting {
                let raw = t.accumulated_rest_ms + delta;
                if raw < t.break_target_ms {
                    t.session_rest_ms = raw;
                    return;
                }
                t.session_rest_ms = t.break_target_ms;
            } else {
                return;
            }
            (mode, running, resting)
        };
        if mode == TimerMode::Pomodoro && running && !resting {
            self.complete_focus(true);
        } else if mode == TimerMode::Pomodoro && resting {
            self.finish_break(false);
        }
    }

    fn tick_stopwatch(&self, t: &mut TimerState, now: DateTime<Local>) {
        if t.is_resting {
            if let Some(rest_start) = t.rest_start_at {
                let delta = (now - rest_start).num_milliseconds();
                if delta > 0 {
                    t.session_rest_ms = t.accumulated_rest_ms + delta;
                }
            }
            return;
        }
        if !t.is_running {
            return;
        }
        let Some(segment_start) = t.segment_start_at else { return; };
        let delta = (now - segment_start).num_milliseconds();
        if delta < 0 {
            return;
        }
        t.session_elapsed_ms = t.accumulated_ms + delta;
    }

    /// How soon the worker must next look at an active Pod. Until focus has
    /// expired this sleeps to the deadline plus a small scheduling pad. Once
    /// it has expired, or during a local break, poll at a low fixed cadence
    /// while keeping the automated post guarded by `overrun_posted`.
    fn pomodoro_wake_delay(&self) -> Option<StdDuration> {
        let now = self.now();
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let t = &guard.timer;
        if t.busy || !t.is_pomodoro() {
            return None;
        }
        if t.is_running {
            let left = t.focus_target_ms - t.accumulated_ms;
            let at = t.segment_start_at.map(|s| s + chrono::Duration::milliseconds(left))?;
            if now < at {
                return (at - now).to_std().ok().map(|d| d + StdDuration::from_millis(15));
            }
        } else if t.is_resting {
            let at = t.rest_start_at.map(|s| s + chrono::Duration::milliseconds(t.break_target_ms - t.accumulated_rest_ms))?;
            if now < at {
                return (at - now).to_std().ok().map(|d| d + StdDuration::from_millis(15));
            }
        }
        Some(StdDuration::from_millis(250))
    }

    fn ring_alarm(&self) {
        let Some(wake) = &self.deps.wake else { return; };
        let settings = wake.settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (subject, break_minutes) = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let t = &guard.timer;
            (t.current_subject.as_ref().map(|s| s.title.clone()), (t.break_target_ms / 60_000).max(1))
        };
        alarm::focus_complete(
            settings.alarm_sound,
            settings.alarm_sound_enabled,
            settings.alarm_notification_enabled,
            wake.ctx.clone(),
            subject,
            break_minutes,
        );
    }

    fn handle(&mut self, cmd: TimerCmd) {
        match cmd {
            TimerCmd::StepOutForBreak => {
                // Window close: leave the local break on disk directly. Do not
                // clear the snapshot or make another stop request.
                self.save_snapshot();
            }
            TimerCmd::Start => self.start(),
            TimerCmd::Pause => self.pause(),
            TimerCmd::Stop => self.stop(),
            TimerCmd::EndFocus => self.complete_focus(false),
            TimerCmd::EndBreak => self.finish_break(true),
            TimerCmd::DismissChime => alarm::stop(),
            TimerCmd::SelectSubject(id) => self.select_subject(id),
            TimerCmd::CreateSubject(title) => self.create_subject(title),
            TimerCmd::RefreshStats => {
                self.refresh_stats();
            }
            TimerCmd::ApplySettings { day_reset_hour, language, timezone } => {
                self.apply_settings(day_reset_hour, language, timezone)
            }
            TimerCmd::ApplyTimerSettings(next) => self.apply_engine_settings(next),
            TimerCmd::ClearNotice => self.with_state(|s| s.clear_notice()),
            TimerCmd::ProbeRemote => self.probe_remote_activity(),
            TimerCmd::Shutdown => {}
        }
    }

    // -------------------------------------------------------------- subjects

    /// Create a subject on YPT, reload the list and select it. Runs on the
    /// timer thread; the UI only sends the command and reads the notice.
    fn create_subject(&self, title: String) {
        let title = title.trim();
        if title.is_empty() {
            return;
        }
        // A subject must exist on YPT (the phone reads the same list), so
        // creation is skipped entirely while offline — there is no honest
        // local fallback for it.
        let use_offline = self.shared.lock().unwrap_or_else(|e| e.into_inner()).offline.wants_offline();
        if use_offline {
            self.with_state(|t| {
                t.notice = Some("Subjects need the internet. Turn off offline mode, then add it.".into())
            });
            return;
        }
        let colors = crate::utils::color::DEFAULT_SUBJECT_COLORS;
        let pick = rand::seq::SliceRandom::choose(colors, &mut rand::thread_rng())
            .copied()
            .unwrap_or(0xFFA78BFA) as i64;
        match self.deps.subjects.create_subject(title, pick) {
            Ok(created) => {
                self.load_subjects();
                self.select_subject(created.id);
                self.refresh_stats();
            }
            Err(e) => {
                let msg = match e {
                    crate::api::ApiError::Decode(m) => m,
                    other => tr_msg("subject_create_failed", None, Some("Falha ao criar matéria")) + &format!(" ({other})"),
                };
                self.with_state(|t| t.notice = Some(msg));
            }
        }
    }

    fn load_subjects(&self) {
        let result = self.deps.subjects.fetch_subjects_data(
            &self.settings.selected_language,
            &self.settings.timezone,
            crate::constants::DEFAULT_VERSION as i64,
        );
        if result.subjects.is_empty() {
            return; // Offline: keep whatever the cache returned last launch.
        }
        let mut subjects = result.subjects;
        subjects.sort_by_key(|s| s.order);
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let current = guard.timer.current_subject.clone();
        let selected = Self::resolve_subject(current, &subjects);
        guard.timer.subjects = subjects;
        if let Some(sel) = selected {
            guard.timer.current_subject = Some(sel);
        }
    }

    fn resolve_subject(
        current: Option<SubjectModel>,
        subjects: &[SubjectModel],
    ) -> Option<SubjectModel> {
        if subjects.is_empty() {
            return None;
        }
        if let Some(current) = current {
            for s in subjects {
                if s.id == current.id {
                    return Some(s.clone());
                }
            }
        }
        subjects.first().cloned()
    }

    fn select_subject(&self, id: i64) {
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if guard.timer.is_running || guard.timer.is_resting {
            return;
        }
        if let Some(subject) = guard.timer.subjects.iter().find(|s| s.id == id) {
            guard.timer.current_subject = Some(subject.clone());
        }
    }

    // ----------------------------------------------------------------- stats

    fn refresh_stats(&self) -> bool {
        // Offline mode keeps local numbers; nothing to poll for.
        if self.shared.lock().unwrap_or_else(|e| e.into_inner()).offline.wants_offline() {
            return false;
        }
        let date = self.study_date();
        let dl = match self.deps.timer.fetch_daily_log_dl_with_reset(
            None,
            self.settings.day_reset_hour as u32,
        ) {
            Ok(dl) => dl,
            Err(_) => return false, // Keep the previous numbers instead of flashing zeros.
        };
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let known = guard.timer.subjects.clone();
        guard.timer.stats = DailyStats::from_daily_log(
            dl.as_ref(),
            &date,
            &known,
        );
        guard.timer.last_study_date = date;
        true
    }

    /// Detects an open session started on another device so the UI can say so.
    /// Read-only on purpose: mirroring a remote session would double count.
    fn probe_remote_activity(&self) {
        if self.shared.lock().unwrap_or_else(|e| e.into_inner()).offline.wants_offline() {
            return;
        }
        let Ok(Some(dl)) = self.deps.timer.fetch_daily_log_dl(None) else { return; };
        let Some(sessions) = dl.get("ls").and_then(Value::as_array) else { return; };
        let Some(last) = sessions.last() else { return; };
        let Some(start_raw) = last.get("st").and_then(Value::as_str) else { return; };
        let Ok(start) = DateTime::parse_from_rfc3339(start_raw) else { return; };
        let ms = last.get("sm").and_then(Value::as_i64).unwrap_or(0);
        if ms <= 0 {
            return;
        }
        let start = start.with_timezone(&Local);
        let end = start + chrono::Duration::milliseconds(ms);
        let still_open = (self.now() - end).num_seconds().abs() < 45;
        if still_open {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.timer.remote_active = true;
        }
    }

    fn check_day_rollover(&self) {
        let current = self.study_date();
        {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if guard.timer.last_study_date.is_empty() || guard.timer.last_study_date == current {
                return;
            }
        }
        // Fetch the new day's totals first; only fall back to an empty day when
        // the request fails (instead of blanking the panel before the fetch).
        if !self.refresh_stats() {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.timer.last_study_date = current.clone();
            guard.timer.stats = DailyStats::empty(&current);
        }
        self.load_subjects();
    }

    // -------------------------------------------------------------- session

    /// Returns false when the snapshot is stale and was discarded.
    fn restore(&mut self, snapshot: TimerSessionSnapshot) -> bool {
        let now = self.now();
        // A snapshot older than a day must not resurrect a session and inflate
        // reported study time (the store filters by wall clock; this also
        // guards the injectable clock and any hand-edited state file).
        let stale = match snapshot.saved_at_dt() {
            Some(saved_at) => now.signed_duration_since(saved_at) > chrono::Duration::hours(24),
            None => true,
        };
        if stale {
            self.clear_snapshot();
            return false;
        }
        if snapshot.mode() == TimerMode::Pomodoro {
            return self.restore_pomodoro(&snapshot);
        }
        let subject = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            Self::find_subject(&guard.timer.subjects, snapshot.subject_id, &snapshot.subject_title)
                .or_else(|| guard.timer.current_subject.clone())
        };

        let mut elapsed = snapshot.accumulated_ms;
        if !snapshot.is_resting {
            if let Some(start) = snapshot.segment_start() {
                let delta = (now - start).num_milliseconds();
                if delta > 0 {
                    elapsed += delta;
                }
            }
        }
        let mut rest = snapshot.session_rest_ms;
        if snapshot.is_resting {
            if let Some(start) = snapshot.rest_start() {
                let delta = (now - start).num_milliseconds();
                if delta > 0 {
                    rest += delta;
                }
            }
        }

        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let t = &mut guard.timer;
        // A recorded Stopwatch snapshot is authoritative even if the app was
        // last left in Pomodoro Ready before the crash.
        t.mode = TimerMode::Stopwatch;
        t.focus_ceiling_ms = 0;
        t.is_running = !snapshot.is_resting;
        t.is_resting = snapshot.is_resting;
        t.segment_start_at = if snapshot.is_resting { None } else { snapshot.segment_start() };
        t.accumulated_ms = snapshot.accumulated_ms;
        t.session_elapsed_ms = elapsed;
        t.session_rest_ms = rest;
        t.rest_start_at = if snapshot.is_resting { snapshot.rest_start() } else { None };
        if let Some(subject) = subject {
            t.current_subject = Some(subject);
        }
        t.segment_base_ms = snapshot.accumulated_ms;
        t.last_synced_ms = snapshot.accumulated_ms;
        t.accumulated_rest_ms = snapshot.session_rest_ms;
        true
    }

    fn find_subject(
        subjects: &[SubjectModel],
        id: i64,
        title: &str,
    ) -> Option<SubjectModel> {
        subjects.iter().find(|s| s.id == id).cloned().or_else(|| {
            subjects.iter().find(|s| s.title == title).cloned()
        })
    }

    fn save_snapshot(&self) {
        let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let t = &guard.timer;
        let Some(subject) = t.current_subject.as_ref() else { return; };
        if !t.has_session() {
            return;
        }
        let snapshot = TimerSessionSnapshot {
            subject_id: subject.id,
            subject_title: subject.title.clone(),
            segment_start_at: if t.is_running {
                t.segment_start_at.map(|d| d.timestamp_millis())
            } else {
                None
            },
            accumulated_ms: t.accumulated_ms,
            is_resting: t.is_resting,
            rest_start_at: if t.is_resting {
                t.rest_start_at.map(|d| d.timestamp_millis())
            } else {
                None
            },
            session_rest_ms: t.session_rest_ms,
            saved_at: self.now().timestamp_millis(),
            mode: Some(t.mode),
            focus_target_ms: (t.mode == TimerMode::Pomodoro).then_some(t.focus_target_ms),
            break_target_ms: (t.mode == TimerMode::Pomodoro).then_some(t.break_target_ms),
        };
        drop(guard);
        TimerSessionStore::save(&self.deps.session_store, &snapshot);
    }

    fn clear_snapshot(&self) {
        TimerSessionStore::clear(&self.deps.session_store);
    }

    fn start(&mut self) {
        {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if guard.timer.is_running || guard.timer.busy {
                return;
            }
            if guard.timer.current_subject.is_none() {
                return;
            }
            if guard.timer.is_pomodoro() && guard.timer.is_resting {
                guard.timer.busy = false;
                return;
            }
            if guard.timer.is_pomodoro() && guard.timer.session_elapsed_ms > 0 {
                guard.timer.busy = false;
                return;
            }
            if !guard.timer.is_pomodoro()
                && guard.timer.session_elapsed_ms == 0
                && self.live_timer_defaults().timer_mode == TimerMode::Pomodoro
            {
                guard.timer.busy = false;
                return;
            }
            // Reserve the start before the network call. A double click must
            // not post two starts (YPT start can block for the full timeout).
            guard.timer.busy = true;
        }
        let now = self.now();
        let was_resting = self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.is_resting;
        let (subject_title, subject_id) = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let Some(subject) = guard.timer.current_subject.clone() else {
                self.with_state(|t| t.busy = false);
                return;
            };
            (subject.title, subject.id)
        };

        // Offline mode (or a pending queue) skips the API entirely: the clock
        // starts locally and the stop is queued with its real times. Otherwise
        // mirrors `.timeout(8s, onTimeout: (ok:false, message:null))`: a
        // timeout yields no notice, an explicit refusal surfaces the message.
        let should_rest = self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.is_resting && !self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.is_pomodoro();
        if should_rest {
            self.post_rest(now);
        }
        let offline = self.shared.lock().unwrap_or_else(|e| e.into_inner()).offline.wants_offline();
        let failure: Option<String> = if offline {
            None
        } else {
            match self
                .deps
                .timer
                .start_study(&subject_title, subject_id, now)
            {
                TimerStartResult { ok: true, .. } => None,
                TimerStartResult { ok: false, message } => message,
            }
        };

        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let t = &mut guard.timer;
        let idle = t.is_pomodoro() && !t.is_resting && t.session_elapsed_ms == 0 && !t.is_running;
        if t.is_pomodoro() || (idle && self.live_timer_defaults().timer_mode == TimerMode::Pomodoro) {
            // Latch the current saved defaults exactly once for a new focus.
            let latest = self.live_timer_defaults();
            t.mode = TimerMode::Pomodoro;
            t.focus_target_ms = latest.focus_minutes.clamp(1, 360) * 60_000;
            t.break_target_ms = latest.break_minutes.clamp(1, 180) * 60_000;
            self.settings.timer_mode = TimerMode::Pomodoro;
            self.settings.focus_minutes = latest.focus_minutes;
            self.settings.break_minutes = latest.break_minutes;
        }
        t.focus_ceiling_ms = if t.is_pomodoro() { t.focus_target_ms } else { 0 };
        self.overrun_posted = false;
        let session_elapsed = if t.is_pomodoro() && !was_resting { 0 } else { t.session_elapsed_ms };
        t.accumulated_rest_ms = 0;
        t.busy = false;
        t.is_running = true;
        t.is_resting = false;
        t.segment_start_at = Some(now);
        t.rest_start_at = None;
        t.session_rest_ms = 0;
        t.accumulated_ms = session_elapsed;
        t.session_elapsed_ms = session_elapsed;
        t.segment_base_ms = session_elapsed;
        // A session of our own means this device is the active one.
        t.remote_active = false;
        t.notice = match failure {
            Some(f) if f.is_empty() => Some(START_EMPTY_NOTICE.to_string()),
            Some(f) => Some(format!("YPT: {f}")),
            None => None,
        };
        drop(guard);
        self.save_snapshot();
    }

    fn pause(&mut self) {
        {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.timer.is_running || guard.timer.busy || guard.timer.is_pomodoro() {
                return;
            }
        }
        self.with_state(|s| s.busy = true);
        self.sync_segment();
        let now = self.now();

        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let t = &mut guard.timer;
        let elapsed_now = Self::computed_elapsed(t, now);
        t.accumulated_rest_ms = 0;
        t.busy = false;
        t.is_running = false;
        t.is_resting = true;
        t.segment_start_at = None;
        t.rest_start_at = Some(now);
        t.session_rest_ms = 0;
        t.session_elapsed_ms = elapsed_now;
        t.accumulated_ms = elapsed_now;
        drop(guard);
        self.save_snapshot();
    }

    fn stop(&mut self) {
        let (running, resting, mode, target) = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let t = &mut guard.timer;
            if t.busy {
                return;
            }
            if t.is_pomodoro() && t.is_resting && t.break_target_ms == 0 {
                t.is_resting = false;
                t.rest_start_at = None;
                t.session_rest_ms = 0;
                t.accumulated_rest_ms = 0;
                t.notice = None;
                return;
            }
            (t.is_running, t.is_resting, t.mode, t.focus_target_ms)
        };
        if mode == TimerMode::Pomodoro && resting {
            self.dismiss_pod();
            return;
        }
        if mode == TimerMode::Pomodoro && !running {
            return;
        }
        if mode == TimerMode::Pomodoro {
            let overdue = {
                let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                let t = &guard.timer;
                Self::computed_elapsed(t, self.now()) >= t.focus_target_ms
            };
            if overdue {
                // Deadline already passed without a tick: finalise at the
                // ceiling once (natural completion starts the local break).
                self.tick_at(self.now());
                return;
            }
        }
        self.with_state(|s| s.busy = true);
        alarm::stop();
        if running {
            if mode == TimerMode::Pomodoro {
                // The cached 250 ms tick can lag: an early Stop saves the real
                // wall-clock span, clamped to the focus ceiling.
                let elapsed = {
                    let t = self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.clone();
                    Self::computed_elapsed(&t, self.now()).min(t.focus_target_ms)
                };
                self.with_state(|t| t.session_elapsed_ms = elapsed);
            }
            self.sync_segment();
        } else if resting && mode != TimerMode::Pomodoro {
            self.post_rest(self.now());
        }

        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let t = &mut guard.timer;
        t.accumulated_rest_ms = 0;
        t.busy = false;
        t.is_running = false;
        t.is_resting = false;
        t.segment_start_at = None;
        t.rest_start_at = None;
        t.session_rest_ms = 0;
        t.session_elapsed_ms = 0;
        t.accumulated_ms = 0;
        t.last_synced_ms = 0;
        t.segment_base_ms = 0;
        t.remote_active = false;
        t.focus_ceiling_ms = 0;
        // Stop closes a block; a new one latches saved defaults when started.
        t.notice = None;
        drop(guard);
        self.clear_snapshot();
        self.refresh_stats();
    }

    /// Persisted clock restart for a Pod. A remembered break never asks YPT to
    /// save study time. A remembered focus is saved once, at its original end.
    fn restore_pomodoro(&mut self, snapshot: &TimerSessionSnapshot) -> bool {
        let subject = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            Self::find_subject(&guard.timer.subjects, snapshot.subject_id, &snapshot.subject_title)
                .or_else(|| guard.timer.current_subject.clone())
        };
        let focus_target = snapshot.focus_target_ms().clamp(1 * 60_000, 360 * 60_000);
        let break_target = snapshot.break_target_ms().clamp(1 * 60_000, 180 * 60_000);
        let now = self.now();
        if snapshot.is_resting {
            let start = snapshot.rest_start();
            let elapsed = start.map(|s| {
                let delta = (now - s).num_milliseconds().max(0);
                (snapshot.session_rest_ms.saturating_add(delta)).min(break_target)
            }).unwrap_or(0);
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let t = &mut guard.timer;
            t.mode = TimerMode::Pomodoro;
            t.is_running = false;
            t.is_resting = elapsed < break_target && start.is_some();
            t.rest_start_at = if t.is_resting { start } else { None };
            t.accumulated_rest_ms = snapshot.session_rest_ms.max(0);
            t.session_rest_ms = elapsed;
            t.focus_target_ms = focus_target;
            t.break_target_ms = break_target;
            t.focus_ceiling_ms = 0;
            if let Some(subject) = subject.clone() { t.current_subject = Some(subject); }
            drop(guard);
            if !self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.is_resting {
                self.clear_snapshot();
            }
            return self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.is_resting
                || subject.is_some();
        }
        let Some(start) = snapshot.segment_start() else {
            self.clear_snapshot();
            return false;
        };
        let elapsed = snapshot.accumulated_ms.max(0)
            .saturating_add((now - start).num_milliseconds().max(0));
        if elapsed < focus_target {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let t = &mut guard.timer;
            t.mode = TimerMode::Pomodoro;
            t.is_running = true;
            t.is_resting = false;
            t.segment_start_at = Some(start);
            t.accumulated_ms = snapshot.accumulated_ms.max(0);
            t.segment_base_ms = snapshot.accumulated_ms.max(0);
            t.last_synced_ms = snapshot.accumulated_ms.max(0);
            t.session_elapsed_ms = elapsed;
            t.focus_target_ms = focus_target;
            t.break_target_ms = break_target;
            t.focus_ceiling_ms = focus_target;
            if let Some(subject) = subject { t.current_subject = Some(subject); }
            return true;
        }
        // Do not resume a late counted segment. Post only the unsynced slice
        // up to the focus deadline (no time for the time spent closed), then
        // leave a permanent snapshot of the still-relevant break.
        let end = start + chrono::Duration::milliseconds(focus_target);
        if let Some(subject) = subject {
            let unsynced = focus_target.saturating_sub(snapshot.accumulated_ms.max(0));
            let mut recorded = true;
            if unsynced > 0 {
                if self.shared.lock().unwrap_or_else(|e| e.into_inner()).offline.wants_offline() {
                    self.deps.offline.enqueue_session(subject.id, &subject.title, start, end, unsynced);
                    self.with_state(|t| t.notice = Some(OFFLINE_NOTICE.to_string()));
                } else {
                    match self.deps.timer.stop_study(&subject.title, subject.id, end, unsynced, start) {
                        Ok(Some(_)) => { self.refresh_stats(); }
                        _ => {
                            self.deps.offline.enqueue_session(subject.id, &subject.title, start, end, unsynced);
                            self.with_state(|t| t.notice = Some(OFFLINE_NOTICE.to_string()));
                            recorded = false;
                        }
                    }
                }
            }
            if !recorded {
                // The whole focus block is owned by the offline queue after a
                // failed/lost response. A fresh boot must not post it a second
                // time; the queue alone retries with the server duplicate guard.
                self.clear_snapshot();
                self.completed_offline = false;
                return false;
            }
            let break_end = end + chrono::Duration::milliseconds(break_target);
            if now < break_end {
                // Never call the mutating restore recursively here: the first
                // completed block has already been posted at its ceiling.
                let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                let t = &mut guard.timer;
                t.mode = TimerMode::Pomodoro;
                t.is_running = false;
                t.is_resting = true;
                t.segment_start_at = None;
                t.rest_start_at = Some(end);
                t.session_rest_ms = (now - end).num_milliseconds().max(0).min(break_target);
                t.accumulated_rest_ms = 0;
                t.focus_target_ms = focus_target;
                t.break_target_ms = break_target;
                t.focus_ceiling_ms = 0;
                t.current_subject = Some(subject);
                drop(guard);
                self.completed_offline = true;
                self.save_snapshot();
                return true;
            }
        }
        self.clear_snapshot();
        false
    }

    /// Leave focus in either direction. Natural completion snaps to the target,
    /// never to a late polling wakeup; an early finish saves the actual span.
    fn complete_focus(&mut self, natural: bool) {
        {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.timer.is_pomodoro() || !guard.timer.is_running || guard.timer.busy {
                return;
            }
        }
        self.with_state(|s| s.busy = true);
        let now = self.now();
        let (target, rest_target, segment_start) = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let t = &guard.timer;
            (t.focus_target_ms, t.break_target_ms, t.segment_start_at)
        };
        let end = if natural {
            segment_start.map(|s| s + chrono::Duration::milliseconds(target)).unwrap_or(now)
        } else {
            now
        };
        self.sync_at(end, natural && !self.overrun_posted);
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let t = &mut guard.timer;
        t.busy = false;
        t.is_running = false;
        t.is_resting = true;
        t.segment_start_at = None;
        t.rest_start_at = Some(now);
        t.accumulated_rest_ms = 0;
        t.session_rest_ms = 0;
        t.break_target_ms = rest_target;
        t.focus_target_ms = target;
        t.focus_ceiling_ms = 0;
        t.session_elapsed_ms = 0;
        t.accumulated_ms = 0;
        t.segment_base_ms = 0;
        t.last_synced_ms = 0;
        t.remote_active = false;
        drop(guard);
        self.save_snapshot();
        self.refresh_stats();
        if natural {
            self.ring_alarm();
        }
    }

    /// A Pomodoro break is local; it is never sent as YPT study or rest time.
    fn finish_break(&mut self, early: bool) {
        self.dismiss_pod();
        if early {
            self.with_state(|t| t.notice = Some("Break ended early. Ready for another focus block.".into()));
        }
    }

    /// The only way a break ends, whether by clock, user Skip, window close or
    /// sign-out. Keeping the original `focus_target_ms` matters for a break
    /// restored after sign-out: its focus entry is already resolved at the ceiling.
    fn dismiss_pod(&mut self) {
        let can_finish = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.timer.is_pomodoro() && guard.timer.is_resting && !guard.timer.busy
        };
        if !can_finish { return; }
        if let Some(wake) = &self.deps.wake {
            wake.ctx.memory_mut(|m| m.data.remove_temp::<Option<AlarmSound>>(alarm::pod_snooze_id()));
        }
        alarm::stop();
        let latest = self.live_timer_defaults();
        let mode = latest.timer_mode;
        let focus_ms = latest.focus_minutes.clamp(1, 360) * 60_000;
        let break_ms = latest.break_minutes.clamp(1, 180) * 60_000;
        self.with_state(|t| {
            t.is_running = false;
            t.is_resting = false;
            t.rest_start_at = None;
            t.session_rest_ms = 0;
            t.accumulated_rest_ms = 0;
            t.remote_active = false;
            t.mode = mode;
            t.focus_target_ms = focus_ms;
            t.break_target_ms = break_ms;
            t.focus_ceiling_ms = 0;
            t.session_elapsed_ms = 0;
        });
        self.overrun_posted = false;
        self.clear_snapshot();
    }

    fn computed_elapsed(t: &TimerState, now: DateTime<Local>) -> i64 {
        if t.is_running {
            if let Some(start) = t.segment_start_at {
                let delta = (now - start).num_milliseconds();
                if delta > 0 {
                    return t.accumulated_ms + delta;
                }
            }
        }
        t.session_elapsed_ms.max(t.accumulated_ms)
    }

    /// Pushes the segment that has not reached YPT yet. On failure the segment
    /// is queued and marked "known" locally, so the queue is the single owner of
    /// that time and the UI never counts it twice.
    fn sync_segment(&mut self) {
        self.sync_at(self.now(), false);
    }


    fn sync_at(&mut self, now: DateTime<Local>, force_full: bool) {
        if self.syncing {
            return;
        }
        let (start, elapsed, segment_ms, subject) = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let t = &guard.timer;
            let start = match t.segment_start_at {
                Some(s) => s,
                None => return,
            };
            let subject = match t.current_subject.clone() {
                Some(s) => s,
                None => return,
            };
            // Count the last slice even if it is zero: acknowledge that the
            // whole prepared target has been accounted for. Never send past it.
            let elapsed = if force_full {
                t.focus_ceiling_ms
            } else {
                let computed = Self::computed_elapsed(t, now);
                if t.is_pomodoro() && t.focus_ceiling_ms > 0 {
                    computed.min(t.focus_ceiling_ms)
                } else {
                    computed
                }
            };
            let segment_ms = if force_full {
                (elapsed - t.segment_base_ms).max(0)
            } else {
                elapsed - t.segment_base_ms
            };
            (start, elapsed, segment_ms, subject)
        };
        if segment_ms <= 0 {
            if force_full {
                self.with_state(|t| t.last_synced_ms = elapsed);
            }
            return;
        }

        // Offline mode: nothing leaves the device. The stop goes into the
        // queue with its real timestamps; the replay sends it (and any older
        // queued days) once the internet is back.
        if self.shared.lock().unwrap_or_else(|e| e.into_inner()).offline.wants_offline() {
            let stop_at = start + chrono::Duration::milliseconds(segment_ms);
            self.deps.offline.enqueue_session(
                subject.id,
                &subject.title,
                start,
                stop_at,
                segment_ms,
            );
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.timer.last_synced_ms = elapsed;
            if force_full {
                self.overrun_posted = true;
            }
            return;
        }

        self.syncing = true;
        let stop_at = start + chrono::Duration::milliseconds(segment_ms);
        let outcome = self.deps.timer.stop_study(
            &subject.title,
            subject.id,
            stop_at,
            segment_ms,
            start,
        );
        self.syncing = false;

        match outcome {
            Ok(Some(res)) => {
                let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                guard.timer.last_synced_ms = elapsed;
                let known = guard.timer.subjects.clone();
                let base = guard.timer.stats.clone();
                guard.timer.stats = Self::stats_from_response(&base, &res, subject, segment_ms, &known);
            }
            _ => {
                // Network failure or rejection: queue it (server copy wins on replay).
                self.deps.offline.enqueue_session(
                    subject.id,
                    &subject.title,
                    start,
                    stop_at,
                    segment_ms,
                );
                self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.last_synced_ms = elapsed;
                self.with_state(|s| s.notice = Some(OFFLINE_NOTICE.to_string()));
            }
        }
        if force_full {
            self.overrun_posted = true;
        }
    }

    fn stats_from_response(
        base: &DailyStats,
        res: &Value,
        subject: SubjectModel,
        segment_ms: i64,
        known: &[SubjectModel],
    ) -> DailyStats {
        if let Some(dl) = res.get("dl") {
            if dl.is_object() {
                return DailyStats::from_daily_log(Some(dl), &base.date, known);
            }
        }
        // No totals in the response: keep the existing day's numbers and bump
        // the current subject's row, rather than wiping every other subject.
        base.with_live_delta(Some(subject.id), Some(&subject.title), segment_ms)
    }

    fn post_rest(&self, until: DateTime<Local>) {
        let start = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            match guard.timer.rest_start_at {
                Some(s) => s,
                None => return,
            }
        };
        // Compute the span from the timestamps: `session_rest_ms` is refreshed
        // by the 250 ms tick and can lag behind `until` (e.g. on Stop).
        let rest_ms = (until - start).num_milliseconds();
        if rest_ms < 5000 {
            return;
        }
        let _ = self.deps.timer.record_rest(start, until, rest_ms);
    }

    fn apply_settings(&mut self, day_reset_hour: i64, language: String, timezone: String) {
        let reset_changed = self.settings.day_reset_hour != day_reset_hour;
        self.settings.day_reset_hour = day_reset_hour;
        if self.settings.selected_language != language || self.settings.timezone != timezone {
            self.settings.selected_language = language;
            self.settings.timezone = timezone;
            self.load_subjects();
        }
        if reset_changed {
            self.check_day_rollover();
        }
        let current = self.study_date();
        self.with_state(|s| s.last_study_date = current);
    }

    fn apply_engine_settings(&mut self, next: SettingsState) {
        self.settings = next;
        let (idle, _active_mode, active_focus, active_break) = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let t = &guard.timer;
            (!t.is_running && !t.is_resting && t.session_elapsed_ms == 0 && !t.busy,
             t.mode, t.focus_target_ms, t.break_target_ms)
        };
        let focus = self.settings.focus_minutes.clamp(1, 360) * 60_000;
        let pause = self.settings.break_minutes.clamp(1, 180) * 60_000;
        let mode = self.settings.timer_mode;
        self.with_state(|t| {
            if t.is_pomodoro() {
                t.focus_target_ms = active_focus;
                t.break_target_ms = active_break;
                // Mode or durations edited during a running block take effect
                // on the next transition, never mid-block.
                if idle {
                    t.mode = mode;
                    t.focus_target_ms = focus;
                    t.break_target_ms = pause;
                    t.focus_ceiling_ms = 0;
                }
            } else if idle {
                t.mode = mode;
                t.focus_target_ms = focus;
                t.break_target_ms = pause;
                t.focus_ceiling_ms = 0;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repositories::subject::{SubjectFetchResult, SubjectsApi};
    use crate::repositories::timer::{TimerApi, TimerStartResult};
    use crate::store::Store;

    fn fixed_now() -> DateTime<Local> {
        DateTime::parse_from_rfc3339("2026-01-15T12:00:00+00:00")
            .unwrap()
            .with_timezone(&Local)
    }

    struct FakeTimerApi;

    impl TimerApi for FakeTimerApi {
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
            Ok(None)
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
            _: chrono::Duration,
        ) -> bool {
            false
        }
    }

    struct FakeSubjectsApi;

    impl SubjectsApi for FakeSubjectsApi {
        fn fetch_subjects_data(&self, _: &str, _: &str, _: i64) -> SubjectFetchResult {
            SubjectFetchResult {
                subjects: vec![],
                today_total_ms: 0,
                today_rest_ms: 0,
            }
        }
    }

    fn controller() -> (TimerController, Arc<Mutex<Shared>>) {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let store = Arc::new(Mutex::new(Store::in_memory()));
        let api: Arc<dyn TimerApi> = Arc::new(FakeTimerApi);
        let deps = Arc::new(TimerDeps {
            timer: api.clone(),
            subjects: Arc::new(FakeSubjectsApi),
            offline: Arc::new(OfflineSyncRepository::new(api, store.clone())),
            session_store: store,
            wake: None,
        });
        let (tx, _rx) = std::sync::mpsc::channel();
        let ctrl = TimerController::new(
            shared.clone(),
            deps,
            SettingsState::default(),
            Some(fixed_now),
            tx,
        );
        (ctrl, shared)
    }

    fn snapshot(
        saved_at: DateTime<Local>,
        segment_start: Option<DateTime<Local>>,
    ) -> TimerSessionSnapshot {
        TimerSessionSnapshot {
            subject_id: 1,
            subject_title: "Math".into(),
            mode: Some(TimerMode::Stopwatch),
            focus_target_ms: None,
            break_target_ms: None,
            segment_start_at: segment_start.map(|d| d.timestamp_millis()),
            accumulated_ms: 0,
            is_resting: false,
            rest_start_at: None,
            session_rest_ms: 0,
            saved_at: saved_at.timestamp_millis(),
        }
    }

    #[test]
    fn rejects_snapshot_older_than_24h() {
        let (mut ctrl, shared) = controller();
        let now = fixed_now();
        let old = snapshot(
            now - chrono::Duration::hours(25),
            Some(now - chrono::Duration::hours(25)),
        );
        assert!(!ctrl.restore(old));
        let guard = shared.lock().unwrap();
        assert!(!guard.timer.has_session());
        assert!(!guard.timer.is_running);
        assert!(!guard.timer.is_resting);
    }

    #[test]
    fn restores_fresh_running_snapshot() {
        let (mut ctrl, shared) = controller();
        let now = fixed_now();
        let fresh = snapshot(now, Some(now - chrono::Duration::minutes(10)));
        assert!(ctrl.restore(fresh));
        let guard = shared.lock().unwrap();
        assert!(guard.timer.is_running);
        assert_eq!(guard.timer.session_elapsed_ms, 600_000);
        assert_eq!(guard.timer.accumulated_ms, 0);
    }

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Default)]
    struct PodProbe {
        stops: Mutex<Vec<(i64, i64)>>,
        starts: AtomicUsize,
        reject: AtomicBool,
    }

    impl TimerApi for PodProbe {
        fn start_study(&self, _: &str, _: i64, _: DateTime<Local>) -> TimerStartResult {
            self.starts.fetch_add(1, Ordering::SeqCst);
            TimerStartResult { ok: true, message: None }
        }
        fn stop_study(&self, _: &str, _: i64, _: DateTime<Local>, ms: i64, start: DateTime<Local>) -> Result<Option<Value>, String> {
            self.stops.lock().unwrap().push((start.timestamp_millis(), ms));
            if self.reject.load(Ordering::SeqCst) { Err("connection error".into()) } else { Ok(Some(serde_json::json!({}))) }
        }
        fn record_rest(&self, _: DateTime<Local>, _: DateTime<Local>, _: i64) -> bool { true }
        fn fetch_daily_log_dl(&self, _: Option<DateTime<Local>>) -> Result<Option<Value>, String> { Ok(None) }
        fn has_recorded_session(&self, _: &str, _: DateTime<Local>, _: chrono::Duration) -> bool { false }
    }

    fn pod(at: DateTime<Local>) -> (TimerController, Arc<Mutex<Shared>>, Arc<PodProbe>, Arc<Mutex<Store>>) {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let store = Arc::new(Mutex::new(Store::in_memory()));
        let probe = Arc::new(PodProbe::default());
        let api: Arc<dyn TimerApi> = probe.clone();
        let deps = Arc::new(TimerDeps {
            timer: api.clone(),
            subjects: Arc::new(FakeSubjectsApi),
            offline: Arc::new(OfflineSyncRepository::new(api, store.clone())),
            session_store: store.clone(),
            wake: None,
        });
        let (tx, _rx) = std::sync::mpsc::channel();
        let _ = at;
        let now_func: fn() -> DateTime<Local> = fixed_now;
        let mut ctrl = TimerController::new(shared.clone(), deps, SettingsState::default(), Some(now_func), tx);
        ctrl.settings.timer_mode = TimerMode::Pomodoro;
        let subject = SubjectModel { id: 1, title: "Math".into(), ..Default::default() };
        {
            let mut guard = shared.lock().unwrap();
            guard.timer.subjects = vec![subject.clone()];
            guard.timer.current_subject = Some(subject);
            guard.timer.mode = TimerMode::Pomodoro;
            guard.timer.focus_target_ms = 25 * 60_000;
            guard.timer.break_target_ms = 5 * 60_000;
            guard.timer.focus_ceiling_ms = 25 * 60_000;
        }
        let _ = at;
        (ctrl, shared, probe, store)
    }

    fn start_pod(ctrl: &mut TimerController) {
        ctrl.start();
        assert!(ctrl.shared.lock().unwrap().timer.is_running);
    }

    #[test]
    fn natural_focus_break_and_late_wakeup_stay_bounded() {
        let (mut ctrl, shared, probe, store) = pod(fixed_now());
        let at = fixed_now();
        start_pod(&mut ctrl);
        assert_eq!(shared.lock().unwrap().timer.remaining_ms(), 25 * 60_000);
        ctrl.tick_at(at + chrono::Duration::minutes(26));
        let then = shared.lock().unwrap().timer.clone();
        assert!(then.is_resting);
        assert_eq!(then.break_target_ms, 5 * 60_000);
        assert_eq!(probe.stops.lock().unwrap().as_slice(), &[(at.timestamp_millis(), 25 * 60_000)]);
        ctrl.tick_at(at + chrono::Duration::seconds(1));
        assert!(shared.lock().unwrap().timer.is_resting);
        ctrl.tick_at(at + chrono::Duration::minutes(5) + chrono::Duration::seconds(1));
        assert!(!shared.lock().unwrap().timer.is_resting);
        assert_eq!(probe.stops.lock().unwrap().len(), 1);
        assert!(!shared.lock().unwrap().timer.has_session());
        assert!(store.lock().unwrap().prefs_get_string("mpt_active_timer_session").is_none());
    }

    #[test]
    fn a_failed_automatic_post_is_queued_once_not_resent_by_stop_or_clock() {
        let (mut ctrl, shared, probe, _store) = pod(fixed_now());
        let at = fixed_now();
        probe.reject.store(true, Ordering::SeqCst);
        start_pod(&mut ctrl);
        ctrl.tick_at(at + chrono::Duration::minutes(26));
        assert!(shared.lock().unwrap().timer.is_resting);
        ctrl.tick_at(at + chrono::Duration::minutes(27));
        ctrl.stop();
        assert_eq!(probe.stops.lock().unwrap().as_slice(), &[(at.timestamp_millis(), 25 * 60_000)]);
        assert!(!shared.lock().unwrap().timer.has_session());
    }

    #[test]
    fn focus_completes_once_at_the_exact_target() {
        let (mut ctrl, shared, probe, _store) = pod(fixed_now());
        let at = fixed_now();
        start_pod(&mut ctrl);
        ctrl.tick_at(at + chrono::Duration::seconds(10));
        assert_eq!(shared.lock().unwrap().timer.remaining_ms(), 1490_000);
        ctrl.tick_at(at + chrono::Duration::minutes(25) + chrono::Duration::seconds(11));
        assert_eq!(probe.stops.lock().unwrap().as_slice(), &[(at.timestamp_millis(), 1500_000)]);
        assert!(shared.lock().unwrap().timer.is_resting);
    }

    #[test]
    fn stopwatch_snapshot_remains_a_stopwatch_after_pomodoro_settings() {
        let (mut ctrl, shared, probe, _store) = pod(fixed_now());
        let at = fixed_now();
        let snap = TimerSessionSnapshot {
            subject_id: 1, subject_title: "Math".into(), mode: Some(TimerMode::Stopwatch),
            segment_start_at: Some((at - chrono::Duration::minutes(10)).timestamp_millis()),
            accumulated_ms: 0, is_resting: false, rest_start_at: None, session_rest_ms: 0,
            saved_at: at.timestamp_millis(), focus_target_ms: None, break_target_ms: None,
        };
        assert!(ctrl.restore(snap));
        ctrl.tick_at(at + chrono::Duration::hours(1));
        let t = shared.lock().unwrap().timer.clone();
        assert_eq!(t.mode, TimerMode::Stopwatch);
        assert!(t.is_running && !t.is_resting);
        assert!(probe.stops.lock().unwrap().is_empty());
    }

    #[test]
    fn break_restore_is_local_and_stop_closes_it_silently() {
        let at = fixed_now();
        let (mut ctrl, shared, probe, store) = pod(at);
        let snap = TimerSessionSnapshot {
            subject_id: 1, subject_title: "Math".into(), mode: Some(TimerMode::Pomodoro),
            segment_start_at: None, accumulated_ms: 0, is_resting: true,
            rest_start_at: Some((at - chrono::Duration::minutes(2)).timestamp_millis()),
            session_rest_ms: 0, saved_at: at.timestamp_millis(), focus_target_ms: Some(1500_000), break_target_ms: Some(300_000),
        };
        assert!(ctrl.restore(snap));
        assert_eq!(shared.lock().unwrap().timer.remaining_ms(), 180_000);
        assert!(probe.stops.lock().unwrap().is_empty());
        ctrl.stop();
        assert!(!shared.lock().unwrap().timer.is_resting);
        assert!(store.lock().unwrap().prefs_get_string("mpt_active_timer_session").is_none());
    }

    #[test]
    fn overdue_focus_can_restore_as_a_bounded_break_without_extra_time() {
        let at = fixed_now();
        let (mut ctrl, shared, probe, store) = pod(at);
        let saved = at - chrono::Duration::minutes(6);
        let started = at - chrono::Duration::minutes(27);
        let snap = TimerSessionSnapshot {
            subject_id: 1, subject_title: "Math".into(), mode: Some(TimerMode::Pomodoro),
            segment_start_at: Some(started.timestamp_millis()), accumulated_ms: 0,
            is_resting: false, rest_start_at: None, session_rest_ms: 0,
            saved_at: saved.timestamp_millis(), focus_target_ms: Some(1500_000), break_target_ms: Some(300_000),
        };
        assert!(ctrl.restore(snap));
        assert_eq!(probe.stops.lock().unwrap().as_slice(), &[(started.timestamp_millis(), 1500_000)]);
        let t = shared.lock().unwrap().timer.clone();
        assert!(t.is_resting && !t.is_running);
        assert_eq!(t.remaining_ms(), 180_000);
        assert!(store.lock().unwrap().prefs_get_string("mpt_active_timer_session").is_some());
    }

    #[test]
    fn focus_restore_keeps_saved_targets_and_break_uses_originals() {
        let at = fixed_now();
        let (mut ctrl, shared, probe, _store) = pod(at);
        let snap = TimerSessionSnapshot {
            subject_id: 1, subject_title: "Math".into(), mode: Some(TimerMode::Pomodoro),
            segment_start_at: Some((at - chrono::Duration::minutes(10)).timestamp_millis()),
            accumulated_ms: 0, is_resting: false, rest_start_at: None, session_rest_ms: 0,
            saved_at: at.timestamp_millis(), focus_target_ms: Some(1500_000), break_target_ms: Some(420_000),
        };
        assert!(ctrl.restore(snap));
        let t = shared.lock().unwrap().timer.clone();
        assert_eq!(t.remaining_ms(), 900_000);
        assert_eq!(t.break_target_ms, 420_000);
        assert!(probe.stops.lock().unwrap().is_empty());
        ctrl.tick_at(at + chrono::Duration::minutes(15));
        assert_eq!(shared.lock().unwrap().timer.break_target_ms, 420_000);
    }
}
