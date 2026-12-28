//! The unobtrusive settings dot and its consolidated settings popover.
//!
//! A single faint ~20 px dot with a tiny gear sits in the empty area of the
//! title bar, just left of the window chrome. Clicking it
//! opens a compact panel holding every app-level setting: the seasonal snow
//! feature (on and permanent by default, toggleable here), snowfall density,
//! the study-day rollover hour, the YPT language and timezone, and offline
//! mode. Changes persist immediately and take effect without a restart.
//!
//! The dot and the popover controls borrow Snowhush's polish: eased hover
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

/// Diameter of the small settings dot in the title bar.
pub(super) const DOT: f32 = 20.0;

/// Paint the settings dot inside `rect` and report a click. `open` gives it a
/// settled, slightly brighter look while the panel is showing.
pub fn dot(ctx: &egui::Context, ui: &mut Ui, rect: Rect, open: bool) -> bool {
    let id = sid("mpt.settings.dot");
    let resp = ui.interact(rect, id, Sense::click());
    let hover = ctx.animate_bool_with_time(id.with("hover"), resp.hovered() || open, 0.14);
    let center = rect.center();
    let r = rect.width().min(rect.height()) * 0.5;

    // At rest the dot is a quiet ring; on hover it lifts softly into the
    // raised surface and the gear brightens and turns a few degrees.
    if hover > 0.002 {
        ui.painter()
            .circle_filled(center, r, mix(Color32::TRANSPARENT, SURFACE_RAISED, hover));
        ui.painter().circle_stroke(
            center,
            r * 0.94,
            Stroke::new(1.0, mix(LINE, LINE_STRONG, hover)),
        );
    }
    let ink = mix(INK_FAINT, INK, hover);
    let angle = hover * 0.28;
    draw_gear(ui.painter(), center, r * 0.52, angle, ink);

    if resp.hovered() {
        resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
        resp.clone().on_hover_text("Settings");
    }
    resp.clicked()
}

/// A tiny eight-tooth gear drawn from primitives so it stays crisp at ~10 px.
fn draw_gear(painter: &egui::Painter, center: Pos2, r: f32, angle: f32, color: Color32) {
    let stroke = Stroke::new(1.0, color);
    painter.circle_stroke(center, r * 0.52, stroke);
    for i in 0..8 {
        let a = angle + i as f32 * std::f32::consts::TAU / 8.0;
        let dir = Vec2::new(a.cos(), a.sin());
        painter.line_segment([center + dir * (r * 0.62), center + dir * r], stroke);
    }
}

