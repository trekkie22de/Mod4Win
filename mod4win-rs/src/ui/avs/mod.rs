//! Built-in Open-Source Winamp AVS (`vis_avs`) / Ryan Geiss Visualization Engine (`AvsEngine`).
//!
//! Used automatically whenever no external Atari Jaguar CD BIOS (`jagcd.rom` / `cdbios.bin`)
//! is present on disk, providing 90 (`Banks A–J × 1–9`) responsive software-rendered presets
//! in 100% safe Rust with zero external dependencies.

pub mod audio;
pub mod warp;

use std::f32::consts::{PI, TAU};

use self::audio::{AVS_POINTS, AvsAudioAnalyzer};
use self::warp::{
    AVS_H, AVS_W, GRID_VERTS, SymmetryMode, WarpMode, apply_bump_lighting, apply_symmetry,
    blur_5tap_in_place, palette_color, step_water_refraction, warp_feedback_grid,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeKind {
    DualOscilloscope,
    PolarRoseScope,
    LissajousKnot,
    SpectrumHorizon,
    BassSpinBlades,
    DotFountain3D,
    StarfieldBurst,
    HarmonicRings,
    HelixRibbon,
    LaserPolygonWeb,
}

#[derive(Clone, Copy, Debug)]
struct AvsPresetSpec {
    warp: WarpMode,
    scope: ScopeKind,
    symmetry: SymmetryMode,
    palette: usize,
    decay_rgb: [u16; 3],
    blur: bool,
    water: bool,
    bump: bool,
    wrap_edges: bool,
}

const BANK_TITLES: [&str; 10] = [
    "Geiss Plasma",
    "SuperScope",
    "HyperTunnel",
    "Liquid Water",
    "Kaleida",
    "Star & Fountain",
    "Cyber Scope",
    "Bump Emboss",
    "RotoBlitter",
    "Overdrive",
];

#[derive(Clone, Copy)]
struct Star3D {
    x: f32,
    y: f32,
    z: f32,
    hue: f32,
}

#[derive(Clone, Copy)]
struct FountainDot {
    angle: f32,
    radius: f32,
    y: f32,
    vy: f32,
    vr: f32,
    col: [u8; 3],
}

pub struct AvsEngine {
    pub audio: AvsAudioAnalyzer,
    fb_cur: Box<[u8]>,
    fb_prev: Box<[u8]>,
    fb_scratch: Box<[u8]>,
    grid_u: Box<[i32]>,
    grid_v: Box<[i32]>,
    water_a: Box<[i16]>,
    water_b: Box<[i16]>,
    stars: Vec<Star3D>,
    fountain: Vec<FountainDot>,
    rng_state: u32,
    roto_dir: f32,
    hue_offset: f32,
    spin_angle: f32,
    strobe_flash: f32,
    pub bank: usize,
    pub sub: usize,
    pub frame_count: u64,
}

impl Default for AvsEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AvsEngine {
    pub fn new() -> Self {
        let mut fb_cur = vec![0u8; AVS_W * AVS_H * 4].into_boxed_slice();
        let mut fb_prev = vec![0u8; AVS_W * AVS_H * 4].into_boxed_slice();
        for px in fb_cur.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        for px in fb_prev.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let mut eng = Self {
            audio: AvsAudioAnalyzer::new(),
            fb_cur,
            fb_prev,
            fb_scratch: vec![0u8; AVS_W * AVS_H * 4].into_boxed_slice(),
            grid_u: vec![0i32; GRID_VERTS].into_boxed_slice(),
            grid_v: vec![0i32; GRID_VERTS].into_boxed_slice(),
            water_a: vec![0i16; AVS_W * AVS_H].into_boxed_slice(),
            water_b: vec![0i16; AVS_W * AVS_H].into_boxed_slice(),
            stars: Vec::with_capacity(180),
            fountain: Vec::with_capacity(320),
            rng_state: 0x1995_0420,
            roto_dir: 1.0,
            hue_offset: 0.0,
            spin_angle: 0.0,
            strobe_flash: 0.0,
            bank: 0,
            sub: 0,
            frame_count: 0,
        };
        for _ in 0..180 {
            let x = eng.rand_signed() * 1.4;
            let y = eng.rand_signed() * 1.0;
            let z = 0.1 + eng.rand_unit() * 1.9;
            let hue = eng.rand_unit();
            eng.stars.push(Star3D { x, y, z, hue });
        }
        eng
    }

    #[inline]
    fn rand_u32(&mut self) -> u32 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng_state = x;
        x
    }

    #[inline]
    fn rand_unit(&mut self) -> f32 {
        ((self.rand_u32() & 0x00FF_FFFF) as f32) * (1.0 / 16_777_216.0)
    }

    #[inline]
    fn rand_signed(&mut self) -> f32 {
        self.rand_unit() * 2.0 - 1.0
    }

    pub fn select_preset(&mut self, bank: usize, sub_0_to_8: usize) {
        self.bank = bank.min(9);
        self.sub = sub_0_to_8.min(8);
    }

    pub fn trigger_strobe(&mut self) {
        self.strobe_flash = 1.0;
        self.roto_dir = -self.roto_dir;
        self.hue_offset = (self.hue_offset + 0.27).rem_euclid(1.0);
    }

    pub fn preset_title(&self) -> &'static str {
        Self::preset_title_for(self.bank)
    }

    #[inline]
    pub fn preset_title_for(bank: usize) -> &'static str {
        BANK_TITLES[bank.min(9)]
    }

    fn spec_for(bank: usize, sub: usize) -> AvsPresetSpec {
        let b = bank.min(9);
        let s = sub.min(8);
        let idx = b * 9 + s;

        const WARPS: [WarpMode; 15] = [
            WarpMode::RadialZoomSwirl,
            WarpMode::HyperTunnel,
            WarpMode::PsychoticSpiral,
            WarpMode::SinusPlasmaMelt,
            WarpMode::GravityWells,
            WarpMode::Sunburster,
            WarpMode::BubblingOutward,
            WarpMode::SpinnyTube,
            WarpMode::Grapevine,
            WarpMode::FisheyePulse,
            WarpMode::ShearWave,
            WarpMode::VortexImplode,
            WarpMode::RotoBlitter,
            WarpMode::LiquidWater,
            WarpMode::SolarWind,
        ];
        const SCOPES: [ScopeKind; 10] = [
            ScopeKind::DualOscilloscope,
            ScopeKind::PolarRoseScope,
            ScopeKind::LissajousKnot,
            ScopeKind::SpectrumHorizon,
            ScopeKind::BassSpinBlades,
            ScopeKind::DotFountain3D,
            ScopeKind::StarfieldBurst,
            ScopeKind::HarmonicRings,
            ScopeKind::HelixRibbon,
            ScopeKind::LaserPolygonWeb,
        ];

        // Bank-curated archetype + sub-preset variation so all 90 presets have distinct character
        let warp = match b {
            0 => WARPS[(s * 3) % 7],                      // Geiss Plasma & Swirls
            1 => WARPS[(s + 2) % 15],                     // SuperScope Lasers
            2 => [WarpMode::HyperTunnel, WarpMode::SpinnyTube, WarpMode::VortexImplode][s % 3],
            3 => WarpMode::LiquidWater,                   // Liquid Water
            4 => WARPS[(s * 2 + 1) % 12],                 // Kaleidoscope Mandalas
            5 => WARPS[(s + 5) % 15],                     // Starfields & Fountains
            6 => WARPS[(s * 4 + 3) % 15],                 // Cyber Scopes
            7 => WARPS[(s * 2) % 14],                     // Bump Emboss Shaders
            8 => WarpMode::RotoBlitter,                   // Nullsoft RotoBlitter
            _ => WARPS[(s * 5 + 1) % 15],                 // Overdrive
        };

        let scope = match b {
            0 => [ScopeKind::PolarRoseScope, ScopeKind::DualOscilloscope, ScopeKind::HarmonicRings][s % 3],
            1 => [ScopeKind::PolarRoseScope, ScopeKind::LissajousKnot, ScopeKind::HelixRibbon, ScopeKind::LaserPolygonWeb][s % 4],
            2 => [ScopeKind::HarmonicRings, ScopeKind::StarfieldBurst, ScopeKind::PolarRoseScope][s % 3],
            3 => [ScopeKind::SpectrumHorizon, ScopeKind::HarmonicRings, ScopeKind::DualOscilloscope][s % 3],
            4 => SCOPES[(s + 1) % 10],
            5 => if s.is_multiple_of(2) { ScopeKind::DotFountain3D } else { ScopeKind::StarfieldBurst },
            6 => [ScopeKind::DualOscilloscope, ScopeKind::HelixRibbon, ScopeKind::LissajousKnot][s % 3],
            7 => SCOPES[(s * 3) % 10],
            8 => [ScopeKind::BassSpinBlades, ScopeKind::SpectrumHorizon, ScopeKind::LaserPolygonWeb][s % 3],
            _ => SCOPES[(idx * 3 + 4) % 10],
        };

        let symmetry = match b {
            4 => match s % 4 {
                0 => SymmetryMode::Quad4Way,
                1 => SymmetryMode::Kaleido6Way,
                2 => SymmetryMode::Kaleido8Way,
                _ => SymmetryMode::MirrorHorizontal,
            },
            9 if s >= 5 => SymmetryMode::Kaleido6Way,
            _ => match idx % 9 {
                3 => SymmetryMode::MirrorHorizontal,
                6 => SymmetryMode::Quad4Way,
                8 if b % 2 == 1 => SymmetryMode::MirrorVertical,
                _ => SymmetryMode::None,
            },
        };

        let palette = (b + s * 3) % 10;
        let decay_rgb = match palette % 5 {
            0 => [246, 234, 218], // warm Geiss fire trail
            1 => [222, 245, 232], // emerald trail
            2 => [242, 224, 246], // neon magenta/violet trail
            3 => [218, 236, 247], // deep cyan ocean trail
            _ => [240, 240, 242], // balanced prism trail
        };

        AvsPresetSpec {
            warp,
            scope,
            symmetry,
            palette,
            decay_rgb,
            blur: (s % 3) != 2,
            water: b == 3 || (b == 9 && s == 3),
            bump: b == 7 || (b == 9 && s == 7),
            wrap_edges: b == 8 || (idx % 5 == 4),
        }
    }

    pub fn push_live_pcm(&mut self, samples: &[(i16, i16)]) {
        self.audio.push_pcm(samples);
    }

    pub fn clear_live_pcm(&mut self) {
        self.audio.clear();
    }

    #[inline]
    pub fn frame_rgba(&self) -> (&[u8], usize, usize, usize) {
        (&self.fb_cur[..], AVS_W, AVS_W, AVS_H)
    }

    /// Render one `60 Hz` Winamp AVS / Geiss frame into `fb_cur` (`352×240` RGBA8888).
    pub fn step_frame(&mut self, mod_playing: bool) {
        self.audio.step_frame(1.0 / 60.0, mod_playing);
        let spec = Self::spec_for(self.bank, self.sub);

        if self.audio.is_beat {
            if self.audio.beat_count.is_multiple_of(4) {
                self.roto_dir = -self.roto_dir;
            }
            self.hue_offset = (self.hue_offset + 0.085).rem_euclid(1.0);
            if spec.water {
                // Drop a bass ripple into the 2D water heightfield on beat!
                let rx = 36 + ((self.rand_u32() as usize) % (AVS_W - 72));
                let ry = 28 + ((self.rand_u32() as usize) % (AVS_H - 56));
                self.splash_water(rx as i32, ry as i32, 7, (1800.0 + 2400.0 * self.audio.bass) as i16);
            }
        }
        self.hue_offset = (self.hue_offset + 0.0022).rem_euclid(1.0);
        self.spin_angle = (self.spin_angle + (0.025 + 0.065 * self.audio.bass) * self.roto_dir).rem_euclid(TAU);

        // Swap current -> previous feedback buffer
        std::mem::swap(&mut self.fb_cur, &mut self.fb_prev);

        // 1. Feedback Warp (`Dynamic Movement` / `RotoBlitter` / `Water`)
        warp_feedback_grid(
            &self.fb_prev[..],
            &mut self.fb_cur[..],
            &mut self.grid_u,
            &mut self.grid_v,
            spec.warp,
            spec.wrap_edges,
            spec.decay_rgb,
            self.audio.time_sec,
            self.audio.bass,
            self.audio.mid,
            self.audio.treb,
            self.audio.beat_pulse,
            self.roto_dir,
        );

        if spec.water {
            // Inject continuous subtle spectrum droplets along horizon
            if (self.frame_count & 1) == 0 {
                let wx = 24 + ((self.rand_u32() as usize) % (AVS_W - 48));
                let wy = 24 + ((self.rand_u32() as usize) % (AVS_H - 48));
                let amp = (550.0 + 1400.0 * (self.audio.mid + self.audio.treb)) as i16;
                self.splash_water(wx as i32, wy as i32, 4, amp);
            }
            self.fb_scratch.copy_from_slice(&self.fb_cur[..]);
            step_water_refraction(
                &mut self.water_a,
                &mut self.water_b,
                &self.fb_scratch[..],
                &mut self.fb_cur[..],
            );
        }

        if spec.blur {
            blur_5tap_in_place(&mut self.fb_cur[..], &mut self.fb_scratch[..]);
        }

        // 2. Foreground `SuperScope` / Particle / Spectrum Renderer (additive energy injection!)
        self.render_foreground_scope(spec);

        // 3. Optional `Trans / Bump` 2D heightmap emboss lighting
        if spec.bump {
            let lx = ((AVS_W as f32) * (0.5 + 0.36 * (self.audio.time_sec * 1.9).cos())) as i32;
            let ly = ((AVS_H as f32) * (0.5 + 0.36 * (self.audio.time_sec * 2.4).sin())) as i32;
            apply_bump_lighting(&mut self.fb_cur[..], &mut self.fb_scratch[..], lx, ly);
        }

        // 4. Optional `Trans / Mirror` & `Kaleidoscope`
        if spec.symmetry != SymmetryMode::None {
            apply_symmetry(&mut self.fb_cur[..], &mut self.fb_scratch[..], spec.symmetry);
        }

        // 5. User Strobe Flash (`Space` / `X` / `STRB` button)
        if self.strobe_flash > 0.02 {
            let boost = (self.strobe_flash * 170.0) as u16;
            for px in self.fb_cur.as_chunks_mut::<4>().0 {
                px[0] = ((px[0] as u16) + boost).min(255) as u8;
                px[1] = ((px[1] as u16) + boost).min(255) as u8;
                px[2] = ((px[2] as u16) + boost).min(255) as u8;
            }
            self.strobe_flash *= 0.76;
        }

        self.frame_count = self.frame_count.wrapping_add(1);
    }

    fn splash_water(&mut self, cx: i32, cy: i32, radius: i32, strength: i16) {
        let r2 = radius * radius;
        for dy in -radius..=radius {
            let y = cy + dy;
            if !(1..(AVS_H as i32 - 1)).contains(&y) {
                continue;
            }
            for dx in -radius..=radius {
                if dx * dx + dy * dy > r2 {
                    continue;
                }
                let x = cx + dx;
                if !(1..(AVS_W as i32 - 1)).contains(&x) {
                    continue;
                }
                let idx = (y as usize) * AVS_W + (x as usize);
                self.water_a[idx] = self.water_a[idx].saturating_add(strength);
            }
        }
    }

    fn render_foreground_scope(&mut self, spec: AvsPresetSpec) {
        let hw = (AVS_W as f32) * 0.5;
        let hh = (AVS_H as f32) * 0.5;
        let t = self.audio.time_sec;
        let bass = self.audio.bass;
        let mid = self.audio.mid;
        let treb = self.audio.treb;
        let beat = self.audio.beat_pulse;
        let boost = 0.85 + 0.55 * (bass * 0.5 + beat * 0.5);

        match spec.scope {
            ScopeKind::DualOscilloscope => {
                let mut prev_l = None;
                let mut prev_r = None;
                for i in 0..AVS_POINTS {
                    let u = (i as f32) / ((AVS_POINTS - 1) as f32);
                    let x = (u * ((AVS_W - 8) as f32) + 4.0) as i32;
                    let yl = (hh - 26.0 + self.audio.wave_l[i] * 68.0) as i32;
                    let yr = (hh + 26.0 + self.audio.wave_r[i] * 68.0) as i32;
                    let c1 = palette_color(spec.palette, self.hue_offset + u * 0.65, boost);
                    let c2 = palette_color(spec.palette, self.hue_offset + 0.45 + u * 0.65, boost);
                    if let Some((px, py)) = prev_l {
                        draw_glow_line(&mut self.fb_cur[..], px, py, x, yl, c1);
                    }
                    if let Some((px, py)) = prev_r {
                        draw_glow_line(&mut self.fb_cur[..], px, py, x, yr, c2);
                    }
                    prev_l = Some((x, yl));
                    prev_r = Some((x, yr));
                }
            }
            ScopeKind::PolarRoseScope => {
                let petals = (2 + (self.sub % 6)) as f32;
                let base_r = 46.0 + 24.0 * bass + 14.0 * beat;
                let mut prev = None;
                let mut first = None;
                for i in 0..AVS_POINTS {
                    let u = (i as f32) / (AVS_POINTS as f32);
                    let ang = u * TAU + self.spin_angle;
                    let w = 0.5 * (self.audio.wave_l[i] + self.audio.wave_r[i]);
                    let rose = (ang * petals + t * 1.6).cos() * (18.0 + 26.0 * mid);
                    let r = (base_r + rose + w * 42.0).max(6.0);
                    let x = (hw + r * ang.cos()) as i32;
                    let y = (hh + r * ang.sin()) as i32;
                    let col = palette_color(spec.palette, self.hue_offset + u, boost);
                    if let Some((px, py)) = prev {
                        draw_glow_line(&mut self.fb_cur[..], px, py, x, y, col);
                    } else {
                        first = Some((x, y, col));
                    }
                    prev = Some((x, y));
                }
                if let (Some((lx, ly)), Some((fx, fy, fc))) = (prev, first) {
                    draw_glow_line(&mut self.fb_cur[..], lx, ly, fx, fy, fc);
                }
            }
            ScopeKind::LissajousKnot => {
                let ca = (t * 0.9).cos();
                let sa = (t * 0.9).sin();
                let scale = 88.0 + 28.0 * bass;
                let mut prev = None;
                for i in 0..AVS_POINTS {
                    let u = (i as f32) / (AVS_POINTS as f32);
                    let wl = self.audio.wave_l[i] + 0.35 * (u * TAU * 3.0 + t * 2.1).sin();
                    let wr = self.audio.wave_r[i] + 0.35 * (u * TAU * 2.0 - t * 1.7).cos();
                    let rx = wl * ca - wr * sa;
                    let ry = wl * sa + wr * ca;
                    let x = (hw + rx * scale) as i32;
                    let y = (hh + ry * scale * 0.78) as i32;
                    let col = palette_color(spec.palette, self.hue_offset + u * 0.9, boost);
                    if let Some((px, py)) = prev {
                        draw_glow_line(&mut self.fb_cur[..], px, py, x, y, col);
                    }
                    prev = Some((x, y));
                }
            }
            ScopeKind::SpectrumHorizon => {
                let bars = 64usize;
                let bar_step = (AVS_W - 24) as f32 / (bars as f32);
                for b in 0..bars {
                    let si = (b * (AVS_POINTS / 2)) / bars;
                    let mag = 0.5 * (self.audio.spec_l[si] + self.audio.spec_r[si]);
                    let bh = (mag * 88.0 + 3.0).min(108.0) as i32;
                    let x = (12.0 + (b as f32) * bar_step) as i32;
                    let u = (b as f32) / (bars as f32);
                    let col = palette_color(spec.palette, self.hue_offset + u * 0.85, boost + mag * 0.4);
                    draw_glow_line(&mut self.fb_cur[..], x, (hh as i32) - bh, x, (hh as i32) + bh, col);
                }
            }
            ScopeKind::BassSpinBlades => {
                // Authentic Nullsoft `Render / Bass Spin` dual counter-rotating triangles!
                for side in 0..2 {
                    let sign = if side == 0 { -1.0f32 } else { 1.0f32 };
                    let cx = hw + sign * (58.0 + 18.0 * mid);
                    let cy = hh + (t * 1.8 + (side as f32) * PI).sin() * 22.0;
                    let rad = 28.0 + 62.0 * bass + 20.0 * beat;
                    let base_a = self.spin_angle * sign * 2.2 + (side as f32) * 1.05;
                    let col = palette_color(
                        spec.palette,
                        self.hue_offset + (side as f32) * 0.42,
                        boost + 0.25,
                    );
                    let mut pts = [(0i32, 0i32); 3];
                    for (k, pt) in pts.iter_mut().enumerate() {
                        let a = base_a + (k as f32) * (TAU / 3.0);
                        let wobble = if side == 0 {
                            self.audio.wave_l[k * 64] * 18.0
                        } else {
                            self.audio.wave_r[k * 64] * 18.0
                        };
                        *pt = (
                            (cx + (rad + wobble) * a.cos()) as i32,
                            (cy + (rad + wobble) * a.sin()) as i32,
                        );
                    }
                    draw_glow_line(&mut self.fb_cur[..], pts[0].0, pts[0].1, pts[1].0, pts[1].1, col);
                    draw_glow_line(&mut self.fb_cur[..], pts[1].0, pts[1].1, pts[2].0, pts[2].1, col);
                    draw_glow_line(&mut self.fb_cur[..], pts[2].0, pts[2].1, pts[0].0, pts[0].1, col);
                }
            }
            ScopeKind::DotFountain3D => {
                // Authentic Nullsoft `Render / Dot Fountain` 3D spectrum fountain!
                let spawn_n = 18usize;
                for i in 0..spawn_n {
                    if self.fountain.len() >= 320 {
                        self.fountain.swap_remove(0);
                    }
                    let u = (i as f32) / (spawn_n as f32);
                    let sidx = (i * 8).min(AVS_POINTS - 1);
                    let mag = 0.5 * (self.audio.spec_l[sidx] + self.audio.spec_r[sidx]);
                    let angle = u * TAU + self.spin_angle * 1.4;
                    let col = palette_color(spec.palette, self.hue_offset + u, boost + mag * 0.4);
                    self.fountain.push(FountainDot {
                        angle,
                        radius: 6.0,
                        y: 42.0,
                        vy: -(2.6 + mag * 4.4 + beat * 1.6),
                        vr: 1.1 + mag * 1.9,
                        col,
                    });
                }
                let tilt = 0.42f32;
                let mut idx = 0;
                while idx < self.fountain.len() {
                    let mut d = self.fountain[idx];
                    d.angle += 0.025 * self.roto_dir;
                    d.radius += d.vr;
                    d.y += d.vy;
                    d.vy += 0.13; // gravity
                    if d.y > 95.0 || d.radius > 210.0 {
                        self.fountain.swap_remove(idx);
                        continue;
                    }
                    self.fountain[idx] = d;
                    let x3 = d.radius * d.angle.cos();
                    let z3 = d.radius * d.angle.sin() + 190.0;
                    let y3 = d.y + d.radius * d.angle.sin() * tilt;
                    if z3 > 25.0 {
                        let proj = 175.0 / z3;
                        let sx = (hw + x3 * proj) as i32;
                        let sy = (hh + 22.0 + y3 * proj) as i32;
                        draw_glow_dot(&mut self.fb_cur[..], sx, sy, d.col);
                    }
                    idx += 1;
                }
            }
            ScopeKind::StarfieldBurst => {
                let speed = 0.018 + 0.055 * bass + 0.045 * beat;
                let pal = spec.palette;
                let hue_base = self.hue_offset;
                for i in 0..self.stars.len() {
                    let mut st = self.stars[i];
                    let prev_z = st.z;
                    st.z -= speed;
                    if st.z <= 0.06 {
                        st.x = self.rand_signed() * 1.45;
                        st.y = self.rand_signed() * 1.05;
                        st.z = 1.85 + self.rand_unit() * 0.25;
                        st.hue = self.rand_unit();
                        self.stars[i] = st;
                        continue;
                    }
                    self.stars[i] = st;
                    let x0 = (hw + (st.x / prev_z) * hw * 0.75) as i32;
                    let y0 = (hh + (st.y / prev_z) * hh * 0.85) as i32;
                    let x1 = (hw + (st.x / st.z) * hw * 0.75) as i32;
                    let y1 = (hh + (st.y / st.z) * hh * 0.85) as i32;
                    let bright = ((2.0 - st.z) * 0.75).clamp(0.25, 1.4);
                    let col = palette_color(pal, hue_base + st.hue * 0.5, bright);
                    draw_glow_line(&mut self.fb_cur[..], x0, y0, x1, y1, col);
                }
            }
            ScopeKind::HarmonicRings => {
                for ring in 0..3usize {
                    let rf = ring as f32;
                    let base_r = 26.0 + rf * 26.0 + bass * 22.0 + beat * 12.0;
                    let dir = if ring % 2 == 0 { 1.0 } else { -1.0 };
                    let col = palette_color(
                        spec.palette,
                        self.hue_offset + rf * 0.28,
                        boost + 0.15,
                    );
                    let segs = 96usize;
                    let mut prev = None;
                    let mut first = None;
                    for s in 0..segs {
                        let u = (s as f32) / (segs as f32);
                        let a = u * TAU + self.spin_angle * dir * (1.0 + rf * 0.4);
                        let sp = self.audio.spec_l[(s * 2 + ring * 24) % AVS_POINTS];
                        let r = base_r + sp * 28.0;
                        let x = (hw + r * a.cos()) as i32;
                        let y = (hh + r * a.sin()) as i32;
                        if let Some((px, py)) = prev {
                            draw_glow_line(&mut self.fb_cur[..], px, py, x, y, col);
                        } else {
                            first = Some((x, y));
                        }
                        prev = Some((x, y));
                    }
                    if let (Some((lx, ly)), Some((fx, fy))) = (prev, first) {
                        draw_glow_line(&mut self.fb_cur[..], lx, ly, fx, fy, col);
                    }
                }
            }
            ScopeKind::HelixRibbon => {
                let steps = 96usize;
                let mut prev_a = None;
                let mut prev_b = None;
                for i in 0..steps {
                    let u = (i as f32) / ((steps - 1) as f32);
                    let x = (16.0 + u * ((AVS_W - 32) as f32)) as i32;
                    let ph = u * TAU * 2.5 + t * 3.4;
                    let widx = (i * AVS_POINTS) / steps;
                    let amp = 44.0 + 34.0 * bass + self.audio.wave_l[widx] * 28.0;
                    let ya = (hh + ph.sin() * amp) as i32;
                    let yb = (hh - ph.sin() * amp) as i32;
                    let c1 = palette_color(spec.palette, self.hue_offset + u * 0.7, boost);
                    let c2 = palette_color(spec.palette, self.hue_offset + 0.5 + u * 0.7, boost);
                    if let Some((px, py)) = prev_a {
                        draw_glow_line(&mut self.fb_cur[..], px, py, x, ya, c1);
                    }
                    if let Some((px, py)) = prev_b {
                        draw_glow_line(&mut self.fb_cur[..], px, py, x, yb, c2);
                    }
                    if i % 6 == 0 {
                        let rung = palette_color(spec.palette, self.hue_offset + 0.25 + u, boost * 0.75);
                        draw_glow_line(&mut self.fb_cur[..], x, ya, x, yb, rung);
                    }
                    prev_a = Some((x, ya));
                    prev_b = Some((x, yb));
                }
            }
            ScopeKind::LaserPolygonWeb => {
                let verts = 5 + (self.sub % 5); // 5..9 vertices
                let rad = 52.0 + 38.0 * bass + 18.0 * treb + 16.0 * beat;
                let mut pts = [(0i32, 0i32); 9];
                for (v, pt) in pts[..verts].iter_mut().enumerate() {
                    let u = (v as f32) / (verts as f32);
                    let a = u * TAU + self.spin_angle * 1.5;
                    let sp = self.audio.spec_r[(v * 20) % AVS_POINTS];
                    let r = rad * (0.75 + 0.45 * sp);
                    *pt = ((hw + r * a.cos()) as i32, (hh + r * a.sin()) as i32);
                }
                for i in 0..verts {
                    let c1 = palette_color(
                        spec.palette,
                        self.hue_offset + (i as f32) / (verts as f32),
                        boost + 0.2,
                    );
                    let j = (i + 1) % verts;
                    let k = (i + 2) % verts;
                    draw_glow_line(&mut self.fb_cur[..], pts[i].0, pts[i].1, pts[j].0, pts[j].1, c1);
                    draw_glow_line(&mut self.fb_cur[..], pts[i].0, pts[i].1, pts[k].0, pts[k].1, c1);
                }
            }
        }
    }
}

