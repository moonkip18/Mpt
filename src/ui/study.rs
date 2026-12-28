//! The study screen and the mini player.
//!
//! Everything is positioned inside one body rect with the same paddings the
//! Flutter layout used (34/26/34/24 on the study column, a 316 px subject
//! panel), so window resizing behaves the same: the column flexes, the panel
//! keeps its width, and the clock stays optically centred.

use eframe::egui::{
    self, Align2, Color32, Id, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2,
};

use crate::groups::STRIP_SLOTS;
use crate::models::GroupMemberModel;
use crate::offline_sync::OfflineCmd;
use crate::state::{GroupsState, OfflineSyncState, TimerState};
use crate::theme::colors::*;
use crate::theme::fonts;
use crate::timer::TimerCmd;
use crate::utils::format::{format_clock, format_day_label, format_hm, format_hm_compact};
use crate::MptApp;

use super::{caps_job, caps_lift, font, hairline, mix, spinner, title_bar};

const PANEL_WIDTH: f32 = 316.0;
const CHIP_HEIGHT: f32 = 30.0;
const BUTTON_HEIGHT: f32 = 42.0;
const STAT_ROW_HEIGHT: f32 = 40.0;
const GROUP_TAB_HEIGHT: f32 = 30.0;
// 44 px avatar + name row + time row, plus the glow ring above/below.
const GROUP_ROW_HEIGHT: f32 = 80.0;

#[allow(deprecated)]
fn sid(name: impl std::hash::Hash + std::fmt::Debug) -> Id {
    Id::new(name)
}

/// One frame's worth of state, copied out of the shared lock so the drawing
/// code never holds it.
struct Snap {
    timer: TimerState,
    offline: OfflineSyncState,
    groups: GroupsState,
    user_name: String,
    day_reset_hour: i64,
}

fn snapshot(app: &MptApp) -> Snap {
    let guard = app.shared.lock().unwrap_or_else(|e| e.into_inner());
    Snap {
        timer: guard.timer.clone(),
        offline: guard.offline.clone(),
        groups: guard.groups.clone(),
        user_name: guard
            .auth
            .user
            .as_ref()
            .map(|u| u.name.clone())
            .unwrap_or_default(),
        day_reset_hour: app.day_reset_hour,
    }
}

/// Today's per-subject numbers as shown in the panel: server stats plus any
/// queued offline stops for this study day, plus the live unsynced clock.
/// Both the header total and the panel use this so they never disagree.
fn effective_stats(snap: &Snap) -> crate::daily_stats::DailyStats {
    if !snap.offline.wants_offline() {
        return snap.timer.display_stats();
    }
    let today = snap.timer.stats.date.clone();
    let mut grouped: Vec<(i64, String, i64)> = Vec::new();
    for s in &snap.offline.pending_sessions {
        let date = crate::utils::study_date::get_study_date_string(
            chrono::DateTime::from_timestamp_millis(s.start_at)
                .map(|d| d.with_timezone(&chrono::Local))
                .unwrap_or_else(chrono::Local::now),
            snap.day_reset_hour as u32,
        );
        if date != today {
            continue;
        }
        if let Some(g) = grouped.iter_mut().find(|g| g.0 == s.subject_id) {
            g.2 += s.study_ms;
        } else {
            grouped.push((s.subject_id, s.subject_title.clone(), s.study_ms));
        }
    }
    let mut stats = snap.timer.stats.clone();
    for (id, title, ms) in &grouped {
        stats = stats.with_live_delta(Some(*id), Some(title.as_str()), *ms);
    }
    stats.with_live_delta(
        snap.timer.current_subject.as_ref().map(|s| s.id),
        snap.timer.current_subject.as_ref().map(|s| s.title.as_str()),
        snap.timer.live_delta_ms(),
    )
}

/// Entry point from `main`.
pub fn home_screen(app: &mut MptApp, ctx: &egui::Context, ui: &mut Ui) {
    let booted = app.shared.lock().unwrap_or_else(|e| e.into_inner()).timer_booted;
    let actions = title_bar(ctx, ui, app.logo.as_ref(), true, app.is_mini, app.settings_open);
    hairline(ui);

    if !booted {
        // Bootstrap (subjects + today's stats) takes a couple of seconds on
        // the API. Hold the chrome with a quiet spinner instead of drawing an
        // empty home; the settle fade covers the switch once data lands.
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
        let body = ui.available_rect_before_wrap();
        spinner(ui, body.center(), 16.0, INK_FAINT);
        actions.apply(app, ctx);
        return;
    }

    if !app.synced_on_entry {
        app.synced_on_entry = true;
        // One command lets the worker load the queue and sync it if needed;
        // reading shared state here would race the worker's reply.
        let _ = app.offline_tx.send(OfflineCmd::LoadPending);
    }

    let snap = snapshot(app);
    if app.is_mini {
        mini_body(app, ui, &snap);
    } else {
        full_body(app, ctx, ui, &snap);
    }

    actions.apply(app, ctx);
}

// ------------------------------------------------------------------ full view

fn full_body(app: &mut MptApp, ctx: &egui::Context, ui: &mut Ui, snap: &Snap) {
    let body = ui.available_rect_before_wrap();
    if body.width() < 40.0 || body.height() < 40.0 {
        return;
    }

    // The panel is fixed; the study column takes whatever is left. Keep the
    // panel from ever stealing the column, even at odd window sizes.
    let panel_width = PANEL_WIDTH
        .min((body.width() * 0.42).max(240.0))
        .max(220.0)
        .min((body.width() - 320.0).max(220.0));
    let split = body.max.x - panel_width;

    ui.painter().rect_filled(
        Rect::from_min_max(Pos2::new(split, body.min.y), Pos2::new(split + 1.0, body.max.y)),
        0.0,
        LINE,
    );

    let study = Rect::from_min_max(body.min, Pos2::new(split, body.max.y));
    study_column(app, ctx, ui, study, snap);

    let panel = Rect::from_min_max(Pos2::new(split + 1.0, body.min.y), body.max);
    subject_panel(app, ctx, ui, panel, snap);

    all_subjects_menu(app, ctx, ui, snap);
    group_menu(app, ctx, ui, snap);
}

fn study_column(app: &mut MptApp, ctx: &egui::Context, ui: &mut Ui, rect: Rect, snap: &Snap) {
    let inner = Rect::from_min_max(
        Pos2::new(rect.min.x + 34.0, rect.min.y + 26.0),
        Pos2::new(rect.max.x - 34.0, rect.max.y - 24.0),
    );
    let t = &snap.timer;
    let running = t.is_running;
    let resting = t.is_resting;
    let idle = !running && !resting;

    header(ui, inner, snap);

    // Bottom-up: the strip and actions sit above the floor, the clock centres
    // in whatever is left between them and the header.
    let notice_h = if t.notice.is_some() { 34.0 } else { 16.0 };
    let notice_y = inner.max.y - notice_h;
    let controls_y = notice_y - 14.0 - BUTTON_HEIGHT;
    let strip_y = controls_y - 22.0 - CHIP_HEIGHT;

    let clock_top = inner.min.y + 52.0;
    let clock_room = (strip_y - clock_top).max(120.0);
    clock_block(ui, Pos2::new(inner.min.x, clock_top), inner.width(), clock_room, snap);

    subject_strip(app, ui, Rect::from_min_size(
        Pos2::new(inner.min.x, strip_y),
        Vec2::new(inner.width(), CHIP_HEIGHT),
    ), snap, idle);

    controls(app, ui, Pos2::new(inner.min.x, controls_y), snap);

    if let Some(notice) = &t.notice {
        notice_line(app, ui, Rect::from_min_size(
            Pos2::new(inner.min.x, notice_y),
            Vec2::new(inner.width(), notice_h),
        ), notice);
    }

    let _ = ctx;
}

