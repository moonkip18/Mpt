//! Christmas theme — deliberately isolated so it is trivial to remove.
//!
//! Everything holiday-related lives in this one module, gated by
//! `HOLIDAY_ENABLED` (compile-time) and `SNOW_ENABLED` (the user's persisted
//! toggle in the settings dot). To turn the theme off in the next update, set
//! `HOLIDAY_ENABLED` to `false` (no snow is allocated, no extra repaint is
//! requested, no hats are drawn). To remove it completely, delete this file,
//! drop `mod holiday;` from `main.rs`, and remove the lines marked `holiday::`
//! in `background.rs`, `main.rs` and `ui/study.rs`.
//!
//! Snow is small, subtle and falls inside the app's own drifting backdrop —
//! painted behind the UI, sharing the motes' coordinates, time step, dimming
//! and vignette rather than sitting on top as a screen overlay. Flakes use
//! original embedded six-fold snow-crystal PNG sprites so they read as snow,
//! not procedural dots. There is no ground accumulation or settling: the
//! cursor can nudge flakes in the air as it passes, the way a hand stirs
//! falling snow, but nothing piles up on the UI. Small Santa hats sit on the
//! animated studicon characters.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use eframe::egui::{self, Color32, Mesh, Pos2, Rect, Shape, Stroke, TextureHandle, Vec2, pos2};

/// Compile-time switch for the whole holiday theme. Flip to `false` to disable.
pub const HOLIDAY_ENABLED: bool = true;

/// Runtime switch, persisted by the settings panel. Defaults to on and permanent.
static SNOW_ENABLED: AtomicBool = AtomicBool::new(true);
/// Snowfall density on a 0..100 scale, persisted by the settings panel.
static SNOW_INTENSITY: AtomicU32 = AtomicU32::new(100);
/// Snowflake opacity on a 0..100 scale, persisted by the settings panel.
static SNOW_OPACITY: AtomicU32 = AtomicU32::new(85);

/// Gentle ~30 fps repaint cadence while snow is falling. Slow enough to stay
/// quiet on the CPU, smooth enough that the drift reads as continuous.
pub const REPAINT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(33);