/// The settings popover, anchored to the dot. Call once per frame, near the
/// end of `MptApp::ui` so it sits above the snow foreground.
pub fn popover(app: &mut MptApp, ctx: &egui::Context) {
    let mut open = app.settings_open;
    if !open {
        return;
    }

    let resp = Window::new("mpt.settings.popover")
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .open(&mut open)
        .anchor(Align2::RIGHT_TOP, Vec2::new(-14.0, 44.0))
        .frame(
            egui::Frame::new()
                .fill(SURFACE_RAISED)
                .stroke(Stroke::new(1.0, LINE_STRONG))
                .corner_radius(6.0)
                .shadow(egui::epaint::Shadow::NONE)
                .inner_margin(egui::Margin::symmetric(16, 14)),
        )
        .show(ctx, |ui| body(app, ui));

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

fn body(app: &mut MptApp, ui: &mut Ui) {
    let width = 250.0f32.min(ui.available_width().max(180.0));
    ui.set_width(width);
    let mut y = ui.cursor().min.y;
    let x0 = ui.cursor().min.x;
    let mut rect = |dy: f32, h: f32| {
        y += dy;
        let r = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(width, h));
        y += h;
        r
    };

    // Header: "SETTINGS" in caps, a small close glyph on the right.
    let head = rect(0.0, 18.0);
    let galley = ui.painter().layout_job(caps_job("SETTINGS", INK_DIM));
    ui.painter().galley(head.min, galley, INK_DIM);
    let close = Rect::from_min_size(
        Pos2::new(head.max.x - 18.0, head.min.y - 2.0),
        Vec2::new(18.0, 18.0),
    );
    let close_resp = ui.interact(close, sid("mpt.settings.close"), Sense::click());
    if close_resp.hovered() {
        close_resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    ui.painter().text(
        close.center(),
        Align2::CENTER_CENTER,
        "✕",
        font(11.0, fonts::UI),
        if close_resp.hovered() { INK } else { INK_FAINT },
    );
    if close_resp.clicked() {
        app.settings_open = false;
    }

    rule(ui, rect(12.0, 1.0));

    // -- Seasonal snow -------------------------------------------------------
    label(ui, rect(12.0, 14.0), "SEASONAL SNOW");
    let snow_enabled = app.settings.snow_enabled;
    let row = rect(8.0, 26.0);
    text(ui, row, "Snowfall", if snow_enabled { INK } else { INK_DIM });
    let sw = switch(ui, row, sid("mpt.settings.snow"), snow_enabled);
    if sw != snow_enabled {
        app.settings.snow_enabled = sw;
        crate::holiday::set_enabled(sw);
        SettingsState::save_snow_enabled(&mut app.store.lock().unwrap_or_else(|e| e.into_inner()), sw);
    }

    let intensity_enabled = app.settings.snow_enabled;
    let row = rect(6.0, 28.0);
    let label_color = if intensity_enabled { INK_DIM } else { INK_FAINT };
    text(ui, row, "Snowfall density", label_color);
    let pct_text = format!("{}%", app.settings.snow_intensity);
    ui.painter().text(
        Pos2::new(row.max.x, row.min.y + 6.0),
        Align2::RIGHT_TOP,
        &pct_text,
        font(11.0, fonts::MONO),
        label_color,
    );
    let track = Rect::from_min_max(
        Pos2::new(row.min.x, row.max.y - 8.0),
        Pos2::new(row.max.x, row.max.y - 4.0),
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

    rule(ui, rect(12.0, 1.0));

    // -- Study day -----------------------------------------------------------
    label(ui, rect(12.0, 14.0), "STUDY DAY");
    let row = rect(8.0, 26.0);
    text(ui, row, "Day resets at", INK_DIM);
    let hour = app.settings.day_reset_hour;
    let stepper = Rect::from_min_size(
        Pos2::new(row.max.x - 96.0, row.min.y + 3.0),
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

    let row = rect(6.0, 26.0);
    text(ui, row, "Language", INK_DIM);
    let lang = app.settings.selected_language.clone();
    let combo = Rect::from_min_size(
        Pos2::new(row.max.x - 96.0, row.min.y + 2.0),
        Vec2::new(96.0, 22.0),
    );
    let new_lang = language_combo(ui, combo, sid("mpt.settings.language"), &lang);
    if new_lang != lang {
        app.settings.selected_language = new_lang.clone();
        SettingsState::save_language(
            &mut app.store.lock().unwrap_or_else(|e| e.into_inner()),
            &new_lang,
        );
        sync_timer_settings(app);
    }

    let row = rect(6.0, 26.0);
    text(ui, row, "Timezone", INK_DIM);
    let tz_before = app.settings.timezone.clone();
    let field = Rect::from_min_size(
        Pos2::new(row.max.x - 120.0, row.min.y + 2.0),
        Vec2::new(120.0, 22.0),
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

    rule(ui, rect(12.0, 1.0));

    // -- Connection ----------------------------------------------------------
    label(ui, rect(12.0, 14.0), "CONNECTION");
    let offline = app
        .shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .offline
        .offline_mode;
    let row = rect(8.0, 26.0);
    text(ui, row, "Offline mode", if offline { INK } else { INK_DIM });
    let sw = switch(ui, row, sid("mpt.settings.offline"), offline);
    if sw != offline {
        let _ = app.offline_tx.send(OfflineCmd::SetOffline(sw));
    }

    rule(ui, rect(12.0, 1.0));
    let foot = rect(8.0, 14.0);
    ui.painter().text(
        Pos2::new(foot.min.x, foot.min.y),
        Align2::LEFT_TOP,
        "Saved automatically",
        font(10.0, fonts::MONO),
        INK_FAINT,
    );
}

/// Push language / day reset / timezone to the timer worker if it is alive.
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
        Pos2::new(track.min.x - 4.0, track.min.y - 6.0),
        Pos2::new(track.max.x + 4.0, track.max.y + 6.0),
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
    let kr = 5.0 + hover * 1.2;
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
    let lc = if l.hovered() { INK } else { INK_FAINT };
    let rc = if r.hovered() { INK } else { INK_FAINT };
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

/// Compact language selector: clicking cycles through the YPT payload codes.
fn language_combo(ui: &mut Ui, rect: Rect, id: Id, current: &str) -> String {
    let resp = ui.interact(rect, id, Sense::click());
    let hover = ui
        .ctx()
        .animate_bool_with_time(id.with("hover"), resp.hovered(), 0.12);
    ui.painter().rect_filled(
        rect,
        2.0,
        mix(Color32::TRANSPARENT, SURFACE, hover),
    );
    ui.painter().rect_stroke(
        rect,
        2.0,
        Stroke::new(1.0, mix(LINE, LINE_STRONG, hover)),
        StrokeKind::Inside,
    );
    let code = if ["en", "ko", "ja", "zh"].contains(&current) {
        current
    } else {
        "en"
    };
    ui.painter().text(
        Pos2::new(rect.min.x + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        language_name(code),
        font(11.0, fonts::UI),
        mix(INK_DIM, INK, hover),
    );
    ui.painter().text(
        Pos2::new(rect.max.x - 7.0, rect.center().y),
        Align2::RIGHT_CENTER,
        "▾",
        font(10.0, fonts::UI),
        INK_FAINT,
    );
    if resp.hovered() {
        resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    if resp.clicked() {
        match code {
            "en" => "ko".into(),
            "ko" => "ja".into(),
            "ja" => "zh".into(),
            _ => "en".into(),
        }
    } else {
        current.to_string()
    }
}

fn language_name(code: &str) -> &'static str {
    match code {
        "ko" => "한국어",
        "ja" => "日本語",
        "zh" => "中文",
        _ => "English",
    }
}