fn header(ui: &mut Ui, inner: Rect, snap: &Snap) {
    let t = &snap.timer;

    let caps = ui.painter().layout_job(caps_job("STUDY LOG", INK_FAINT));
    ui.painter().galley(
        Pos2::new(inner.min.x, inner.min.y + caps_lift(caps.size().y, 11.0)),
        caps,
        INK_FAINT,
    );
    // Show the study day (which rolls over at day_reset_hour), not the wall
    // clock date, so the header and the day's totals agree after midnight.
    let day_label = chrono::NaiveDate::parse_from_str(&t.stats.date, "%Y-%m-%d")
        .map(format_day_label)
        .unwrap_or_else(|_| format_day_label(chrono::Local::now().date_naive()));
    ui.painter().text(
        Pos2::new(inner.min.x, inner.min.y + 19.0),
        Align2::LEFT_TOP,
        day_label,
        font(20.0, fonts::DISPLAY),
        INK,
    );
    // holiday:: light snow dusting on the header date
    crate::holiday::text(
        crate::holiday::id("header.day"),
        Rect::from_min_size(Pos2::new(inner.min.x, inner.min.y + 19.0), Vec2::new(200.0, 24.0)),
    );

    let right = inner.max.x;
    let caps = ui.painter().layout_job(caps_job("TODAY", INK_FAINT));
    ui.painter().galley(
        // Right-align to the column edge — a galley paints from its left
        // edge, so positioning at `right` would push the label off-window.
        Pos2::new(right - caps.size().x, inner.min.y + caps_lift(caps.size().y, 11.0)),
        caps,
        INK_FAINT,
    );
    ui.painter().text(
        Pos2::new(right, inner.min.y + 15.0),
        Align2::RIGHT_TOP,
        format_hm(effective_stats(snap).total_ms),
        font(26.0, fonts::MONO),
        INK,
    );
    // holiday:: snow settles on the header TODAY total
    crate::holiday::text(
        crate::holiday::id("header.total"),
        Rect::from_min_max(
            Pos2::new(right - 110.0, inner.min.y + 15.0),
            Pos2::new(right, inner.min.y + 44.0),
        ),
    );

    // Rest time and the phone badge share the line under the total.
    let mut x = right;
    let badge_y = inner.min.y + 46.0;
    if t.remote_active {
        let label = "PHONE LIVE";
        let galley = ui
            .painter()
            .layout_no_wrap(label.to_string(), font(9.0, fonts::MONO), ACCENT);
        let w = galley.size().x;
        ui.painter()
            .galley(Pos2::new(x - w, badge_y), galley, ACCENT);
        x -= w + 10.0;
    }
    if t.stats.rest_ms > 0 {
        let label = format!("rest {}", format_hm(t.stats.rest_ms));
        let galley = ui
            .painter()
            .layout_no_wrap(label, font(11.0, fonts::MONO), INK_FAINT);
        let w = galley.size().x;
        ui.painter()
            .galley(Pos2::new(x - w, badge_y - 1.0), galley, INK_FAINT);
    }
}

fn clock_block(ui: &mut Ui, at: Pos2, width: f32, room: f32, snap: &Snap) {
    let t = &snap.timer;
    let state = if t.is_running {
        "STUDYING"
    } else if t.is_resting {
        "RESTING"
    } else if t.session_elapsed_ms > 0 {
        "PAUSED"
    } else {
        "READY"
    };

    // 11 + 12 + 30 + 8 + 86 + a little breathing room.
    let block_h = 152.0;
    let top = at.y + ((room - block_h) * 0.5).max(0.0);

    let mut x = at.x;
    if t.is_running {
        ui.painter()
            .circle_filled(Pos2::new(x + 2.5, top + 5.5), 2.5, ACCENT);
        x += 13.0;
    }
    let state_galley = ui.painter().layout_job(caps_job(state, INK_FAINT));
    ui.painter().galley(
        Pos2::new(x, top + caps_lift(state_galley.size().y, 11.0)),
        state_galley,
        INK_FAINT,
    );

    let subject = t
        .current_subject
        .as_ref()
        .map(|s| s.title.as_str())
        .unwrap_or("No subject");
    let galley = ui.painter().layout(
        subject.to_string(),
        font(27.0, fonts::DISPLAY_ITALIC),
        INK,
        width,
    );
    ui.painter()
        .galley(Pos2::new(at.x, top + 22.0), galley.clone(), INK);

    let clock_str = format_clock(t.session_elapsed_ms);
    let clock_galley = ui
        .painter()
        .layout_no_wrap(clock_str, font(86.0, fonts::MONO), INK);
    ui.painter().galley(
        Pos2::new(at.x, top + 58.0),
        clock_galley.clone(),
        if t.is_running { INK } else { INK_DIM },
    );
    // holiday:: snow falls onto and settles on the big clock numbers
    crate::holiday::text(
        crate::holiday::id("clock.time"),
        Rect::from_min_size(Pos2::new(at.x, top + 58.0), clock_galley.size()),
    );
    crate::holiday::text(
        crate::holiday::id("clock.subject"),
        Rect::from_min_size(Pos2::new(at.x, top + 22.0), galley.size()),
    );
}

