//! The quiet gear and its single auto-saving settings sheet.
//!
//! Dimensions, warm ink, hairlines and the small damped switches match the
//! rest of Mpt. The compact view opens with the settings you actually change:
//! timer, focus chimes, and the proxy. Study-day options stay one click away.

use eframe::egui::{
    self, Align2, Color32, Id, Key, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2,
};

use crate::alarm;
use crate::network::{test_connection, test_profile, SocksRoute};
use crate::settings::{AlarmSound, SettingsState, TimerMode, BREAK_MINUTES, FOCUS_MINUTES};
use crate::theme::colors::*;
use crate::theme::fonts;
use crate::timer::TimerCmd;
use crate::MptApp;

use super::{font, mix, spinner};

#[allow(deprecated)]
fn sid(name: impl std::hash::Hash + std::fmt::Debug) -> Id {
    Id::new(name)
}

#[derive(Clone, Debug)]
pub struct SettingsDraft {
    pub timer_mode: TimerMode,
    pub focus: String,
    pub pause: String,
    pub proxy_host: String,
    pub proxy_port: String,
    pub proxy_enabled: bool,
    pub advanced: bool,
    pub error: Option<String>,
    draft_token: String,
}

impl SettingsDraft {
    pub fn from_settings(settings: &SettingsState) -> Self {
        let mut draft = Self {
            timer_mode: settings.timer_mode,
            focus: settings.focus_minutes.to_string(),
            pause: settings.break_minutes.to_string(),
            proxy_host: settings.proxy_host.clone(),
            proxy_port: settings.proxy_port.to_string(),
            proxy_enabled: settings.proxy_enabled,
            advanced: false,
            error: None,
            draft_token: String::new(),
        };
        draft.error = draft.validation_error(settings).err();
        draft.refresh_token(settings);
        draft
    }

    pub fn validation_error(&self, base: &SettingsState) -> Result<SettingsState, String> {
        SettingsState::from_editor(
            base, self.timer_mode, &self.focus, &self.pause,
            &self.proxy_host, &self.proxy_port, self.proxy_enabled,
        )
    }

    /// True when the draft differs from saved state. The check button previews
    /// the draft, while the connection itself is only changed on valid save.
    fn refresh_token(&mut self, saved: &SettingsState) {
        let mut token = self.preview_route().map(|r| r.url()).unwrap_or_else(|| "auto".into());
        token.push_str(if self.proxy_enabled { "|on" } else { "|off" });
        self.draft_token = token;
        let _ = saved;
    }

    pub fn preview_route(&self) -> Option<SocksRoute> {
        if !self.proxy_enabled { return None; }
        let port = self.proxy_port.trim().parse::<u16>().ok().filter(|p| *p > 0)?;
        let host = self.proxy_host.trim();
        if host.is_empty() || host.chars().any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '@' | ':' | '[' | ']' | '?' | '#') | c.is_control())
            || host.starts_with('.') || host.ends_with('.') { return None; }
        Some(SocksRoute { host: host.to_string(), port })
    }
}

/// One background worker at a time; generation in shared state prevents older
/// replies from labeling a changed draft as connected or failed.
pub fn pump_proxy_check(app: &mut MptApp, ctx: &egui::Context) {
    if !app.settings_open { return; }
    let state = app.proxy_test.lock().unwrap_or_else(|e| e.into_inner());
    if state.is_testing() { ctx.request_repaint_after(std::time::Duration::from_millis(100)); }
}

/// Kick a check of a *validated draft route*. The connection-check profile
/// bypasses the current saved proxy for direct mode, even if the system has an
/// unrelated proxy setting. SOCKS hostnames are resolved by the remote proxy.
pub fn start_provider_probe(app: &mut MptApp, ctx: &egui::Context, enabled: bool, route: Option<SocksRoute>) {
    let Some((generation, token, _, route)) = app.proxy_test.lock().unwrap_or_else(|e| e.into_inner())
        .start(enabled, route, true) else { return; };
    let slot = app.proxy_test.clone();
    let (profile, _, socks) = test_profile(if enabled { route } else { None });
    let repaint = ctx.clone();
    std::thread::spawn(move || {
        let outcome = test_connection(&profile, socks.as_ref());
        let result = if token == "automatic:system-or-direct" { crate::network::TestResult { ok: false, message: "Turn on YPT proxy to test SOCKS5.".into() } } else { outcome };
        if slot.lock().unwrap_or_else(|e| e.into_inner()).finish(generation, result) {
            repaint.request_repaint();
        }
    });
}

/// Smooth 40×38 gear button in the window group, directly beside Minimize.
pub fn chrome_button(ctx: &egui::Context, ui: &mut Ui, rect: Rect, open: bool) -> bool {
    let id = sid("mpt.settings.btn");
    let resp = ui.interact(rect, id, Sense::click());
    let hover = ctx.animate_bool_with_time(id.with("hover"), resp.hovered() || open, 0.12);
    if hover > 0.002 {
        ui.painter().rect_filled(rect, 0.0, mix(Color32::TRANSPARENT, LINE, hover));
    }
    let ink = mix(INK_DIM, INK, hover);
    draw_gear(ui.painter(), rect.center(), 6.1, hover * 0.22, ink);
    resp.clone().on_hover_text("Settings");
    if resp.hovered() { resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand); }
    resp.clicked()
}

fn draw_gear(painter: &egui::Painter, center: Pos2, r: f32, angle: f32, color: Color32) {
    let stroke = Stroke::new(1.15, color);
    painter.circle_stroke(center, r * 0.46, stroke);
    for i in 0..8 {
        let a = angle + i as f32 * std::f32::consts::TAU / 8.0;
        let dir = Vec2::new(a.cos(), a.sin());
        painter.line_segment([center + dir * (r * 0.68), center + dir * r], stroke);
    }
    painter.circle_filled(center, 1.05, color);
}

const SHEET_W: f32 = 304.0;
// Setting names stay in the visual column; compact controls align to one edge.
const RIGHT: f32 = SHEET_W - 18.0;
const HEAD_H: f32 = 24.0;
const TAB_H: f32 = 30.0;
const MODE_H: f32 = 30.0;
const ROW_H: f32 = 29.0;
const SMALL_ROW: f32 = 23.0;
const LABEL_H: f32 = 15.0;

