//! Mpt — a minimal YPT study timer for the desktop.
//!
//! Entry point only: window setup, frame pump, close interception. Screens live
//! in `ui/`, feature state in `state::Shared`, and every network-facing feature
//! runs on its own worker thread so a slow request never stalls a frame.

// The client carries the full YPT request surface (sign-up, groups, subject
// management) even where the desktop UI does not call it today. Kept whole on
// purpose: it is the part of the app that talks to the service.
#![allow(dead_code)]

// No console window behind the app when double-clicked from Explorer.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod alarm;
mod api;
mod auth;
mod background;
mod config;
mod constants;
mod daily_stats;
mod groups;
mod holiday;
mod localization;
mod model_utils;
mod models;
mod network;
mod oauth;
mod offline_sync;
mod repositories;
mod settings;
mod state;
mod store;
mod theme;
mod timer;
mod timer_session_store;
mod ui;
mod updater;
mod utils;

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::auth::{spawn_auth_thread, AuthCmd};
use crate::groups::{spawn_group_thread, GroupCmd};
use crate::offline_sync::{spawn_offline_thread, OfflineCmd};
use crate::repositories::auth::AuthRepository;
use crate::repositories::group::GroupRepository;
use crate::repositories::offline_sync::OfflineSyncRepository;
use crate::repositories::subject::SubjectRepository;
use crate::repositories::timer::TimerRepository;
use crate::settings::SettingsState;
use crate::state::Shared;
use crate::network::ProxyCheckState;
use crate::timer::{spawn_timer_thread, AlarmWake, TimerCmd, TimerDeps};

const WINDOW_TITLE: &str = "Mpt";
const FULL_SIZE: [f32; 2] = [1180.0, 760.0];
const FULL_MIN: [f32; 2] = [900.0, 560.0];
const MINI_SIZE: [f32; 2] = [360.0, 148.0];
const MINI_MIN: [f32; 2] = [340.0, 140.0];

/// Closing must stop the running session first, but never hang the window.
const CLOSE_STOP_BUDGET: Duration = Duration::from_millis(1500);

pub struct MptApp {
    pub(crate) shared: Arc<Mutex<Shared>>,

    /// Spawned on first sign-in, torn down on logout: a restored session must
    /// never outlive the account it belongs to.
    timer_tx: Arc<Mutex<Option<Sender<TimerCmd>>>>,
    timer_args: Option<TimerArgs>,
    pub(crate) auth_tx: Sender<AuthCmd>,
    pub(crate) offline_tx: Sender<OfflineCmd>,
    pub(crate) group_tx: Sender<GroupCmd>,

    // Group switcher: selected group id and the dropdown's anchor rect.
    pub(crate) selected_group_id: Option<i64>,
    pub(crate) group_menu_rect: Option<egui::Rect>,

    // Login form.
    pub(crate) email: String,
    pub(crate) password: String,
    pub(crate) obscure_password: bool,
    pub(crate) local_error: Option<String>,

    pub(crate) google_enabled: bool,
    pub(crate) logo: Option<egui::TextureHandle>,

    // Mini player bookkeeping.
    pub(crate) is_mini: bool,
    restore_size: [f32; 2],
    restore_position: Option<egui::Pos2>,

    // Consolidated settings dot + persisted app settings.
    pub(crate) settings_open: bool,
    /// Skip the popover's click-outside dismissal on the frame it opens.
    pub(crate) settings_just_opened: bool,
    pub(crate) settings: SettingsState,
    /// Shared with the alarm worker and other contexts so natural completion
    /// reads the latest sound/notification choices without restarting a Pod.
    pub(crate) live_settings: Arc<Mutex<SettingsState>>,
    pub(crate) proxy_test: Arc<Mutex<ProxyCheckState>>,
    pub(crate) settings_draft: ui::settings_dot::SettingsDraft,
    pub(crate) alarm_palette_open: bool,
    pub(crate) store: Arc<Mutex<store::Store>>,