fn subject_strip(app: &mut MptApp, ui: &mut Ui, rect: Rect, snap: &Snap, enabled: bool) {
    let subjects = &snap.timer.subjects;
    if subjects.is_empty() {
        ui.painter().text(
            rect.min,
            Align2::LEFT_TOP,
            "No subjects yet. Create one in the YPT app and it will appear here.",
            font(12.0, fonts::UI),
            INK_FAINT,
        );
        return;
    }

    let current_id = snap.timer.current_subject.as_ref().map(|s| s.id);
    let all_btn_w = if subjects.len() > 1 { 38.0 } else { 0.0 };
    let strip_right = rect.max.x - all_btn_w;

    let mut x = rect.min.x;
    for subject in subjects {
        let galley = ui.painter().layout_no_wrap(
            subject.title.clone(),
            font(12.0, fonts::UI),
            INK_DIM,
        );
        let chip_w = 11.0 + 6.0 + 7.0 + galley.size().x + 11.0;
        if x + chip_w > strip_right {
            break;
        }

        let chip = Rect::from_min_size(
            Pos2::new(x, rect.min.y),
            Vec2::new(chip_w, CHIP_HEIGHT),
        );
        // holiday:: snow settles on each subject chip
        crate::holiday::shelf(crate::holiday::id_of("chip", subject.id), chip);
        let resp = ui.interact(chip, sid(("mpt.chip", subject.id)), Sense::click());
        let selected = Some(subject.id) == current_id;
        let hovered = resp.hovered() && enabled;
        let h = ui.ctx().animate_bool_with_time(
            sid(("mpt.chip.hover", subject.id)),
            hovered,
            0.12,
        );

        let fill = if selected {
            SURFACE_RAISED
        } else {
            mix(Color32::TRANSPARENT, SURFACE, h)
        };
        ui.painter().rect_filled(chip, 2.0, fill);
        ui.painter().rect_stroke(
            chip,
            2.0,
            Stroke::new(1.0, if selected { LINE_STRONG } else { LINE }),
            StrokeKind::Inside,
        );

        ui.painter().circle_filled(
            Pos2::new(x + 11.0 + 3.0, chip.center().y),
            3.0,
            from_argb(subject.color_int),
        );
        ui.painter().galley(
            Pos2::new(x + 11.0 + 6.0 + 7.0, chip.center().y - galley.size().y / 2.0),
            galley,
            if selected { INK } else { INK_DIM },
        );

        if enabled {
            resp.clone()
                .on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() && enabled {
            app.send_timer(TimerCmd::SelectSubject(subject.id));
        }

        x += chip_w + 8.0;
    }

    if subjects.len() > 1 {
        let btn = Rect::from_min_size(
            Pos2::new(rect.max.x - 30.0, rect.min.y),
            Vec2::new(30.0, CHIP_HEIGHT),
        );
        crate::holiday::shelf(crate::holiday::id("all.subjects"), btn); // holiday::
        let resp = ui.interact(btn, sid("mpt.all_subjects"), Sense::click());
        let hovered = resp.hovered();
        ui.painter().rect_filled(
            btn,
            2.0,
            if hovered { SURFACE } else { Color32::TRANSPARENT },
        );
        ui.painter().rect_stroke(
            btn,
            2.0,
            Stroke::new(1.0, if hovered { LINE_STRONG } else { LINE }),
            StrokeKind::Inside,
        );
        ui.painter().text(
            btn.center(),
            Align2::CENTER_CENTER,
            "›",
            font(16.0, fonts::UI),
            if hovered { INK } else { INK_DIM },
        );
        resp.clone().on_hover_text("All subjects");
        resp.clone()
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.clicked() {
            app.all_subjects_rect = Some(btn);
        }
    }
}

/// The full list behind the `›` button: every subject with today's time, and
/// an inline "+ add subject" at the bottom that creates one on YPT.
fn all_subjects_menu(app: &mut MptApp, ctx: &egui::Context, ui: &mut Ui, snap: &Snap) {
    let Some(anchor) = app.all_subjects_rect else {
        return;
    };
    if snap.timer.subjects.is_empty() {
        app.all_subjects_rect = None;
        return;
    }

    // A create request keeps the input row open until the timer thread
    // reloads the subject list (or reports an error / the request times out),
    // so a second submit cannot race the first one.
    if let Some((before_len, before_notice, sent_at)) = &app.subject_create_pending {
        if snap.timer.subjects.len() != *before_len
            || snap.timer.notice != *before_notice
            || sent_at.elapsed() >= std::time::Duration::from_secs(8)
        {
            app.subject_create_pending = None;
            app.subject_creating = None;
        }
    }

    // Rows + hairline + add row. The add row grows into an input row.
    let adding = app.subject_creating.is_some();
    let rows = snap.timer.subjects.len() as f32;
    let height = (rows * 30.0 + 42.0).min(340.0);
    let below = anchor.bottom() + 4.0;
    let y = if below + height > ui.max_rect().max.y - 8.0 {
        (anchor.top() - height - 4.0).max(ui.max_rect().min.y + 4.0)
    } else {
        below
    };
    let x = anchor.min.x.min(ui.max_rect().max.x - 244.0).max(ui.max_rect().min.x + 4.0);

    let stats = snap.timer.display_stats();
    let current_id = snap.timer.current_subject.as_ref().map(|s| s.id);
    let enabled = !snap.timer.is_running && !snap.timer.is_resting;

    let area = egui::Area::new(sid("mpt.all_subjects.menu"))
        .order(egui::Order::Foreground)
        .fixed_pos(Pos2::new(x, y))
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(SURFACE_RAISED)
                .stroke(Stroke::new(1.0, LINE_STRONG))
                .corner_radius(2.0f32)
                .inner_margin(egui::Margin::same(5))
                .show(ui, |ui| {
                    ui.set_width(232.0);
                    egui::ScrollArea::vertical()
                        .max_height(330.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for subject in &snap.timer.subjects {
                                let (row, resp) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 30.0),
                                    Sense::click(),
                                );
                                let selected = Some(subject.id) == current_id;
                                if resp.hovered() {
                                    ui.painter().rect_filled(row, 2.0, SURFACE);
                                }
                                ui.painter().circle_filled(
                                    Pos2::new(row.min.x + 8.0, row.center().y),
                                    3.0,
                                    from_argb(subject.color_int),
                                );
                                ui.painter().text(
                                    Pos2::new(row.min.x + 19.0, row.center().y),
                                    Align2::LEFT_CENTER,
                                    &subject.title,
                                    if selected {
                                        font(12.5, fonts::UI_STRONG)
                                    } else {
                                        font(12.5, fonts::UI)
                                    },
                                    if selected { INK } else { INK_DIM },
                                );
                                let today = stats.ms_for(Some(subject.id), &subject.title);
                                if today > 0 {
                                    ui.painter().text(
                                        Pos2::new(row.max.x - 8.0, row.center().y),
                                        Align2::RIGHT_CENTER,
                                        format_hm(today),
                                        font(11.0, fonts::MONO),
                                        INK_FAINT,
                                    );
                                }
                                if resp.clicked() && enabled {
                                    app.send_timer(TimerCmd::SelectSubject(subject.id));
                                    app.all_subjects_rect = None;
                                }
                            }

                            // Inline creation: quiet row until clicked, then a
                            // one-line field. Enter creates, Esc cancels.
                            ui.painter().rect_filled(
                                Rect::from_min_max(
                                    Pos2::new(ui.min_rect().min.x + 6.0, ui.max_rect().min.y + 4.0),
                                    Pos2::new(ui.max_rect().max.x - 6.0, ui.max_rect().min.y + 5.0),
                                ),
                                0.0,
                                LINE,
                            );
                            if adding {
                                let (row, _) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 30.0),
                                    Sense::hover(),
                                );
                                if app.subject_create_pending.is_some() {
                                    ui.painter().text(
                                        Pos2::new(row.min.x + 8.0, row.center().y),
                                        Align2::LEFT_CENTER,
                                        "creating…",
                                        font(12.0, fonts::MONO),
                                        INK_FAINT,
                                    );
                                } else {
                                    let field_w = row.width() - 54.0;
                                    let response = egui::TextEdit::singleline(&mut app.subject_draft)
                                        .desired_width(field_w)
                                        .font(egui::FontSelection::FontId(font(12.5, fonts::UI)))
                                        .text_color(INK)
                                        .frame(egui::Frame::NONE)
                                        .show(ui);
                                    response.response.request_focus();
                                    ui.painter().text(
                                        Pos2::new(row.max.x - 8.0, row.center().y),
                                        Align2::RIGHT_CENTER,
                                        "↵",
                                        font(12.0, fonts::UI),
                                        INK_FAINT,
                                    );
                                    let title = app.subject_draft.trim().to_string();
                                    let submit =
                                        ui.input(|i| i.key_pressed(egui::Key::Enter)) && !title.is_empty();
                                    let cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
                                    if submit {
                                        app.send_timer(TimerCmd::CreateSubject(title));
                                        app.subject_draft.clear();
                                        // Keep the input row open (showing
                                        // "creating…") until the timer thread
                                        // reloads the list.
                                        app.subject_create_pending = Some((
                                            snap.timer.subjects.len(),
                                            snap.timer.notice.clone(),
                                            std::time::Instant::now(),
                                        ));
                                    } else if cancel {
                                        app.subject_draft.clear();
                                        app.subject_creating = None;
                                    }
                                }
                            } else {
                                let (row, resp) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 30.0),
                                    Sense::click(),
                                );
                                if resp.hovered() {
                                    ui.painter().rect_filled(row, 2.0, SURFACE);
                                }
                                ui.painter().text(
                                    Pos2::new(row.min.x + 8.0, row.center().y),
                                    Align2::LEFT_CENTER,
                                    "+ add subject",
                                    font(12.0, fonts::MONO),
                                    if resp.hovered() { INK } else { INK_FAINT },
                                );
                                // Creating is allowed mid-session, like YPT;
                                // selecting the new subject still waits for idle.
                                if resp.clicked() {
                                    app.subject_creating = Some(String::new());
                                    app.subject_draft.clear();
                                }
                            }
                        });
                });
        });

    // A click anywhere outside dismisses it.
    let menu = area.response.rect;
    let clicked_outside = ui.input(|i| {
        i.pointer
            .any_click()
            .then(|| i.pointer.interact_pos())
            .flatten()
            .map(|p| !menu.contains(p) && !anchor.contains(p))
            .unwrap_or(false)
    });
    if clicked_outside {
        app.all_subjects_rect = None;
    }
}

