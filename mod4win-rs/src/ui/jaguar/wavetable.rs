//! Procedural Atari Jaguar `Jerry` Wavetable ROM synthesis (`$F1D000..$F1DFFF`, 4096 bytes).
//!
//! Clean-room mathematical generation of the 8 documented 128-entry 16-bit signed waveforms
//! in the Atari Jaguar Technical Reference Manual ("Jerry Sound System — Wavetable ROM"):
//! - `$F1D000` (`ROM_TRI`):     Triangle wave (`±16383`)
//! - `$F1D200` (`ROM_SINE`):    Full-scale sine wave (`±32767`)
//! - `$F1D400` (`ROM_AMSINE`):  Amplitude-modulated sine wave
//! - `$F1D600` (`ROM_12W`):     Fundamental + 2nd harmonic (`sin(w) + sin(2w)`)
//! - `$F1D800` (`ROM_CHIRP16`): 1x..16x frequency-sweep chirp (`sin(w * (1 + 15 * t))`)
//! - `$F1DA00` (`ROM_NTRI`):    Triangle wave with zero-mean LFSR noise dither
//! - `$F1DC00` (`ROM_DELTA`):   Narrow triangular impulse spike
//! - `$F1DE00` (`ROM_NOISE`):   Zero-mean pseudo-random white noise
//!
//! Each entry is stored as a big-endian sign-extended 32-bit longword (`i16 as i32`).
//! Contains zero dumped ROM data.

use std::f64::consts::TAU;
use std::sync::OnceLock;

static PROCEDURAL_WAVETABLE: OnceLock<[u8; 4096]> = OnceLock::new();

#[inline]
fn write_sext_i16_be(buf: &mut [u8; 4096], table: usize, idx: usize, sample: i16) {
    let off = table * 512 + idx * 4;
    let bytes = (sample as i32).to_be_bytes();
    buf[off..off + 4].copy_from_slice(&bytes);
}

#[inline]
fn next_lfsr(state: &mut u32) -> i16 {
    // Maximal-length 16-bit Galois LFSR (x^16 + x^14 + x^13 + x^11 + 1)
    let lsb = *state & 1;
    *state >>= 1;
    if lsb != 0 {
        *state ^= 0xB400;
    }
    (*state as u16) as i16
}

/// Returns a reference to the procedurally synthesized 4,096-byte `Jerry` Wavetable ROM.
pub fn wavetable_rom() -> &'static [u8; 4096] {
    PROCEDURAL_WAVETABLE.get_or_init(synthesize_wavetable_rom)
}

pub fn synthesize_wavetable_rom() -> [u8; 4096] {
    let mut rom = [0u8; 4096];
    let mut lfsr_ntri: u32 = 0xACE1;
    let mut lfsr_noise: u32 = 0xCAFE;

    for i in 0..128usize {
        let phase = ((i + 1) as f64) / 128.0;
        let theta = phase * TAU;

        // 0 ($F1D000): ROM_TRI — symmetric 15-bit triangle wave (-16383..+16383)
        let tri: i32 = match i {
            0..=30 => -15871 + (i as i32) * 512,
            31 => 0,
            32..=63 => 511 + ((i - 32) as i32) * 512,
            64..=94 => 15871 - ((i - 64) as i32) * 512,
            95 => 0,
            _ => -511 - ((i - 96) as i32) * 512,
        };
        write_sext_i16_be(&mut rom, 0, i, tri.clamp(-32767, 32767) as i16);

        // 1 ($F1D200): ROM_SINE — full-scale 16-bit sine wave
        let sine = (32767.0 * theta.sin()).round().clamp(-32767.0, 32767.0) as i16;
        write_sext_i16_be(&mut rom, 1, i, sine);

        // 2 ($F1D400): ROM_AMSINE — amplitude-modulated sine wave
        let env = if i < 64 {
            ((i + 1) as f64) / 100.4
        } else {
            (1.0 - (((i - 64) as f64) / 64.0) * 0.35).clamp(0.0, 1.0)
        };
        let amsine = (32767.0 * theta.sin() * env)
            .round()
            .clamp(-32767.0, 32767.0) as i16;
        write_sext_i16_be(&mut rom, 2, i, amsine);

        // 3 ($F1D600): ROM_12W — fundamental + octave harmonic
        let w12 = (16383.5 * (theta.sin() + (2.0 * theta).sin()))
            .round()
            .clamp(-32767.0, 32767.0) as i16;
        write_sext_i16_be(&mut rom, 3, i, w12);

        // 4 ($F1D800): ROM_CHIRP16 — 1x to 16x swept sine chirp
        let chirp = (32767.0 * (theta * (1.0 + 15.0 * phase)).sin())
            .round()
            .clamp(-32767.0, 32767.0) as i16;
        write_sext_i16_be(&mut rom, 4, i, chirp);

        // 5 ($F1DA00): ROM_NTRI — noisy triangle wave
        let dither = (next_lfsr(&mut lfsr_ntri) as i32) >> 4;
        let ntri = (tri + dither).clamp(-32767, 32767) as i16;
        write_sext_i16_be(&mut rom, 5, i, ntri);

        // 6 ($F1DC00): ROM_DELTA — narrow positive triangular impulse at center
        let delta: i16 = match i {
            60 => 0x1FFF,
            61 => 0x3FFF,
            62 => 0x5FFF,
            63 => 0x7FFF,
            64 => 0x5FFF,
            65 => 0x3FFF,
            66 => 0x1FFF,
            _ => 0,
        };
        write_sext_i16_be(&mut rom, 6, i, delta);

        // 7 ($F1DE00): ROM_NOISE — band-scaled zero-mean white noise
        let noise = ((next_lfsr(&mut lfsr_noise) as i32) >> 1) as i16;
        write_sext_i16_be(&mut rom, 7, i, noise);
    }

    rom
}