fn step(items: &[&str], width: f32, h: f32, selected: usize, id: Id, ui: &mut Ui, enabled: bool) -> Option<usize> {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, h), Sense::hover());
    ui.painter().rect_filled(rect, 3.0, BACKGROUND);
    ui.painter().rect_stroke(rect, 3.0, Stroke::new(1.0, LINE), StrokeKind::Inside);
    let w = rect.width() / items.len().max(1) as f32;
    let mut clicked = None;
    for (i, text) in items.iter().enumerate() {
        let cell = Rect::from_min_size(Pos2::new(rect.min.x + i as f32 * w, rect.min.y), Vec2::new(w, h));
        let pressed = ui.interact(cell.shrink(2.0), id.with(i), Sense::click());
        let on = selected == i;
        let hov = ui.ctx().animate_bool_with_time(id.with(("hover", i)), pressed.hovered() && enabled, 0.11);
        let bg = if on { SURFACE_RAISED } else { mix(Color32::TRANSPARENT, SURFACE, hov) };
        ui.painter().rect_filled(cell.shrink(2.0), 2.0, bg);
        ui.painter().text(
            cell.center(), Align2::CENTER_CENTER, *text,
            font(11.5, if on { fonts::UI_STRONG } else { fonts::UI }),
            if on { INK } else { mix(INK_DIM, INK, hov).gamma_multiply(if enabled { 1.0 } else { 0.45 }) },
        );
        if enabled && pressed.hovered() {
            pressed.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        if enabled && pressed.clicked() { clicked = Some(i); }
    }
    clicked
}

fn row_label(ui: &Ui, rect: Rect, label: &str, enabled: bool) {
    ui.painter().text(
        Pos2::new(rect.min.x, rect.center().y), Align2::LEFT_CENTER, label,
        font(12.0, fonts::UI), if enabled { INK_DIM } else { INK_FAINT },
    );
}

fn pill(ui: &mut Ui, rect: Rect, label: &str, mut on: bool, id: Id, enabled: bool) -> bool {
    let resp = ui.interact(rect, id, Sense::click());
    let hov = ui.ctx().animate_bool_with_time(id.with("hover"), resp.hovered() && enabled, 0.13);
    let bg = if on { mix(ACCENT_SOFT, SURFACE_RAISED, hov * 0.22) }
        else { mix(Color32::TRANSPARENT, SURFACE_RAISED, hov) };
    ui.painter().rect_filled(rect, 2.5, bg);
    ui.painter().rect_stroke(rect, 2.5, Stroke::new(1.0, if on { ACCENT_SOFT } else { LINE_STRONG }), StrokeKind::Inside);
    // A tiny state dot is enough: no checkmark glyph is needed, so nothing
    // depends on a symbol font for the most frequently touched control.
    let tx = rect.min.x + 9.0;
    ui.painter().circle_filled(Pos2::new(tx + 2.0, rect.center().y), 2.3, if on { ACCENT } else { INK_FAINT });
    ui.painter().text(
        Pos2::new(tx + 10.0, rect.center().y), Align2::LEFT_CENTER, label,
        font(11.0, fonts::UI), if on { INK } else { INK_DIM },
    );
    if enabled && resp.hovered() { resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand); }
    if resp.clicked() && enabled { on = !on; }
    on
}

fn number_field(ui: &mut Ui, rect: Rect, value: &mut String, hint: &str, id: Id, valid: bool) -> bool {
    ui.painter().rect_filled(rect, 2.0, BACKGROUND);
    let resp = ui.put(rect, egui::TextEdit::singleline(value)
        .id(id).hint_text(hint)
        .font(egui::FontSelection::FontId(font(12.0, fonts::MONO)))
        .text_color(if valid { INK } else { ACCENT })
        .desired_width(rect.width())
        .align(egui::Align2::CENTER_CENTER)
        // `margin()` is ignored when a custom frame is supplied, so the
        // padding lives on the frame itself.
        .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(4, 4))));
    let line = if !valid { ACCENT_SOFT } else if resp.has_focus() { INK_FAINT } else { LINE_STRONG };
    ui.painter().rect_stroke(rect, 2.0, Stroke::new(1.0, line), StrokeKind::Inside);
    resp.changed()
}

fn slider(ui: &mut Ui, track: Rect, id: Id, value: f32, enabled: bool) -> f32 {
    let hit = Rect::from_min_max(
        Pos2::new(track.min.x - 4.0, track.min.y - 7.0),
        Pos2::new(track.max.x + 4.0, track.max.y + 7.0),
    );
    let resp = ui.interact(hit, id, Sense::drag());
    let hover = ui.ctx().animate_bool_with_time(id.with("hover"), resp.hovered() || resp.dragged(), 0.12);
    let val = if enabled && (resp.dragged() || resp.clicked()) {
        let x = ui.input(|i| i.pointer.interact_pos()).map(|p| p.x).unwrap_or(track.min.x);
        ((x - track.min.x) / track.width().max(1.0)).clamp(0.0, 1.0)
    } else { value };
    let fill = mix(LINE, INK_DIM, if enabled { 1.0 } else { 0.25 });
    ui.painter().rect_filled(track, 2.0, LINE_STRONG);
    let filled = Rect::from_min_max(track.min, Pos2::new(track.min.x + track.width() * val, track.max.y));
    if filled.width() > 0.5 { ui.painter().rect_filled(filled, 2.0, fill); }
    let kx = track.min.x + track.width() * val;
    ui.painter().circle_filled(
        Pos2::new(kx, track.center().y), 4.3 + hover * 1.0,
        mix(INK_DIM, INK, (0.4 + hover * 0.6) * if enabled { 1.0 } else { 0.25 }),
    );
    if enabled && resp.hovered() { resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand); }
    val
}

fn smooth_switch(ui: &mut Ui, rect: Rect, id: Id, on: bool, enabled: bool) -> bool {
    // The whole row is the hit target, but the painted track is a compact
    // 34 px pill at the right edge — never a full-width bar behind the label.
    let hit = Rect::from_min_size(Pos2::new(rect.min.x, rect.center().y - 12.0), Vec2::new(rect.width(), 24.0));
    let resp = ui.interact(hit, id, Sense::click());
    let hover = ui.ctx().animate_bool_with_time(id.with("hover"), resp.hovered() && enabled, 0.12);
    let anim = ui.ctx().animate_bool_with_time(id.with("on"), on, 0.14);
    let track = Rect::from_min_size(
        Pos2::new(rect.max.x - 34.0, rect.center().y - 9.0),
        Vec2::new(34.0, 18.0),
    );
    let off = mix(LINE_STRONG, LINE, hover * 0.5);
    let on_col = mix(ACCENT_SOFT, ACCENT, 0.25 + hover * 0.25);
    let dim = if enabled { 1.0 } else { 0.45 };
    ui.painter().rect_filled(track, 9.0, mix(off, on_col, anim).gamma_multiply(dim));
    let r = 6.0;
    let kx = track.min.x + 3.0 + r + anim * (track.width() - 6.0 - 2.0 * r);
    ui.painter().circle_filled(Pos2::new(kx, track.center().y), r, mix(INK_DIM, INK, hover.max(anim)).gamma_multiply(dim));
    if enabled && resp.hovered() { resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand); }
    if enabled && resp.clicked() { !on } else { on }
}