fn controls(app: &mut MptApp, ui: &mut Ui, at: Pos2, snap: &Snap) {
    let t = &snap.timer;
    let busy = t.busy;
    let mut x = at.x;
    let y = at.y;

    if !t.is_running && !t.is_resting {
        let label = if t.session_elapsed_ms > 0 {
            "Resume"
        } else {
            "Start"
        };
        let enabled = t.current_subject.is_some() && !busy;
        if action_button(ui, &mut x, y, label, ButtonKind::Primary, enabled, "start") {
            app.send_timer(TimerCmd::Start);
        }
        if t.session_elapsed_ms > 0 {
            if action_button(
                ui,
                &mut x,
                y,
                "Save & finish",
                ButtonKind::Ghost,
                !busy,
                "finish",
            ) {
                app.send_timer(TimerCmd::Stop);
            }
        }
    } else {
        let label = if t.is_resting { "Resume" } else { "Pause" };
        if action_button(ui, &mut x, y, label, ButtonKind::Primary, !busy, "pause") {
            app.send_timer(if t.is_resting {
                TimerCmd::Start
            } else {
                TimerCmd::Pause
            });
        }
        if action_button(ui, &mut x, y, "Stop", ButtonKind::Accent, !busy, "stop") {
            app.send_timer(TimerCmd::Stop);
        }
        if busy {
            spinner(ui, Pos2::new(x + 7.0, y + BUTTON_HEIGHT / 2.0), 12.0, INK_FAINT);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ButtonKind {
    Primary,
    Ghost,
    Accent,
}

/// A 42 px action button; returns true on click.
fn action_button(
    ui: &mut Ui,
    x: &mut f32,
    y: f32,
    label: &str,
    kind: ButtonKind,
    enabled: bool,
    id: &str,
) -> bool {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font(13.0, fonts::UI_STRONG), INK);
    let width = (galley.size().x + 52.0).max(96.0);
    let rect = Rect::from_min_size(Pos2::new(*x, y), Vec2::new(width, BUTTON_HEIGHT));
    // holiday:: snow settles on every study action button
    crate::holiday::shelf(crate::holiday::id(id), rect);
    let resp = ui.interact(rect, sid(("mpt.action", id)), Sense::click());
    let h = ui
        .ctx()
        .animate_bool_with_time(sid(("mpt.action.hover", id)), resp.hovered() && enabled, 0.12);

    let (bg, fg, border) = if !enabled {
        (SURFACE, INK_FAINT, None)
    } else {
        match kind {
            // The original only brightens on hover; no extra darkening while
            // the pointer is down.
            ButtonKind::Primary => (mix(SYNAPSE, Color32::WHITE, h), BACKGROUND, None),
            ButtonKind::Accent => (
                mix(Color32::TRANSPARENT, ACCENT, h),
                mix(ACCENT, INK, h),
                Some(ACCENT_SOFT),
            ),
            ButtonKind::Ghost => (
                mix(Color32::TRANSPARENT, SURFACE_RAISED, h),
                INK,
                Some(LINE_STRONG),
            ),
        }
    };

    ui.painter().rect_filled(rect, 2.0, bg);
    if let Some(border) = border {
        ui.painter()
            .rect_stroke(rect, 2.0, Stroke::new(1.0, border), StrokeKind::Inside);
    }
    // galley() only colours PLACEHOLDER runs — the ink baked in above would
    // win and leave a light label on the light primary slab. Override.
    ui.painter().galley_with_override_text_color(
        Pos2::new(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        fg,
    );

    if enabled {
        resp.clone()
            .on_hover_cursor(egui::CursorIcon::PointingHand);
    }

    *x += width + 10.0;
    resp.clicked() && enabled
}

fn notice_line(app: &mut MptApp, ui: &mut Ui, rect: Rect, notice: &str) {
    crate::holiday::text(crate::holiday::id("notice"), rect); // holiday::
    ui.painter().text(
        Pos2::new(rect.min.x, rect.min.y + 2.0),
        Align2::LEFT_TOP,
        "ⓘ",
        font(12.0, fonts::UI),
        INK_FAINT,
    );
    let galley = ui.painter().layout(
        notice.to_string(),
        font(12.0, fonts::UI),
        INK_DIM,
        rect.width() - 34.0,
    );
    ui.painter()
        .galley(Pos2::new(rect.min.x + 20.0, rect.min.y), galley, INK_DIM);

    let close = Rect::from_min_size(
        Pos2::new(rect.max.x - 14.0, rect.min.y),
        Vec2::new(14.0, 14.0),
    );
    let resp = ui.interact(close, sid("mpt.notice.close"), Sense::click());
    ui.painter().text(
        close.center(),
        Align2::CENTER_CENTER,
        "✕",
        font(11.0, fonts::UI),
        if resp.hovered() { INK } else { INK_FAINT },
    );
    if resp.clicked() {
        app.send_timer(TimerCmd::ClearNotice);
    }
}

// --------------------------------------------------------------- subject panel

fn subject_panel(app: &mut MptApp, ctx: &egui::Context, ui: &mut Ui, rect: Rect, snap: &Snap) {
    let inner = Rect::from_min_max(
        Pos2::new(rect.min.x + 20.0, rect.min.y + 26.0),
        Pos2::new(rect.max.x - 20.0, rect.max.y - 18.0),
    );
    let stats = effective_stats(snap);
    let idle = !snap.timer.is_running && !snap.timer.is_resting;
    let current_id = snap.timer.current_subject.as_ref().map(|s| s.id);

    let caps = ui
        .painter()
        .layout_job(caps_job("TODAY BY SUBJECT", INK_FAINT));
    ui.painter().galley(
        Pos2::new(inner.min.x, inner.min.y + caps_lift(caps.size().y, 11.0)),
        caps,
        INK_FAINT,
    );
    ui.painter().text(
        Pos2::new(inner.max.x, inner.min.y + 1.0),
        Align2::RIGHT_TOP,
        format_hm_compact(stats.total_ms),
        font(11.0, fonts::MONO),
        INK_FAINT,
    );
    // holiday:: snow dusts the panel header and compact total
    crate::holiday::text(
        crate::holiday::id("panel.caps"),
        Rect::from_min_size(Pos2::new(inner.min.x, inner.min.y), Vec2::new(inner.width(), 16.0)),
    );

    // Reserve the footer, group presence block and offline strip before the
    // subject list gets its height. The group block sits just above the footer
    // (the lower part of the right tab), where there is room without pushing
    // today's list out of view.
    let footer_h = 52.0;
    let offline_h = if snap.offline.wants_offline() { 27.0 } else { 0.0 };
    let group_h = if snap.groups.groups.is_empty() {
        0.0
    } else {
        GROUP_TAB_HEIGHT + 10.0 + GROUP_ROW_HEIGHT + 8.0
    };
    let list = Rect::from_min_max(
        Pos2::new(inner.min.x, inner.min.y + 18.0),
        Pos2::new(inner.max.x, inner.max.y - footer_h - offline_h - group_h),
    );

    if stats.subjects.is_empty() {
        ui.painter().text(
            list.min,
            Align2::LEFT_TOP,
            "Nothing logged yet today.\nPress start and the hours appear here.",
            font(12.0, fonts::UI),
            INK_FAINT,
        );
    } else {
        let max_ms = stats.subjects.first().map(|s| s.ms).unwrap_or(0).max(1);
        ui.scope_builder(egui::UiBuilder::new().max_rect(list), |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for row in &stats.subjects {
                        let (row_rect, resp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), STAT_ROW_HEIGHT),
                            Sense::click(),
                        );
                        let h = ui.ctx().animate_bool_with_time(
                            sid(("mpt.row.hover", row.id, row.title.as_str())),
                            resp.hovered() && idle,
                            0.12,
                        );
                        if h > 0.002 {
                            ui.painter()
                                .rect_filled(row_rect, 2.0, mix(Color32::TRANSPARENT, SURFACE, h));
                        }

                        let colour = from_argb(row.color_int);
                        ui.painter().rect_filled(
                            Rect::from_min_size(
                                Pos2::new(row_rect.min.x + 8.0, row_rect.min.y + 6.0),
                                Vec2::new(2.0, 12.0),
                            ),
                            0.0,
                            colour,
                        );
                        ui.painter().text(
                            Pos2::new(row_rect.min.x + 19.0, row_rect.min.y + 6.0),
                            Align2::LEFT_TOP,
                            &row.title,
                            font(12.5, fonts::UI),
                            if idle && row.id == current_id {
                                INK
                            } else {
                                INK_DIM
                            },
                        );
                        ui.painter().text(
                            Pos2::new(row_rect.max.x - 8.0, row_rect.min.y + 6.0),
                            Align2::RIGHT_TOP,
                            format_hm(row.ms),
                            font(11.5, fonts::MONO),
                            INK,
                        );

                        // Hairline track with a coloured fill sized against the
                        // biggest subject of the day.
                        let track_y = row_rect.min.y + 27.0;
                        let x0 = row_rect.min.x + 8.0;
                        let x1 = row_rect.max.x - 8.0;
                        // holiday:: snow gathers along each subject's bar track
                        crate::holiday::line(
                            crate::holiday::id_of("panel.bar", row.id.unwrap_or(-1)),
                            Rect::from_min_max(Pos2::new(x0, track_y), Pos2::new(x1, track_y + 2.0)),
                        );
                        ui.painter().rect_filled(
                            Rect::from_min_max(
                                Pos2::new(x0, track_y),
                                Pos2::new(x1, track_y + 2.0),
                            ),
                            0.0,
                            LINE,
                        );
                        let target = (row.ms as f32 / max_ms as f32).clamp(0.0, 1.0);
                        let fraction = ui.ctx().animate_value_with_time(
                            sid(("mpt.bar", row.id, row.title.as_str())),
                            target,
                            0.45,
                        );
                        ui.painter().rect_filled(
                            Rect::from_min_max(
                                Pos2::new(x0, track_y),
                                Pos2::new(x0 + (x1 - x0) * fraction, track_y + 2.0),
                            ),
                            0.0,
                            colour,
                        );

                        if resp.clicked() && idle {
                            if let Some(id) = row.id {
                                app.send_timer(TimerCmd::SelectSubject(id));
                            }
                        }
                        if idle {
                            resp.clone()
                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                        }
                    }
                });
        });
    }

    let mut y = list.max.y;

    // Group presence: a group switcher above up to four studying members of
    // the selected group. Only shown for accounts that belong to a group.
    if group_h > 0.0 {
        group_block(app, ui, Rect::from_min_max(
            Pos2::new(inner.min.x, y),
            Pos2::new(inner.max.x, y + group_h),
        ), snap);
        y += group_h;
    }

    // Offline strip: one small line. Hidden entirely when online and empty;
    // shows queue depth when it exists; clicking it enters or leaves
    // offline mode. Not a banner — part of the layout's quiet furniture.
    if snap.offline.wants_offline() {
        let offline_line = Rect::from_min_max(
            Pos2::new(inner.min.x, y),
            Pos2::new(inner.max.x, y + 1.0),
        );
        ui.painter().rect_filled(offline_line, 0.0, LINE);
        crate::holiday::line(crate::holiday::id("offline.line"), offline_line); // holiday::
        y += 7.0;
        let strip_rect = Rect::from_min_max(
            Pos2::new(inner.min.x, y - 2.0),
            Pos2::new(inner.max.x, y + 16.0),
        );
        let count = snap.offline.pending_count();
        let mode = snap.offline.offline_mode;
        let label = if snap.offline.is_syncing {
            "syncing saved sessions…".to_string()
        } else if count > 0 {
            let unit = if count == 1 { "session" } else { "sessions" };
            if mode {
                format!("offline mode · {count} {unit} saved")
            } else {
                format!("{count} {unit} waiting to sync")
            }
        } else {
            "offline mode".to_string()
        };
        let resp = ui.interact(strip_rect, sid("mpt.offline.strip"), Sense::click());
        if resp.hovered() {
            ui.painter()
                .rect_filled(strip_rect, 2.0, mix(Color32::TRANSPARENT, SURFACE, 1.0));
        }
        // The dot is accent-coloured in offline mode (an intentional choice),
        // faint when only the queue is left from a dropped connection.
        let dot = if mode { ACCENT } else { INK_FAINT };
        ui.painter().circle_filled(Pos2::new(inner.min.x + 4.0, y + 5.0), 2.0, dot);
        ui.painter().text(
            Pos2::new(inner.min.x + 13.0, y),
            Align2::LEFT_TOP,
            label,
            font(11.0, fonts::MONO),
            if mode { INK } else { INK_FAINT },
        );
        ui.painter().text(
            Pos2::new(inner.max.x, y),
            Align2::RIGHT_TOP,
            if mode { "turn off" } else { "turn on" },
            font(11.0, fonts::MONO),
            if resp.hovered() { INK } else { INK_FAINT },
        );
        if resp.clicked() {
            let _ = app.offline_tx.send(OfflineCmd::SetOffline(!mode));
        }
    }

    // Footer: account and sign-out.
    let footer_top = inner.max.y - 38.0;
    let footer_line = Rect::from_min_max(
        Pos2::new(inner.min.x, footer_top),
        Pos2::new(inner.max.x, footer_top + 1.0),
    );
    ui.painter().rect_filled(footer_line, 0.0, LINE);
    crate::holiday::line(crate::holiday::id("footer.line"), footer_line); // holiday::
    ui.painter().text(
        Pos2::new(inner.min.x, footer_top + 12.0),
        Align2::LEFT_TOP,
        &snap.user_name,
        font(13.0, fonts::UI),
        INK,
    );
    ui.painter().text(
        Pos2::new(inner.min.x, footer_top + 30.0),
        Align2::LEFT_TOP,
        if snap.offline.offline_mode {
            "offline mode"
        } else {
            "connected to YPT"
        },
        font(11.0, fonts::MONO),
        INK_FAINT,
    );

    let logout = Rect::from_min_size(
        Pos2::new(inner.max.x - 22.0, footer_top + 12.0),
        Vec2::new(22.0, 22.0),
    );
    crate::holiday::shelf(crate::holiday::id("footer.logout"), logout); // holiday::
    let resp = ui.interact(logout, sid("mpt.logout"), Sense::click());
    ui.painter().text(
        logout.center(),
        Align2::CENTER_CENTER,
        "⎋",
        font(14.0, fonts::UI),
        if resp.hovered() { INK } else { INK_FAINT },
    );
    resp.clone().on_hover_text("Sign out");
    if resp.clicked() {
        app.logout_requested = true;
    }

    update_button(app, ui, Rect::from_min_max(
        Pos2::new(inner.min.x + 130.0, footer_top + 10.0),
        Pos2::new(inner.max.x - 34.0, footer_top + 34.0),
    ));

    let _ = ctx;
}

