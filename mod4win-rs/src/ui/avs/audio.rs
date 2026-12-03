//! Real-time stereo waveform, 512-point Radix-2 FFT spectrum, and adaptive beat detector
//! for the built-in Winamp AVS / Geiss-style visualization engine.

use std::f32::consts::TAU;

pub const FFT_SIZE: usize = 512;
pub const SPEC_BINS: usize = FFT_SIZE / 2; // 256 bins
pub const AVS_POINTS: usize = 288;

pub struct AvsAudioAnalyzer {
    ring_l: [f32; FFT_SIZE],
    ring_r: [f32; FFT_SIZE],
    ring_pos: usize,
    hann: [f32; FFT_SIZE],

    pub wave_l: [f32; AVS_POINTS],
    pub wave_r: [f32; AVS_POINTS],
    pub spec_l: [f32; AVS_POINTS],
    pub spec_r: [f32; AVS_POINTS],

    pub bass: f32,
    pub mid: f32,
    pub treb: f32,
    pub is_beat: bool,
    pub beat_pulse: f32,
    pub beat_count: u64,
    pub time_sec: f32,

    agc_peak: f32,
    energy_hist: [f32; 44],
    energy_idx: usize,
    beat_cooldown: u32,
}

impl Default for AvsAudioAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl AvsAudioAnalyzer {
    pub fn new() -> Self {
        let mut hann = [0.0f32; FFT_SIZE];
        for (i, w) in hann.iter_mut().enumerate() {
            *w = 0.5 * (1.0 - (TAU * (i as f32) / (FFT_SIZE as f32)).cos());
        }
        Self {
            ring_l: [0.0; FFT_SIZE],
            ring_r: [0.0; FFT_SIZE],
            ring_pos: 0,
            hann,
            wave_l: [0.0; AVS_POINTS],
            wave_r: [0.0; AVS_POINTS],
            spec_l: [0.0; AVS_POINTS],
            spec_r: [0.0; AVS_POINTS],
            bass: 0.0,
            mid: 0.0,
            treb: 0.0,
            is_beat: false,
            beat_pulse: 0.0,
            beat_count: 0,
            time_sec: 0.0,
            agc_peak: 0.25,
            energy_hist: [0.02; 44],
            energy_idx: 0,
            beat_cooldown: 0,
        }
    }

    pub fn clear(&mut self) {
        self.ring_l.fill(0.0);
        self.ring_r.fill(0.0);
        self.wave_l.fill(0.0);
        self.wave_r.fill(0.0);
        self.spec_l.fill(0.0);
        self.spec_r.fill(0.0);
        self.bass = 0.0;
        self.mid = 0.0;
        self.treb = 0.0;
        self.is_beat = false;
        self.beat_pulse = 0.0;
    }

    pub fn push_pcm(&mut self, samples: &[(i16, i16)]) {
        for &(l, r) in samples {
            self.ring_l[self.ring_pos] = (l as f32) * (1.0 / 32768.0);
            self.ring_r[self.ring_pos] = (r as f32) * (1.0 / 32768.0);
            self.ring_pos = (self.ring_pos + 1) & (FFT_SIZE - 1);
        }
    }