/// Fine, recognisable paper-plane outline drawn with strokes. A tiny sweep arc
/// around its nose gives the button a quiet sense of activity without a spinner.
fn send_icon(ui: &mut Ui, center: Pos2, color: Color32, active: bool, time: f64) {
    let p = ui.painter();
    let pts = [
        Pos2::new(center.x - 6.8, center.y - 1.2),
        Pos2::new(center.x + 6.8, center.y - 5.3),
        Pos2::new(center.x + 2.7, center.y + 5.6),
        Pos2::new(center.x - 1.3, center.y + 1.1),
        Pos2::new(center.x - 6.8, center.y - 1.2),
    ];
    p.add(egui::Shape::line(pts.to_vec(), Stroke::new(1.3, color)));
    p.line_segment([Pos2::new(center.x - 1.3, center.y + 1.1), Pos2::new(center.x + 6.8, center.y - 5.3)], Stroke::new(1.1, color));
    if active {
        let a0 = (time * 2.8) as f32;
        let arc: Vec<Pos2> = (0..=12).map(|i| {
            let a = a0 + i as f32 * 0.10;
            center + Vec2::new(a.cos(), a.sin()) * 11.0
        }).collect();
        p.add(egui::Shape::line(arc, Stroke::new(1.0, mix(INK_FAINT, INK, 0.45))));
    }
}

/// Four-point sparkle for focus-attention cues. Drawn, never an emoji.
fn sparkle(ui: &Ui, center: Pos2, radius: f32, color: Color32, fill: bool) {
    let pts = [
        Pos2::new(center.x, center.y - radius), Pos2::new(center.x + radius * 0.30, center.y - radius * 0.30),
        Pos2::new(center.x + radius, center.y), Pos2::new(center.x + radius * 0.30, center.y + radius * 0.30),
        Pos2::new(center.x, center.y + radius), Pos2::new(center.x - radius * 0.30, center.y + radius * 0.30),
        Pos2::new(center.x - radius, center.y), Pos2::new(center.x - radius * 0.30, center.y - radius * 0.30),
    ];
    if fill { ui.painter().add(egui::Shape::convex_polygon(pts.to_vec(), color, Stroke::NONE)); }
    else { ui.painter().add(egui::Shape::closed_line(pts.to_vec(), Stroke::new(1.0, color))); }
}