/// Update control at the footer's right edge. The check runs on every launch,
/// so a newer release lights this up as soon as the app opens. Clicking the
/// update label starts the download and reveals an inline progress bar with
/// live percentage and speed; when the download finishes, a Restart button
/// replaces it and applies the update on click.
fn update_button(app: &mut MptApp, ui: &mut Ui, rect: Rect) {
    let state = app.update.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // The download worker publishes progress and speed asynchronously; keep
    // repainting while it runs so the readout is real time.
    if matches!(state, crate::updater::UpdateState::Downloading { .. }) {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }

    let visible = matches!(
        state,
        crate::updater::UpdateState::Available { .. }
            | crate::updater::UpdateState::Downloading { .. }
            | crate::updater::UpdateState::Ready
            | crate::updater::UpdateState::Failed(_)
    );
    if !visible {
        return;
    }
    crate::holiday::shelf(crate::holiday::id("footer.update"), rect); // holiday::

    // Downloading: an inline progress bar with live percentage and speed.
    if let crate::updater::UpdateState::Downloading {
        progress,
        speed,
        done,
        total,
    } = &state
    {
        let pct = (progress.clamp(0.0, 1.0) * 100.0) as u32;
        let rate = crate::updater::format_speed(*speed);
        let label = if *total > 0 {
            format!("{pct}% · {rate}")
        } else {
            format!("downloading · {rate}")
        };
        ui.painter().text(
            Pos2::new(rect.right(), rect.min.y),
            Align2::RIGHT_TOP,
            label,
            font(10.5, fonts::MONO),
            INK_DIM,
        );
        // Track + filled bar just under the label, right-aligned to the footer.
        let bar_y = rect.max.y - 4.0;
        let track = Rect::from_min_max(
            Pos2::new(rect.min.x, bar_y),
            Pos2::new(rect.max.x, bar_y + 3.0),
        );
        ui.painter().rect_filled(track, 1.5, LINE);
        let fill = if *total > 0 {
            progress.clamp(0.0, 1.0)
        } else {
            // Indeterminate sweep when the server omits Content-Length.
            ((ui.input(|i| i.time) * 1.2).sin().abs() * 0.35 + 0.1) as f32
        };
        let w = rect.width() * fill;
        if w > 0.5 {
            ui.painter().rect_filled(
                Rect::from_min_size(Pos2::new(rect.max.x - w, bar_y), Vec2::new(w, 3.0)),
                1.5,
                ACCENT,
            );
        }
        let tip = if *total > 0 {
            format!(
                "{} of {} · {rate}",
                crate::updater::format_bytes(*done),
                crate::updater::format_bytes(*total)
            )
        } else {
            format!("{} · {rate}", crate::updater::format_bytes(*done))
        };
        ui.interact(rect, sid("mpt.update"), Sense::hover())
            .on_hover_text(tip);
        return;
    }

    // Ready: a distinct Restart button that swaps and relaunches the exe.
    if state == crate::updater::UpdateState::Ready {
        let btn = Rect::from_min_max(
            Pos2::new(rect.right() - 72.0, rect.min.y),
            Pos2::new(rect.right(), rect.max.y),
        );
        let resp = ui.interact(btn, sid("mpt.update"), Sense::click());
        let hover = resp.hovered();
        ui.painter().rect_filled(
            btn,
            3.0,
            mix(SYNAPSE, Color32::WHITE, if hover { 0.35 } else { 0.0 }),
        );
        ui.painter().text(
            btn.center(),
            Align2::CENTER_CENTER,
            "Restart",
            font(11.0, fonts::UI_STRONG),
            BACKGROUND,
        );
        resp.clone()
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        resp.clone().on_hover_text("Restart to apply the update");
        if resp.clicked() {
            crate::updater::apply(app.update.clone());
        }
        return;
    }

    // Available / Failed: a quiet text action on the right edge.
    let (label, clickable) = match &state {
        crate::updater::UpdateState::Available { version, .. } => {
            (format!("update to {version}"), true)
        }
        crate::updater::UpdateState::Failed(_) => ("retry update".into(), true),
        _ => return,
    };

    let resp = ui.interact(rect, sid("mpt.update"), Sense::click());
    let hover = resp.hovered() && clickable;
    ui.painter().text(
        Pos2::new(rect.right(), rect.center().y),
        Align2::RIGHT_CENTER,
        label,
        font(11.0, fonts::MONO),
        if hover { Color32::WHITE } else { ACCENT },
    );
    if hover {
        resp.clone()
            .on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    if let crate::updater::UpdateState::Failed(e) = &state {
        if resp.hovered() {
            resp.clone().on_hover_text(e.clone());
        }
    } else if let crate::updater::UpdateState::Available { size, .. } = &state {
        if resp.hovered() {
            resp.clone().on_hover_text(format!("{:.1} MB", *size as f32 / 1_048_576.0));
        }
    }

    if !resp.clicked() || !clickable {
        return;
    }
    match state {
        crate::updater::UpdateState::Failed(_) => {
            crate::updater::check(app.update.clone());
        }
        crate::updater::UpdateState::Available { url, sha256, .. } => {
            crate::updater::download(app.update.clone(), url, sha256);
        }
        _ => {}
    }
}

// --------------------------------------------------------------- group presence

/// The lower part of the right tab: a switcher to pick which of my groups to
/// look at, then up to four studying members with their avatars and today's time.
fn group_block(app: &mut MptApp, ui: &mut Ui, rect: Rect, snap: &Snap) {
    let groups = &snap.groups.groups;
    if groups.is_empty() {
        return;
    }
    let selected = snap
        .groups
        .selected_group(app.selected_group_id)
        .or_else(|| groups.first());

    let group_line = Rect::from_min_max(
        Pos2::new(rect.min.x, rect.min.y),
        Pos2::new(rect.max.x, rect.min.y + 1.0),
    );
    ui.painter().rect_filled(group_line, 0.0, LINE);
    crate::holiday::line(crate::holiday::id("group.line"), group_line); // holiday::

    // Tab strip: the selected group plus small dots for the others; clicking
    // anywhere on the tab opens the full group switcher.
    let tab = Rect::from_min_size(
        Pos2::new(rect.min.x, rect.min.y + 8.0),
        Vec2::new(rect.width(), GROUP_TAB_HEIGHT),
    );
    crate::holiday::shelf(crate::holiday::id("group.tab"), tab); // holiday::
    let resp = ui.interact(tab, sid("mpt.group.tab"), Sense::click());
    let hover = ui
        .ctx()
        .animate_bool_with_time(sid("mpt.group.tab.hover"), resp.hovered(), 0.12);
    if hover > 0.002 {
        ui.painter()
            .rect_filled(tab, 2.0, mix(Color32::TRANSPARENT, SURFACE, hover));
    }
    ui.painter().text(
        Pos2::new(tab.min.x + 2.0, tab.center().y),
        Align2::LEFT_CENTER,
        "GROUP",
        font(11.0, fonts::UI),
        INK_FAINT,
    );

    // Right-side furniture (live badge + dots) is laid out first so the name
    // is ellipsized against the room actually left of it.
    let chevron_w = 18.0;
    let name_x = tab.min.x + 48.0;
    let mut reserved_left = tab.max.x - chevron_w - 4.0;
    let mut dot_x = reserved_left;

    // Active count for the selected group, plus one faint dot per other group.
    let count = selected
        .and_then(|g| snap.groups.active_counts.get(&g.id).copied())
        .unwrap_or(0);
    if count > 0 {
        let badge = format!("{count} live");
        let g = ui
            .painter()
            .layout_no_wrap(badge, font(10.0, fonts::MONO), OK);
        dot_x -= g.size().x;
        ui.painter().galley(
            Pos2::new(dot_x, tab.center().y - g.size().y / 2.0),
            g,
            OK,
        );
        reserved_left = dot_x - 6.0;
        dot_x = reserved_left;
    }
    for g in groups {
        if Some(g.id) == selected.map(|s| s.id) {
            continue;
        }
        dot_x -= 9.0;
        let live = snap.groups.active_counts.get(&g.id).copied().unwrap_or(0) > 0;
        ui.painter()
            .circle_filled(Pos2::new(dot_x, tab.center().y), 2.0, if live { OK } else { INK_FAINT });
        reserved_left = reserved_left.min(dot_x - 4.0);
    }

    // Selected group name, ellipsized into the room left of the chevron.
    let name_w = (reserved_left - name_x).max(20.0);
    let label = selected.map(|g| g.name.as_str()).unwrap_or("No group");
    let name_galley = ellipsize(ui, label, font(12.0, fonts::UI_STRONG), INK, name_w);
    ui.painter()
        .galley(Pos2::new(name_x, tab.center().y - name_galley.size().y / 2.0), name_galley, INK);

    ui.painter().text(
        Pos2::new(tab.max.x - 2.0, tab.center().y),
        Align2::RIGHT_CENTER,
        "›",
        font(16.0, fonts::UI),
        if resp.hovered() { INK } else { INK_DIM },
    );
    resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        // Clicking the tab toggles the switcher, so an open menu can also be
        // dismissed from its own anchor.
        app.group_menu_rect = if app.group_menu_rect.is_some() {
            None
        } else {
            Some(tab)
        };
    }

    // Show members who studied today; only render slots that have data.
    let studying: Vec<&GroupMemberModel> = snap.groups.studying.iter().take(STRIP_SLOTS).collect();
    if studying.is_empty() {
        // No one studied today - keep the reserved height and say so instead
        // of drawing empty placeholder circles.
        let empty_y = tab.bottom() + 8.0 + GROUP_ROW_HEIGHT * 0.5;
        let empty_label = if snap.groups.is_loading {
            "Loading…"
        } else {
            "No activity today"
        };
        ui.painter().text(
            Pos2::new(rect.center().x, empty_y),
            Align2::CENTER_CENTER,
            empty_label,
            font(11.0, fonts::UI),
            INK_FAINT,
        );
        return;
    }

    let row_top = tab.bottom() + 8.0;
    let row = Rect::from_min_size(
        Pos2::new(rect.min.x, row_top),
        Vec2::new(rect.width(), GROUP_ROW_HEIGHT),
    );
    // Dynamic slot width based on how many members we have (up to 4)
    let count = studying.len().min(STRIP_SLOTS);
    let slot_w = row.width() / count as f32;
    let avatar_size = (slot_w - 8.0).min(44.0).max(32.0);

    // Animation time for effects
    let time = ui.input(|i| i.time);

    for (i, member) in studying.iter().enumerate() {
        let cell = Rect::from_min_size(
            Pos2::new(row.min.x + i as f32 * slot_w, row.min.y),
            Vec2::new(slot_w, row.height()),
        );

        let cx = cell.center().x;
        let avatar_y = row.min.y + avatar_size * 0.5 + 4.0;
        let center = Pos2::new(cx, avatar_y);

        // holiday:: snow rests on the studicon (and its hat) and on the time
        crate::holiday::shelf(
            crate::holiday::id_of("group.avatar", i as i64),
            Rect::from_center_size(center, Vec2::splat(avatar_size)),
        );
        crate::holiday::text(
            crate::holiday::id_of("group.time", i as i64),
            Rect::from_min_size(
                Pos2::new(cx - slot_w * 0.5, row.min.y + avatar_size + 22.0),
                Vec2::new(slot_w, 14.0),
            ),
        );

        // Draw the studicon character
        draw_studicon(ui, center, avatar_size, member, time);

        // Name below avatar
        let name = ellipsize(
            ui,
            &member.name,
            font(10.0, fonts::UI),
            INK,
            slot_w - 4.0,
        );
        ui.painter().galley(
            Pos2::new(cx - name.size().x / 2.0, row.min.y + avatar_size + 9.0),
            name,
            INK,
        );

        // Study time below name
        let time_str = format_hm(member.study_ms);
        let t_galley = ui.painter().layout_no_wrap(time_str, font(9.0, fonts::MONO), INK_FAINT);
        ui.painter().galley(
            Pos2::new(cx - t_galley.size().x / 2.0, row.min.y + avatar_size + 22.0),
            t_galley,
            INK_FAINT,
        );
    }

    // Throttle the studicon animation to ~15 fps instead of requesting a
    // full-rate repaint every frame, which kept the whole UI at 60+ fps.
    let interval = if studying.iter().any(|m| m.is_active()) {
        std::time::Duration::from_millis(66)
    } else {
        std::time::Duration::from_millis(200)
    };
    ui.ctx().request_repaint_after(interval);
}