    /// Analyze the latest PCM window (or synthesize a subtle ambient attract carrier when `mod_playing == false`).
    pub fn step_frame(&mut self, dt_sec: f32, mod_playing: bool) {
        // Wrap smoothly after ~6.28 hours (`3600 * TAU`) so `f32` trig stays crisp on multi-hour runs
        self.time_sec = (self.time_sec + dt_sec) % (3600.0 * TAU);

        if !mod_playing {
            // Subtle idle attract wave so AVS presets gently breathe when stopped
            let t = self.time_sec;
            for i in 0..AVS_POINTS {
                let u = (i as f32) / (AVS_POINTS as f32);
                let a = (t * 1.3 + u * TAU * 2.0).sin() * 0.16
                    + (t * 0.7 - u * TAU * 3.0).cos() * 0.09;
                let b = (t * 1.1 - u * TAU * 2.0).sin() * 0.16
                    + (t * 0.9 + u * TAU * 4.0).sin() * 0.08;
                self.wave_l[i] = a;
                self.wave_r[i] = b;
                let sp = ((1.0 - u) * 0.18 * (0.5 + 0.5 * (t * 1.5 + u * 8.0).sin())).max(0.0);
                self.spec_l[i] = sp;
                self.spec_r[i] = sp;
            }
            self.bass = 0.22 + 0.10 * (t * 1.4).sin();
            self.mid = 0.16 + 0.08 * (t * 2.1).cos();
            self.treb = 0.12 + 0.06 * (t * 2.9).sin();
            self.is_beat = false;
            self.beat_pulse *= 0.88;
            return;
        }

        // 1. Unwrap latest FFT_SIZE stereo samples and track peak for soft AGC
        let mut re_l = [0.0f32; FFT_SIZE];
        let mut im_l = [0.0f32; FFT_SIZE];
        let mut re_r = [0.0f32; FFT_SIZE];
        let mut im_r = [0.0f32; FFT_SIZE];
        let mut frame_peak = 0.01f32;

        for i in 0..FFT_SIZE {
            let idx = (self.ring_pos + i) & (FFT_SIZE - 1);
            let sl = self.ring_l[idx];
            let sr = self.ring_r[idx];
            frame_peak = frame_peak.max(sl.abs()).max(sr.abs());
            let w = self.hann[i];
            re_l[i] = sl * w;
            re_r[i] = sr * w;
        }

        if frame_peak > self.agc_peak {
            self.agc_peak = self.agc_peak * 0.70 + frame_peak * 0.30;
        } else {
            self.agc_peak = (self.agc_peak * 0.995 + frame_peak * 0.005).max(0.08);
        }
        let gain = (0.85 / self.agc_peak).clamp(0.75, 4.5);

        // 2. Resample waveform into AVS_POINTS [-1.0..1.0]
        for i in 0..AVS_POINTS {
            let src = (i * FFT_SIZE) / AVS_POINTS;
            let idx = (self.ring_pos + src) & (FFT_SIZE - 1);
            self.wave_l[i] = (self.ring_l[idx] * gain).clamp(-1.0, 1.0);
            self.wave_r[i] = (self.ring_r[idx] * gain).clamp(-1.0, 1.0);
        }

        // 3. In-place 512-point Radix-2 Cooley-Tukey FFT on Left and Right channels
        fft_in_place(&mut re_l, &mut im_l);
        fft_in_place(&mut re_r, &mut im_r);

        let mut mag_l = [0.0f32; SPEC_BINS];
        let mut mag_r = [0.0f32; SPEC_BINS];
        let norm = (2.8 / (FFT_SIZE as f32)) * gain;
        for k in 1..SPEC_BINS {
            // Slight high-frequency pre-emphasis (pink-noise compensation) like Winamp AVS
            let pre_emph = 1.0 + (k as f32) * 0.035;
            let ml = (re_l[k] * re_l[k] + im_l[k] * im_l[k]).sqrt() * norm * pre_emph;
            let mr = (re_r[k] * re_r[k] + im_r[k] * im_r[k]).sqrt() * norm * pre_emph;
            mag_l[k] = ml.min(1.5);
            mag_r[k] = mr.min(1.5);
        }

        // Map logarithmic-ish perceptual curve onto AVS_POINTS spectrum array
        for i in 0..AVS_POINTS {
            let u = (i as f32) / ((AVS_POINTS - 1) as f32);
            let bin_f = (u * u * 0.65 + u * 0.35) * ((SPEC_BINS - 2) as f32) + 1.0;
            let b0 = (bin_f as usize).clamp(1, SPEC_BINS - 2);
            let frac = bin_f - (b0 as f32);
            let sl = mag_l[b0] + (mag_l[b0 + 1] - mag_l[b0]) * frac;
            let sr = mag_r[b0] + (mag_r[b0 + 1] - mag_r[b0]) * frac;
            self.spec_l[i] = (self.spec_l[i] * 0.35 + sl * 0.65).clamp(0.0, 1.2);
            self.spec_r[i] = (self.spec_r[i] * 0.35 + sr * 0.65).clamp(0.0, 1.2);
        }

        // 4. Compute Bass (~40..260 Hz = bins 1..6), Mid (~260..2200 Hz = bins 7..26), Treb (2.2..14 kHz = bins 27..160)
        let raw_bass = band_avg(&mag_l, &mag_r, 1, 6) * 1.35;
        let raw_mid = band_avg(&mag_l, &mag_r, 7, 28) * 1.25;
        let raw_treb = band_avg(&mag_l, &mag_r, 29, 150) * 1.30;

        self.bass = smooth_env(self.bass, raw_bass, 0.55, 0.18);
        self.mid = smooth_env(self.mid, raw_mid, 0.50, 0.20);
        self.treb = smooth_env(self.treb, raw_treb, 0.55, 0.22);

        // 5. Adaptive Beat Detector (kick/snare transient flux vs rolling history)
        let beat_energy = raw_bass * 0.78 + raw_mid * 0.22;
        let avg_energy: f32 =
            self.energy_hist.iter().copied().sum::<f32>() / (self.energy_hist.len() as f32);

        if self.beat_cooldown > 0 {
            self.beat_cooldown -= 1;
        }

        let triggered = self.beat_cooldown == 0
            && beat_energy > 0.14
            && beat_energy > avg_energy * 1.36 + 0.035;

        self.energy_hist[self.energy_idx] = beat_energy;
        self.energy_idx = (self.energy_idx + 1) % self.energy_hist.len();

        if triggered {
            self.is_beat = true;
            self.beat_pulse = 1.0;
            self.beat_count = self.beat_count.wrapping_add(1);
            self.beat_cooldown = 8; // ~133 ms min interval (up to 450 BPM)
        } else {
            self.is_beat = false;
            self.beat_pulse *= 0.84;
        }
    }
}