fn paint_sheet(app: &mut MptApp, ui: &mut Ui, close_clicked: &mut bool) {
    // Every position in the sheet is relative to its own top-left. The sheet
    // is an anchored overlay, so screen (0, 0) is the window corner, not the
    // sheet corner; mixing absolute and cursor coordinates clipped the header
    // and scattered controls outside the panel.
    let origin = ui.cursor().min;
    let (x0, y0) = (origin.x, origin.y);
    // All vertical rhythm is explicit `add_space`, so widget auto-spacing must
    // not slip extra pixels between rows and throw the alignment off.
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    let mut apply_mode: Option<TimerMode> = None;
    let mut changed_mode = app.settings_draft.timer_mode;
    let mode_locked = false;
    let mut changed_host = app.settings_draft.proxy_host.clone();
    let mut changed_port = app.settings_draft.proxy_port.clone();
    let mut changed_proxy = app.settings_draft.proxy_enabled;
    let mut ping = false;
    let mut new_hour_wanted: Option<i64> = None;
    let mut snow_density_wanted: Option<i64> = None;
    let mut snow_opacity_wanted: Option<i64> = None;
    let mut google_toggle_wanted: Option<bool> = None;
    let mut sound_changed = false;

    ui.painter().text(Pos2::new(x0, y0 + 4.0), Align2::LEFT_TOP, "Settings", font(21.0, fonts::DISPLAY), INK);

    // Header close target at the same top-right baseline as the title.
    let close = Rect::from_min_size(Pos2::new(x0 + RIGHT - 16.0, y0 + 6.0), Vec2::splat(22.0));
    let close_resp = ui.interact(close, sid("mpt.settings.close"), Sense::click());
    let hov = ui.ctx().animate_bool_with_time(sid("mpt.settings.close.hover"), close_resp.hovered(), 0.12);
    if hov > 0.002 { ui.painter().rect_filled(close, 2.0, mix(Color32::TRANSPARENT, SURFACE, hov)); }
    ui.painter().text(close.center(), Align2::CENTER_CENTER, "✕", font(11.0, fonts::UI), mix(INK_FAINT, INK, hov));
    if close_resp.hovered() { close_resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand); }
    if close_resp.clicked() { *close_clicked = true; }

    ui.add_space(34.0);
    if let Some(error) = &app.settings_draft.error {
        ui.painter().text(Pos2::new(x0, ui.cursor().top()), Align2::LEFT_TOP, error, font(10.0, fonts::UI), ACCENT);
        ui.add_space(15.0);
    }
    paint_rule(ui);
    ui.add_space(12.0);

    // A single choice strip: changing the default for the *next* focus is always
    // valid. An active focus keeps its own mode and snapshot until its end;
    // the note below the strip makes that deferral clear without disabled knobs.
    ui.painter().text(ui.cursor().min + Vec2::new(0.0, 1.0), Align2::LEFT_TOP, "TIMER", font(9.5, fonts::UI_STRONG), INK_FAINT);
    ui.add_space(LABEL_H + 3.0);
    if let Some(i) = step(&["Pomodoro", "Stopwatch"], SHEET_W, MODE_H, if changed_mode == TimerMode::Pomodoro { 0 } else { 1 }, sid("mpt.settings.mode"), ui, true) {
        changed_mode = if i == 0 { TimerMode::Pomodoro } else { TimerMode::Stopwatch };
        apply_mode = Some(changed_mode);
    }
    ui.add_space(3.0);
    if mode_locked {
        ui.label(egui::RichText::new("Applies after the current focus or break.").font(font(10.0, fonts::UI)).color(INK_FAINT));
    }

    ui.add_space(8.0);
    let (fields, _) = ui.allocate_exact_size(Vec2::new(SHEET_W, 48.0), Sense::hover());
    for (i, (label, value, hint, is_focus, id)) in [
        ("FOCUS", &mut app.settings_draft.focus, "1–360", true, sid("mpt.settings.focus")),
        ("REST", &mut app.settings_draft.pause, "1–180", false, sid("mpt.settings.pause")),
    ].into_iter().enumerate() {
        let offset = i as f32 * 78.0;
        ui.painter().text(Pos2::new(fields.min.x + offset, fields.min.y), Align2::LEFT_TOP, label, font(9.5, fonts::UI_STRONG), if mode_locked || changed_mode == TimerMode::Stopwatch { INK_FAINT } else { INK_DIM });
        let input = Rect::from_min_size(Pos2::new(fields.min.x + offset + 50.0, fields.min.y + 15.0), Vec2::new(43.0, 28.0));
        let bounds = if is_focus { FOCUS_MINUTES.clone() } else { BREAK_MINUTES.clone() };
        let valid = value.trim().parse::<i64>().is_ok_and(|m| bounds.contains(&m));
        let _ = number_field(ui, input, value, hint, id, valid);
    }
    ui.painter().text(Pos2::new(fields.max.x, fields.min.y + 30.0), Align2::RIGHT_CENTER, "minutes", font(10.0, fonts::UI), INK_FAINT);

    ui.add_space(9.0);
    paint_rule(ui);
    ui.add_space(10.0);

    // End-of-focus cues live together. Cues are for a natural expiry only;
    // ending focus early remains quiet, and a break completion is always quiet.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.label(egui::RichText::new("FOCUS CHIME").font(font(9.5, fonts::UI_STRONG)).color(INK_FAINT));
        ui.add_space(7.0);
        sparkle(ui, ui.cursor().left_center() + Vec2::new(3.0, 0.0), 3.0, INK_FAINT, true);
        ui.label(egui::RichText::new("at 0:00").font(font(10.0, fonts::UI)).color(INK_FAINT));
    });
    ui.add_space(5.0);

    // Snapshot before any control mutates live settings, so the save check
    // below sees every edit made in this frame and persists it.
    let wiring = app.live_settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let sound_on = wiring.alarm_sound_enabled;
    let note_on = wiring.alarm_notification_enabled;
    let (cues, _) = ui.allocate_exact_size(Vec2::new(SHEET_W, 28.0), Sense::hover());
    let left_cue = Rect::from_min_size(Pos2::new(cues.min.x, cues.min.y + 2.0), Vec2::new(97.0, 24.0));
    let right_cue = Rect::from_min_size(Pos2::new(cues.min.x + 107.0, cues.min.y + 2.0), Vec2::new(108.0, 24.0));
    let next_sound = pill(ui, left_cue, "Sound", sound_on, sid("mpt.settings.sound"), true);
    if next_sound != sound_on {
        app.live_settings.lock().unwrap_or_else(|e| e.into_inner()).alarm_sound_enabled = next_sound;
        if !next_sound { app.send_timer(TimerCmd::DismissChime); }
    }
    let next_note = pill(ui, right_cue, "Notification", note_on, sid("mpt.settings.notify"), true);
    if next_note != note_on {
        app.live_settings.lock().unwrap_or_else(|e| e.into_inner()).alarm_notification_enabled = next_note;
    }

    // The chime controls follow the sound toggle in the same frame.
    let palette_on = next_sound;
    ui.add_space(4.0);
    let sounds_w = 163.0;
    let (picker, picker_resp) = ui.allocate_exact_size(Vec2::new(sounds_w, 27.0), Sense::click());
    let pick_hover = ui.ctx().animate_bool_with_time(sid("mpt.settings.palette.trigger"), picker_resp.hovered() && palette_on, 0.12);
    ui.painter().rect_filled(picker, 2.0, mix(BACKGROUND, SURFACE_RAISED, pick_hover * 0.65));
    ui.painter().rect_stroke(picker, 2.0, Stroke::new(1.0, if app.alarm_palette_open { ACCENT_SOFT } else if pick_hover > 0.2 { LINE_STRONG } else { LINE }), StrokeKind::Inside);
    ui.painter().text(Pos2::new(picker.min.x + 10.0, picker.center().y), Align2::LEFT_CENTER, wiring.alarm_sound.name(), font(11.0, fonts::UI), if palette_on { if pick_hover > 0.2 { INK } else { INK_DIM } } else { INK_FAINT });
    ui.painter().text(Pos2::new(picker.max.x - 9.0, picker.center().y - 1.0), Align2::RIGHT_CENTER, if app.alarm_palette_open { "›" } else { "⌄" }, font(12.0, fonts::UI), if palette_on { mix(INK_FAINT, INK, pick_hover) } else { INK_FAINT });
    if palette_on && picker_resp.hovered() { picker_resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand); }
    if palette_on && picker_resp.clicked() { app.alarm_palette_open = !app.alarm_palette_open; }
    let mut pick = wiring.alarm_sound;
    let mut picker_menu: Option<Rect> = None;
    if app.alarm_palette_open && palette_on {
        let (index, menu) = alarm_picker(ui, picker, pick, sounds_w);
        picker_menu = Some(menu);
        if let Some(index) = index {
            if index < AlarmSound::ALL.len() { pick = AlarmSound::ALL[index]; }
            app.alarm_palette_open = false;
            picker_menu = None;
        }
    }
    app.alarm_palette_rect = picker_menu;
    if pick != wiring.alarm_sound {
        app.live_settings.lock().unwrap_or_else(|e| e.into_inner()).alarm_sound = pick;
        sound_changed = palette_on;
    }
    let preview = Rect::from_min_size(Pos2::new(x0 + RIGHT - 76.0, ui.cursor().top() - 27.0), Vec2::new(76.0, 27.0));
    let preview_resp = ui.interact(preview, sid("mpt.settings.preview"), Sense::click());
    let p_hover = ui.ctx().animate_bool_with_time(sid("mpt.settings.preview.hover"), preview_resp.hovered(), 0.12);
    let preview_color = if palette_on { mix(INK_DIM, INK, p_hover) } else { INK_FAINT };
    ui.painter().text(Pos2::new(preview.max.x, preview.center().y), Align2::RIGHT_CENTER, "Preview", font(11.0, fonts::UI), preview_color);
    if preview_resp.hovered() && palette_on {
        preview_resp.clone().on_hover_text("Play the selected chime.");
        preview_resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    if preview_resp.clicked() || sound_changed {
        if palette_on { alarm::preview(pick, ui.ctx().clone()); }
    }
    if app.live_settings.lock().unwrap_or_else(|e| e.into_inner()).alarm_sound != pick {
        app.live_settings.lock().unwrap_or_else(|e| e.into_inner()).alarm_sound = pick;
    }
    let edited = app.live_settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if edited.alarm_sound != wiring.alarm_sound
        || edited.alarm_sound_enabled != wiring.alarm_sound_enabled
        || edited.alarm_notification_enabled != wiring.alarm_notification_enabled
    {
        app.settings.alarm_sound = edited.alarm_sound;
        app.settings.alarm_sound_enabled = edited.alarm_sound_enabled;
        app.settings.alarm_notification_enabled = edited.alarm_notification_enabled;
        app.settings.save_alarm_choices(&mut app.store.lock().unwrap_or_else(|e| e.into_inner()));
    }

    ui.add_space(10.0);
    paint_rule(ui);
    ui.add_space(10.0);

    // One local, off-by-default SOCKS route. While off, no windows proxy,
    // adapter, DNS or VPN setting is touched: normal Windows connectivity is
    // unchanged. While on, only YPT (and Google only when opted-in below) uses it.
    ui.painter().text(ui.cursor().min + Vec2::new(0.0, 1.0), Align2::LEFT_TOP, "CONNECTION", font(9.5, fonts::UI_STRONG), INK_FAINT);
    ui.add_space(LABEL_H + 2.0);
    let row = ui.cursor().top();
    row_label(ui, Rect::from_min_size(Pos2::new(x0, row), Vec2::new(150.0, 24.0)), "YPT proxy · SOCKS5", true);
    let proxy_toggle = Rect::from_min_size(Pos2::new(x0, row), Vec2::new(SHEET_W, 24.0));
    changed_proxy = smooth_switch(ui, proxy_toggle, sid("mpt.settings.proxy"), changed_proxy, true);
    let addr_on = changed_proxy;
    // Row height, then room for the Host/Port captions above their fields.
    ui.add_space(24.0 + 14.0);
    let host = Rect::from_min_size(Pos2::new(x0, ui.cursor().top()), Vec2::new(177.0, 29.0));
    let port = Rect::from_min_size(Pos2::new(host.max.x + 10.0, host.min.y), Vec2::new(x0 + RIGHT - host.max.x - 10.0, 29.0));
    let valid_port = changed_port.trim().parse::<u16>().ok().is_some_and(|p| p > 0);
    let valid_host = !changed_host.trim().is_empty() && !changed_host.chars().any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '@' | ':' | '[' | ']' | '?' | '#') || c.is_control());
    // Paint the field grounds before the text edits so the text is not
    // covered by a later background rect.
    ui.painter().rect_filled(host, 2.0, BACKGROUND);
    ui.painter().rect_filled(port, 2.0, BACKGROUND);
    let host_edit = ui.put(host, egui::TextEdit::singleline(&mut changed_host).hint_text("127.0.0.1").font(egui::FontSelection::FontId(font(11.0, fonts::MONO))).text_color(if addr_on { INK } else { INK_FAINT }).align(Align2::LEFT_CENTER).desired_width(host.width()).frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 6))));
    ui.painter().rect_stroke(host, 2.0, Stroke::new(1.0, if addr_on && !valid_host { ACCENT_SOFT } else if host_edit.has_focus() { INK_FAINT } else { LINE }), StrokeKind::Inside);
    ui.painter().text(Pos2::new(host.min.x + 8.0, host.min.y - 13.0), Align2::LEFT_TOP, "Host", font(9.5, fonts::UI), INK_FAINT);
    let port_edit = ui.put(port, egui::TextEdit::singleline(&mut changed_port).hint_text("10808").font(egui::FontSelection::FontId(font(11.0, fonts::MONO))).text_color(if addr_on { INK } else { INK_FAINT }).align(Align2::LEFT_CENTER).desired_width(port.width()).frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 6))));
    ui.painter().rect_stroke(port, 2.0, Stroke::new(1.0, if addr_on && !valid_port { ACCENT_SOFT } else if port_edit.has_focus() { INK_FAINT } else { LINE }), StrokeKind::Inside);
    ui.painter().text(Pos2::new(port.min.x + 8.0, port.min.y - 13.0), Align2::LEFT_TOP, "Port", font(9.5, fonts::UI), INK_FAINT);
    ui.add_space(12.0);

    let hint = if changed_proxy { "Only MPT. Windows and other apps stay as they are." } else { "Windows and direct connections stay unchanged." };
    ui.painter().text(Pos2::new(x0, ui.cursor().top() + 2.0), Align2::LEFT_TOP, hint, font(10.2, fonts::UI), INK_FAINT);
    ui.add_space(18.0);

    // Quiet action line under the fields: current probe status left, action right.
    let action_row = ui.cursor().top();
    let status = app.proxy_test.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let testing = status.is_testing();
    let test_enabled = !testing && (!changed_proxy || (valid_host && valid_port));
    let test_rect = Rect::from_min_size(Pos2::new(x0 + RIGHT - 120.0, action_row), Vec2::new(120.0, 20.0));
    let button = ui.interact(test_rect, sid("mpt.settings.connection.controls"), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(sid("mpt.settings.connection.hover"), button.hovered() && test_enabled, 0.12);
    if button.clicked() && test_enabled { ping = true; }
    // The action slot is the shared colour accent. The status line tells the truth:
    // no green ring until the exact test route has returned a successful HTTPS response.
    let mut action_x = test_rect.min.x;
    if testing {
        spinner(ui, Pos2::new(action_x + 6.0, test_rect.center().y), 10.0, INK_DIM);
    } else {
        send_icon(ui, Pos2::new(action_x + 5.0, test_rect.center().y), mix(INK_FAINT, INK, hover), false, 0.0);
    }
    action_x += 16.0;
    ui.painter().text(Pos2::new(action_x, test_rect.center().y), Align2::LEFT_CENTER, if testing { "Testing…" } else { "Test connection" }, font(11.0, fonts::UI), mix(INK_DIM, INK, hover));
    if test_enabled || testing { if button.hovered() { button.clone().on_hover_cursor(egui::CursorIcon::PointingHand); } }
    if let Some(result) = &status.result {
        let color = if result.ok { OK } else { ACCENT };
        let msg = result.message.clone();
        let compact = truncate_label(if !changed_proxy && msg.contains("Connected") { "Connected" } else { &msg }, 159.0, 10.5);
        ui.painter().text(Pos2::new(x0, test_rect.min.y + 7.0), Align2::LEFT_CENTER, compact, font(10.5, fonts::MONO), color);
        if result.message.contains("SOCKS5") || result.message.contains("connection") || result.message.contains("Timed out") {
            ui.painter().text(Pos2::new(x0, test_rect.max.y + 12.0), Align2::LEFT_CENTER, if changed_proxy { "Check that your client's SOCKS port matches." } else { "Turn the proxy on to test a SOCKS route." }, font(9.5, fonts::UI), INK_FAINT);
        }
    } else if !testing {
        ui.painter().text(Pos2::new(x0, test_rect.center().y), Align2::LEFT_CENTER, "Not checked", font(10.0, fonts::MONO), INK_FAINT);
    }
    ui.add_space(24.0);
    if ping {
        // Route from the draft exactly as shown, not from the last saved route.
        let route = if changed_proxy && valid_host && valid_port { app.settings_draft.preview_route() } else { None };
        if !changed_proxy || route.is_some() {
            start_provider_probe(app, ui.ctx(), changed_proxy, route);
        }
    }

    ui.add_space(28.0);
    paint_rule(ui);
    ui.add_space(5.0);

    // Advanced keeps the study day, snow and Google-route controls together so
    // the sheet never turns into a wall of options. It expands, it never jumps
    // sideways or opens a modal behind the current one.
    let advanced = app.settings_draft.advanced;
    let (adv_rect, adv_resp) = ui.allocate_exact_size(Vec2::new(SHEET_W, 24.0), Sense::click());
    let adv_hover = ui.ctx().animate_bool_with_time(sid("mpt.settings.advanced.hover"), adv_resp.hovered(), 0.12);
    ui.painter().text(Pos2::new(x0, adv_rect.center().y), Align2::LEFT_CENTER, if advanced { "Hide advanced" } else { "Advanced" }, font(11.0, fonts::UI), mix(INK_FAINT, INK_DIM, adv_hover));
    ui.painter().text(Pos2::new(x0 + RIGHT, adv_rect.center().y), Align2::RIGHT_CENTER, if advanced { "−" } else { "+" }, font(12.0, fonts::UI), mix(INK_FAINT, INK, adv_hover));
    if adv_resp.hovered() { adv_resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand); }
    if adv_resp.clicked() { app.settings_draft.advanced = !advanced; }

    if advanced {
        ui.add_space(3.0);
        paint_rule(ui);
        ui.add_space(9.0);
        ui.painter().text(ui.cursor().min, Align2::LEFT_TOP, "STUDY DAY", font(9.5, fonts::UI_STRONG), INK_FAINT);
        ui.add_space(LABEL_H);
        let row_y = ui.cursor().top();
        row_label(ui, Rect::from_min_size(Pos2::new(x0, row_y), Vec2::new(SHEET_W, 24.0)), "Day resets at", true);
        let hour = app.settings.day_reset_hour;
        let stepper = Rect::from_min_size(Pos2::new(x0 + RIGHT - 93.0, row_y + 2.0), Vec2::new(93.0, 20.0));
        // Re-implemented compactly so the stepper shares the same right margin.
        // Slightly padded hit targets so the tiny glyphs are easy to click.
        let minus = Rect::from_min_max(Pos2::new(stepper.min.x - 2.0, stepper.min.y - 2.0), Pos2::new(stepper.min.x + 23.0, stepper.min.y + 22.0));
        let plus = Rect::from_min_max(Pos2::new(stepper.max.x - 23.0, stepper.min.y - 2.0), Pos2::new(stepper.max.x + 2.0, stepper.min.y + 22.0));
        let m = ui.interact(minus, sid("mpt.settings.dayreset.dec"), Sense::click());
        let p = ui.interact(plus, sid("mpt.settings.dayreset.inc"), Sense::click());
        ui.painter().text(minus.center(), Align2::CENTER_CENTER, "−", font(13.0, fonts::UI), if m.hovered() { INK } else { INK_FAINT });
        ui.painter().text(plus.center(), Align2::CENTER_CENTER, "+", font(13.0, fonts::UI), if p.hovered() { INK } else { INK_FAINT });
        ui.painter().text(stepper.center(), Align2::CENTER_CENTER, format!("{:02}:00", hour), font(11.0, fonts::MONO), INK_DIM);
        if m.hovered() { m.clone().on_hover_cursor(egui::CursorIcon::PointingHand); }
        if p.hovered() { p.clone().on_hover_cursor(egui::CursorIcon::PointingHand); }
        let new_hour = if m.clicked() { (hour - 1).rem_euclid(24) } else if p.clicked() { (hour + 1).rem_euclid(24) } else { hour };
        if new_hour != hour { new_hour_wanted = Some(new_hour); }
        ui.add_space(26.0);
        row_label(ui, Rect::from_min_size(Pos2::new(x0, ui.cursor().top()), Vec2::new(100.0, 24.0)), "Timezone", true);
        let tz_rect = Rect::from_min_size(Pos2::new(x0 + RIGHT - 130.0, ui.cursor().top() + 2.0), Vec2::new(130.0, 22.0));
        ui.painter().rect_filled(tz_rect, 2.0, BACKGROUND);
        let field = ui.put(tz_rect, egui::TextEdit::singleline(&mut app.settings.timezone).font(egui::FontSelection::FontId(font(11.0, fonts::MONO))).text_color(INK).align(Align2::LEFT_CENTER).desired_width(tz_rect.width()).frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 5))));
        ui.painter().rect_stroke(tz_rect, 2.0, Stroke::new(1.0, if field.has_focus() { LINE_STRONG } else { LINE }), StrokeKind::Inside);
        if field.lost_focus() {
            // The field edits `app.settings.timezone` live, so compare against
            // the persisted value instead of the in-memory one.
            let trimmed = app.settings.timezone.trim().to_string();
            let next = if trimmed.is_empty() {
                crate::constants::DEFAULT_TIMEZONE.to_string()
            } else {
                trimmed
            };
            app.settings.timezone = next.clone();
            let mut store = app.store.lock().unwrap_or_else(|e| e.into_inner());
            if SettingsState::saved_timezone(&store).as_deref() != Some(next.as_str()) {
                SettingsState::save_timezone(&mut store, &next);
                drop(store);
                sync_timer_settings(app);
            }
        }
        ui.add_space(28.0);
        ui.painter().text(ui.cursor().min, Align2::LEFT_TOP, "SNOWFALL", font(9.5, fonts::UI_STRONG), INK_FAINT);
        ui.add_space(LABEL_H + 3.0);
        let snow_on = app.settings.snow_enabled;
        let snow_y = ui.cursor().top();
        row_label(ui, Rect::from_min_size(Pos2::new(x0, snow_y), Vec2::new(120.0, 24.0)), "Snowfall", snow_on);
        let snow_toggle = smooth_switch(ui, Rect::from_min_size(Pos2::new(x0, snow_y), Vec2::new(SHEET_W, 24.0)), sid("mpt.settings.snow"), snow_on, true);
        if snow_toggle != snow_on {
            app.settings.snow_enabled = snow_toggle;
            crate::holiday::set_enabled(snow_toggle);
            SettingsState::save_snow_enabled(&mut app.store.lock().unwrap_or_else(|e| e.into_inner()), snow_toggle);
        }
        ui.add_space(28.0);
        let snow_on = app.settings.snow_enabled;
        for (label, key, current, value, range) in [
            ("Density", sid("mpt.settings.density"), app.settings.snow_intensity, app.settings.snow_intensity as f32 / 100.0, 0u8),
            ("Opacity", sid("mpt.settings.opacity"), app.settings.snow_opacity, app.settings.snow_opacity as f32 / 100.0, 1u8),
        ] {
            let y = ui.cursor().top();
            row_label(ui, Rect::from_min_size(Pos2::new(x0, y), Vec2::new(108.0, 20.0)), label, snow_on);
            let track = Rect::from_min_max(Pos2::new(x0 + 113.0, y + 10.0), Pos2::new(x0 + RIGHT - 37.0, y + 11.0));
            let mapped = slider(ui, track, key, value, snow_on);
            ui.painter().text(Pos2::new(x0 + RIGHT, y + 10.0), Align2::RIGHT_CENTER, format!("{current}%"), font(10.0, fonts::MONO), if snow_on { INK_DIM } else { INK_FAINT });
            if snow_on && (mapped - value).abs() > 0.001 {
                let new = (mapped * 100.0).round() as i64;
                if range == 0 { snow_density_wanted = Some(new); } else { snow_opacity_wanted = Some(new); }
            }
            ui.add_space(23.0);
        }
        let google = app.settings.google_via_proxy;
        let google_y = ui.cursor().top();
        let google_on = changed_proxy && google;
        row_label(ui, Rect::from_min_size(Pos2::new(x0, google_y), Vec2::new(200.0, 19.0)), "Google sign-in via SOCKS5", changed_proxy);
        ui.painter().text(Pos2::new(x0, google_y + 18.0), Align2::LEFT_TOP, "Token exchange only; your browser stays direct.", font(9.5, fonts::UI), INK_FAINT);
        let google_toggle = smooth_switch(ui, Rect::from_min_size(Pos2::new(x0, google_y + 6.0), Vec2::new(SHEET_W, 24.0)), sid("mpt.settings.googleproxy"), google_on, changed_proxy);
        if changed_proxy && google_toggle != google {
            google_toggle_wanted = Some(google_toggle);
        }
        ui.add_space(35.0);
        ui.painter().text(ui.cursor().min, Align2::LEFT_TOP, "Manual route only. Windows and the updater stay unchanged.", font(9.5, fonts::UI), INK_FAINT);
        ui.add_space(14.0);
    }
    // A working copy of the draft updates atomically. Invalid input stays
    // outlined in place without clobbering the last valid saved configuration.
    let mut next_draft = app.settings_draft.clone();
    next_draft.error = next_draft.validation_error(&app.settings).err();
    next_draft.timer_mode = changed_mode;
    next_draft.proxy_host = changed_host;
    next_draft.proxy_port = changed_port;
    next_draft.proxy_enabled = changed_proxy;
    next_draft.refresh_token(&app.settings);
    let draft_changed = next_draft.draft_token != app.settings_draft.draft_token
        || next_draft.error != app.settings_draft.error;
    app.settings_draft = next_draft;
    if draft_changed {
        app.proxy_test.lock().unwrap_or_else(|e| e.into_inner()).invalidate_if_changed(&app.settings_draft.draft_token);
    }

    let active = {
        let t = app.shared.lock().unwrap_or_else(|e| e.into_inner()).timer.clone();
        t.is_pomodoro() && (t.is_running || t.is_resting) && !t.busy
    };
    if let Some(mode) = apply_mode {
        // Mode updates in the idle surface now. A timer worker that has not yet
    // loaded its first shared snapshot reads the saved mode on first start.
        app.settings.timer_mode = mode;
        app.live_settings.lock().unwrap_or_else(|e| e.into_inner()).timer_mode = mode;
        app.settings.save(&mut app.store.lock().unwrap_or_else(|e| e.into_inner()));
        if !active {
            let mut shared = app.shared.lock().unwrap_or_else(|e| e.into_inner());
            let t = &mut shared.timer;
            if !t.is_running && !t.is_resting && !t.busy {
                t.mode = mode;
                t.focus_target_ms = app.settings.focus_minutes * 60_000;
                t.break_target_ms = app.settings.break_minutes * 60_000;
                t.focus_ceiling_ms = 0;
            }
        }
    }
    let route_valid = app.settings_draft.validation_error(&app.settings);
    if let Ok(next) = route_valid {
        let changed_routes = next.timer_mode != app.settings.timer_mode
            || next.proxy_enabled != app.settings.proxy_enabled
            || next.focus_minutes != app.settings.focus_minutes
            || next.break_minutes != app.settings.break_minutes
            || next.proxy_host != app.settings.proxy_host
            || next.proxy_port != app.settings.proxy_port;
        // Inputs stay editable: persistent per-route workers observe the store
        // on their next request. No route rebuild is triggered by unrelated rows.
        if changed_routes {
            app.settings = next;
            app.settings.save(&mut app.store.lock().unwrap_or_else(|e| e.into_inner()));
            app.live_settings.lock().unwrap_or_else(|e| e.into_inner()).clone_from(&app.settings);
            // The timer only owns the immutable targets of the block it is
            // running; idle targets follow the new defaults immediately.
            app.send_timer(TimerCmd::ApplyTimerSettings(app.settings.clone()));
        }
    }
    let ctx = ui.ctx();
    if let Some(h) = new_hour_wanted {
        app.settings.day_reset_hour = h;
        app.day_reset_hour = h;
        SettingsState::save_day_reset_hour(&mut app.store.lock().unwrap_or_else(|e| e.into_inner()), h);
        sync_timer_settings(app);
        ctx.request_repaint();
    }
    // Chrome-old for labels ensures new controls are usable immediately on the
    // next rendered frame even when pointer input has just changed focus.
    if let Some(new) = snow_density_wanted {
        app.settings.snow_intensity = new;
        crate::holiday::set_intensity(new);
        SettingsState::save_snow_intensity(&mut app.store.lock().unwrap_or_else(|e| e.into_inner()), new);
    }
    if let Some(new) = snow_opacity_wanted {
        app.settings.snow_opacity = new;
        crate::holiday::set_opacity(new);
        SettingsState::save_snow_opacity(&mut app.store.lock().unwrap_or_else(|e| e.into_inner()), new);
    }
    if let Some(google) = google_toggle_wanted {
        app.settings.google_via_proxy = google;
        app.settings.save_google_via_proxy(&mut app.store.lock().unwrap_or_else(|e| e.into_inner()));
    }
    let _ = (active, new_hour_wanted, snow_density_wanted, snow_opacity_wanted, google_toggle_wanted);
}