    // Study-screen overlays.
    pub(crate) all_subjects_rect: Option<egui::Rect>,
    pub(crate) logout_requested: bool,
    /// Non-blocking logout: when set, we're waiting for the timer to stop.
    logout_stop_sent: Option<Instant>,
    /// Whether the logout requested a processing timer stop or may finish as
    /// soon as the stopped timer worker reports not busy.
    logout_saw_busy: bool,
    /// One-shot: replay the offline queue the first time the study screen shows.
    pub(crate) synced_on_entry: bool,

    // Close interception.
    closing: bool,
    close_started: Option<Instant>,
    close_saw_busy: bool,
    focused: bool,

    background: background::Background,
    /// Last time we checked GitHub for a newer release; on every launch we
    /// check immediately, and re-check on focus gain after a short cooldown.
    last_update_check: Option<Instant>,
    /// The window has been placed once (eframe does not centre on its own).
    positioned: bool,
    /// When the timer thread first reported real data; drives the one-shot
    /// 300 ms settle that marks "the app is loaded". None until then.
    pub(crate) loaded_at: Option<Instant>,
    /// In-app update flow, polled by the footer control when an update exists.
    pub(crate) update: updater::UpdateShared,
    /// "+ add subject" input state inside the all-subjects menu: Some(() while
    /// the input row is open.
    pub(crate) subject_creating: Option<String>,
    /// Set while a created subject is in flight: (subject count and notice at
    /// send time, when). The input stays open until the list or notice changes.
    pub(crate) subject_create_pending: Option<(usize, Option<String>, Instant)>,
    pub(crate) subject_draft: String,
    /// YPT day-reset hour, copied for the UI's offline stats math.
    pub(crate) day_reset_hour: i64,
    pub(crate) pod_resetting: bool,
    account_done: std::sync::mpsc::Receiver<()>,
    subjects_ready: bool,
}

/// Everything the timer thread needs, parked until authentication happens.
struct TimerArgs {
    deps: Arc<TimerDeps>,
}