/// Draw a minimal studicon character - a cute, simple figure that represents
/// a studying person. Style varies based on study time (more intense = more "on fire").
fn draw_studicon(ui: &mut Ui, center: Pos2, size: f32, member: &GroupMemberModel, time: f64) {
    let painter = ui.painter();
    let is_live = member.is_active();
    let hours = member.study_ms as f64 / 3_600_000.0;

    // Intensity level based on study time (like YPT's poses)
    let intensity = if hours >= 10.0 {
        4 // explosion/fire
    } else if hours >= 6.0 {
        3 // intense
    } else if hours >= 3.0 {
        2 // working hard
    } else if hours >= 1.0 {
        1 // warming up
    } else {
        0 // just started
    };

    let r = size * 0.5;

    // Glow effect for live members - pulsing ring
    if is_live {
        let pulse = ((time * 2.5).sin() * 0.5 + 0.5) as f32;
        let glow_r = r + 4.0 + pulse * 3.0;
        let glow_alpha = (60.0 + pulse * 50.0) as u8;

        // Color based on intensity
        let glow_base = match intensity {
            4 => Color32::from_rgb(0xFF, 0x6B, 0x35), // orange fire
            3 => Color32::from_rgb(0xFF, 0x8C, 0x42), // warm orange
            _ => OK,
        };
        let glow_color = Color32::from_rgba_unmultiplied(glow_base.r(), glow_base.g(), glow_base.b(), glow_alpha);

        painter.circle_stroke(center, glow_r, Stroke::new(2.0 + pulse, glow_color));

        // Inner subtle glow
        let inner_alpha = (30.0 + pulse * 20.0) as u8;
        let inner_glow = Color32::from_rgba_unmultiplied(glow_base.r(), glow_base.g(), glow_base.b(), inner_alpha);
        painter.circle_filled(center, r + 2.0, inner_glow);
    }

    // Body circle - raised when live, resting on the surface when not.
    let body_color = if is_live { SURFACE_RAISED } else { SURFACE };
    painter.circle_filled(center, r, body_color);
    painter.circle_stroke(center, r, Stroke::new(1.0, LINE_STRONG));

    // Face area (upper portion of circle)
    let face_y = center.y - r * 0.15;

    // Eyes - simple dots, blink occasionally
    let blink_cycle = (time * 0.3).fract();
    let is_blinking = blink_cycle > 0.95;
    let eye_spread = r * 0.28;
    let eye_y = face_y - r * 0.05;

    if is_blinking {
        // Closed eyes (happy lines)
        let eye_w = r * 0.12;
        painter.line_segment(
            [Pos2::new(center.x - eye_spread - eye_w, eye_y), Pos2::new(center.x - eye_spread + eye_w, eye_y)],
            Stroke::new(1.5, INK_DIM),
        );
        painter.line_segment(
            [Pos2::new(center.x + eye_spread - eye_w, eye_y), Pos2::new(center.x + eye_spread + eye_w, eye_y)],
            Stroke::new(1.5, INK_DIM),
        );
    } else {
        // Open eyes
        let eye_size = r * 0.08;
        painter.circle_filled(Pos2::new(center.x - eye_spread, eye_y), eye_size, INK);
        painter.circle_filled(Pos2::new(center.x + eye_spread, eye_y), eye_size, INK);
    }

    // Expression based on intensity
    let mouth_y = face_y + r * 0.25;
    match intensity {
        4 => {
            // Fire mode - determined expression, slight frown of concentration
            let mouth_w = r * 0.15;
            painter.line_segment(
                [Pos2::new(center.x - mouth_w, mouth_y), Pos2::new(center.x + mouth_w, mouth_y)],
                Stroke::new(1.5, INK_DIM),
            );
            // Fire particles above head
            if is_live {
                let fire_phase = ((time * 4.0).sin() * 0.5 + 0.5) as f32;
                let fire_colors = [
                    Color32::from_rgb(0xFF, 0x6B, 0x35),
                    Color32::from_rgb(0xFF, 0x8C, 0x42),
                    Color32::from_rgb(0xFF, 0xA5, 0x00),
                ];
                for (j, &color) in fire_colors.iter().enumerate() {
                    let angle = (time * 3.0 + j as f64 * 2.1).sin() as f32 * 0.3;
                    let fx = center.x + angle * r * 0.4 + (j as f32 - 1.0) * r * 0.25;
                    let fy = center.y - r - 4.0 - fire_phase * 4.0 - j as f32 * 3.0;
                    let fsize = (3.0 - j as f32) * (0.8 + fire_phase * 0.4);
                    painter.circle_filled(Pos2::new(fx, fy), fsize, color);
                }
            }
        }
        3 => {
            // Intense - focused, small determined mouth
            painter.circle_filled(Pos2::new(center.x, mouth_y), r * 0.06, INK_DIM);
        }
        2 => {
            // Working - slight smile
            let smile_w = r * 0.18;
            let points = [
                Pos2::new(center.x - smile_w, mouth_y - r * 0.02),
                Pos2::new(center.x, mouth_y + r * 0.06),
                Pos2::new(center.x + smile_w, mouth_y - r * 0.02),
            ];
            painter.line_segment([points[0], points[1]], Stroke::new(1.5, INK_DIM));
            painter.line_segment([points[1], points[2]], Stroke::new(1.5, INK_DIM));
        }
        1 => {
            // Warming up - neutral/slight smile
            let mouth_w = r * 0.12;
            painter.line_segment(
                [Pos2::new(center.x - mouth_w, mouth_y), Pos2::new(center.x + mouth_w, mouth_y + r * 0.03)],
                Stroke::new(1.5, INK_DIM),
            );
        }
        _ => {
            // Just started - small neutral
            painter.circle_filled(Pos2::new(center.x, mouth_y), r * 0.04, INK_FAINT);
        }
    }

    // Sweat drops for high intensity (but not fire level)
    if intensity == 2 || intensity == 3 {
        if is_live {
            let sweat_phase = ((time * 2.0).sin() * 0.5 + 0.5) as f32;
            let sweat_y = face_y - r * 0.3 + sweat_phase * 2.0;
            let sweat_alpha = (100.0 - sweat_phase * 50.0) as u8;
            painter.circle_filled(
                Pos2::new(center.x + r * 0.4, sweat_y),
                2.0,
                Color32::from_rgba_unmultiplied(0x87, 0xCE, 0xEB, sweat_alpha),
            );
        }
    }

    // Book/desk indicator at bottom for studying context
    if is_live {
        let desk_y = center.y + r * 0.6;
        let desk_w = r * 0.5;
        painter.rect_filled(
            Rect::from_center_size(Pos2::new(center.x, desk_y), Vec2::new(desk_w, r * 0.12)),
            1.0,
            INK_FAINT,
        );
    }

    // holiday:: small Santa hat on each studicon.
    if crate::holiday::enabled() {
        crate::holiday::draw_hat(painter, center, r, time);
    }
}