fn truncate_label(text: &str, max: f32, size: f32) -> String {
    // Monospace settings readouts: count columns (each is ~0.60 em). Truly long
    // failures stay short and predictable instead of colliding with the action.
    let cells = (max / (size * 0.60)).floor() as usize;
    let mut chars = text.chars();
    let out: String = chars.by_ref().take(cells.saturating_sub(1)).collect();
    if chars.next().is_some() { out + "…" } else { text.to_string() }
}
/// The selection popover lives inside the sheet (not a sibling OS window), so
/// the picker flows with scroll and click-outside dismissal stays predictable.
fn alarm_picker(ui: &Ui, rect: Rect, current: AlarmSound, width: f32) -> (Option<usize>, Rect) {
    let id = sid("mpt.settings.palette");
    let _ = id;
    let height = 113.0;
    let above = rect.center().y - height - 7.0;
    let x = rect.min.x;
    let mut clicked_index = None;
    let response = egui::Area::new(id)
        .order(egui::Order::Foreground)
        .fixed_pos(Pos2::new(x, above))
        .show(ui.ctx(), |ui| {
            egui::Frame::new().fill(SURFACE_RAISED).stroke(Stroke::new(1.0, LINE_STRONG))
                .corner_radius(3.0).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
                    ui.set_width(width - 8.0);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for sound in AlarmSound::ALL {
                        let (r, resp) = ui.allocate_exact_size(Vec2::new(width - 8.0, 20.0), Sense::click());
                        let on = current == sound;
                        let hov = ui.ctx().animate_bool_with_time(id.with(("hover", sound.id())), resp.hovered(), 0.11);
                        let color = if on { INK } else { mix(INK_FAINT, INK_DIM, hov) };
                        if hov > 0.001 { ui.painter().rect_filled(r, 2.0, mix(Color32::TRANSPARENT, SURFACE, hov)); }
                        if on { ui.painter().rect_filled(Rect::from_min_size(Pos2::new(r.min.x + 4.0, r.center().y - 2.0), Vec2::splat(4.0)), 1.0, ACCENT); }
                        let trace = match sound {
                            AlarmSound::DeskyChime => [3.0, 3.0, 3.0, 1.5, 1.5, 0.8, 2.2, 2.8, 3.0],
                            AlarmSound::SoftBell => [2.0, 2.5, 2.2, 1.5, 1.2, 0.9, 1.7, 2.3, 2.7],
                            AlarmSound::DoublePulse => [3.0, 2.4, 1.2, 0.5, 0.4, 0.4, 2.6, 2.0, 1.0],
                            AlarmSound::RhythmicAlert => [1.4, 2.0, 2.9, 1.0, 1.8, 2.6, 2.0, 2.8, 2.4],
                            AlarmSound::MinimalBeep => [2.5, 2.5, 2.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5],
                        };
                        for (i, amp) in trace.iter().enumerate() {
                            let bx = r.min.x + 17.0 + i as f32 * 5.0;
                            let bh = amp * 0.92;
                            ui.painter().rect_filled(Rect::from_center_size(Pos2::new(bx, r.center().y), Vec2::new(2.0, bh)), 0.0, color.gamma_multiply(0.80));
                        }
                        ui.painter().text(Pos2::new(r.min.x + 67.0, r.center().y), Align2::LEFT_CENTER, sound.name(), font(10.5, fonts::UI), color);
                        if resp.hovered() { resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand); }
                        if resp.clicked() { clicked_index = Some(AlarmSound::ALL.iter().position(|s| *s == sound).unwrap_or(0)); }
                    }
                });
        });
    let menu = response.response.rect;
    let outside = ui.input(|i| i.pointer.any_click()).then(|| ui.input(|i| i.pointer.interact_pos())).flatten()
        .is_some_and(|p| !menu.contains(p) && !rect.contains(p));
    if outside { return (Some(usize::MAX), menu); }
    (clicked_index, menu)
}
fn paint_rule(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(SHEET_W, 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, LINE);
}