impl MptApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx);

        let store = Arc::new(Mutex::new(store::Store::load()));
        let settings = SettingsState::from_store(&store.lock().unwrap_or_else(|e| e.into_inner()));
        let day_reset_hour = settings.day_reset_hour;
        let live_settings = Arc::new(Mutex::new(settings.clone()));
        let proxy_test = Arc::new(Mutex::new(ProxyCheckState::default()));
        let settings_draft = ui::settings_dot::SettingsDraft::from_settings(&settings);
        // Persisted settings drive the runtime holiday switches on every launch.
        holiday::set_enabled(settings.snow_enabled);
        holiday::set_intensity(settings.snow_intensity);
        holiday::set_opacity(settings.snow_opacity);
        let shared = Arc::new(Mutex::new(Shared::default()));

        let timer_repo = Arc::new(TimerRepository::new(&store));
        let subject_repo = Arc::new(SubjectRepository::new(&store));
        let offline_repo = Arc::new(OfflineSyncRepository::new(
            timer_repo.clone() as _,
            store.clone(),
        ));
        let auth_repo = Arc::new(AuthRepository::new(&store));
        let group_repo = Arc::new(GroupRepository::new(&store));

        let group_tx = spawn_group_thread(shared.clone(), group_repo);
        let group_tx_for_auth = group_tx.clone();

        let offline_tx = spawn_offline_thread(shared.clone(), offline_repo.clone());
        // Enqueues from the timer thread must refresh the offline worker's
        // shared queue state so auto-replay and offline stats stay accurate.
        offline_repo.attach_notifier(offline_tx.clone());
        let offline_tx_for_auth = offline_tx.clone();

        let (account_tx, account_done) = std::sync::mpsc::channel();
        let auth_tx = spawn_auth_thread(
            shared.clone(),
            auth_repo,
            account_tx,
            Box::new(move || {
                // Entering the app: replay any stops queued while signed out.
                let _ = offline_tx_for_auth.send(OfflineCmd::SyncNow);
                let _ = group_tx_for_auth.send(GroupCmd::Refresh);
            }),
        );

        let timer_args = Some(TimerArgs {
            deps: Arc::new(TimerDeps {
                timer: timer_repo as _,
                subjects: subject_repo as _,
                offline: offline_repo,
                session_store: store.clone(),
                wake: Some(AlarmWake { ctx: cc.egui_ctx.clone(), settings: live_settings.clone() }),
            }),
        });

        // Check for a newer release every time the app is opened. A newer
        // release lights the footer control; failures stay quiet at startup.
        let update: updater::UpdateShared = Arc::new(Mutex::new(updater::UpdateState::Idle));
        updater::check_quiet(update.clone());

        Self {
            shared,
            timer_tx: Arc::new(Mutex::new(None)),
            timer_args,
            auth_tx,
            offline_tx: offline_tx.clone(),
            group_tx,
            selected_group_id: None,
            group_menu_rect: None,
            email: String::new(),
            password: String::new(),
            obscure_password: true,
            local_error: None,
            google_enabled: !config::env_instance().get_google_client_id().is_empty(),
            logo: load_logo(&cc.egui_ctx),
            is_mini: false,
            restore_size: FULL_SIZE,
            restore_position: None,
            all_subjects_rect: None,
            logout_requested: false,
            logout_stop_sent: None,
            logout_saw_busy: false,
            synced_on_entry: false,
            closing: false,
            close_started: None,
            close_saw_busy: false,
            focused: true,
            background: background::Background::new(&cc.egui_ctx),
            settings_open: false,
            settings_just_opened: false,
            settings,
            live_settings,
            proxy_test,
            settings_draft,
            alarm_palette_open: false,
            store: store.clone(),
            last_update_check: Some(Instant::now()),
            positioned: false,
            loaded_at: None,
            update,
            subject_creating: None,
            subject_create_pending: None,
            subject_draft: String::new(),
            day_reset_hour,
            pod_resetting: false,
            account_done,
            subjects_ready: false,
        }
    }
    /// Send a command to the timer thread, spawning it on first use.
    pub(crate) fn send_timer(&self, cmd: TimerCmd) {
        if let Some(tx) = self.ensure_timer_thread() {
            let _ = tx.send(cmd);
        }
    }

    fn ensure_timer_thread(&self) -> Option<Sender<TimerCmd>> {
        let mut slot = self.timer_tx.lock().ok()?;
        if let Some(tx) = slot.as_ref() {
            return Some(tx.clone());
        }
        let args = self.timer_args.as_ref()?;
        let tx = spawn_timer_thread(
            self.shared.clone(),
            args.deps.clone(),
            SettingsState::from_store(&self.store.lock().unwrap_or_else(|e| e.into_inner())),
            None,
        );
        let _ = slot.replace(tx.clone());
        Some(tx)
    }

    /// Swap a new account's timer in without a stale command cards having to
    /// race a sleeping thread. A replaced in-flight POST may still finish on
    /// its old thread, but its snapshot belongs to the pre-logout identity and
    /// must not be deleted from the file until that thread has stopped.
    fn shutdown_timer(&self) {
        if let Ok(mut slot) = self.timer_tx.lock() {
            if let Some(tx) = slot.take() {
                let _ = tx.send(TimerCmd::Shutdown);
            }
        }
    }

    /// Retire an old worker and wait for its thread to finish, so the next
    /// sign-in starts a clean timer with the newly saved routing/settings.
    fn retire_timer_and_wait(&self) {
        let Some(tx) = self.timer_tx.lock().ok().and_then(|mut tx| tx.take()) else { return; };
        let (reply, ready) = std::sync::mpsc::channel();
        if tx.send(crate::timer::TimerCmd::ShutdownAndJoin(reply)).is_err() {
            return;
        }
        // Normal Stop can be up to HTTP timeout + polling; wait only a short
        // frame-safety budget here when switching identity while UI remains live.
        let _ = ready.recv_timeout(Duration::from_millis(1200));
    }

    pub fn toggle_mini(&mut self, ctx: &egui::Context) {
        if !self.is_mini {
            // Remember where the window was and how big, so leaving the mini
            // player puts it back exactly.
            let (pos, size) = ctx.input(|i| {
                let v = i.viewport();
                (v.outer_rect.map(|r| r.min), v.inner_rect.map(|r| r.size()))
            });
            self.restore_position = pos;
            if let Some(size) = size {
                self.restore_size = [size.x, size.y];
            }
            self.is_mini = true;
            // Shrink the minimum before the size, or the window refuses to move.
            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::vec2(
                MINI_MIN[0], MINI_MIN[1],
            )));
            ctx.send_viewport_cmd(egui::ViewportCommand::MaxInnerSize(egui::vec2(
                MINI_SIZE[0], MINI_SIZE[1],
            )));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                MINI_SIZE[0], MINI_SIZE[1],
            )));
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::AlwaysOnTop,
            ));
        } else {
            self.is_mini = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(egui::WindowLevel::Normal));
            ctx.send_viewport_cmd(egui::ViewportCommand::MaxInnerSize(egui::vec2(
                f32::MAX,
                f32::MAX,
            )));
            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::vec2(
                FULL_MIN[0], FULL_MIN[1],
            )));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                self.restore_size[0],
                self.restore_size[1],
            )));
            if let Some(pos) = self.restore_position {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
            }
        }
    }

    /// Stop the session (bounded), then let the window go — the snapshot on
    /// disk keeps whatever was still in flight.
    pub(crate) fn begin_close(&mut self, ctx: &egui::Context) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.close_started = Some(Instant::now());
        let (has_session, busy, breaking) = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let t = &guard.timer;
            (t.has_session(), t.busy, t.is_pomodoro() && t.is_resting)
        };
        if breaking && !busy {
            // A break is local and needs no network round-trip: keep its exact
            // timestamps/targets for the next launch and close this frame.
            self.send_timer(TimerCmd::StepOutForBreak);
            self.close_started = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        self.close_saw_busy = busy;
        if has_session {
            self.send_timer(TimerCmd::Stop);
        } else {
            self.close_started = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn handle_close_budget(&mut self, ctx: &egui::Context) {
        let Some(started) = self.close_started else {
            return;
        };
        let busy = self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.busy;
        self.close_saw_busy |= busy;
        // Leave once the stop landed, or once the budget elapses with the stop
        // still in flight — the snapshot keeps the rest.
        let settled = self.close_saw_busy && !busy;
        if settled || started.elapsed() >= CLOSE_STOP_BUDGET {
            self.close_started = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Teardown once a pending stop has settled (or the wait budget elapsed):
    /// drop every piece of per-account UI state, then ask the workers to reset.
    fn complete_logout(&mut self) {
        self.logout_requested = false;
        self.logout_stop_sent = None;
        self.logout_saw_busy = false;
        self.is_mini = false;
        self.all_subjects_rect = None;
        self.group_menu_rect = None;
        self.selected_group_id = None;
        self.subject_creating = None;
        self.subject_create_pending = None;
        self.subject_draft.clear();
        self.synced_on_entry = false;
        self.loaded_at = None;
        alarm::stop();
        *self.proxy_test.lock().unwrap_or_else(|e| e.into_inner()) = ProxyCheckState::default();
        if self.pod_resetting {
            self.pod_resetting = false;
            self.timer_tx.lock().unwrap_or_else(|e| e.into_inner()).take();
            // The explicit End break (or the natural break expiry) was the only
            // reason for this cleanup. A saved sign-in can resume; a pending
            // focus is never deleted here.
            if let Some(args) = &self.timer_args {
                if timer_session_store::TimerSessionStore::load(&args.deps.session_store)
                    .is_some_and(|snapshot| snapshot.is_resting)
                {
                    timer_session_store::TimerSessionStore::clear(&args.deps.session_store);
                }
            }
        } else {
            if let Some(args) = &self.timer_args {
                let snapshot = {
                    let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                    let t = &guard.timer;
                    t.current_subject.as_ref().filter(|_| t.is_pomodoro() && t.has_session()).map(|s| {
                        timer_session_store::TimerSessionSnapshot {
                            subject_id: s.id, subject_title: s.title.clone(),
                            segment_start_at: t.is_running.then(|| t.segment_start_at.map(|d| d.timestamp_millis())).flatten(),
                            accumulated_ms: t.accumulated_ms, is_resting: t.is_resting,
                            rest_start_at: t.is_resting.then(|| t.rest_start_at.map(|d| d.timestamp_millis())).flatten(),
                            session_rest_ms: t.session_rest_ms, saved_at: chrono::Local::now().timestamp_millis(),
                            mode: Some(crate::settings::TimerMode::Pomodoro),
                            focus_target_ms: Some(t.focus_target_ms),
                            break_target_ms: Some(t.break_target_ms),
                        }
                    })
                };
                if let Some(snapshot) = snapshot {
                    timer_session_store::TimerSessionStore::save(&args.deps.session_store, &snapshot);
                }
            }
            // Keep the timer channel until the auth lane acknowledges Logout.
            // Only then can no old-token request read the per-account queue.
        }
        // The auth worker returns a receipt after removing both token copies
        // and all prior auth requests have run. Only then is the old queue erased.
        self.auth_tx.send(AuthCmd::Logout).ok();
    }

    /// The auth worker's Logout is ordered after its prior token-bearing work.
    /// Only then may the UI drop the per-account queue, and only a genuine
    /// account logout releases (rather than closes) the account-restored Pod.
    fn retire_worker_after_logout(&mut self) {
        self.logout_stop_sent = None;
        self.logout_saw_busy = false;
        self.synced_on_entry = false;
        self.subjects_ready = false;
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer = crate::state::TimerState::default();
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer_booted = false;
        let _ = self.offline_tx.send(OfflineCmd::Reset);
        self.group_tx.send(GroupCmd::Select(None)).ok();
        if self.pod_resetting {
            self.pod_resetting = false;
            if let Some(args) = &self.timer_args {
                if timer_session_store::TimerSessionStore::load(&args.deps.session_store)
                    .is_some_and(|s| s.is_resting)
                {
                    timer_session_store::TimerSessionStore::clear(&args.deps.session_store);
                }
            }
            let _ = self.auth_tx.send(AuthCmd::ResumeSavedLogin);
        }
        // The old timer uses the same shared snapshot as the next worker. Its
        // in-flight network call may still return; because there is no app
        // shutdown join, retain the channel until that call cannot mutate state
        // for the next user. With no requests in flight this closes immediately;
        // the next sign-in waits for a new epoch only, not a blind delay.
        if let Some(tx) = self.timer_tx.lock().ok().and_then(|mut slot| slot.take()) {
            let _ = tx.send(TimerCmd::Shutdown);
        }
    }

    /// Account switch, after the previous token-lane requests have settled.
    /// Saving the active pod first means even a timeout/retry never loses time.
    pub(crate) fn finish_account_logout(&mut self) {
        if self.pod_resetting { return; }
        if let Some(args) = &self.timer_args {
            let snapshot = {
                let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                let t = &guard.timer;
                t.current_subject.as_ref().filter(|_| t.is_pomodoro() && t.has_session()).map(|s| {
                    timer_session_store::TimerSessionSnapshot {
                        subject_id: s.id, subject_title: s.title.clone(),
                        segment_start_at: t.is_running.then(|| t.segment_start_at.map(|d| d.timestamp_millis())).flatten(),
                        accumulated_ms: t.accumulated_ms, is_resting: t.is_resting,
                        rest_start_at: t.is_resting.then(|| t.rest_start_at.map(|d| d.timestamp_millis())).flatten(),
                        session_rest_ms: t.session_rest_ms, saved_at: chrono::Local::now().timestamp_millis(),
                        mode: Some(crate::settings::TimerMode::Pomodoro),
                        focus_target_ms: Some(t.focus_target_ms),
                        break_target_ms: Some(t.break_target_ms),
                    }
                })
            };
            if let Some(snapshot) = snapshot {
                timer_session_store::TimerSessionStore::save(&args.deps.session_store, &snapshot);
            }
        }
        // The auth lane no longer sends authenticated requests under the old
        // token. Clear this account's queue now, before revealing the login.
        self.auth_tx.send(AuthCmd::Logout).ok();
    }

    /// Window focus: refresh the day's totals as soon as the window comes back.
    fn handle_focus(&mut self, ctx: &egui::Context) {
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if focused && !self.focused {
            let authenticated = self.shared.lock().unwrap_or_else(|e| e.into_inner()).auth.is_authenticated();
            if authenticated {
                self.send_timer(TimerCmd::RefreshStats);
                let _ = self.group_tx.send(GroupCmd::Refresh);
                // Replay a waiting queue as soon as the window is back in
                // focus, without waiting for the 30 s probe.
                if self.shared.lock().unwrap_or_else(|e| e.into_inner()).offline.wants_offline() {
                    let _ = self.offline_tx.send(OfflineCmd::Probe);
                }
            }
            // Re-check for a newer release when the app is brought back, so a
            // long-running instance still picks up updates. Cooldown avoids
            // hammering GitHub on every alt-tab.
            let stale = self
                .last_update_check
                .map(|t| t.elapsed() >= Duration::from_secs(300))
                .unwrap_or(true);
            let busy = matches!(
                *self.update.lock().unwrap_or_else(|e| e.into_inner()),
                updater::UpdateState::Available { .. }
                    | updater::UpdateState::Downloading { .. }
                    | updater::UpdateState::Ready
            );
            if stale && !busy {
                self.last_update_check = Some(Instant::now());
                updater::check_quiet(self.update.clone());
            }
        }
        self.focused = focused;
    }
}

fn load_logo(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let (width, height, rgba) = decode_logo_rgba()?;
    let color_image = egui::ColorImage::from_rgba_unmultiplied([width, height], &rgba);
    Some(ctx.load_texture("logo", color_image, egui::TextureOptions::LINEAR))
}

/// Decode the embedded mark into straight RGBA. `IconData` and `ColorImage`
/// both need 4 bytes per pixel, but the source PNG is RGB (color type 2) —
/// feeding a 3-byte buffer to the window icon leaves alt-tab and the taskbar
/// with a garbled, effectively blank icon.
fn decode_logo_rgba() -> Option<(usize, usize, Vec<u8>)> {
    // Embedded so the exe is a single file, wherever it is run from.
    let bytes: &[u8] = include_bytes!("../assets/images/logo.png");
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let (width, height) = (info.width as usize, info.height as usize);
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|g| [*g, *g, *g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf
            .chunks(2)
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        png::ColorType::Indexed => return None,
    };
    Some((width, height, rgba))
}

impl eframe::App for MptApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // The clock and the spinners animate; 200 ms is plenty for a 1 s clock.
        ctx.request_repaint_after(Duration::from_millis(200));

        self.handle_focus(&ctx);
        self.handle_close_budget(&ctx);
        crate::ui::settings_dot::pump_proxy_check(self, &ctx);
        crate::ui::study::pump_pod_end(self, &ctx);

        // First frame: place the window in the middle of the monitor.
        if !self.positioned {
            if let Some(monitor) = ctx.input(|i| i.viewport().monitor_size) {
                self.positioned = true;
                if !self.is_mini {
                    let x = (monitor.x - FULL_SIZE[0]) * 0.5;
                    let y = (monitor.y - FULL_SIZE[1]) * 0.5;
                    if x > 0.0 && y > 0.0 {
                        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                            x, y,
                        )));
                    }
                }
            }
        }

        // Sign-out waits for the worker's Stop to finish, then hands off to the
        // auth lane. That logout command is ordered after any in-flight YPT
        // requests, so the queue is cleared only when no old-token request can
        // still consume it. A local Pomodoro break does not wait on YPT.
        if self.logout_requested && self.logout_stop_sent.is_none() {
            self.logout_requested = false;
            let state = self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.clone();
            self.logout_saw_busy = state.busy;
            self.logout_stop_sent = Some(Instant::now());
            if state.is_pomodoro() && !state.busy {
                self.pod_resetting = true;
                self.complete_logout();
                return;
            }
            if !state.busy { self.send_timer(TimerCmd::Stop); }
        }
        if self.logout_stop_sent.is_some() {
            let state = self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.clone();
            let done = (!self.logout_saw_busy && !state.busy)
                || (self.logout_saw_busy && !state.busy)
                || self.logout_stop_sent.is_some_and(|t| t.elapsed() >= Duration::from_secs(17));
            if done {
                self.finish_account_logout();
                let _ = self.account_done.try_recv();
            }
        }
        if self.account_done.try_recv().is_ok() {
            self.retire_worker_after_logout();
        }

        let (authenticated, loading) = {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            (guard.auth.is_authenticated(), guard.auth.is_loading)
        };
        if authenticated {
            if !self.subjects_ready {
                self.subjects_ready = true;
                self.selected_group_id = None;
                self.ensure_timer_thread();
            }
            // First frame after sign-in bootstraps the timer thread.
            // Stamp the loaded moment once the timer thread has answered with
            // real state — that is the frame the settle should start from.
            let booted = self.shared.lock().unwrap_or_else(|e| e.into_inner()).timer_booted;
            if booted && self.loaded_at.is_none() {
                self.loaded_at = Some(Instant::now());
            }
        } else {
            self.is_mini = false;
            self.subjects_ready = false;
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(theme::colors::BACKGROUND))
            .show(ui, |ui| {
                        self.background.paint(ui, authenticated);

                if !authenticated {
                    if loading {
                        ui::boot_screen(self, ui);
                    } else {
                        ui::login_screen(self, &ctx, ui);
                    }
                } else {
                    ui::loaded_settle(&self.loaded_at, ui);
                    ui::study::home_screen(self, &ctx, ui);
                }
            });

        // The consolidated settings popover sits above the snow foreground.
        ui::settings_dot::popover(self, &ctx);
        self.resize_edges(&ctx, ui);
    }
}

