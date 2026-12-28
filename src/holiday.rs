//! Christmas theme — deliberately isolated so it is trivial to remove.
//!
//! Everything holiday-related lives in this one module, gated by
//! `HOLIDAY_ENABLED` (compile-time) and `SNOW_ENABLED` (the user's persisted
//! toggle in the settings dot). To turn the theme off in the next update, set
//! `HOLIDAY_ENABLED` to `false` (no snow is allocated, no extra repaint is
//! requested, no hats are drawn, and `catch` becomes a no-op). To remove it
//! completely, delete this file, drop `mod holiday;` from `main.rs`, and
//! remove the lines marked `holiday::` in `background.rs`, `main.rs`,
//! `ui/mod.rs` and `ui/study.rs`.
//!
//! The snow is part of the app's own world, not a screen overlay:
//!  - Far and mid flakes are painted in the backdrop (before the UI), sharing
//!    the drifting motes' coordinates, time step, dimming and vignette.
//!  - Near flakes are painted after the UI, so they visibly fall in front of
//!    the numbers and buttons and land on them.
//!  - Each section registers its snow-catching surfaces via `catch(...)` while
//!    it draws. Flakes collide with those surfaces, deposit snow into
//!    per-surface heightmaps, and the settled snow is painted as soft,
//!    granular drifts resting on the exact geometry of the hairlines, numbers,
//!    buttons and edges. Accumulation ramps in slowly over the first couple of
//!    minutes so snow builds up progressively rather than appearing at once.
//!  - The pointer is a physical force in this world: it carves through settled
//!    drifts, throws up powder and grains, and drags a wake through falling
//!    flakes, the way a cursor parts snow on a window ledge.
//!
//! Flakes and the drift surface use original embedded PNG textures (six-fold
//! snow crystals and a baked snow-grain tile) so they read as snow rather than
//! procedural dots. No external downloads or new dependencies are needed.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use eframe::egui::{self, Color32, Mesh, Pos2, Rect, Shape, Stroke, TextureHandle, Vec2, pos2};

/// Compile-time switch for the whole holiday theme. Flip to `false` to disable.
pub const HOLIDAY_ENABLED: bool = true;

/// Runtime switch, persisted by the settings dot. Defaults to on and permanent.
static SNOW_ENABLED: AtomicBool = AtomicBool::new(true);
/// Snowfall density on a 0..100 scale, persisted by the settings dot.
static SNOW_INTENSITY: AtomicU32 = AtomicU32::new(62);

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

/// Fraction of the full flake field that is active, 0..1.
fn density() -> f32 {
    (intensity() as f32 / 100.0).clamp(0.0, 1.0)
}

const FLAKE_COUNT: usize = 128;
/// Flakes closer than this are painted in front of the UI and can land on
/// numbers and buttons; farther flakes stay behind everything for depth.
const NEAR_DEPTH: f32 = 0.70;
const FLAKE_COLOR: (u8, u8, u8) = (0xF2, 0xF6, 0xFB);
const SNOW_COLOR: (u8, u8, u8) = (0xEC, 0xF2, 0xF9);
const SNOW_RIDGE: (u8, u8, u8) = (0xFB, 0xFD, 0xFF);
const HAT_RED: Color32 = Color32::from_rgb(0xC8, 0x43, 0x3C);
const HAT_TRIM: Color32 = Color32::from_rgb(0xEE, 0xEF, 0xF2);

/// Resolution of each surface's accumulation heightmap.
const BINS: usize = 64;
const BOTTOM_CAP: f32 = 13.0;
const MAX_CASCADES: usize = 40;
const MAX_GRAINS: usize = 180;
/// Seconds over which snowfall gradually builds up to its full intensity.
const BUILDUP_SECONDS: f32 = 75.0;
/// Cursor interaction radius in points.
const CURSOR_RADIUS: f32 = 11.0;
/// Size of one repeat of the baked snow-grain tile in points.
const GRAIN_TILE: f32 = 128.0;

// ------------------------------------------------------------------ surfaces

/// What kind of furniture a surface is. Controls how much snow it catches and
/// how the settled snow is drawn.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A thin hairline, divider or rule — snow gathers along it like a ledge.
    Line,
    /// The top edge of a button, chip or panel section.
    Shelf,
    /// The bounding box of a number or label — only a light dusting settles,
    /// drawn as discrete flakes so the digits stay readable.
    Text,
}

#[derive(Clone, Copy)]
pub struct Surface {
    pub id: u64,
    pub rect: Rect,
    pub kind: Kind,
}

/// Deterministic FNV-1a id so a surface's pile survives frame-to-frame
/// recomputation of its rect and survives window resizes.
pub const fn id(name: &str) -> u64 {
    let bytes = name.as_bytes();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        h ^= bytes[i] as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    h
}

