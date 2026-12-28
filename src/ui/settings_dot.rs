//! The settings button and its consolidated settings popover.
//!
//! A single gear button sits in the title bar beside Minimize, matching the
//! other window chrome buttons. Clicking it opens a compact panel holding
//! every app-level setting: the gentle falling snow (on and permanent by
//! default, toggleable here), snowfall density, snowflake opacity, the
//! study-day rollover hour, the YPT timezone, and offline mode. Changes persist
//! immediately and take effect without a restart.
//!
//! The button and its controls borrow Snowhush's polish: eased hover
//! transitions, a gently rotating gear, and damped toggle/slider feedback, all
//! drawn with plain painter primitives so they cost almost nothing.

use eframe::egui::{
    self, Align2, Color32, Id, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, Window,
};

use crate::offline_sync::OfflineCmd;
use crate::settings::SettingsState;
use crate::timer::TimerCmd;
use crate::theme::colors::*;
use crate::theme::fonts;
use crate::MptApp;

use super::{caps_job, font, mix};

/// Stable widget id from a name, matching the rest of the chrome.
#[allow(deprecated)]
fn sid(name: impl std::hash::Hash + std::fmt::Debug) -> Id {
    Id::new(name)
}

/// A 40×38 chrome button with a small gear, matching the window controls.
/// Drawn in the title bar next to Minimize. Returns true on click.
pub fn chrome_button(ctx: &egui::Context, ui: &mut Ui, rect: Rect, open: bool) -> bool {
    let id = sid("mpt.settings.btn");
    let resp = ui.interact(rect, id, Sense::click());
    let hover = ctx.animate_bool_with_time(id.with("hover"), resp.hovered() || open, 0.12);
    if hover > 0.002 {
        ui.painter()
            .rect_filled(rect, 0.0, mix(Color32::TRANSPARENT, LINE, hover));
    }
    let ink = mix(INK_DIM, INK, hover);
    draw_gear(ui.painter(), rect.center(), 6.2, hover * 0.30, ink);
    resp.clone().on_hover_text("Settings");
    if resp.hovered() {
        resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

/// A tiny eight-tooth gear drawn from primitives so it stays crisp at ~12 px.
fn draw_gear(painter: &egui::Painter, center: Pos2, r: f32, angle: f32, color: Color32) {
    let stroke = Stroke::new(1.1, color);
    painter.circle_stroke(center, r * 0.52, stroke);
    for i in 0..8 {
        let a = angle + i as f32 * std::f32::consts::TAU / 8.0;
        let dir = Vec2::new(a.cos(), a.sin());
        painter.line_segment([center + dir * (r * 0.66), center + dir * r], stroke);
    }
}

/// The settings popover, anchored to the top-right chrome. Call once per frame
/// at the end of `MptApp::ui`, above the backdrop.
pub fn popover(app: &mut MptApp, ctx: &egui::Context) {
    let mut open = app.settings_open;
    if !open {
        return;
    }

    let mut close_clicked = false;
    let resp = Window::new("mpt.settings.popover")
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::RIGHT_TOP, Vec2::new(-4.0, 42.0))
        .frame(
            egui::Frame::new()
                .fill(SURFACE_RAISED)
                .stroke(Stroke::new(1.0, LINE_STRONG))
                .corner_radius(6.0)
                .shadow(egui::epaint::Shadow::NONE)
                .inner_margin(egui::Margin::symmetric(18, 16)),
        )
        .show(ctx, |ui| body(app, ui, &mut close_clicked));

    if close_clicked {
        open = false;
    }
    let just_opened = app.settings_just_opened;
    app.settings_just_opened = false;
    if !just_opened {
        if let Some(inner) = resp {
            if inner.response.clicked_elsewhere() {
                open = false;
            }
        }
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        open = false;
    }
    app.settings_open = open;
}

// ------------------------------------------------------------------ layout

/// Every row's rect, computed in one place so the reserved height always
/// matches the painted content — this is what keeps the whole panel inside the
/// window frame.
struct Rects {
    head: Rect,
    close: Rect,
    rule1: Rect,
    sec_snow: Rect,
    snow_toggle: Rect,
    density_head: Rect,
    density_pct: Rect,
    density_slider: Rect,
    opacity_head: Rect,
    opacity_pct: Rect,
    opacity_slider: Rect,
    rule2: Rect,
    sec_study: Rect,
    day_reset: Rect,
    timezone: Rect,
    rule3: Rect,
    sec_conn: Rect,
    offline_toggle: Rect,
    rule4: Rect,
    foot: Rect,
}

fn layout(origin: Pos2, width: f32) -> (Rects, f32) {
    let mut y = origin.y;
    let x = origin.x;
    let mut row = |dy: f32, h: f32| {
        y += dy;
        let r = Rect::from_min_size(Pos2::new(x, y), Vec2::new(width, h));
        y += h;
        r
    };

    let head = row(0.0, 18.0);
    let close = Rect::from_min_size(
        Pos2::new(head.max.x - 18.0, head.min.y - 2.0),
        Vec2::new(18.0, 18.0),
    );
    let rule1 = row(12.0, 1.0);

    let sec_snow = row(12.0, 14.0);
    let snow_toggle = row(8.0, 26.0);
    let density_head = row(6.0, 18.0);
    let density_pct = Rect::from_min_max(
        Pos2::new(head.max.x - 54.0, density_head.min.y),
        Pos2::new(head.max.x, density_head.max.y),
    );
    let density_slider = row(2.0, 18.0);
    let opacity_head = row(6.0, 18.0);
    let opacity_pct = Rect::from_min_max(
        Pos2::new(head.max.x - 54.0, opacity_head.min.y),
        Pos2::new(head.max.x, opacity_head.max.y),
    );
    let opacity_slider = row(2.0, 18.0);
    let rule2 = row(12.0, 1.0);

    let sec_study = row(12.0, 14.0);
    let day_reset = row(8.0, 26.0);
    let timezone = row(6.0, 26.0);
    let rule3 = row(12.0, 1.0);

    let sec_conn = row(12.0, 14.0);
    let offline_toggle = row(8.0, 26.0);
    let rule4 = row(12.0, 1.0);
    let foot = row(8.0, 14.0);

    (
        Rects {
            head,
            close,
            rule1,
            sec_snow,
            snow_toggle,
            density_head,
            density_pct,
            density_slider,
            opacity_head,
            opacity_pct,
            opacity_slider,
            rule2,
            sec_study,
            day_reset,
            timezone,
            rule3,
            sec_conn,
            offline_toggle,
            rule4,
            foot,
        },
        y - origin.y,
    )
}

fn body(app: &mut MptApp, ui: &mut Ui, close_clicked: &mut bool) {
    let width = 248.0f32;
    ui.set_width(width);
    // Reserve the exact height first so egui's Window frame wraps all rows.
    let (_, total) = layout(Pos2::ZERO, width);
    let (content, _) = ui.allocate_exact_size(Vec2::new(width, total), Sense::hover());
    let (r, _) = layout(content.min, width);

    // Header: "SETTINGS" in caps, a small close glyph on the right.
    let galley = ui.painter().layout_job(caps_job("SETTINGS", INK_DIM));
    ui.painter().galley(r.head.min, galley, INK_DIM);
    let close_resp = ui.interact(r.close, sid("mpt.settings.close"), Sense::click());
    if close_resp.hovered() {
        close_resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    ui.painter().text(
        r.close.center(),
        Align2::CENTER_CENTER,
        "✕",
        font(11.0, fonts::UI),
        mix(INK_FAINT, INK, close_resp.hovered() as u8 as f32),
    );
    if close_resp.clicked() {
        *close_clicked = true;
    }

    rule(ui, r.rule1);

    // -- Falling snow --------------------------------------------------------
    label(ui, r.sec_snow, "SNOWFALL");
    let snow_enabled = app.settings.snow_enabled;
    text(ui, r.snow_toggle, "Snowfall", if snow_enabled { INK } else { INK_DIM });
    let sw = switch(ui, r.snow_toggle, sid("mpt.settings.snow"), snow_enabled);
    if sw != snow_enabled {
        app.settings.snow_enabled = sw;
        crate::holiday::set_enabled(sw);
        SettingsState::save_snow_enabled(
            &mut app.store.lock().unwrap_or_else(|e| e.into_inner()),
            sw,
        );
    }

    let intensity_enabled = app.settings.snow_enabled;
    let label_color = if intensity_enabled { INK_DIM } else { INK_FAINT };
    text(ui, r.density_head, "Density", label_color);
    let pct_text = format!("{}%", app.settings.snow_intensity);
    ui.painter().text(
        Pos2::new(r.density_pct.max.x, r.density_head.center().y),
        Align2::RIGHT_CENTER,
        &pct_text,
        font(11.0, fonts::MONO),
        label_color,
    );
    let track = Rect::from_min_max(
        Pos2::new(r.density_slider.min.x, r.density_slider.center().y - 2.0),
        Pos2::new(r.density_slider.max.x, r.density_slider.center().y + 2.0),
    );
    let value = slider(
        ui,
        track,
        sid("mpt.settings.density"),
        app.settings.snow_intensity as f32 / 100.0,
        intensity_enabled,
    );
    if intensity_enabled {
        let new_int = (value * 100.0).round() as i64;
        if new_int != app.settings.snow_intensity {
            app.settings.snow_intensity = new_int;
            crate::holiday::set_intensity(new_int);
            SettingsState::save_snow_intensity(
                &mut app.store.lock().unwrap_or_else(|e| e.into_inner()),
                new_int,
            );
        }
    }

    text(ui, r.opacity_head, "Opacity", label_color);
    let op_text = format!("{}%", app.settings.snow_opacity);
    ui.painter().text(
        Pos2::new(r.opacity_pct.max.x, r.opacity_head.center().y),
        Align2::RIGHT_CENTER,
        &op_text,
        font(11.0, fonts::MONO),
        label_color,
    );
    let op_track = Rect::from_min_max(
        Pos2::new(r.opacity_slider.min.x, r.opacity_slider.center().y - 2.0),
        Pos2::new(r.opacity_slider.max.x, r.opacity_slider.center().y + 2.0),
    );
    let op_value = slider(
        ui,
        op_track,
        sid("mpt.settings.opacity"),
        app.settings.snow_opacity as f32 / 100.0,
        intensity_enabled,
    );
    if intensity_enabled {
        let new_op = (op_value * 100.0).round() as i64;
        if new_op != app.settings.snow_opacity {
            app.settings.snow_opacity = new_op;
            crate::holiday::set_opacity(new_op);
            SettingsState::save_snow_opacity(
                &mut app.store.lock().unwrap_or_else(|e| e.into_inner()),
                new_op,
            );
        }
    }

    rule(ui, r.rule2);

    // -- Study day -----------------------------------------------------------
    label(ui, r.sec_study, "STUDY DAY");
    text(ui, r.day_reset, "Day resets at", INK_DIM);
    let hour = app.settings.day_reset_hour;
    let stepper = Rect::from_min_size(
        Pos2::new(r.day_reset.max.x - 96.0, r.day_reset.min.y + 3.0),
        Vec2::new(96.0, 20.0),
    );
    let new_hour = hour_stepper(ui, stepper, sid("mpt.settings.dayreset"), hour);
    if new_hour != hour {
        app.settings.day_reset_hour = new_hour;
        app.day_reset_hour = new_hour;
        SettingsState::save_day_reset_hour(
            &mut app.store.lock().unwrap_or_else(|e| e.into_inner()),
            new_hour,
        );
        sync_timer_settings(app);
    }

    text(ui, r.timezone, "Timezone", INK_DIM);
    let tz_before = app.settings.timezone.clone();
    let field = Rect::from_min_size(
        Pos2::new(r.timezone.max.x - 122.0, r.timezone.min.y + 2.0),
        Vec2::new(122.0, 22.0),
    );
    let resp = ui.put(
        field,
        egui::TextEdit::singleline(&mut app.settings.timezone)
            .font(egui::FontSelection::FontId(font(11.0, fonts::MONO)))
            .text_color(INK)
            .frame(egui::Frame::NONE),
    );
    if resp.hovered() || resp.has_focus() {
        ui.painter()
            .rect_stroke(field, 2.0, Stroke::new(1.0, LINE_STRONG), StrokeKind::Inside);
    }
    if resp.lost_focus() {
        let trimmed = app.settings.timezone.trim().to_string();
        if trimmed.is_empty() {
            app.settings.timezone = crate::constants::DEFAULT_TIMEZONE.into();
        } else if trimmed != tz_before {
            app.settings.timezone = trimmed.clone();
            SettingsState::save_timezone(
                &mut app.store.lock().unwrap_or_else(|e| e.into_inner()),
                &trimmed,
            );
            sync_timer_settings(app);
        }
    }

    rule(ui, r.rule3);

    // -- Connection ----------------------------------------------------------
    label(ui, r.sec_conn, "CONNECTION");
    let offline = app
        .shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .offline
        .offline_mode;
    text(ui, r.offline_toggle, "Offline mode", if offline { INK } else { INK_DIM });
    let sw = switch(ui, r.offline_toggle, sid("mpt.settings.offline"), offline);
    if sw != offline {
        let _ = app.offline_tx.send(OfflineCmd::SetOffline(sw));
    }

    rule(ui, r.rule4);
    ui.painter().text(
        r.foot.min,
        Align2::LEFT_TOP,
        "Saved automatically",
        font(10.0, fonts::MONO),
        INK_FAINT,
    );
}

/// Push day reset / language / timezone to the timer worker if it is alive.
fn sync_timer_settings(app: &MptApp) {
    app.send_timer(TimerCmd::ApplySettings {
        day_reset_hour: app.settings.day_reset_hour,
        language: app.settings.selected_language.clone(),
        timezone: app.settings.timezone.clone(),
    });
}

// ------------------------------------------------------------------ controls

fn rule(ui: &mut Ui, rect: Rect) {
    ui.painter().rect_filled(rect, 0.0, LINE);
}

fn label(ui: &mut Ui, rect: Rect, text: &str) {
    let galley = ui.painter().layout_job(caps_job(text, INK_FAINT));
    ui.painter().galley(rect.min, galley, INK_FAINT);
}

fn text(ui: &mut Ui, rect: Rect, text: &str, color: Color32) {
    ui.painter().text(
        Pos2::new(rect.min.x, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        font(12.0, fonts::UI),
        color,
    );
}

/// Smooth, damped toggle switch drawn with painter primitives.
fn switch(ui: &mut Ui, row: Rect, id: Id, on: bool) -> bool {
    let size = Vec2::new(30.0, 16.0);
    let rect = Rect::from_min_size(
        Pos2::new(row.max.x - size.x, row.center().y - size.y * 0.5),
        size,
    );
    let resp = ui.interact(rect, id, Sense::click());
    let hover = ui
        .ctx()
        .animate_bool_with_time(id.with("hover"), resp.hovered(), 0.12);
    let anim = ui.ctx().animate_bool_with_time(id.with("on"), on, 0.14);
    if resp.hovered() {
        resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    }

    let track = mix(LINE_STRONG, ACCENT_SOFT, anim);
    ui.painter()
        .rect_filled(rect, 8.0, mix(track, mix(track, LINE_STRONG, 0.5), hover));
    let r = 6.2;
    let kx = rect.min.x + 2.0 + r + anim * (rect.width() - 4.0 - 2.0 * r);
    ui.painter()
        .circle_filled(Pos2::new(kx, rect.center().y), r, mix(INK_DIM, INK, hover.max(anim)));
    resp.clicked() ^ on
}

/// Smooth horizontal slider returning a 0..1 value.
fn slider(ui: &mut Ui, track: Rect, id: Id, value: f32, enabled: bool) -> f32 {
    let hit = Rect::from_min_max(
        Pos2::new(track.min.x - 4.0, track.min.y - 7.0),
        Pos2::new(track.max.x + 4.0, track.max.y + 7.0),
    );
    let resp = ui.interact(hit, id, Sense::drag());
    let hover = ui
        .ctx()
        .animate_bool_with_time(id.with("hover"), resp.hovered() || resp.dragged(), 0.12);
    let val = if resp.dragged() || resp.clicked() {
        let x = ui
            .input(|i| i.pointer.interact_pos())
            .map(|p| p.x)
            .unwrap_or(track.min.x);
        ((x - track.min.x) / track.width().max(1.0)).clamp(0.0, 1.0)
    } else {
        value
    };

    let fill = mix(LINE, INK_DIM, if enabled { 1.0 } else { 0.35 });
    ui.painter().rect_filled(track, 2.0, LINE_STRONG);
    let filled = Rect::from_min_max(
        track.min,
        Pos2::new(track.min.x + track.width() * val, track.max.y),
    );
    if filled.width() > 0.5 {
        ui.painter().rect_filled(filled, 2.0, fill);
    }
    let kx = track.min.x + track.width() * val;
    let ky = track.center().y;
    let kr = 4.6 + hover * 1.2;
    ui.painter().circle_filled(
        Pos2::new(kx, ky),
        kr,
        mix(INK_DIM, INK, (0.4 + hover * 0.6) * if enabled { 1.0 } else { 0.4 }),
    );
    if resp.dragged() || hover > 0.1 {
        resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    val
}

/// Compact `HH:00` hour stepper with − / + buttons.
fn hour_stepper(ui: &mut Ui, rect: Rect, id: Id, hour: i64) -> i64 {
    let btn_w = 22.0;
    let left = Rect::from_min_size(rect.min, Vec2::new(btn_w, rect.height()));
    let right = Rect::from_min_size(
        Pos2::new(rect.max.x - btn_w, rect.min.y),
        Vec2::new(btn_w, rect.height()),
    );
    let l = ui.interact(left, id.with("dec"), Sense::click());
    let r = ui.interact(right, id.with("inc"), Sense::click());
    let lc = mix(INK_FAINT, INK, ui.ctx().animate_bool_with_time(id.with("dh"), l.hovered(), 0.12));
    let rc = mix(INK_FAINT, INK, ui.ctx().animate_bool_with_time(id.with("rh"), r.hovered(), 0.12));
    ui.painter().text(left.center(), Align2::CENTER_CENTER, "−", font(13.0, fonts::UI), lc);
    ui.painter().text(right.center(), Align2::CENTER_CENTER, "+", font(13.0, fonts::UI), rc);
    if l.hovered() || r.hovered() {
        l.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let label = format!("{:02}:00", hour.clamp(0, 23));
    ui.painter().text(
        Pos2::new(rect.center().x, rect.center().y),
        Align2::CENTER_CENTER,
        &label,
        font(11.0, fonts::MONO),
        INK_DIM,
    );
    if l.clicked() {
        (hour - 1).rem_euclid(24)
    } else if r.clicked() {
        (hour + 1).rem_euclid(24)
    } else {
        hour
    }
}
