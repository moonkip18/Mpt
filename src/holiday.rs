//! Christmas theme — deliberately isolated so it is trivial to remove.
//!
//! Everything holiday-related lives in this one module, gated by
//! `HOLIDAY_ENABLED`. To turn the theme off in the next update, set that flag
//! to `false` (no snow is allocated, no extra repaint is requested, no hats are
//! drawn, and `catch` becomes a no-op). To remove it completely, delete this
//! file, drop `mod holiday;` from `main.rs`, and remove the lines marked
//! `holiday::` in `background.rs`, `main.rs`, `ui/mod.rs` and `ui/study.rs`.
//!
//! The snow is part of the app's own world, not a screen overlay:
//!  - Far and mid flakes are painted in the backdrop (before the UI), sharing
//!    the drifting motes' coordinates, time step, dimming and vignette.
//!  - Near flakes are painted after the UI, so they visibly fall in front of
//!    the numbers and buttons and land on them.
//!  - Each section registers its snow-catching surfaces via `catch(...)` while
//!    it draws. Flakes collide with those surfaces, deposit snow into
//!    per-surface heightmaps, and the settled snow is painted resting on the
//!    exact geometry of the hairlines, numbers, buttons and edges — so snow
//!    gathers along the bottom lines and edges and settles on the numbers and
//!    study buttons with avalanching, sloughing and cascades.
//!
//! No external assets or dependencies are needed — flakes, drifts and hats are
//! drawn procedurally to match the app's aesthetic.

use std::cell::RefCell;
use std::collections::HashMap;

use eframe::egui::{self, Color32, Pos2, Rect, Stroke};

/// Single switch for the whole holiday theme. Flip to `false` to disable.
pub const HOLIDAY_ENABLED: bool = true;

/// Gentle ~30 fps repaint cadence while snow is falling. Slow enough to stay
/// quiet on the CPU, smooth enough that the drift reads as continuous.
pub const REPAINT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(33);

const FLAKE_COUNT: usize = 72;
/// Flakes closer than this are painted in front of the UI and can land on
/// numbers and buttons; farther flakes stay behind everything for depth.
const NEAR_DEPTH: f32 = 0.72;
const FLAKE_COLOR: (u8, u8, u8) = (0xE6, 0xED, 0xF5);
const SNOW_COLOR: (u8, u8, u8) = (0xEC, 0xF2, 0xF8);
const HAT_RED: Color32 = Color32::from_rgb(0xC8, 0x43, 0x3C);
const HAT_TRIM: Color32 = Color32::from_rgb(0xEE, 0xEF, 0xF2);