/// Id for repeated surfaces (subject chips, stat rows, group avatars, ...).
pub fn id_of(name: &str, n: i64) -> u64 {
    let mut h = id(name);
    for b in n.to_le_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

thread_local! {
    /// Surfaces registered during the current frame, drained at frame end.
    static SURFACES: RefCell<Vec<Surface>> = const { RefCell::new(Vec::new()) };
}

/// Register a snow-catching surface while drawing a section. One line per
/// surface; the collector is cleared each frame by `Snow::ingest`.
#[inline]
pub fn catch(id: u64, rect: Rect, kind: Kind) {
    if !enabled() || rect.width() < 4.0 || rect.height() < 1.0 {
        return;
    }
    SURFACES.with(|s| s.borrow_mut().push(Surface { id, rect, kind }));
}

/// Register a hairline / rule (snow gathers along it like a ledge).
#[inline]
pub fn line(id: u64, rect: Rect) {
    catch(id, rect, Kind::Line);
}

/// Register the top edge of a button, chip or section.
#[inline]
pub fn shelf(id: u64, rect: Rect) {
    catch(id, rect, Kind::Shelf);
}

/// Register the bounding box of a number or label (light discrete dusting).
#[inline]
pub fn text(id: u64, rect: Rect) {
    catch(id, rect, Kind::Text);
}

fn take_surfaces() -> Vec<Surface> {
    SURFACES.with(|s| std::mem::take(&mut *s.borrow_mut()))
}

fn next_rand(rng: &mut u32) -> f32 {
    *rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    (*rng >> 8) as f32 / 16_777_216.0
}

/// Clamp a normalised 0..1 position to a valid heightmap bin (0..BINS-1).
/// `u == 1.0` must never index `BINS`, which is out of bounds.
#[inline]
fn bin_index(u: f32) -> usize {
    ((u.clamp(0.0, 1.0) * BINS as f32) as usize).min(BINS - 1)
}

/// Send a flake back to the top with a new horizontal position.
fn recycle(f: &mut Flake, rng: &mut u32) {
    f.y = -0.02 - next_rand(rng) * 0.06;
    f.x = next_rand(rng);
    f.push = Vec2::ZERO;
    f.cooldown = 0.12;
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
    /// Brief grace period after recycling so a flake cannot hit twice at once.
    cooldown: f32,
}

/// A snow puff sliding off the end of a pile and falling to the next ledge.
#[derive(Clone, Copy)]
struct Cascade {
    x: f32,
    y: f32,
    vy: f32,
    amount: f32,
}

/// Powder thrown up when the cursor carves through a settled drift.
#[derive(Clone, Copy)]
struct Grain {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    size: f32,
    alpha: f32,
}

/// Accumulated snow along one surface, as a heightmap in pixels.
struct Pile {
    bins: [f32; BINS],
    rect: Rect,
    kind: Kind,
    /// True between `ingest` and the following `advance` for surfaces still on
    /// screen; false piles slough away over a few frames.
    present: bool,
    /// Stable per-surface phase so the ambient drift is uneven and organic.
    phase: f32,
}

impl Pile {
    fn new(rect: Rect, kind: Kind, phase: f32) -> Self {
        Self {
            bins: [0.0; BINS],
            rect,
            kind,
            present: true,
            phase,
        }
    }

    fn capacity(&self) -> f32 {
        match self.kind {
            Kind::Line => 8.0,
            Kind::Shelf => 6.0,
            Kind::Text => 3.0,
        }
    }

    /// Gentle ambient snowfall scaled by the buildup ramp. Represents faint
    /// far flakes too small to track individually, with an uneven spatial
    /// pattern so drifts form naturally in some spots before others.
    fn ambient_flux(&mut self, dt: f32, buildup: f32) {
        let cap = self.capacity();
        let flux: f32 = match self.kind {
            Kind::Line => 0.11,
            Kind::Shelf => 0.08,
            Kind::Text => 0.032,
        };
        for i in 0..BINS {
            let u = i as f32 / BINS as f32;
            // Two overlapping waves give a lumpy, non-repeating snowline.
            let wobble = 0.45
                + 0.35 * (u * 9.0 + self.phase).sin()
                + 0.20 * (u * 23.0 - self.phase * 1.7).sin();
            let wobble = wobble.max(0.05);
            self.bins[i] = (self.bins[i] + flux * wobble * buildup * dt).min(cap);
        }
    }

    fn deposit(&mut self, px: f32, amount: f32) {
        let cap = self.capacity();
        let u = ((px - self.rect.min.x) / self.rect.width().max(1.0)).clamp(0.0, 1.0);
        let center = bin_index(u) as isize;
        // Soft kernel so drifts mound up instead of growing as spikes.
        for d in -2..=2 {
            let i = center + d;
            if i < 0 || i >= BINS as isize {
                continue;
            }
            let weight = match d.abs() {
                0 => 1.0,
                1 => 0.55,
                _ => 0.18,
            };
            let idx = i as usize;
            self.bins[idx] = (self.bins[idx] + amount * weight).min(cap);
        }
    }

    /// Avalanche relaxation plus sloughing off the ends. Returns the puffs
    /// that fell off so they can cascade onto whatever is below.
    fn settle(&mut self, dt: f32) -> Vec<(f32, f32, f32)> {
        let cap = self.capacity();
        // A slope steeper than ~70% of a bin's width slumps toward its neighbour.
        let max_slope = (self.rect.width() / BINS as f32).clamp(2.0, 10.0) * 0.7;
        let rate = (dt * 6.0).clamp(0.0, 0.5);
        for _ in 0..2 {
            for i in 0..BINS - 1 {
                let diff = self.bins[i] - self.bins[i + 1];
                if diff > max_slope {
                    let m = (diff - max_slope) * rate;
                    self.bins[i] -= m;
                    self.bins[i + 1] += m;
                } else if -diff > max_slope {
                    let m = (-diff - max_slope) * rate;
                    self.bins[i + 1] -= m;
                    self.bins[i] += m;
                }
            }
        }
        // Slow, height-proportional settling: drifts deepen over time toward a
        // natural equilibrium instead of pinning every bin to the ceiling.
        for h in &mut self.bins {
            *h = (*h - *h * 0.018 * dt).max(0.0).min(cap);
        }
        // Spill off the left/right ends into falling puffs.
        let mut spills = Vec::new();
        let edge = cap * 0.55;
        if self.bins[0] > edge {
            let amount = (self.bins[0] - edge) * 0.14;
            self.bins[0] -= amount;
            spills.push((self.rect.min.x, self.rect.min.y, amount));
        }
        if self.bins[BINS - 1] > edge {
            let amount = (self.bins[BINS - 1] - edge) * 0.14;
            self.bins[BINS - 1] -= amount;
            spills.push((self.rect.max.x, self.rect.min.y, amount));
        }
        spills
    }
}

/// A slow, layered field of real snowflake sprites sharing the backdrop's
/// coordinate space, plus persistent accumulation heightmaps for every
/// registered surface and Snowhush-style pointer interaction.
pub struct Snow {
    flakes: Vec<Flake>,
    piles: HashMap<u64, Pile>,
    /// Surfaces from the previous frame, used for collision this frame.
    active: Vec<Surface>,
    /// Full-width snow drift along the bottom edge.
    bottom: [f32; BINS],
    /// Snow puffs cascading off the ends of piles.
    cascades: Vec<Cascade>,
    /// Powder thrown up by the cursor.
    grains: Vec<Grain>,
    /// Smoothed pointer state in panel coordinates.
    cursor_pos: Option<Vec2>,
    cursor_vel: Vec2,
    /// Embedded snow-crystal sprites and the baked snow-grain tile.
    sprites: Vec<TextureHandle>,
    grain: TextureHandle,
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
                // parallax: most sit far back, a few drift close to the glass.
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
                    fall: 0.006 + depth * 0.013 + next() * 0.003,
                    drift_amp: (0.004 + depth * 0.010) * (0.6 + next() * 0.8),
                    drift_freq: 0.22 + next() * 0.40,
                    phase,
                    size: 5.0 + depth * 12.0 + next() * 1.0,
                    alpha: 42.0 + depth * 92.0,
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
        .map(|(i, bytes)| load_texture(ctx, &format!("holiday.flake.{i}"), bytes, egui::TextureOptions::LINEAR))
        .collect();
        let grain = load_texture(
            ctx,
            "holiday.grain",
            include_bytes!("../assets/images/snow_grain.png"),
            egui::TextureOptions::LINEAR_REPEAT,
        );

        Self {
            flakes,
            piles: HashMap::new(),
            active: Vec::new(),
            bottom: [0.0; BINS],
            cascades: Vec::new(),
            grains: Vec::new(),
            cursor_pos: None,
            cursor_vel: Vec2::ZERO,
            sprites,
            grain,
            time: 0.0,
            rng,
        }
    }

    /// Smooth ease-in from 0 to 1 over `BUILDUP_SECONDS`, so snow starts
    /// empty and gathers progressively rather than appearing all at once.
    fn buildup(&self) -> f32 {
        let t = (self.time / BUILDUP_SECONDS).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    /// Consume the surfaces registered while the UI was drawing this frame,
    /// updating each pile's rect and kind. Surfaces that vanished (a notice
    /// closed, a button changed) melt away over the next couple of frames.
    pub fn ingest(&mut self) {
        let surfaces = take_surfaces();
        for s in &surfaces {
            let phase = (s.id as f32 * 0.0001).sin() * std::f32::consts::TAU;
            let pile = self
                .piles
                .entry(s.id)
                .or_insert_with(|| Pile::new(s.rect, s.kind, phase));
            pile.rect = s.rect;
            pile.kind = s.kind;
            pile.present = true;
        }
        self.active = surfaces;
    }

    /// Advance positions and accumulation by the backdrop's clamped `dt`.
    /// `cursor` is the pointer position in screen coordinates, if hovering.
    pub fn advance(&mut self, dt: f32, rect: Rect, cursor: Option<Vec2>) {
        let dt = dt.clamp(0.0, 0.1);
        self.time += dt;
        let time = self.time;
        let density = density();
        let buildup = self.buildup() * (0.25 + 0.75 * density);
        // Very slow, gentle air current; combined with each flake's two-tone
        // drift this reads as floating rather than a mechanical oscillation.
        let breeze = (time * 0.09).sin() * 0.003 + (time * 0.037).cos() * 0.002;
        let w = rect.width().max(1.0);
        let h = rect.height().max(1.0);

        // Smooth the pointer position and velocity (Snowhush's EMA trick), so
        // every downstream force gets a continuous input instead of raw deltas.
        let local = cursor.map(|p| p - rect.min.to_vec2());
        let mut cursor_delta = Vec2::ZERO;
        if let Some(p) = local {
            if let Some(prev) = self.cursor_pos {
                cursor_delta = p - prev;
                let raw = cursor_delta / dt.max(1.0 / 240.0);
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
        // A wake exists only while the pointer actually moves, like Snowhush.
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

        // Active flake count scales with the user's intensity setting.
        let active = ((self.flakes.len() as f32 * density).ceil() as usize).min(self.flakes.len());
        let rng = &mut self.rng;
        for f in self.flakes.iter_mut().take(active) {
            let prev_y = f.y;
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
            if let Some((cp, cv)) = wake {
                let d = Vec2::new(px - cp.x, py - cp.y).length();
                if d < 46.0 {
                    let falloff = 1.0 - d / 46.0;
                    f.push += cv * (0.9 * falloff * (0.4 + 0.6 * f.depth));
                }
            }

            // Near and mid flakes interact with surfaces; the farthest band
            // drifts behind everything for depth.
            if f.cooldown <= 0.0 && f.depth >= 0.40 {
                let prev_py = prev_y * h;
                // Highest (smallest top) surface crossed by this step wins.
                let mut hit: Option<(u64, Kind)> = None;
                let mut hit_top = f32::INFINITY;
                for s in self.active.iter() {
                    let top = s.rect.min.y - rect.min.y;
                    if prev_py <= top
                        && py >= top
                        && px >= s.rect.min.x - rect.min.x - 2.0
                        && px <= s.rect.max.x - rect.min.x + 2.0
                        && top < hit_top
                    {
                        hit_top = top;
                        hit = Some((s.id, s.kind));
                    }
                }
                if let Some((sid, kind)) = hit {
                    let amount = (0.30 + f.depth * 0.45) * buildup
                        * match kind {
                            Kind::Line => 1.0,
                            Kind::Shelf => 0.85,
                            Kind::Text => 0.50,
                        };
                    if let Some(pile) = self.piles.get_mut(&sid) {
                        pile.deposit(px + rect.min.x, amount);
                    }
                    recycle(f, rng);
                    continue;
                }
                // Reached the bottom edge without hitting a ledge.
                if py >= h - 2.0 {
                    let idx = bin_index(px / w);
                    self.bottom[idx] =
                        (self.bottom[idx] + (0.35 + f.depth * 0.30) * buildup).min(BOTTOM_CAP);
                    recycle(f, rng);
                    continue;
                }
            } else if f.y > 1.04 {
                recycle(f, rng);
            }

            if f.x < -0.04 {
                f.x += 1.08;
            } else if f.x > 1.04 {
                f.x -= 1.08;
            }
        }

        // Ambient snowfall + relaxation; collect puffs that sloughed off ends.
        let mut spills = Vec::new();
        for pile in self.piles.values_mut() {
            if pile.present {
                pile.ambient_flux(dt, buildup);
            } else {
                // Surface is gone: let its snow slough away quickly.
                for bh in &mut pile.bins {
                    *bh = (*bh - dt * 10.0).max(0.0);
                }
            }
            spills.extend(pile.settle(dt));
            pile.present = false;
        }
        self.flux_bottom(dt, buildup);
        self.settle_bottom(dt);

        // Cascade puffs fall until they land on a lower surface or the bottom.
        let mut alive = Vec::new();
        for c in &mut self.cascades {
            let prev = c.y;
            c.vy += 260.0 * dt;
            c.y += c.vy * dt;
            let mut landed = false;
            for s in &self.active {
                let top = s.rect.min.y - rect.min.y;
                if prev <= top
                    && c.y >= top
                    && c.x >= s.rect.min.x - rect.min.x
                    && c.x <= s.rect.max.x - rect.min.x
                {
                    if let Some(pile) = self.piles.get_mut(&s.id) {
                        pile.deposit(c.x + rect.min.x, c.amount);
                    }
                    landed = true;
                    break;
                }
            }
            if !landed && c.y >= h - 2.0 {
                let idx = bin_index(c.x / w);
                self.bottom[idx] = (self.bottom[idx] + c.amount).min(BOTTOM_CAP);
                landed = true;
            }
            if !landed && c.y < h + 8.0 {
                alive.push(*c);
            }
        }
        self.cascades = alive;
        for (x, y, amount) in spills {
            if self.cascades.len() < MAX_CASCADES && amount > 0.02 {
                self.cascades.push(Cascade {
                    x: x - rect.min.x,
                    y: y + 1.0 - rect.min.y,
                    vy: 12.0,
                    amount: amount.min(1.5),
                });
            }
        }

        // The pointer carves through settled drifts, throwing up powder.
        if let Some(p) = self.cursor_pos {
            let travel = cursor_delta.length();
            self.carve(rect, p, travel);
        }
        self.advance_grains(dt, rect);
    }

    /// Subtract snow inside the cursor's circular reach, spraying a share as
    /// airborne grains and pushing the rest to either side (Snowhush's `carve`).
    fn carve(&mut self, rect: Rect, center: Vec2, travel: f32) {
        let r = CURSOR_RADIUS;
        let speed = self.cursor_vel.length();
        let spray_share = smoothstep(60.0, 420.0, speed);
        let mut left_area = 0.0;
        let mut right_area = 0.0;
        for pile in self.piles.values_mut() {
            if !pile.present || pile.kind == Kind::Text {
                continue;
            }
            let top = pile.rect.min.y - rect.min.y;
            let left = pile.rect.min.x - rect.min.x;
            let right = pile.rect.max.x - rect.min.x;
            if center.y + r < top - pile.capacity() - 2.0 || center.y - r > top + 2.0 {
                continue;
            }
            let lower = ((center.x - r - left) / pile.rect.width() * BINS as f32)
                .floor()
                .max(0.0) as usize;
            let upper = ((center.x + r - left) / pile.rect.width() * BINS as f32)
                .floor()
                .min((BINS - 1) as f32) as usize;
            if lower > upper {
                continue;
            }
            let bw = pile.rect.width() / BINS as f32;
            for i in lower..=upper {
                let x = left + (i as f32 + 0.5) * bw;
                let dx = x - center.x;
                let reach = r * r - dx * dx;
                if reach <= 0.0 {
                    continue;
                }
                let half = reach.sqrt();
                let bed = top - pile.bins[i];
                let bottom = (center.y + half - bed).max(0.0);
                let ceil = center.y - half - bed;
                if pile.bins[i] <= bottom + 0.01 {
                    continue;
                }
                let removed = (pile.bins[i] - bottom).min(ceil - bottom);
                if removed <= 0.001 {
                    continue;
                }
                pile.bins[i] -= removed;
                let area = removed * bw;
                let sprayed = area * spray_share;
                if sprayed > 0.08 && self.grains.len() < MAX_GRAINS {
                    let count = ((sprayed / 0.6).ceil() as usize).min(3);
                    for _ in 0..count {
                        let side = if dx.abs() > 0.01 { dx.signum() } else { 1.0 };
                        self.grains.push(Grain {
                            x,
                            y: bed + pile.bins[i],
                            vx: self.cursor_vel.x * 0.55 + side * speed * 0.12
                                + (next_rand(&mut self.rng) - 0.5) * 40.0,
                            vy: self.cursor_vel.y * 0.5 - speed * 0.14
                                - next_rand(&mut self.rng) * 35.0,
                            size: 0.9 + next_rand(&mut self.rng) * 1.1,
                            alpha: (120.0 + 90.0 * next_rand(&mut self.rng)).min(210.0),
                        });
                    }
                }
                let side = if speed.abs() > 40.0 { self.cursor_vel.x } else { dx };
                if side < 0.0 {
                    left_area += area - sprayed;
                } else {
                    right_area += area - sprayed;
                }
            }
            let _ = right;
        }
        // Bottom drift carves too — sweeping the cursor along the base parts it.
        let bw = rect.width() / BINS as f32;
        let lower = (center.x / bw).floor().max(0.0) as usize;
        let upper = (center.x / bw).floor().min((BINS - 1) as f32) as usize;
        for i in lower..=upper {
            let x = (i as f32 + 0.5) * bw;
            let reach = r * r - (x - center.x).powi(2);
            if reach <= 0.0 {
                continue;
            }
            let bed = rect.height();
            let bottom_in_circle = (center.y + reach.sqrt() - (bed - self.bottom[i])).max(0.0);
            if self.bottom[i] <= bottom_in_circle + 0.01 {
                continue;
            }
            let removed = self.bottom[i] - bottom_in_circle;
            self.bottom[i] -= removed;
            if removed * bw * spray_share > 0.1 && self.grains.len() < MAX_GRAINS {
                self.grains.push(Grain {
                    x,
                    y: bed - self.bottom[i],
                    vx: self.cursor_vel.x * 0.6 + (next_rand(&mut self.rng) - 0.5) * 60.0,
                    vy: -speed * 0.15 - next_rand(&mut self.rng) * 40.0,
                    size: 0.9 + next_rand(&mut self.rng) * 1.2,
                    alpha: 150.0,
                });
            }
        }
        // Displaced snow settles just past the cursor on the left and right.
        if travel > 0.5 {
            for (area, x) in [
                (left_area, center.x - r - 6.0),
                (right_area, center.x + r + 6.0),
            ] {
                if area <= 0.05 {
                    continue;
                }
                for pile in self.piles.values_mut() {
                    if pile.present
                        && x + rect.min.x >= pile.rect.min.x
                        && x + rect.min.x <= pile.rect.max.x
                        && (center.y - (pile.rect.min.y - rect.min.y)).abs() <= 8.0
                    {
                        pile.deposit(x + rect.min.x, area.min(2.0));
                        break;
                    }
                }
            }
        }
    }

    fn advance_grains(&mut self, dt: f32, rect: Rect) {
        let drag = (-0.8 * dt).exp();
        let mut alive = Vec::new();
        for g in &mut self.grains {
            g.vy += 900.0 * dt;
            g.vx *= drag;
            g.vy *= drag;
            g.x += g.vx * dt;
            g.y += g.vy * dt;
            let land = self.active.iter().find(|s| {
                let top = s.rect.min.y - rect.min.y;
                g.y >= top
                    && g.y - g.vy * dt <= top
                    && g.x >= s.rect.min.x - rect.min.x
                    && g.x <= s.rect.max.x - rect.min.x
            });
            if let Some(s) = land {
                if let Some(pile) = self.piles.get_mut(&s.id) {
                    pile.deposit(g.x + rect.min.x, 0.18);
                }
                continue;
            }
            if g.y >= rect.height() - 2.0 {
                let idx = bin_index(g.x / rect.width().max(1.0));
                self.bottom[idx] = (self.bottom[idx] + 0.18).min(BOTTOM_CAP);
                continue;
            }
            if g.x > -8.0 && g.x < rect.width() + 8.0 {
                alive.push(*g);
            }
        }
        self.grains = alive;
    }

    /// The bottom edge gathers the most snow: a steady ambient flux plus
    /// everything that slides off the ledges above it.
    fn flux_bottom(&mut self, dt: f32, buildup: f32) {
        for i in 0..BINS {
            let u = i as f32 / BINS as f32;
            let wobble = 0.55 + 0.30 * (u * 7.0 + 1.3).sin() + 0.15 * (u * 19.0).sin();
            self.bottom[i] = (self.bottom[i] + 0.17 * wobble.max(0.1) * buildup * dt)
                .min(BOTTOM_CAP);
        }
    }

    fn settle_bottom(&mut self, dt: f32) {
        let max_slope = 2.6;
        let rate = (dt * 6.0).clamp(0.0, 0.5);
        for _ in 0..2 {
            for i in 0..BINS - 1 {
                let diff = self.bottom[i] - self.bottom[i + 1];
                if diff > max_slope {
                    let m = (diff - max_slope) * rate;
                    self.bottom[i] -= m;
                    self.bottom[i + 1] += m;
                } else if -diff > max_slope {
                    let m = (-diff - max_slope) * rate;
                    self.bottom[i + 1] -= m;
                    self.bottom[i] += m;
                }
            }
        }
        for bh in &mut self.bottom {
            *bh = (*bh - *bh * 0.018 * dt).max(0.0).min(BOTTOM_CAP);
        }
    }

    /// Paint the far and mid flakes into the backdrop, behind the app's
    /// content. `dim` matches the backdrop's settled dimming.
    pub fn paint_backdrop(&self, painter: &egui::Painter, rect: Rect, dim: f32) {
        if !enabled() {
            return;
        }
        let active = ((self.flakes.len() as f32 * density()).ceil() as usize).min(self.flakes.len());
        let mut meshes: [Mesh; 4] = std::array::from_fn(|i| Mesh::with_texture(self.sprites[i].id()));
        for f in self.flakes.iter().take(active) {
            if f.depth < NEAR_DEPTH {
                self.push_flake(&mut meshes, rect, dim, f);
            }
        }
        for mesh in meshes {
            if !mesh.is_empty() {
                painter.add(Shape::mesh(mesh));
            }
        }
    }

    /// Paint settled snow and near flakes after the UI content, so snow rests
    /// on top of the numbers, buttons, hairlines and edges it collided with.
    pub fn paint_settled(&self, painter: &egui::Painter, rect: Rect, dim: f32) {
        if !enabled() {
            return;
        }
        // Boosted a little over the backdrop dim so accumulated snow stays
        // legible on the study screen without competing with the clock.
        let snow_dim = 0.50 + 0.50 * dim;
        for pile in self.piles.values() {
            if pile.present {
                self.paint_pile(painter, pile, snow_dim);
            }
        }
        self.paint_edges(painter, rect, snow_dim);

        let active = ((self.flakes.len() as f32 * density()).ceil() as usize).min(self.flakes.len());
        let mut meshes: [Mesh; 4] = std::array::from_fn(|i| Mesh::with_texture(self.sprites[i].id()));
        for f in self.flakes.iter().take(active) {
            if f.depth >= NEAR_DEPTH {
                self.push_flake(&mut meshes, rect, dim * 0.92, f);
            }
        }
        for mesh in meshes {
            if !mesh.is_empty() {
                painter.add(Shape::mesh(mesh));
            }
        }

        let (r, g, b) = FLAKE_COLOR;
        for c in &self.cascades {
            let a = (105.0 * snow_dim) as u8;
            painter.circle_filled(Pos2::new(c.x + rect.min.x, c.y + rect.min.y), 1.2, rgba(r, g, b, a));
        }
        for gr in &self.grains {
            painter.circle_filled(
                Pos2::new(gr.x + rect.min.x, gr.y + rect.min.y),
                gr.size,
                rgba(r, g, b, (gr.alpha * snow_dim) as u8),
            );
        }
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
        let alpha = (f.alpha * dim * (0.86 + 0.14 * flutter)).clamp(0.0, 255.0) as u8;
        if alpha == 0 {
            return;
        }
        let angle = f.phase + self.time * f.spin;
        push_quad(&mut meshes[f.sprite], pos, size * 0.5, angle, Color32::from_white_alpha(alpha));
    }

    /// A continuous, grain-textured bank of settled snow following the
    /// heightmap — overlapping columns give a smooth undulating snowline with
    /// a bright powdery crest and a feathered top, never bars or bubbles.
    fn paint_pile(&self, painter: &egui::Painter, pile: &Pile, dim: f32) {
        let max_h = pile.bins.iter().copied().fold(0.0f32, f32::max);
        if max_h < 0.25 {
            return;
        }
        let (r, g, b) = SNOW_COLOR;
        let (rr, rg, rb) = SNOW_RIDGE;
        let bw = pile.rect.width() / BINS as f32;
        let top = pile.rect.min.y;

        if pile.kind == Kind::Text {
            // Sparse, irregular soft specks on the top of digits so the glyphs
            // underneath stay crisp — never a regular row of dots.
            let smooth = smooth_bins(&pile.bins);
            let seed = (pile.rect.min.x * 13.0 + pile.rect.min.y * 7.0) as i64;
            for i in 0..BINS {
                let h = smooth[i];
                if h < 0.6 || ((i as i64 * 2654435761 + seed * 40503) % 100) > 32 {
                    continue;
                }
                let cx = pile.rect.min.x + (i as f32 + 0.5) * bw;
                painter.circle_filled(
                    Pos2::new(cx, top - h * 0.45),
                    (0.9 + h * 0.28).min(2.0),
                    rgba(r, g, b, (95.0 * dim) as u8),
                );
            }
            return;
        }

        let smooth = smooth_bins(&pile.bins);
        let mesh = bank_mesh(&self.grain, &smooth, pile.rect.min.x, pile.rect.width(), top, dim);
        painter.add(Shape::mesh(mesh));
        // Sparse bright crests on the tallest drifts.
        for i in (1..BINS - 1).step_by(3) {
            let h = smooth[i];
            if h < 1.4 || h < smooth[i - 1] || h < smooth[i + 1] {
                continue;
            }
            let cx = pile.rect.min.x + (i as f32 + 0.5) * bw;
            painter.circle_filled(
                Pos2::new(cx, top - h + 0.4),
                (0.9 + h * 0.18).min(2.0),
                rgba(rr, rg, rb, (150.0 * dim) as u8),
            );
        }
    }

    /// Soft bottom drift and gentle corner banks where it meets the side edges.
    fn paint_edges(&self, painter: &egui::Painter, rect: Rect, dim: f32) {
        let (r, g, b) = SNOW_COLOR;
        let mesh = bank_mesh(&self.grain, &self.bottom, rect.min.x, rect.width(), rect.max.y, dim);
        painter.add(Shape::mesh(mesh));
        // Soft mounds where the drift piles into the bottom corners.
        for (x, bh, side) in [
            (rect.min.x, self.bottom[0], 1.0),
            (rect.max.x, self.bottom[BINS - 1], -1.0),
        ] {
            if bh < 0.8 {
                continue;
            }
            let up = (bh * 1.5).min(18.0);
            for k in 0..3 {
                let t = k as f32 / 3.0;
                let rad = (1.0 - t) * (2.2 + bh * 0.24) + 1.1;
                painter.circle_filled(
                    Pos2::new(x + side * rad * 0.45, rect.max.y - up * t),
                    rad,
                    rgba(r, g, b, (120.0 * dim) as u8),
                );
            }
        }
    }
}

// ------------------------------------------------------------------ helpers

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn smooth_bins(bins: &[f32; BINS]) -> [f32; BINS] {
    let mut out = [0.0; BINS];
    for i in 0..BINS {
        let a = bins[i.saturating_sub(1)];
        let b = bins[i];
        let c = bins[(i + 1).min(BINS - 1)];
        out[i] = a * 0.25 + b * 0.5 + c * 0.25;
    }
    out
}

#[inline]
fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// Build one textured mesh for a whole snow bank: a solid, grain-tiled body
/// plus a thin feathered crest. UVs are anchored in world space so the grain
/// stays put as the drift deepens, and one mesh means one draw call per bank.
fn bank_mesh(
    grain: &TextureHandle,
    bins: &[f32; BINS],
    x0_origin: f32,
    width: f32,
    base_y: f32,
    dim: f32,
) -> Mesh {
    let mut mesh = Mesh::with_texture(grain.id());
    if bins.iter().copied().fold(0.0f32, f32::max) < 0.2 {
        return mesh;
    }
    let bw = width / BINS as f32;
    let body = Color32::from_white_alpha((215.0 * dim).clamp(0.0, 255.0) as u8);
    let feather = Color32::from_white_alpha((62.0 * dim).clamp(0.0, 255.0) as u8);
    let uv = |x: f32, y: f32| pos2(x / GRAIN_TILE, y / GRAIN_TILE);

    for i in 0..BINS {
        let h = bins[i];
        if h < 0.18 {
            continue;
        }
        let x0 = x0_origin + i as f32 * bw;
        let x1 = x0 + bw + 0.8; // slight overlap removes vertical seams
        let crest = base_y - h;
        let idx = mesh.vertices.len() as u32;
        // Solid granular body down to the ledge.
        mesh.vertices.extend_from_slice(&[
            egui::epaint::Vertex { pos: pos2(x0, crest), uv: uv(x0, crest), color: body },
            egui::epaint::Vertex { pos: pos2(x1, crest), uv: uv(x1, crest), color: body },
            egui::epaint::Vertex { pos: pos2(x0, base_y + 1.5), uv: uv(x0, base_y + 1.5), color: body },
            egui::epaint::Vertex { pos: pos2(x1, base_y + 1.5), uv: uv(x1, base_y + 1.5), color: body },
        ]);
        mesh.indices.extend_from_slice(&[idx, idx + 1, idx + 2, idx + 2, idx + 1, idx + 3]);
        // Thin feathered edge above the contour.
        let fy = crest - 1.4;
        let idx = mesh.vertices.len() as u32;
        mesh.vertices.extend_from_slice(&[
            egui::epaint::Vertex { pos: pos2(x0, fy), uv: uv(x0, fy), color: feather },
            egui::epaint::Vertex { pos: pos2(x1, fy), uv: uv(x1, fy), color: feather },
            egui::epaint::Vertex { pos: pos2(x0, crest), uv: uv(x0, crest), color: feather },
            egui::epaint::Vertex { pos: pos2(x1, crest), uv: uv(x1, crest), color: feather },
        ]);
        mesh.indices.extend_from_slice(&[idx, idx + 1, idx + 2, idx + 2, idx + 1, idx + 3]);
    }
    mesh
}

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
