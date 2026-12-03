//! Winamp AVS (`vis_avs`) / Ryan Geiss Software Framebuffer Feedback Pipeline:
//! - `33×25` Bilinear UV Warp Grid (`Dynamic Movement` / MilkDrop-1 mesh warper, 16.16 fixed-point scanline core)
//! - 2D Wave-Equation `Water` simulation & `Bump` Phong/Emboss lighting
//! - Chromatic 5-tap `Blur` decay & `Mirror` / `Kaleidoscope` symmetries
//! - 10 procedural 256-entry RGB palettes with beat-reactive hue shift

use std::f32::consts::{FRAC_PI_2, PI, TAU};

/// Pure-Rust minimax `atan2(y, x)` (accuracy `< 2e-5 rad`), faster than libm and free of C-runtime `_atan2` imports on Win32s.
#[inline]
fn fast_atan2(y: f32, x: f32) -> f32 {
    if x == 0.0 && y == 0.0 {
        return 0.0;
    }
    let ax = x.abs();
    let ay = y.abs();
    let a = ax.min(ay) / ax.max(ay);
    let s = a * a;
    let mut r = ((-0.046_496_473 * s + 0.159_314_22) * s - 0.327_622_77) * s * a + a;
    if ay > ax {
        r = FRAC_PI_2 - r;
    }
    if x < 0.0 {
        r = PI - r;
    }
    if y < 0.0 {
        -r
    } else {
        r
    }
}