/// Pick the group whose studying members the strip shows.
fn group_menu(app: &mut MptApp, ctx: &egui::Context, ui: &mut Ui, snap: &Snap) {
    let Some(anchor) = app.group_menu_rect else {
        return;
    };
    let groups = &snap.groups.groups;
    if groups.is_empty() {
        app.group_menu_rect = None;
        return;
    }

    // Calculate menu width based on content (longest group name + padding)
    let mut max_name_w: f32 = 0.0;
    for group in groups {
        let galley = ui.painter().layout_no_wrap(
            group.name.clone(),
            font(12.5, fonts::UI),
            INK,
        );
        max_name_w = max_name_w.max(galley.size().x);
    }
    // dot (20) + name + padding (16) + optional "X studying" (~70)
    let menu_width = (max_name_w + 106.0).min(280.0).max(140.0);

    let rows = groups.len() as f32;
    let height = (rows * 32.0 + 10.0).min(260.0);
    let below = anchor.bottom() + 4.0;
    let y = if below + height > ui.max_rect().max.y - 8.0 {
        (anchor.top() - height - 4.0).max(ui.max_rect().min.y + 4.0)
    } else {
        below
    };
    let x = anchor.min.x.min(ui.max_rect().max.x - menu_width - 8.0).max(ui.max_rect().min.x + 4.0);

    let area = egui::Area::new(sid("mpt.group.menu"))
        .order(egui::Order::Foreground)
        .fixed_pos(Pos2::new(x, y))
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(SURFACE_RAISED)
                .stroke(Stroke::new(1.0, LINE_STRONG))
                .corner_radius(4.0f32)
                .inner_margin(egui::Margin::same(4))
                .show(ui, |ui| {
                    ui.set_width(menu_width);
                    egui::ScrollArea::vertical()
                        .max_height(250.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            // The tab falls back to the first group when no
                            // explicit selection exists; mark the same one here.
                            let selected_id = snap
                                .groups
                                .selected_group(app.selected_group_id)
                                .or_else(|| groups.first())
                                .map(|g| g.id);
                            for group in groups {
                                let (row, resp) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 32.0),
                                    Sense::click(),
                                );
                                let selected = selected_id == Some(group.id);

                                // Smooth hover animation
                                let hover_t = ui.ctx().animate_bool_with_time(
                                    sid(("mpt.group.row.hover", group.id)),
                                    resp.hovered(),
                                    0.1,
                                );
                                if hover_t > 0.01 || selected {
                                    let bg = if selected {
                                        mix(SURFACE, SURFACE_RAISED, 0.5)
                                    } else {
                                        mix(Color32::TRANSPARENT, SURFACE, hover_t)
                                    };
                                    ui.painter().rect_filled(row, 3.0, bg);
                                }

                                let live = snap.groups.active_counts.get(&group.id).copied().unwrap_or(0);
                                // Live indicator dot
                                ui.painter().circle_filled(
                                    Pos2::new(row.min.x + 10.0, row.center().y),
                                    3.0,
                                    if live > 0 { OK } else { INK_FAINT },
                                );

                                // Group name
                                let name_max_w = row.width() - if live > 0 { 90.0 } else { 28.0 };
                                let name = ellipsize(
                                    ui,
                                    &group.name,
                                    font(12.0, fonts::UI),
                                    if selected { INK } else { INK_DIM },
                                    name_max_w,
                                );
                                ui.painter().galley(
                                    Pos2::new(row.min.x + 22.0, row.center().y - name.size().y / 2.0),
                                    name,
                                    if selected { INK } else { INK_DIM },
                                );

                                // Live count badge
                                if live > 0 {
                                    let badge = format!("{live} live");
                                    let badge_galley = ui.painter().layout_no_wrap(
                                        badge,
                                        font(9.5, fonts::MONO),
                                        OK,
                                    );
                                    ui.painter().galley(
                                        Pos2::new(row.max.x - badge_galley.size().x - 8.0, row.center().y - badge_galley.size().y / 2.0),
                                        badge_galley,
                                        OK,
                                    );
                                }

                                if resp.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if resp.clicked() {
                                    app.selected_group_id = Some(group.id);
                                    let _ = app.group_tx.send(crate::groups::GroupCmd::Select(Some(group.id)));
                                    app.group_menu_rect = None;
                                }
                            }
                        });
                });
        });

    let menu = area.response.rect;
    let clicked_outside = ui.input(|i| {
        i.pointer
            .any_click()
            .then(|| i.pointer.interact_pos())
            .flatten()
            .map(|p| !menu.contains(p) && !anchor.contains(p))
            .unwrap_or(false)
    });
    if clicked_outside {
        app.group_menu_rect = None;
    }
}