impl MptApp {
    /// A window without decorations gets no OS resize border, so the 5 px ring
    /// is ours to provide. Hit-testing only — the frame draws no border of its
    /// own; hairlines belong to the screens, not the window edge.
    fn resize_edges(&self, ctx: &egui::Context, ui: &mut egui::Ui) {
        use egui::CursorIcon;
        use egui::viewport::ResizeDirection as Dir;

        let Some(win) = ctx.input(|i| i.viewport().inner_rect) else {
            return;
        };
        let b = 5.0;
        let (l, r, t, bo) = (win.min.x, win.max.x, win.min.y, win.max.y);
        let z = |x0: f32, y0: f32, x1: f32, y1: f32| {
            egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1))
        };
        let zones = [
            (z(l, t, l + b, t + b), Dir::NorthWest, CursorIcon::ResizeNwSe),
            (z(r - b, t, r, t + b), Dir::NorthEast, CursorIcon::ResizeNeSw),
            (z(l, bo - b, l + b, bo), Dir::SouthWest, CursorIcon::ResizeNeSw),
            (z(r - b, bo - b, r, bo), Dir::SouthEast, CursorIcon::ResizeNwSe),
            (z(l, t + b, l + b, bo - b), Dir::West, CursorIcon::ResizeHorizontal),
            (z(r - b, t + b, r, bo - b), Dir::East, CursorIcon::ResizeHorizontal),
            (z(l + b, t, r - b, t + b), Dir::North, CursorIcon::ResizeVertical),
            (z(l + b, bo - b, r - b, bo), Dir::South, CursorIcon::ResizeVertical),
        ];
        for (i, (zone, dir, cursor)) in zones.into_iter().enumerate() {
            let resp = ui.interact(zone, ui.scope_id().with(("resize", i)), egui::Sense::drag());
            if resp.hovered() {
                ctx.set_cursor_icon(cursor);
                if ctx.input(|i| i.pointer.primary_pressed()) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
                }
            }
        }
    }
}

fn main() -> eframe::Result {
    install_panic_log();
    // The previous instance renamed itself out of the way when it updated;
    // give its handle a moment to close, then clear the leftover.
    updater::cleanup_old();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(WINDOW_TITLE)
        .with_decorations(false)
        .with_inner_size(FULL_SIZE)
        .with_min_inner_size(FULL_MIN);
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        WINDOW_TITLE,
        options,
        Box::new(|cc| Ok(Box::new(MptApp::new(cc)))),
    )
}

/// There is no console to print to, so a crash leaves one small file behind
/// instead of the app simply vanishing.
fn install_panic_log() {
    std::panic::set_hook(Box::new(|info| {
        let path = crate::store::app_data_dir().join("crash.log");
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&path, format!("{info}\n"));
    }));
}

/// Taskbar / alt-tab icon, from the same PNG the title bar draws.
fn window_icon() -> Option<egui::IconData> {
    let (width, height, rgba) = decode_logo_rgba()?;
    Some(egui::IconData {
        rgba,
        width: width as u32,
        height: height as u32,
    })
}