pub const AVS_W: usize = 352;
pub const AVS_H: usize = 240;
pub const GRID_COLS: usize = 32; // 32 * 11 = 352
pub const GRID_ROWS: usize = 24; // 24 * 10 = 240
pub const CELL_W: usize = AVS_W / GRID_COLS; // 11
pub const CELL_H: usize = AVS_H / GRID_ROWS; // 10
pub const GRID_VERTS: usize = (GRID_COLS + 1) * (GRID_ROWS + 1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WarpMode {
    RadialZoomSwirl,
    HyperTunnel,
    PsychoticSpiral,
    SinusPlasmaMelt,
    GravityWells,
    Sunburster,
    BubblingOutward,
    SpinnyTube,
    Grapevine,
    FisheyePulse,
    ShearWave,
    VortexImplode,
    RotoBlitter,
    LiquidWater,
    SolarWind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymmetryMode {
    None,
    MirrorHorizontal,
    MirrorVertical,
    Quad4Way,
    Kaleido6Way,
    Kaleido8Way,
}

/// Evaluate the `33×25` UV source coordinates `(src_x_fp16, src_y_fp16)` for the current frame,
/// then warp `prev_rgba` -> `dst_rgba` with subpixel bilinear interpolation and chromatic persistence.
#[allow(clippy::too_many_arguments)]
pub fn warp_feedback_grid(
    prev_rgba: &[u8],
    dst_rgba: &mut [u8],
    grid_u: &mut [i32; GRID_VERTS],
    grid_v: &mut [i32; GRID_VERTS],
    mode: WarpMode,
    wrap_edges: bool,
    decay_rgb: [u16; 3], // 0..=256 per-channel persistence
    t: f32,
    bass: f32,
    mid: f32,
    treb: f32,
    beat_pulse: f32,
    roto_dir: f32,
) {
    let hw = (AVS_W as f32) * 0.5;
    let hh = (AVS_H as f32) * 0.5;
    let aspect = (AVS_W as f32) / (AVS_H as f32);

    // 1. Compute source (u, v) in 16.16 fixed-point at each of the 33x25 grid vertices
    for gy in 0..=GRID_ROWS {
        let py = (gy * CELL_H) as f32;
        let ny = (py - hh) / hh; // -1.0 .. +1.0
        for gx in 0..=GRID_COLS {
            let px = (gx * CELL_W) as f32;
            let nx = ((px - hw) / hw) * aspect; // aspect-corrected -1.46 .. +1.46

            let r = (nx * nx + ny * ny).sqrt().max(1e-4);
            let ang = fast_atan2(ny, nx);

            let (sx_norm, sy_norm) = match mode {
                WarpMode::RadialZoomSwirl => {
                    let zoom = 0.935 - 0.055 * bass - 0.035 * beat_pulse;
                    let twist = 0.035 * roto_dir * (1.0 + 1.8 * mid) * (1.3 - 0.55 * r);
                    let nr = r * zoom;
                    let na = ang + twist;
                    (nr * na.cos() / aspect, nr * na.sin())
                }
                WarpMode::HyperTunnel => {
                    let pull = 0.89 - 0.07 * bass;
                    let ripple = 0.022 * (r * 9.0 - t * 4.2).sin() * (0.4 + bass);
                    let nr = (r * pull + ripple).max(0.002);
                    let na = ang + 0.045 * roto_dir + 0.02 * (t * 1.3 + r * 4.0).sin();
                    (nr * na.cos() / aspect, nr * na.sin())
                }
                WarpMode::PsychoticSpiral => {
                    let zoom = 0.945 - 0.04 * beat_pulse;
                    let swirl = (0.09 + 0.08 * bass) * roto_dir * (r * 3.5 - t * 2.2).cos();
                    let nr = r * zoom;
                    let na = ang + swirl;
                    (nr * na.cos() / aspect, nr * na.sin())
                }
                WarpMode::SinusPlasmaMelt => {
                    let amp = 0.024 + 0.030 * bass + 0.018 * mid;
                    let dx = (ny * 4.2 + t * 2.3).sin() * amp;
                    let dy = (nx * 3.8 - t * 1.9).cos() * amp;
                    ((nx * 0.975 + dx) / aspect, ny * 0.975 + dy)
                }
                WarpMode::GravityWells => {
                    let w1x = (t * 1.4).cos() * 0.65;
                    let w1y = (t * 1.9).sin() * 0.55;
                    let d1x = nx - w1x;
                    let d1y = ny - w1y;
                    let dist2 = (d1x * d1x + d1y * d1y + 0.14).max(0.14);
                    let pull = (0.016 + 0.028 * bass) / dist2;
                    let swirl = 0.025 * roto_dir / dist2.sqrt();
                    let ux = nx - d1x * pull - d1y * swirl;
                    let uy = ny - d1y * pull + d1x * swirl;
                    ((ux * 0.97) / aspect, uy * 0.97)
                }
                WarpMode::Sunburster => {
                    let rays = 7.0;
                    let ray_mod = 1.0 - (0.045 + 0.055 * bass) * (ang * rays + t * 2.0).cos().abs();
                    let nr = r * 0.93 * ray_mod;
                    let na = ang + 0.018 * (r * 6.0 - t * 3.0).sin();
                    (nr * na.cos() / aspect, nr * na.sin())
                }
                WarpMode::BubblingOutward => {
                    let ring = (r * 14.0 - t * 6.5).sin();
                    let nr = (r * (0.94 - 0.03 * bass) + ring * (0.018 + 0.024 * beat_pulse)).max(0.0);
                    let na = ang + 0.015 * roto_dir;
                    (nr * na.cos() / aspect, nr * na.sin())
                }
                WarpMode::SpinnyTube => {
                    let zoom = 0.93 - 0.04 * mid;
                    let tube = 0.032 * (ang * 3.0 + t * 2.7).sin() * (0.5 + bass);
                    let nr = r * zoom + tube;
                    let na = ang + 0.055 * roto_dir;
                    (nr * na.cos() / aspect, nr * na.sin())
                }
                WarpMode::Grapevine => {
                    let k = 0.026 + 0.025 * (mid + treb * 0.5);
                    let ux = nx * 0.96 + (ny * 7.5 + t * 3.1).sin() * k;
                    let uy = ny * 0.96 + (nx * 7.5 - t * 2.8).sin() * k;
                    (ux / aspect, uy)
                }
                WarpMode::FisheyePulse => {
                    let k = 0.86 + (0.14 - 0.18 * (bass + beat_pulse * 0.7)) * r * r;
                    let nr = r * k;
                    let na = ang + 0.022 * roto_dir;
                    (nr * na.cos() / aspect, nr * na.sin())
                }
                WarpMode::ShearWave => {
                    let sh_x = ((ny * 5.0 + t * 3.4).sin() * (0.03 + 0.04 * bass)) / aspect;
                    let sh_y = (nx * 4.0 - t * 2.6).cos() * (0.02 + 0.03 * mid);
                    ((nx * 0.965) / aspect + sh_x, ny * 0.965 + sh_y)
                }
                WarpMode::VortexImplode => {
                    // Expands source radius > 1 -> pulls outer pixels inward toward center!
                    let zoom = 1.055 + 0.045 * bass;
                    let twist = (0.075 + 0.06 * mid) * roto_dir / (r + 0.35);
                    let nr = r * zoom;
                    let na = ang + twist;
                    (nr * na.cos() / aspect, nr * na.sin())
                }
                WarpMode::RotoBlitter => {
                    let zoom = 0.92 - 0.09 * beat_pulse + 0.05 * (t * 1.7).sin();
                    let rot = (0.055 + 0.045 * bass) * roto_dir;
                    let ca = rot.cos();
                    let sa = rot.sin();
                    let rx = (nx * ca - ny * sa) * zoom;
                    let ry = (nx * sa + ny * ca) * zoom;
                    let shift_x = (t * 1.1).cos() * 0.015 * mid;
                    let shift_y = (t * 1.4).sin() * 0.015 * mid;
                    ((rx + shift_x) / aspect, ry + shift_y)
                }
                WarpMode::LiquidWater => {
                    let w1 = ((nx * 9.0 + t * 3.8).sin() + (ny * 8.0 - t * 3.2).cos()) * 0.5;
                    let amp = 0.018 + 0.028 * (bass * 0.7 + treb * 0.5);
                    ((nx * 0.985 + w1 * amp) / aspect, ny * 0.985 - w1 * amp)
                }
                WarpMode::SolarWind => {
                    let drift_x = -0.022 - 0.025 * bass;
                    let curl_y = (nx * 5.5 + t * 4.0).sin() * (0.022 + 0.03 * mid);
                    ((nx * 0.96 + drift_x) / aspect, ny * 0.95 + curl_y)
                }
            };

            let sx = (sx_norm * hw + hw) * 65536.0;
            let sy = (sy_norm * hh + hh) * 65536.0;
            let vidx = gy * (GRID_COLS + 1) + gx;
            grid_u[vidx] = sx as i32;
            grid_v[vidx] = sy as i32;
        }
    }

    // 2. Rasterize each 11×10 grid cell using 16.16 fixed-point bilinear interpolation
    let max_x_fp = ((AVS_W - 2) as i32) << 16;
    let max_y_fp = ((AVS_H - 2) as i32) << 16;
    let w_fp = (AVS_W as i32) << 16;
    let h_fp = (AVS_H as i32) << 16;
    let dr = decay_rgb[0] as u32;
    let dg = decay_rgb[1] as u32;
    let db = decay_rgb[2] as u32;

    for gy in 0..GRID_ROWS {
        let row0 = gy * (GRID_COLS + 1);
        let row1 = (gy + 1) * (GRID_COLS + 1);
        for gx in 0..GRID_COLS {
            let u00 = grid_u[row0 + gx];
            let v00 = grid_v[row0 + gx];
            let u10 = grid_u[row0 + gx + 1];
            let v10 = grid_v[row0 + gx + 1];
            let u01 = grid_u[row1 + gx];
            let v01 = grid_v[row1 + gx];
            let u11 = grid_u[row1 + gx + 1];
            let v11 = grid_v[row1 + gx + 1];

            let du_left = (u01 - u00) / (CELL_H as i32);
            let dv_left = (v01 - v00) / (CELL_H as i32);
            let du_right = (u11 - u10) / (CELL_H as i32);
            let dv_right = (v11 - v10) / (CELL_H as i32);

            let mut ul = u00;
            let mut vl = v00;
            let mut ur = u10;
            let mut vr = v10;

            let base_x = gx * CELL_W;
            let base_y = gy * CELL_H;

            for cy in 0..CELL_H {
                let y = base_y + cy;
                let step_u = (ur - ul) / (CELL_W as i32);
                let step_v = (vr - vl) / (CELL_W as i32);
                let mut cu = ul;
                let mut cv = vl;
                let mut dst_idx = (y * AVS_W + base_x) * 4;

                for _ in 0..CELL_W {
                    let (su, sv) = if wrap_edges {
                        (cu.rem_euclid(w_fp), cv.rem_euclid(h_fp))
                    } else {
                        (cu.clamp(0, max_x_fp), cv.clamp(0, max_y_fp))
                    };

                    let ix0 = ((su >> 16) as usize).min(AVS_W - 1);
                    let iy0 = ((sv >> 16) as usize).min(AVS_H - 1);
                    let ix1 = if ix0 + 1 < AVS_W {
                        ix0 + 1
                    } else if wrap_edges {
                        0
                    } else {
                        ix0
                    };
                    let iy1 = if iy0 + 1 < AVS_H {
                        iy0 + 1
                    } else if wrap_edges {
                        0
                    } else {
                        iy0
                    };

                    let fx = ((su >> 8) & 0xFF) as u32;
                    let fy = ((sv >> 8) & 0xFF) as u32;
                    let ifx = 256 - fx;
                    let ify = 256 - fy;

                    let w00 = ifx * ify;
                    let w10 = fx * ify;
                    let w01 = ifx * fy;
                    let w11 = fx * fy;

                    let p00 = (iy0 * AVS_W + ix0) * 4;
                    let p10 = (iy0 * AVS_W + ix1) * 4;
                    let p01 = (iy1 * AVS_W + ix0) * 4;
                    let p11 = (iy1 * AVS_W + ix1) * 4;

                    let r = (prev_rgba[p00] as u32 * w00
                        + prev_rgba[p10] as u32 * w10
                        + prev_rgba[p01] as u32 * w01
                        + prev_rgba[p11] as u32 * w11)
                        >> 16;
                    let g = (prev_rgba[p00 + 1] as u32 * w00
                        + prev_rgba[p10 + 1] as u32 * w10
                        + prev_rgba[p01 + 1] as u32 * w01
                        + prev_rgba[p11 + 1] as u32 * w11)
                        >> 16;
                    let b = (prev_rgba[p00 + 2] as u32 * w00
                        + prev_rgba[p10 + 2] as u32 * w10
                        + prev_rgba[p01 + 2] as u32 * w01
                        + prev_rgba[p11 + 2] as u32 * w11)
                        >> 16;

                    dst_rgba[dst_idx] = ((r * dr) >> 8).min(255) as u8;
                    dst_rgba[dst_idx + 1] = ((g * dg) >> 8).min(255) as u8;
                    dst_rgba[dst_idx + 2] = ((b * db) >> 8).min(255) as u8;
                    dst_rgba[dst_idx + 3] = 255;

                    cu += step_u;
                    cv += step_v;
                    dst_idx += 4;
                }

                ul += du_left;
                vl += dv_left;
                ur += du_right;
                vr += dv_right;
            }
        }
    }
}

/// Authentic Winamp AVS 5-tap cross blur (`[0,1,0; 1,4,1; 0,1,0] / 8`) for silky feedback trails.
pub fn blur_5tap_in_place(fb: &mut [u8], scratch: &mut [u8]) {
    scratch.copy_from_slice(fb);
    for y in 1..(AVS_H - 1) {
        let row_off = y * AVS_W * 4;
        let up_off = (y - 1) * AVS_W * 4;
        let dn_off = (y + 1) * AVS_W * 4;
        for x in 1..(AVS_W - 1) {
            let i = row_off + x * 4;
            let il = i - 4;
            let ir = i + 4;
            let iu = up_off + x * 4;
            let id = dn_off + x * 4;
            for c in 0..3 {
                let sum = (scratch[i + c] as u32) * 4
                    + (scratch[il + c] as u32)
                    + (scratch[ir + c] as u32)
                    + (scratch[iu + c] as u32)
                    + (scratch[id + c] as u32);
                fb[i + c] = (sum >> 3) as u8;
            }
        }
    }
}

/// True 2D wave-equation ripple step (`Trans / Water` in Winamp AVS) refracting `src` -> `dst`.
pub fn step_water_refraction(
    h_cur: &mut [i16; AVS_W * AVS_H],
    h_prev: &mut [i16; AVS_W * AVS_H],
    src_rgba: &[u8],
    dst_rgba: &mut [u8],
) {
    for y in 1..(AVS_H - 1) {
        let row = y * AVS_W;
        for x in 1..(AVS_W - 1) {
            let idx = row + x;
            let neighbors = (h_cur[idx - 1] as i32)
                + (h_cur[idx + 1] as i32)
                + (h_cur[idx - AVS_W] as i32)
                + (h_cur[idx + AVS_W] as i32);
            let mut next = (neighbors >> 1) - (h_prev[idx] as i32);
            next -= next >> 5; // wave damping
            h_prev[idx] = next.clamp(-32767, 32767) as i16;
        }
    }
    std::mem::swap(h_cur, h_prev);

    for y in 1..(AVS_H - 1) {
        let row = y * AVS_W;
        for x in 1..(AVS_W - 1) {
            let idx = row + x;
            let dx = ((h_cur[idx - 1] as i32) - (h_cur[idx + 1] as i32)) >> 6;
            let dy = ((h_cur[idx - AVS_W] as i32) - (h_cur[idx + AVS_W] as i32)) >> 6;
            let sx = ((x as i32) + dx).clamp(0, (AVS_W - 1) as i32) as usize;
            let sy = ((y as i32) + dy).clamp(0, (AVS_H - 1) as i32) as usize;
            let si = (sy * AVS_W + sx) * 4;
            let di = idx * 4;
            let spec = dx.clamp(-24, 36);
            dst_rgba[di] = ((src_rgba[si] as i32) + spec).clamp(0, 255) as u8;
            dst_rgba[di + 1] = ((src_rgba[si + 1] as i32) + spec).clamp(0, 255) as u8;
            dst_rgba[di + 2] = ((src_rgba[si + 2] as i32) + spec).clamp(0, 255) as u8;
            dst_rgba[di + 3] = 255;
        }
    }
}

/// Winamp AVS `Trans / Bump` 2D specular heightmap lighting with orbiting point light!
pub fn apply_bump_lighting(fb: &mut [u8], scratch: &mut [u8], light_x: i32, light_y: i32) {
    scratch.copy_from_slice(fb);
    for y in 1..(AVS_H - 1) {
        let row = y * AVS_W * 4;
        for x in 1..(AVS_W - 1) {
            let i = row + x * 4;
            let lum_l = (scratch[i - 4] as i32) + (scratch[i - 3] as i32) + (scratch[i - 2] as i32);
            let lum_r = (scratch[i + 4] as i32) + (scratch[i + 5] as i32) + (scratch[i + 6] as i32);
            let iu = i - AVS_W * 4;
            let id = i + AVS_W * 4;
            let lum_u = (scratch[iu] as i32) + (scratch[iu + 1] as i32) + (scratch[iu + 2] as i32);
            let lum_d = (scratch[id] as i32) + (scratch[id + 1] as i32) + (scratch[id + 2] as i32);

            let nx = (lum_l - lum_r) >> 1;
            let ny = (lum_u - lum_d) >> 1;
            let lx = light_x - (x as i32);
            let ly = light_y - (y as i32);

            let diff_x = (nx - (lx >> 1)).abs();
            let diff_y = (ny - (ly >> 1)).abs();
            let spec = (110 - diff_x - diff_y).max(0);
            if spec > 0 {
                fb[i] = ((fb[i] as i32) + spec).min(255) as u8;
                fb[i + 1] = ((fb[i + 1] as i32) + spec).min(255) as u8;
                fb[i + 2] = ((fb[i + 2] as i32) + spec).min(255) as u8;
            }
        }
    }
}

/// Apply Mirror / Kaleidoscope symmetry (`Trans / Mirror` & `Kaleida` in Winamp AVS).
pub fn apply_symmetry(fb: &mut [u8], scratch: &mut [u8], mode: SymmetryMode) {
    match mode {
        SymmetryMode::None => {}
        SymmetryMode::MirrorHorizontal => {
            for y in 0..AVS_H {
                let row = y * AVS_W * 4;
                for x in 0..(AVS_W / 2) {
                    let src = row + x * 4;
                    let dst = row + (AVS_W - 1 - x) * 4;
                    fb.copy_within(src..src + 4, dst);
                }
            }
        }
        SymmetryMode::MirrorVertical => {
            for y in 0..(AVS_H / 2) {
                let src = y * AVS_W * 4;
                let dst = (AVS_H - 1 - y) * AVS_W * 4;
                fb.copy_within(src..src + AVS_W * 4, dst);
            }
        }
        SymmetryMode::Quad4Way => {
            for y in 0..(AVS_H / 2) {
                let row = y * AVS_W * 4;
                for x in 0..(AVS_W / 2) {
                    let src = row + x * 4;
                    let dst = row + (AVS_W - 1 - x) * 4;
                    fb.copy_within(src..src + 4, dst);
                }
                let mirror_row = (AVS_H - 1 - y) * AVS_W * 4;
                fb.copy_within(row..row + AVS_W * 4, mirror_row);
            }
        }
        SymmetryMode::Kaleido6Way | SymmetryMode::Kaleido8Way => {
            scratch.copy_from_slice(fb);
            let sectors = if mode == SymmetryMode::Kaleido6Way {
                6.0f32
            } else {
                8.0f32
            };
            let wedge = TAU / sectors;
            let half_wedge = wedge * 0.5;
            let hw = (AVS_W as f32) * 0.5;
            let hh = (AVS_H as f32) * 0.5;
            for y in 0..AVS_H {
                let dy = (y as f32) - hh;
                for x in 0..AVS_W {
                    let dx = (x as f32) - hw;
                    let r = (dx * dx + dy * dy).sqrt();
                    let mut a = fast_atan2(dy, dx).rem_euclid(wedge);
                    if a > half_wedge {
                        a = wedge - a;
                    }
                    let sx = ((hw + r * a.cos()) as usize).min(AVS_W - 1);
                    let sy = ((hh + r * a.sin()) as usize).min(AVS_H - 1);
                    let si = (sy * AVS_W + sx) * 4;
                    let di = (y * AVS_W + x) * 4;
                    fb[di..di + 4].copy_from_slice(&scratch[si..si + 4]);
                }
            }
        }
    }
}

/// Sample one of 10 classic Winamp AVS / Geiss procedural color palettes (`pal_id = 0..9`, `t = 0..1`).
#[inline]
pub fn palette_color(pal_id: usize, pos: f32, boost: f32) -> [u8; 3] {
    let p = pos.rem_euclid(1.0);
    let (r, g, b): (f32, f32, f32) = match pal_id % 10 {
        // 0: Geiss Classic Fire (Black -> Crimson -> Orange -> Gold -> White)
        0 => (
            (p * 2.4).clamp(0.0, 1.0),
            ((p - 0.30) * 2.1).clamp(0.0, 1.0),
            ((p - 0.68) * 3.1).clamp(0.0, 1.0),
        ),
        // 1: Nullsoft Matrix Emerald
        1 => (
            ((p - 0.55) * 2.2).clamp(0.0, 1.0) * 0.7,
            (0.25 + 0.75 * (p * PI).sin()).clamp(0.0, 1.0),
            (0.15 + 0.65 * (p * TAU).cos().abs()) * p,
        ),
        // 2: Cyber Neon Magenta / Cyan
        2 => (
            0.5 + 0.5 * (p * TAU).cos(),
            0.2 + 0.6 * (p * TAU + 2.1).cos().max(0.0),
            0.55 + 0.45 * (p * TAU + 1.1).sin(),
        ),
        // 3: Deep Ocean Bioluminescence
        3 => (
            ((p - 0.6) * 2.5).clamp(0.0, 1.0) * 0.8,
            (p * 1.4).clamp(0.0, 1.0),
            (0.35 + p * 0.9).clamp(0.0, 1.0),
        ),
        // 4: Acid Plasma (Lime / Electric Violet / Cyan)
        4 => (
            0.5 + 0.5 * (p * TAU + 0.0).sin(),
            0.5 + 0.5 * (p * TAU + 2.094).sin(),
            0.5 + 0.5 * (p * TAU + 4.188).sin(),
        ),
        // 5: Solar Gold & Cobalt
        5 => (
            (0.2 + 0.9 * (p * PI).sin()).clamp(0.0, 1.0),
            (0.15 + 0.75 * (p * PI).sin().powi(2)).clamp(0.0, 1.0),
            (0.85 * (1.0 - (p * PI).sin()) + 0.25 * p).clamp(0.0, 1.0),
        ),
        // 6: Amiga Copperbar Sunset
        6 => (
            0.6 + 0.4 * (p * TAU).cos(),
            0.25 + 0.55 * (p * TAU - 1.2).sin().max(0.0),
            0.45 + 0.55 * (p * TAU + 1.8).sin().max(0.0),
        ),
        // 7: Ultraviolet Laser
        7 => (
            (0.45 + 0.55 * (p * TAU).sin().abs()),
            ((p - 0.65) * 2.8).clamp(0.0, 1.0),
            (0.55 + 0.45 * (p * PI).sin()),
        ),
        // 8: Ice Crystal Arctic
        8 => (
            (0.30 + 0.70 * p),
            (0.55 + 0.45 * p),
            (0.80 + 0.20 * (p * PI).sin()),
        ),
        // 9: Full Rainbow HSV Prism
        _ => {
            let h6 = p * 6.0;
            let c = 1.0f32;
            let x = c * (1.0 - (h6.rem_euclid(2.0) - 1.0).abs());
            match h6 as usize {
                0 => (c, x, 0.0),
                1 => (x, c, 0.0),
                2 => (0.0, c, x),
                3 => (0.0, x, c),
                4 => (x, 0.0, c),
                _ => (c, 0.0, x),
            }
        }
    };
    let k = boost.clamp(0.1, 1.6);
    [
        (r * 255.0 * k).clamp(0.0, 255.0) as u8,
        (g * 255.0 * k).clamp(0.0, 255.0) as u8,
        (b * 255.0 * k).clamp(0.0, 255.0) as u8,
    ]
}
