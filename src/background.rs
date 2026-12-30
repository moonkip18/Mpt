//! The backdrop.
//!
//! Drew this from the personal-site canvas in `Documents/Default Project/index.html`:
//! a drifting field of points with hairline links, a soft lift of light behind
//! the focal area, and a vignette. The site runs it loud because it *is* the
//! site; here the app is a timer, so it runs at a whisper — enough that the
//! window does not look like a flat black rectangle, never enough to compete
//! with the clock. Behind the study screen it is dimmed further still.

use eframe::egui::{self, Color32, Pos2, Stroke, Ui, Vec2};

const COUNT: usize = 44;
const LINK_DISTANCE: f32 = 132.0;

struct Mote {
    /// Normalised 0..1 so a resize does not teleport the field.
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    size: f32,
    alpha: u8,
}

pub struct Background {
    motes: Vec<Mote>,
    last_time: f64,
    /// Scratch buffer for projected mote positions, reused every frame so the
    /// backdrop does not allocate on the paint path.
    projected: Vec<Pos2>,
    /// holiday:: snow — shares this backdrop's world, coordinates and lighting.
    snow: Option<crate::holiday::Snow>,
}

impl Background {
    pub fn new(ctx: &egui::Context) -> Self {
        // Small LCG: repeatable layout, no dependency, no OS entropy needed.
        let mut seed: u32 = 0x9E37_79B9;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / 16_777_216.0
        };

        let motes = (0..COUNT)
            .map(|_| {
                let (x, y) = (next(), next());
                let angle = next() * std::f32::consts::TAU;
                let speed = 0.0016 + next() * 0.0026;
                Mote {
                    x,
                    y,
                    vx: angle.cos() * speed,
                    vy: angle.sin() * speed,
                    size: 0.9 + next() * 1.1,
                    alpha: 10 + (next() * 16.0) as u8,
                }
            })
            .collect();

        Self {
            motes,
            last_time: 0.0,
            projected: Vec::with_capacity(COUNT),
            snow: crate::holiday::HOLIDAY_ENABLED.then(|| crate::holiday::Snow::new(ctx)),
        }
    }

    fn advance(&mut self, dt: f32, rect: egui::Rect, cursor: Option<egui::Vec2>) {
        let dt = dt.clamp(0.0, 0.1);
        if let Some(snow) = &mut self.snow {
            // holiday:: advance the snow field + surface accumulation
            snow.advance(dt, rect, cursor);
        }
        for m in &mut self.motes {
            m.x += m.vx * dt;
            m.y += m.vy * dt;
            // Wrap rather than bounce: a bounce reads as a hard edge.
            if m.x < -0.05 {
                m.x += 1.1;
            } else if m.x > 1.05 {
                m.x -= 1.1;
            }
            if m.y < -0.05 {
                m.y += 1.1;
            } else if m.y > 1.05 {
                m.y -= 1.1;
            }
        }
    }

    /// Painted before the screen content; `settled` is true once someone is
    /// signed in, where the field steps back.
    pub fn paint(&mut self, ui: &mut Ui, settled: bool) {
        let rect = ui.max_rect();
        if rect.width() < 2.0 || rect.height() < 2.0 {
            return;
        }
        let (time, cursor) = ui.input(|i| {
            (
                i.time,
                i.pointer.hover_pos().map(|p| p.to_vec2()),
            )
        });
        let dt = (time - self.last_time) as f32;
        self.last_time = time;
        self.advance(dt, rect, cursor);

        let painter = ui.painter();
        let dim = if settled { 0.42 } else { 1.0 };

        // A soft lift behind the upper-middle, where the clock and headline sit.
        // Concentric translucent discs approximate a radial gradient cheaply.
        let glow_center = Pos2::new(rect.center().x, rect.min.y + rect.height() * 0.34);
        let base = (rect.width().min(rect.height()) * 0.55).max(120.0);
        for ring in (1..=7).rev() {
            let r = base * ring as f32 / 7.0;
            let alpha = (2.6 * (1.0 - ring as f32 / 8.0) * dim).max(0.0);
            painter.circle_filled(
                glow_center,
                r,
                Color32::from_rgba_unmultiplied(0x9F, 0xD6, 0xFF, alpha as u8),
            );
        }

        let pos = &mut self.projected;
        pos.clear();
        let (w, h) = (rect.width(), rect.height());
        for m in &self.motes {
            pos.push(Pos2::new(rect.min.x + m.x * w, rect.min.y + m.y * h));
        }

        // Hairline links first, so dots sit on top of them. Squared distances
        // avoid a sqrt for every pair on every frame.
        let max_sq = LINK_DISTANCE * LINK_DISTANCE;
        for i in 0..pos.len() {
            for j in (i + 1)..pos.len() {
                let d_sq = pos[i].distance_sq(pos[j]);
                if d_sq > max_sq || d_sq < 1.0 {
                    continue;
                }
                let falloff = 1.0 - d_sq.sqrt() / LINK_DISTANCE;
                let alpha = (falloff * falloff * 13.0 * dim) as u8;
                if alpha == 0 {
                    continue;
                }
                painter.line_segment(
                    [pos[i], pos[j]],
                    Stroke::new(0.6, Color32::from_rgba_unmultiplied(0xDF, 0xE3, 0xE8, alpha)),
                );
            }
        }

        for (m, p) in self.motes.iter().zip(pos.iter()) {
            let alpha = (m.alpha as f32 * dim) as u8;
            if alpha == 0 {
                continue;
            }
            painter.circle_filled(
                *p,
                m.size,
                Color32::from_rgba_unmultiplied(0xDF, 0xE3, 0xE8, alpha),
            );
        }

        // holiday:: subtle snow falls in this same world, before the screen
        // content and before the vignette, so it shares the backdrop's depth.
        if let Some(snow) = &self.snow {
            snow.paint(painter, rect, dim);
            if crate::holiday::enabled() {
                ui.ctx().request_repaint_after(crate::holiday::REPAINT_INTERVAL);
            }
        }

        // Vignette: darken the outer band in thin strips (cheap, no shader).
        let strips = 14;
        let band = Vec2::new(rect.width() * 0.16, rect.height() * 0.16);
        for i in 0..strips {
            let t = i as f32 / strips as f32;
            let alpha = (t * 30.0) as u8;
            if alpha == 0 {
                continue;
            }
            let shade = Color32::from_rgba_unmultiplied(0x05, 0x05, 0x06, alpha);
            let inset = band * t;
            let frame = egui::Rect::from_min_size(rect.min, rect.size());
            // Top and bottom edges.
            painter.rect_filled(
                egui::Rect::from_min_size(frame.min, Vec2::new(frame.width(), inset.y.max(1.0))),
                0.0,
                shade,
            );
            painter.rect_filled(
                egui::Rect::from_min_size(
                    Pos2::new(frame.min.x, frame.max.y - inset.y.max(1.0)),
                    Vec2::new(frame.width(), inset.y.max(1.0)),
                ),
                0.0,
                shade,
            );
            // Left and right edges.
            painter.rect_filled(
                egui::Rect::from_min_size(frame.min, Vec2::new(inset.x.max(1.0), frame.height())),
                0.0,
                shade,
            );
            painter.rect_filled(
                egui::Rect::from_min_size(
                    Pos2::new(frame.max.x - inset.x.max(1.0), frame.min.y),
                    Vec2::new(inset.x.max(1.0), frame.height()),
                ),
                0.0,
                shade,
            );
        }
    }

}