pub fn set_enabled(on: bool) {
    SNOW_ENABLED.store(HOLIDAY_ENABLED && on, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    HOLIDAY_ENABLED && SNOW_ENABLED.load(Ordering::Relaxed)
}

pub fn set_intensity(value: i64) {
    SNOW_INTENSITY.store(value.clamp(0, 100) as u32, Ordering::Relaxed);
}

pub fn intensity() -> i64 {
    SNOW_INTENSITY.load(Ordering::Relaxed) as i64
}

pub fn set_opacity(value: i64) {
    SNOW_OPACITY.store(value.clamp(0, 100) as u32, Ordering::Relaxed);
}

pub fn opacity() -> i64 {
    SNOW_OPACITY.load(Ordering::Relaxed) as i64
}

/// Fraction of the full flake field that is active, 0..1.
fn density() -> f32 {
    (intensity() as f32 / 100.0).clamp(0.0, 1.0)
}

/// Opacity multiplier, 0..1, from the settings panel.
fn opacity_scale() -> f32 {
    (opacity() as f32 / 100.0).clamp(0.0, 1.0)
}

const FLAKE_COUNT: usize = 88;
const HAT_RED: Color32 = Color32::from_rgb(0xC8, 0x43, 0x3C);
const HAT_TRIM: Color32 = Color32::from_rgb(0xEE, 0xEF, 0xF2);
/// Reach of the cursor's wake through falling flakes, in points.
const WAKE_RADIUS: f32 = 44.0;

fn next_rand(rng: &mut u32) -> f32 {
    *rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    (*rng >> 8) as f32 / 16_777_216.0
}

/// Send a flake back to the top with a new horizontal position.
fn recycle(f: &mut Flake, rng: &mut u32) {
    f.y = -0.02 - next_rand(rng) * 0.06;
    f.x = next_rand(rng);
    f.push = Vec2::ZERO;
    f.cooldown = 0.10;
}

// ---------------------------------------------------------------- simulation

struct Flake {
    /// Base horizontal position, normalised 0..1 (drift is added at draw time).
    x: f32,
    /// Vertical position, normalised 0..1; 0 is the top of the window.
    y: f32,
    /// 0 = far away, 1 = close to the viewer. Drives size, speed and alpha.
    depth: f32,
    /// Fall speed in normalised screen-heights per second.
    fall: f32,
    /// Horizontal drift amplitude, normalised widths.
    drift_amp: f32,
    /// Angular frequency of the drift, radians per second.
    drift_freq: f32,
    /// Per-flake phase offset so they do not move in lockstep.
    phase: f32,
    /// Drawn diameter in points before depth scaling.
    size: f32,
    /// Base opacity before depth and backdrop dimming.
    alpha: f32,
    /// Snow-crystal sprite variant, 0..4.
    sprite: usize,
    /// Tumble rate in radians per second.
    spin: f32,
    /// Transient velocity (points/sec) imparted by the cursor's wake.
    push: Vec2,
    /// Brief grace period after recycling before the wake can grab it again.
    cooldown: f32,
}

/// A slow, small field of snow-crystal sprites sharing the backdrop's
/// coordinate space, with a gentle cursor wake that stirs flakes in the air.
pub struct Snow {
    flakes: Vec<Flake>,
    /// Smoothed pointer state in panel coordinates.
    cursor_pos: Option<Vec2>,
    cursor_vel: Vec2,
    /// Embedded snow-crystal sprites.
    sprites: Vec<TextureHandle>,
    time: f32,
    rng: u32,
}

impl Snow {
    pub fn new(ctx: &egui::Context) -> Self {
        // Seeded LCG: repeatable, no dependency, no OS entropy needed.
        let mut rng: u32 = 0x51A7_C0DE;
        let mut next = || {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (rng >> 8) as f32 / 16_777_216.0
        };

        let flakes = (0..FLAKE_COUNT)
            .map(|i| {
                // Spread flakes across three depth bands so the field has
                // parallax: most sit far back, a few drift a little closer.
                let band = i % 3;
                let depth = match band {
                    0 => 0.10 + next() * 0.22, // far
                    1 => 0.40 + next() * 0.26, // mid
                    _ => 0.74 + next() * 0.26, // near
                };
                let phase = next() * std::f32::consts::TAU;
                Flake {
                    x: next(),
                    y: next(),
                    depth,
                    fall: 0.006 + depth * 0.012 + next() * 0.003,
                    drift_amp: (0.004 + depth * 0.009) * (0.6 + next() * 0.8),
                    drift_freq: 0.22 + next() * 0.40,
                    phase,
                    size: 5.0 + depth * 8.0 + next() * 1.5,
                    alpha: 95.0 + depth * 130.0,
                    sprite: (phase * 13.7) as usize % 4,
                    spin: (0.22 + next() * 0.5) * if next() < 0.5 { -1.0 } else { 1.0 },
                    push: Vec2::ZERO,
                    cooldown: 0.0,
                }
            })
            .collect();

        // Embedded so the exe is a single file, wherever it is run from.
        let sprite_bytes: [&[u8]; 4] = [
            include_bytes!("../assets/images/snowflake_0.png"),
            include_bytes!("../assets/images/snowflake_1.png"),
            include_bytes!("../assets/images/snowflake_2.png"),
            include_bytes!("../assets/images/snowflake_3.png"),
        ];
        let sprites = sprite_bytes
            .into_iter()
            .enumerate()
            .map(|(i, bytes)| {
                load_texture(
                    ctx,
                    &format!("holiday.flake.{i}"),
                    bytes,
                    egui::TextureOptions::LINEAR,
                )
            })
            .collect();

        Self {
            flakes,
            cursor_pos: None,
            cursor_vel: Vec2::ZERO,
            sprites,
            time: 0.0,
            rng,
        }
    }

    /// Advance positions by the backdrop's clamped `dt`. `cursor` is the
    /// pointer position in screen coordinates, if hovering.
    pub fn advance(&mut self, dt: f32, rect: Rect, cursor: Option<Vec2>) {
        let dt = dt.clamp(0.0, 0.1);
        self.time += dt;
        let time = self.time;
        // Very slow, gentle air current; combined with each flake's two-tone
        // drift this reads as floating rather than a mechanical oscillation.
        let breeze = (time * 0.09).sin() * 0.003 + (time * 0.037).cos() * 0.002;
        let w = rect.width().max(1.0);
        let h = rect.height().max(1.0);

        // Smooth the pointer position and velocity (EMA), so the wake gets a
        // continuous input instead of raw deltas.
        let local = cursor.map(|p| p - rect.min.to_vec2());
        if let Some(p) = local {
            if let Some(prev) = self.cursor_pos {
                let raw = (p - prev) / dt.max(1.0 / 240.0);
                let speed = raw.length();
                let raw = if speed > 3000.0 { raw * (3000.0 / speed) } else { raw };
                self.cursor_vel += (raw - self.cursor_vel) * 0.5;
            }
            self.cursor_pos = Some(p);
        } else {
            self.cursor_pos = None;
            self.cursor_vel *= (-dt * 8.0).exp();
        }
        let cursor_speed = self.cursor_vel.length();
        // A wake exists only while the pointer actually moves.
        let wake = if cursor_speed > 20.0 {
            let capped = if cursor_speed > 500.0 {
                self.cursor_vel * (500.0 / cursor_speed)
            } else {
                self.cursor_vel
            };
            self.cursor_pos.map(|p| (p, capped))
        } else {
            None
        };

        let active = self.active_count(rect);
        let rng = &mut self.rng;
        for f in self.flakes.iter_mut().take(active) {
            // Tumbling gently modulates fall speed and horizontal drift.
            let tumble = (f.phase + time * f.drift_freq).sin();
            let slower = (f.phase * 1.7 + time * f.drift_freq * 0.61).sin();
            f.push *= (-dt * 3.0).exp();
            let dx = (breeze * (0.4 + f.depth)
                + f.drift_amp * (0.65 * tumble + 0.35 * slower) * 0.45) * dt
                + f.push.x * dt / w;
            let dy = f.fall * (0.90 + 0.10 * tumble.abs()) * dt + f.push.y * dt / h;
            f.x += dx;
            f.y += dy;
            f.cooldown = (f.cooldown - dt).max(0.0);

            let sway = f.drift_amp * (0.65 * tumble + 0.35 * slower);
            let px = (f.x + sway) * w;
            let py = f.y * h;

            // The cursor's wake carries nearby falling flakes along with it.
            if f.cooldown <= 0.0 {
                if let Some((cp, cv)) = wake {
                    let d = Vec2::new(px - cp.x, py - cp.y).length();
                    if d < WAKE_RADIUS {
                        let falloff = 1.0 - d / WAKE_RADIUS;
                        f.push += cv * (0.9 * falloff * (0.4 + 0.6 * f.depth));
                    }
                }
            }

            // Recycle once a flake drifts off the bottom or far side.
            if f.y > 1.04 {
                recycle(f, rng);
                continue;
            }
            if f.x < -0.04 {
                f.x += 1.08;
            } else if f.x > 1.04 {
                f.x -= 1.08;
            }
        }
    }

    /// Paint the flakes into the backdrop, behind the app's content. `dim`
    /// matches the backdrop's settled dimming.
    pub fn paint(&self, painter: &egui::Painter, rect: Rect, dim: f32) {
        if !enabled() {
            return;
        }
        let active = self.active_count(rect);
        let mut meshes: [Mesh; 4] = std::array::from_fn(|i| Mesh::with_texture(self.sprites[i].id()));
        for f in self.flakes.iter().take(active) {
            self.push_flake(&mut meshes, rect, dim, f);
        }
        for mesh in meshes {
            if !mesh.is_empty() {
                painter.add(Shape::mesh(mesh));
            }
        }
    }

    /// How many flakes this window size should carry. Density is authored for
    /// the full 1180x760 window; scaling by area keeps the mini player (and
    /// small resizes) from looking like a blizzard and saves paint work there.
    fn active_count(&self, rect: Rect) -> usize {
        let area_scale = ((rect.width() * rect.height()) / (1180.0 * 760.0)).clamp(0.08, 1.0);
        ((self.flakes.len() as f32 * density() * area_scale).ceil() as usize)
            .min(self.flakes.len())
    }

    /// Append one rotated, textured snow-crystal quad to the mesh for its sprite.
    fn push_flake(&self, meshes: &mut [Mesh; 4], rect: Rect, dim: f32, f: &Flake) {
        let sway = f.drift_amp * (0.65 * (f.phase + self.time * f.drift_freq).sin()
            + 0.35 * (f.phase * 1.7 + self.time * f.drift_freq * 0.61).sin());
        let pos = Pos2::new(
            rect.min.x + (f.x + sway) * rect.width(),
            rect.min.y + f.y * rect.height(),
        );
        let flutter = (f.phase * 2.0 + self.time * (f.drift_freq * 1.7)).sin();
        let size = f.size * (0.96 + 0.08 * flutter);
        // `dim` steps the backdrop back on the study screen (0.42); snow gets
        // a much gentler dim so the falling crystals stay the visual focus.
        // The user's opacity setting scales the whole field uniformly.
        let light = (0.55 + 0.45 * dim) * opacity_scale();
        let alpha = (f.alpha * light * (0.86 + 0.14 * flutter)).clamp(0.0, 255.0) as u8;
        if alpha == 0 {
            return;
        }
        let angle = f.phase + self.time * f.spin;
        push_quad(&mut meshes[f.sprite], pos, size * 0.5, angle, Color32::from_white_alpha(alpha));
    }
}

// ------------------------------------------------------------------ helpers

/// Append a rotated, textured quad centred at `center` to `mesh`.
fn push_quad(mesh: &mut Mesh, center: Pos2, half: f32, angle: f32, color: Color32) {
    let c = angle.cos();
    let s = angle.sin();
    let corner = |dx: f32, dy: f32| {
        Pos2::new(center.x + dx * c - dy * s, center.y + dx * s + dy * c)
    };
    let idx = mesh.vertices.len() as u32;
    mesh.vertices.extend_from_slice(&[
        egui::epaint::Vertex { pos: corner(-half, -half), uv: pos2(0.0, 0.0), color },
        egui::epaint::Vertex { pos: corner(half, -half), uv: pos2(1.0, 0.0), color },
        egui::epaint::Vertex { pos: corner(-half, half), uv: pos2(0.0, 1.0), color },
        egui::epaint::Vertex { pos: corner(half, half), uv: pos2(1.0, 1.0), color },
    ]);
    mesh.indices.extend_from_slice(&[idx, idx + 1, idx + 2, idx + 2, idx + 1, idx + 3]);
}

/// Decode an embedded RGBA/RGB PNG into straight RGBA bytes.
fn decode_png(bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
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

fn load_texture(ctx: &egui::Context, name: &str, bytes: &[u8], options: egui::TextureOptions) -> TextureHandle {
    let (w, h, rgba) = decode_png(bytes).unwrap_or((1, 1, vec![255, 255, 255, 255]));
    let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
    ctx.load_texture(name, image, options)
}

/// A small Santa hat resting on top of a studicon, in the app's own red accent.
/// `center` and `r` match the studicon's body circle; `time` drives a tiny bob.
pub fn draw_hat(painter: &egui::Painter, center: Pos2, r: f32, time: f64) {
    let bob = (time * 1.4 + center.x as f64 * 0.05).sin() as f32 * 0.8;
    let top_y = center.y - r * 0.76 + bob;
    let brim_w = r * 0.88;
    let tilt = r * 0.06;

    let left = Pos2::new(center.x - brim_w * 0.5, top_y + tilt);
    let right = Pos2::new(center.x + brim_w * 0.5, top_y - tilt);
    // A bent cone leaning to the right: two convex triangles so the droop
    // stays clean (convex_polygon needs convex vertices).
    let apex = Pos2::new(center.x + brim_w * 0.34, top_y - r * 0.82);
    let tip = Pos2::new(center.x + brim_w * 0.74, top_y - r * 0.70);
    painter.add(Shape::convex_polygon(vec![left, right, apex], HAT_RED, Stroke::NONE));
    painter.add(Shape::convex_polygon(vec![right, apex, tip], HAT_RED, Stroke::NONE));

    // White fur brim: a thick band with rounded caps, over the base of the cone.
    let brim_w_stroke = (r * 0.22).max(2.0);
    painter.line_segment([left, right], Stroke::new(brim_w_stroke, HAT_TRIM));
    painter.circle_filled(left, brim_w_stroke * 0.5, HAT_TRIM);
    painter.circle_filled(right, brim_w_stroke * 0.5, HAT_TRIM);

    // Pom-pom at the drooping tip.
    painter.circle_filled(tip, (r * 0.13).max(1.5), HAT_TRIM);
}