#[inline]
fn add_px(fb: &mut [u8], x: i32, y: i32, r: u8, g: u8, b: u8) {
    if (0..(AVS_W as i32)).contains(&x) && (0..(AVS_H as i32)).contains(&y) {
        let i = ((y as usize) * AVS_W + (x as usize)) * 4;
        fb[i] = fb[i].saturating_add(r);
        fb[i + 1] = fb[i + 1].saturating_add(g);
        fb[i + 2] = fb[i + 2].saturating_add(b);
    }
}

#[inline]
fn draw_glow_dot(fb: &mut [u8], x: i32, y: i32, col: [u8; 3]) {
    add_px(fb, x, y, col[0], col[1], col[2]);
    let hr = col[0] >> 1;
    let hg = col[1] >> 1;
    let hb = col[2] >> 1;
    add_px(fb, x - 1, y, hr, hg, hb);
    add_px(fb, x + 1, y, hr, hg, hb);
    add_px(fb, x, y - 1, hr, hg, hb);
    add_px(fb, x, y + 1, hr, hg, hb);
}

/// Additive Bresenham line with soft 1px halo so SuperScope curves leave lush Geiss/AVS trails.
fn draw_glow_line(fb: &mut [u8], mut x0: i32, mut y0: i32, x1: i32, y1: i32, col: [u8; 3]) {
    x0 = x0.clamp(-64, (AVS_W as i32) + 64);
    y0 = y0.clamp(-64, (AVS_H as i32) + 64);
    let tx = x1.clamp(-64, (AVS_W as i32) + 64);
    let ty = y1.clamp(-64, (AVS_H as i32) + 64);

    let dx = (tx - x0).abs();
    let sx = if x0 < tx { 1 } else { -1 };
    let dy = -(ty - y0).abs();
    let sy = if y0 < ty { 1 } else { -1 };
    let mut err = dx + dy;
    let steep = (-dy) > dx;
    let hr = col[0] >> 1;
    let hg = col[1] >> 1;
    let hb = col[2] >> 1;

    for _ in 0..512 {
        add_px(fb, x0, y0, col[0], col[1], col[2]);
        if steep {
            add_px(fb, x0 - 1, y0, hr, hg, hb);
            add_px(fb, x0 + 1, y0, hr, hg, hb);
        } else {
            add_px(fb, x0, y0 - 1, hr, hg, hb);
            add_px(fb, x0, y0 + 1, hr, hg, hb);
        }
        if x0 == tx && y0 == ty {
            break;
        }
        let e2 = err * 2;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_avs_engine_renders_audio_reactive_presets() {
        let mut avs = AvsEngine::new();
        let mut pcm = Vec::with_capacity(735);
        for i in 0..735 {
            let t = (i as f32) / 44_100.0;
            let s = ((t * TAU * 90.0).sin() * 18_000.0 + (t * TAU * 880.0).cos() * 8_000.0) as i16;
            pcm.push((s, -s));
        }

        for bank in [0usize, 3, 4, 5, 7, 9] {
            avs.select_preset(bank, bank % 9);
            for _ in 0..6 {
                avs.push_live_pcm(&pcm);
                avs.step_frame(true);
            }
            let (rgba, stride, w, h) = avs.frame_rgba();
            assert_eq!((stride, w, h), (AVS_W, AVS_W, AVS_H));
            let lit = rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[0] > 8 || px[1] > 8 || px[2] > 8)
                .count();
            assert!(
                lit > 500,
                "Expected vibrant AVS pixels for bank {bank}, got lit={lit}"
            );
        }
    }
}