pub fn popover(app: &mut MptApp, ctx: &egui::Context) {
    if !app.settings_open { return; }
    let mut close = false;
    let max_scroll = (ctx.content_rect().height() - 100.0).max(160.0);
    let resp = egui::Area::new(sid("mpt.settings.popover"))
        .order(egui::Order::Foreground)
        .anchor(Align2::RIGHT_TOP, Vec2::new(-8.0, 42.0))
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(SURFACE_RAISED)
                .stroke(Stroke::new(1.0, LINE_STRONG))
                .corner_radius(5.0)
                .shadow(egui::epaint::Shadow::NONE)
                .inner_margin(egui::Margin::symmetric(18, 15))
                .show(ui, |ui| {
                    // Fixed sheet width. The scroll viewport gets its height
                    // from the window, not from the area's previous frame, so
                    // the sheet opens at its true size on the first painted
                    // frame and grows only when Advanced is expanded.
                    ui.set_width(SHEET_W);
                    let viewport = Rect::from_min_size(
                        ui.cursor().min,
                        Vec2::new(SHEET_W, max_scroll),
                    );
                    ui.scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(viewport)
                            .layout(egui::Layout::top_down(egui::Align::Min)),
                        |ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            ui.set_width(SHEET_W);
                            egui::ScrollArea::vertical()
                                .id_salt("mpt.settings.scroll")
                                .auto_shrink([false, true])
                                .max_height(max_scroll)
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                                    ui.set_width(SHEET_W);
                                    paint_sheet(app, ui, &mut close);
                                });
                        },
                    );
                });
        });
    let sheet = resp.response.rect;
    let just_opened = app.settings_just_opened;
    app.settings_just_opened = false;
    if !just_opened && !close {
        // A click inside the sheet, or inside its chime picker (a separate
        // foreground layer), must never dismiss it. Everything else does.
        let picker = app.alarm_palette_rect;
        let clicked_outside = ctx.input(|i| {
            i.pointer
                .any_click()
                .then(|| i.pointer.interact_pos())
                .flatten()
                .is_some_and(|p| !sheet.contains(p) && !picker.is_some_and(|r| r.contains(p)))
        });
        if clicked_outside { close = true; }
    }
    if ctx.input(|i| i.key_pressed(Key::Escape)) { close = true; }
    if close {
        app.alarm_palette_open = false;
        app.alarm_palette_rect = None;
        app.settings_draft = SettingsDraft::from_settings(&app.settings);
        app.proxy_test.lock().unwrap_or_else(|e| e.into_inner()).clear_result();
        app.settings_open = false;
        // No sound follows the sheet out; a running Pod will chime independently.
        app.send_timer(TimerCmd::DismissChime);
    }
}

fn sync_timer_settings(app: &MptApp) {
    // Day rollover and language changes use the timer's existing settings
    // command. Timer-mode targets are latched at Start from the saved defaults,
    // so an edit can never resize a running focus or break.
    app.send_timer(TimerCmd::ApplySettings {
        day_reset_hour: app.settings.day_reset_hour,
        language: app.settings.selected_language.clone(),
        timezone: app.settings.timezone.clone(),
    });
}