/// Resolution of each surface's accumulation heightmap.
const BINS: usize = 48;
const BOTTOM_CAP: f32 = 15.0;
const MAX_CASCADES: usize = 40;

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
    if !HOLIDAY_ENABLED || rect.width() < 4.0 || rect.height() < 1.0 {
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

/// Send a flake back to the top with a new horizontal position.
fn recycle(f: &mut Flake, rng: &mut u32) {
    f.y = -0.02 - next_rand(rng) * 0.06;
    f.x = next_rand(rng);
    f.cooldown = 0.12;
}

// ---------------------------------------------------------------- simulation

struct Flake {
    /// Base horizontal position, normalised 0..1 (sway is added at draw time).
    x: f32,
    /// Vertical position, normalised 0..1; 0 is the top of the window.
    y: f32,
    /// 0 = far away, 1 = close to the viewer. Drives size, speed and alpha.
    depth: f32,
    /// Fall speed in normalised screen-heights per second.
    fall: f32,
    /// Horizontal sway amplitude in normalised widths per second's sine wave.
    sway_amp: f32,
    /// Angular frequency of the sway, radians per second.
    sway_freq: f32,
    /// Per-flake phase offset so they do not move in lockstep.
    phase: f32,
    /// Base radius in points.
    size: f32,
    /// Base opacity before depth and backdrop dimming.
    alpha: f32,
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
            Kind::Line => 10.0,
            Kind::Shelf => 7.0,
            Kind::Text => 3.6,
        }
    }

    /// Continuous ambient snowfall: represents the many faint far flakes too
    /// small to track individually, so drifts visibly gather over ~30-60 s
    /// instead of waiting for a discrete near flake to hit every bin.
    fn ambient_flux(&mut self, dt: f32) {
        let cap = self.capacity();
        let flux: f32 = match self.kind {
            Kind::Line => 0.34,
            Kind::Shelf => 0.24,
            Kind::Text => 0.10,
        };
        for i in 0..BINS {
            let wobble = 0.72 + 0.28 * (i as f32 * 0.55 + self.phase).sin();
            self.bins[i] = (self.bins[i] + flux * wobble * dt).min(cap);
        }
    }

    fn deposit(&mut self, px: f32, amount: f32) {
        let cap = self.capacity();
        let u = ((px - self.rect.min.x) / self.rect.width().max(1.0)).clamp(0.0, 1.0);
        let center = (u * BINS as f32) as usize;
        // Soft kernel so drifts mound up instead of growing as spikes.
        for d in -2..=2 {
            let i = center as isize + d;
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
        // Slow, height-proportional settling so piles reach a cosy equilibrium
        // rather than pinning every bin against the capacity ceiling.
        for h in &mut self.bins {
            *h = (*h - *h * 0.035 * dt).max(0.0).min(cap);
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

/// A slow, layered field of snowflakes sharing the backdrop's coordinate space,
/// plus persistent accumulation heightmaps for every registered surface.
pub struct Snow {
    flakes: Vec<Flake>,
    piles: HashMap<u64, Pile>,
    /// Surfaces from the previous frame, used for collision this frame.
    active: Vec<Surface>,
    /// Full-width snow drift along the bottom edge.
    bottom: [f32; BINS],
    /// Snow puffs cascading off the ends of piles.
    cascades: Vec<Cascade>,
    time: f32,
    rng: u32,
}

impl Snow {
    pub fn new() -> Self {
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
                    0 => 0.12 + next() * 0.22, // far
                    1 => 0.42 + next() * 0.26, // mid
                    _ => 0.76 + next() * 0.24, // near
                };
                Flake {
                    x: next(),
                    y: next(),
                    depth,
                    fall: 0.010 + depth * 0.020 + next() * 0.004,
                    sway_amp: (0.004 + depth * 0.014) * (0.6 + next() * 0.8),
                    sway_freq: 0.45 + next() * 0.65,
                    phase: next() * std::f32::consts::TAU,
                    size: 0.9 + depth * 2.0 + next() * 0.6,
                    alpha: 32.0 + depth * 96.0,
                    cooldown: 0.0,
                }
            })
            .collect();

        Self {
            flakes,
            piles: HashMap::new(),
            active: Vec::new(),
            bottom: [0.0; BINS],
            cascades: Vec::new(),
            time: 0.0,
            rng,
        }
    }

    fn rand(&mut self) -> f32 {
        next_rand(&mut self.rng)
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
    pub fn advance(&mut self, dt: f32, rect: Rect) {
        let dt = dt.clamp(0.0, 0.1);
        self.time += dt;
        let time = self.time;
        let breeze = (time * 0.17).sin() * 0.006;
        let w = rect.width().max(1.0);
        let h = rect.height().max(1.0);

        // Split the borrows so flakes can be recycled while depositing into
        // piles / the bottom drift without fighting the mutable flake loop.
        let Snow {
            flakes,
            piles,
            active,
            bottom,
            rng,
            ..
        } = self;
        for f in flakes.iter_mut() {
            let prev_y = f.y;
            f.y += f.fall * dt;
            f.x += breeze * (0.4 + f.depth) * dt;
            f.cooldown = (f.cooldown - dt).max(0.0);

            // Near and mid flakes interact with surfaces; the farthest band
            // drifts behind everything for depth.
            if f.cooldown <= 0.0 && f.depth >= 0.40 {
                let sway = f.sway_amp * (f.phase + time * f.sway_freq).sin();
                let px = rect.min.x + (f.x + sway) * w;
                let py = rect.min.y + f.y * h;
                let prev_py = rect.min.y + prev_y * h;

                // Highest (smallest top) surface crossed by this step wins.
                let mut hit: Option<(u64, Kind)> = None;
                let mut hit_top = f32::INFINITY;
                for s in active.iter() {
                    let top = s.rect.min.y;
                    if prev_py <= top
                        && py >= top
                        && px >= s.rect.min.x - 2.0
                        && px <= s.rect.max.x + 2.0
                        && top < hit_top
                    {
                        hit_top = top;
                        hit = Some((s.id, s.kind));
                    }
                }
                if let Some((sid, kind)) = hit {
                    let amount = (0.26 + f.depth * 0.50)
                        * match kind {
                            Kind::Line => 1.0,
                            Kind::Shelf => 0.85,
                            Kind::Text => 0.55,
                        };
                    if let Some(pile) = piles.get_mut(&sid) {
                        pile.deposit(px, amount);
                    }
                    recycle(f, rng);
                    continue;
                }
                // Reached the bottom edge without hitting a ledge.
                if py >= rect.max.y - 2.0 {
                    let u = ((px - rect.min.x) / w).clamp(0.0, 1.0);
                    let idx = (u * BINS as f32) as usize;
                    bottom[idx] = (bottom[idx] + 0.40 + f.depth * 0.35).min(BOTTOM_CAP);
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
        // `present` reflects the previous frame's `ingest`; clear it here so
        // `ingest` can mark the surfaces still on screen this frame.
        let mut spills = Vec::new();
        for pile in self.piles.values_mut() {
            if pile.present {
                pile.ambient_flux(dt);
            } else {
                // Surface is gone: let its snow slough away quickly.
                for bh in &mut pile.bins {
                    *bh = (*bh - dt * 10.0).max(0.0);
                }
            }
            spills.extend(pile.settle(dt));
            pile.present = false;
        }
        self.flux_bottom(dt);
        self.settle_bottom(dt);

        // Cascade puffs fall until they land on a lower surface or the bottom.
        let mut alive = Vec::new();
        for c in &mut self.cascades {
            let prev = c.y;
            c.vy += 260.0 * dt;
            c.y += c.vy * dt;
            let mut landed = false;
            for s in &self.active {
                let top = s.rect.min.y;
                if prev <= top
                    && c.y >= top
                    && c.x >= s.rect.min.x
                    && c.x <= s.rect.max.x
                {
                    if let Some(pile) = self.piles.get_mut(&s.id) {
                        pile.deposit(c.x, c.amount);
                    }
                    landed = true;
                    break;
                }
            }
            if !landed && c.y >= rect.max.y - 2.0 {
                let u = ((c.x - rect.min.x) / w).clamp(0.0, 1.0);
                let idx = (u * BINS as f32) as usize;
                self.bottom[idx] = (self.bottom[idx] + c.amount).min(BOTTOM_CAP);
                landed = true;
            }
            if !landed && c.y < rect.max.y + 8.0 {
                alive.push(*c);
            }
        }
        self.cascades = alive;
        for (x, y, amount) in spills {
            if self.cascades.len() < MAX_CASCADES && amount > 0.02 {
                self.cascades.push(Cascade {
                    x,
                    y: y + 1.0,
                    vy: 12.0,
                    amount: amount.min(1.5),
                });
            }
        }
    }

    /// The bottom edge gathers the most snow: a steady ambient flux plus
    /// everything that slides off the ledges above it.
    fn flux_bottom(&mut self, dt: f32) {
        for i in 0..BINS {
            let wobble = 0.7 + 0.3 * (i as f32 * 0.42 + 1.3).sin();
            self.bottom[i] = (self.bottom[i] + 0.50 * wobble * dt).min(BOTTOM_CAP);
        }
    }

    fn settle_bottom(&mut self, dt: f32) {
        let max_slope = 3.0;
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
            *bh = (*bh - *bh * 0.03 * dt).max(0.0).min(BOTTOM_CAP);
        }
    }

    /// Paint the far and mid flakes into the backdrop, behind the app's
    /// content. `dim` matches the backdrop's settled dimming.
    pub fn paint_backdrop(&self, painter: &egui::Painter, rect: Rect, dim: f32) {
        for f in &self.flakes {
            if f.depth < NEAR_DEPTH {
                self.paint_flake(painter, rect, dim, f);
            }
        }
    }

    /// Paint settled snow and near flakes after the UI content, so snow rests
    /// on top of the numbers, buttons, hairlines and edges it collided with.
    pub fn paint_settled(&self, painter: &egui::Painter, rect: Rect, dim: f32) {
        // Boosted a little over the backdrop dim so accumulated snow stays
        // legible on the study screen without competing with the clock.
        let snow_dim = 0.55 + 0.45 * dim;
        for pile in self.piles.values() {
            if pile.present {
                self.paint_pile(painter, pile, snow_dim);
            }
        }
        self.paint_edges(painter, rect, snow_dim);
        for f in &self.flakes {
            if f.depth >= NEAR_DEPTH {
                self.paint_flake(painter, rect, dim * 0.92, f);
            }
        }
        let (r, g, b) = SNOW_COLOR;
        for c in &self.cascades {
            let a = (150.0 * snow_dim) as u8;
            painter.circle_filled(
                Pos2::new(c.x, c.y),
                1.4,
                Color32::from_rgba_unmultiplied(r, g, b, a),
            );
        }
    }

    fn paint_flake(&self, painter: &egui::Painter, rect: Rect, dim: f32, f: &Flake) {
        let (r, g, b) = FLAKE_COLOR;
        let sway = f.sway_amp * (f.phase + self.time * f.sway_freq).sin();
        let pos = Pos2::new(
            rect.min.x + (f.x + sway) * rect.width(),
            rect.min.y + f.y * rect.height(),
        );
        // Subtle flutter: a flake gently breathes in size and brightness as it
        // tumbles, rather than falling like a rigid dot.
        let flutter = (f.phase * 2.0 + self.time * (f.sway_freq * 1.7)).sin();
        let radius = f.size * (0.9 + 0.12 * flutter);
        let alpha = (f.alpha * dim * (0.85 + 0.15 * flutter)).clamp(0.0, 255.0) as u8;
        if alpha == 0 {
            return;
        }
        // Near flakes get a soft out-of-focus halo for depth; far flakes
        // are just a faint pinpoint.
        if f.depth > 0.72 {
            let halo = (alpha as f32 * 0.22) as u8;
            painter.circle_filled(
                pos,
                radius * 2.4,
                Color32::from_rgba_unmultiplied(r, g, b, halo),
            );
        }
        painter.circle_filled(pos, radius, Color32::from_rgba_unmultiplied(r, g, b, alpha));
    }

    fn paint_pile(&self, painter: &egui::Painter, pile: &Pile, dim: f32) {
        let max_h = pile.bins.iter().copied().fold(0.0f32, f32::max);
        if max_h < 0.35 {
            return;
        }
        let (r, g, b) = SNOW_COLOR;
        let alpha = (195.0 * dim).clamp(0.0, 255.0) as u8;
        let col = Color32::from_rgba_unmultiplied(r, g, b, alpha);
        let bw = pile.rect.width() / BINS as f32;
        let top = pile.rect.min.y;
        let crown = (bw * 0.45).min(4.0);

        for i in 0..BINS {
            let h = pile.bins[i];
            if h < 0.35 {
                continue;
            }
            let cx = pile.rect.min.x + (i as f32 + 0.5) * bw;
            if pile.kind == Kind::Text {
                // Discrete flakes dusting the top of a number or label so the
                // glyphs underneath remain crisp.
                let rad = (1.0 + h * 0.45).min(2.8);
                painter.circle_filled(Pos2::new(cx, top - h * 0.45), rad, col);
            } else {
                painter.rect_filled(
                    Rect::from_min_max(
                        Pos2::new(cx - bw * 0.52, top - h),
                        Pos2::new(cx + bw * 0.52, top + 0.5),
                    ),
                    0.0,
                    col,
                );
                painter.circle_filled(
                    Pos2::new(cx, top - h),
                    crown.min(h * 0.6 + 1.0).max(0.9),
                    col,
                );
            }
        }
    }

    fn paint_edges(&self, painter: &egui::Painter, rect: Rect, dim: f32) {
        let (r, g, b) = SNOW_COLOR;
        let alpha = (205.0 * dim).clamp(0.0, 255.0) as u8;
        let col = Color32::from_rgba_unmultiplied(r, g, b, alpha);
        let bw = rect.width() / BINS as f32;
        let bottom_y = rect.max.y;
        let crown = (bw * 0.45).min(4.5);

        // Continuous, softly undulating drift along the bottom edge.
        for i in 0..BINS {
            let h = self.bottom[i];
            if h < 0.3 {
                continue;
            }
            let cx = rect.min.x + (i as f32 + 0.5) * bw;
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(cx - bw * 0.52, bottom_y - h),
                    Pos2::new(cx + bw * 0.52, bottom_y + 1.0),
                ),
                0.0,
                col,
            );
            painter.circle_filled(
                Pos2::new(cx, bottom_y - h),
                crown.min(h * 0.6 + 1.0).max(0.9),
                col,
            );
        }

        // Snow banks where the bottom drift meets the left and right edges.
        for (x, bh, side) in [
            (rect.min.x, self.bottom[0], 1.0),
            (rect.max.x, self.bottom[BINS - 1], -1.0),
        ] {
            if bh < 0.5 {
                continue;
            }
            let up = (bh * 2.0).min(26.0);
            let steps = 6;
            for k in 0..steps {
                let t = k as f32 / steps as f32;
                let cy = bottom_y - up * t;
                let rad = (1.0 - t) * (2.0 + bh * 0.35) + 0.8;
                let a = (alpha as f32 * (1.0 - t * 0.75)) as u8;
                painter.circle_filled(
                    Pos2::new(x + side * rad * 0.35, cy),
                    rad,
                    Color32::from_rgba_unmultiplied(r, g, b, a),
                );
            }
        }
    }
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
    painter.add(egui::Shape::convex_polygon(vec![left, right, apex], HAT_RED, Stroke::NONE));
    painter.add(egui::Shape::convex_polygon(vec![right, apex, tip], HAT_RED, Stroke::NONE));

    // White fur brim: a thick band with rounded caps, over the base of the cone.
    let brim_w_stroke = (r * 0.22).max(2.0);
    painter.line_segment([left, right], Stroke::new(brim_w_stroke, HAT_TRIM));
    painter.circle_filled(left, brim_w_stroke * 0.5, HAT_TRIM);
    painter.circle_filled(right, brim_w_stroke * 0.5, HAT_TRIM);

    // Pom-pom at the drooping tip.
    painter.circle_filled(tip, (r * 0.13).max(1.5), HAT_TRIM);
}