#[inline]
fn band_avg(l: &[f32; SPEC_BINS], r: &[f32; SPEC_BINS], lo: usize, hi: usize) -> f32 {
    let mut sum = 0.0f32;
    let count = (hi - lo + 1).max(1) as f32;
    for k in lo..=hi {
        sum += 0.5 * (l[k] + r[k]);
    }
    (sum / count).clamp(0.0, 1.8)
}

#[inline]
fn smooth_env(cur: f32, target: f32, attack: f32, release: f32) -> f32 {
    let k = if target > cur { attack } else { release };
    (cur + (target - cur) * k).clamp(0.0, 1.8)
}

fn fft_in_place(re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE]) {
    // Bit-reversal permutation
    let mut j = 0usize;
    for i in 1..FFT_SIZE {
        let mut bit = FFT_SIZE >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    // Butterfly stages
    let mut len = 2usize;
    while len <= FFT_SIZE {
        let half = len >> 1;
        let ang = -TAU / (len as f32);
        let wlen_re = ang.cos();
        let wlen_im = ang.sin();

        let mut start = 0usize;
        while start < FFT_SIZE {
            let mut w_re = 1.0f32;
            let mut w_im = 0.0f32;
            for k in 0..half {
                let u_re = re[start + k];
                let u_im = im[start + k];
                let v_re = re[start + k + half] * w_re - im[start + k + half] * w_im;
                let v_im = re[start + k + half] * w_im + im[start + k + half] * w_re;

                re[start + k] = u_re + v_re;
                im[start + k] = u_im + v_im;
                re[start + k + half] = u_re - v_re;
                im[start + k + half] = u_im - v_im;

                let next_re = w_re * wlen_re - w_im * wlen_im;
                w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
            }
            start += len;
        }
        len <<= 1;
    }
}