fn ellipsize(
    ui: &Ui,
    text: &str,
    font_id: egui::FontId,
    color: Color32,
    max_w: f32,
) -> std::sync::Arc<egui::text::Galley> {
    let galley = ui.painter().layout_no_wrap(text.to_string(), font_id.clone(), color);
    if galley.size().x <= max_w {
        return galley;
    }
    // Binary search for the longest prefix that fits with the ellipsis. The
    // width grows with the prefix, so the loop is O(log n) layouts instead of
    // one per dropped character (long names sit in the 30s poll path).
    let chars: Vec<char> = text.chars().collect();
    let mut low = 0usize;
    let mut high = chars.len().saturating_sub(1);
    let mut best: Option<std::sync::Arc<egui::text::Galley>> = None;
    while low <= high {
        let mid = (low + high) / 2;
        let shorter: String = chars[..mid].iter().collect::<String>() + "…";
        let g = ui.painter().layout_no_wrap(shorter, font_id.clone(), color);
        if g.size().x <= max_w {
            best = Some(g);
            low = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            high = mid - 1;
        }
    }
    best.unwrap_or_else(|| ui.painter().layout_no_wrap("…".to_string(), font_id, color))
}

// ----------------------------------------------------------------- mini player

fn mini_body(app: &mut MptApp, ui: &mut Ui, snap: &Snap) {
    let body = ui.available_rect_before_wrap();
    if body.width() < 40.0 || body.height() < 30.0 {
        return;
    }
    // Flutter: Padding LTRB(16, 10, 12, 12).
    let inner = Rect::from_min_max(
        Pos2::new(body.min.x + 16.0, body.min.y + 10.0),
        Pos2::new(body.max.x - 12.0, body.max.y - 12.0),
    );
    let t = &snap.timer;
    let running = t.is_running;
    let resting = t.is_resting;
    let busy = t.busy;

    // Two 36 px actions on the right, vertically centred.
    let btn_y = inner.center().y - 18.0;
    let play_rect = Rect::from_min_size(Pos2::new(inner.max.x - 72.0, btn_y), Vec2::splat(36.0));
    let stop_rect = Rect::from_min_size(Pos2::new(inner.max.x - 36.0, btn_y), Vec2::splat(36.0));
    // holiday:: snow settles on the mini player's buttons
    crate::holiday::shelf(crate::holiday::id("mini.play"), play_rect);
    crate::holiday::shelf(crate::holiday::id("mini.stop"), stop_rect);

    // Subject line, ellipsized to the room left of the actions like Flutter's
    // Flexible text inside the Expanded column.
    let text_x = inner.min.x + if running { 4.0 + 6.0 } else { 0.0 };
    let max_text_w = (inner.max.x - 72.0 - 12.0 - text_x).max(40.0);
    let title = t
        .current_subject
        .as_ref()
        .map(|s| s.title.clone())
        .unwrap_or_else(|| "No subject".to_string());
    let subject_galley = ellipsize(ui, &title, font(11.0, fonts::UI), INK_DIM, max_text_w);

    // The clock, tightened by the original's -1.5 letter spacing.
    let mut clock_job = egui::text::LayoutJob::simple(
        format_clock(t.session_elapsed_ms),
        font(34.0, fonts::MONO),
        if running { INK } else { INK_DIM },
        f32::INFINITY,
    );
    clock_job.sections[0].format.extra_letter_spacing = -1.5;
    let clock_galley = ui.painter().layout_job(clock_job);

    // Text column centred vertically (Flutter's MainAxisAlignment.center):
    // subject row, 2 px gap, clock.
    let block_h = subject_galley.size().y + 2.0 + clock_galley.size().y;
    let block_top = inner.center().y - block_h * 0.5;

    if running {
        // 4 px accent dot, centred on the subject line, 6 px before the text.
        ui.painter().circle_filled(
            Pos2::new(inner.min.x + 2.0, block_top + subject_galley.size().y * 0.5),
            2.0,
            ACCENT,
        );
    }
    ui.painter()
        .galley(Pos2::new(text_x, block_top), subject_galley.clone(), INK_DIM);
    let clock_top = block_top + subject_galley.size().y + 2.0;
    ui.painter().galley(
        Pos2::new(inner.min.x, clock_top),
        clock_galley.clone(),
        if running { INK } else { INK_DIM },
    );
    // holiday:: snow dusts the mini clock and subject
    crate::holiday::text(
        crate::holiday::id("mini.clock"),
        Rect::from_min_size(Pos2::new(inner.min.x, clock_top), clock_galley.size()),
    );
    crate::holiday::text(
        crate::holiday::id("mini.subject"),
        Rect::from_min_size(Pos2::new(text_x, block_top), subject_galley.size()),
    );

    // Starting needs a subject; pausing and stopping always work.
    let play_enabled = !busy && (running || resting || t.current_subject.is_some());

    // Offline hint: a tiny dot beside the subject name, no layout shift.
    if snap.offline.offline_mode {
        ui.painter().circle_filled(
            Pos2::new(text_x - 6.0, block_top + subject_galley.size().y * 0.5),
            2.0,
            ACCENT,
        );
    }

    let play_resp = ui.interact(play_rect, sid("mpt.mini.play"), Sense::click());
    if play_resp.hovered() && play_enabled {
        ui.painter().rect_filled(play_rect, 2.0, LINE);
    }
    // Drawn rather than typed: no font can turn these into boxes.
    let icon = if play_enabled { INK } else { INK_FAINT };
    let c = play_rect.center();
    if resting || !running {
        ui.painter().add(egui::Shape::convex_polygon(
            vec![
                Pos2::new(c.x - 4.0, c.y - 6.0),
                Pos2::new(c.x - 4.0, c.y + 6.0),
                Pos2::new(c.x + 6.0, c.y),
            ],
            icon,
            Stroke::NONE,
        ));
    } else {
        for dx in [-4.0, 1.5] {
            ui.painter().rect_filled(
                Rect::from_min_size(Pos2::new(c.x + dx, c.y - 6.0), Vec2::new(2.5, 12.0)),
                0.0,
                icon,
            );
        }
    }
    if play_resp.clicked() && play_enabled {
        app.send_timer(if resting || !running {
            TimerCmd::Start
        } else {
            TimerCmd::Pause
        });
    }

    let stop_enabled = !busy && (running || resting);
    let stop_resp = ui.interact(stop_rect, sid("mpt.mini.stop"), Sense::click());
    if stop_resp.hovered() && stop_enabled {
        ui.painter().rect_filled(stop_rect, 2.0, ACCENT_SOFT);
    }
    ui.painter().rect_filled(
        Rect::from_center_size(stop_rect.center(), Vec2::splat(10.0)),
        0.0,
        if stop_enabled { ACCENT } else { INK_FAINT },
    );
    if stop_resp.clicked() && stop_enabled {
        app.send_timer(TimerCmd::Stop);
    }
}

fn from_argb(argb: i64) -> Color32 {
    crate::theme::colors::from_argb_int(argb)
}
