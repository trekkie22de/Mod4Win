//! Dual-Engine Visualization Window (`V`):
//! 1. **Authentic Atari Jaguar CD `VLM-1` (`JaguarVm`)** — automatically engaged whenever an
//!    external `jagcd.rom` / `cdbios.bin` (and optional `jagbios.bin` for the Jaguar startup
//!    intro + `Jerry` audio) is found in `./roms/`, `./jaguar/`, or the user's app-data folder.
//! 2. **Built-in Open-Source Winamp AVS / Geiss Engine (`AvsEngine`)** — automatically used
//!    whenever no external Jaguar ROMs are present (or toggled live via `N`), providing 90
//!    (`Banks A–J × 1–9`) software-rendered presets with zero external binary blobs.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::app::{Mod4WinApp, UiSharedState, WindowKind};
use super::avs::AvsEngine;
use super::ini_config::Mod4WinIniConfig;
use super::jaguar::JaguarVm;
use super::jaguar::jerry::JagButton;
use super::jaguar::op::{MAX_FB_HEIGHT, MAX_FB_WIDTH};
use super::live_audio::VlmAudioPipe;
use super::modern_skin::{draw_modern_hw_btn, draw_modern_lcd_box, draw_modern_window_shell};
use super::widgets::{draw_frame_3d_1px, fill_rect};
use super::winit::event::MouseButton;
use super::winit::event_loop::ActiveEventLoop;
#[cfg(not(feature = "retro-win32"))]
use super::winit::window::Fullscreen;
use super::winit::window::Window;

/// Window dimensions sized so the native `352 × 240` raster fits 1:1 without downscaling.
pub const VLM_CLASSIC_WIN_W: u32 = 376;
pub const VLM_CLASSIC_WIN_H: u32 = 288;
pub const VLM_MODERN_WIN_W: u32 = 392;
pub const VLM_MODERN_WIN_H: u32 = 298;

/// Dedicated `4:3` line-doubled (`2 × 240p = 480p`) virtual raster used in borderless fullscreen
/// (`pixels::ScalingMode::Fill` preserves buffer aspect ratio, giving exact 4:3 CRT pillarbox + `480p` scanlines).
pub const VLM_FULLSCREEN_W: u32 = 640;
pub const VLM_FULLSCREEN_H: u32 = 480;

/// Exact crystal-derived NTSC field period (`442,780 / 26,590,906 Hz` = `16,651,557 ns` ≈ `60.0544 Hz`).
const NTSC_FIELD_NS: u64 = 16_651_557;

/// Stack-allocated ASCII buffer avoiding per-frame `String` heap allocations in 60 Hz HUD redraws.
struct StackStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackStr<N> {
    #[inline]
    const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    #[inline]
    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> std::fmt::Write for StackStr<N> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        for &b in s.as_bytes() {
            if self.len >= N {
                break;
            }
            self.buf[self.len] = if b.is_ascii() { b } else { b'?' };
            self.len += 1;
        }
        Ok(())
    }
}

const ALL_JAG_BTNS: [JagButton; 21] = [
    JagButton::Up,
    JagButton::Down,
    JagButton::Left,
    JagButton::Right,
    JagButton::Star,
    JagButton::Num7,
    JagButton::Num4,
    JagButton::Num1,
    JagButton::Num0,
    JagButton::Num8,
    JagButton::Num5,
    JagButton::Num2,
    JagButton::Hash,
    JagButton::Num9,
    JagButton::Num6,
    JagButton::Num3,
    JagButton::A,
    JagButton::B,
    JagButton::C,
    JagButton::Option,
    JagButton::Pause,
];

enum JaguarCmd {
    Boot {
        with_intro: bool,
        preset: (u8, u8),
    },
    SelectPreset(u8, u8),
    PulseButton(JagButton, u8),
    RescanBios,
}

struct JaguarControl {
    running: bool,
    shutdown: bool,
    auto_cycle: bool,
    has_bios: bool,
    is_in_intro: bool,
    vlm_started: bool,
    is_editing: bool,
    bank_and_effect: (usize, usize),
    cmds: VecDeque<JaguarCmd>,
}

struct JaguarFrameSnapshot {
    rgba: Box<[u8]>,
    width: usize,
    height: usize,
}

/// Dedicated background emulation thread for `JaguarVm`.
///
/// Decouples 26.59 MHz M68000 + Tom GPU + Jerry DSP execution completely from GUI rasterization
/// and Wayland/DX12/RDP swapchain `Present()` latency so Jaguar BIOS Intro audio and 60 Hz VLM
/// synthesis run crystal-locked with zero audio underruns — while parking at `0.0%` CPU on a
/// `Condvar` whenever the VLM window is closed or switched to built-in AVS mode.
pub struct JaguarWorker {
    ctrl: Arc<(Mutex<JaguarControl>, Condvar)>,
    frame: Arc<Mutex<JaguarFrameSnapshot>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl JaguarWorker {
    fn spawn(mut vm: JaguarVm, pipe: Arc<VlmAudioPipe>, preset: (u8, u8), auto_cycle: bool) -> Self {
        vm.initial_preset = preset;
        for _ in 0..22 {
            vm.step_frame();
        }
        let has_bios = vm.has_bios();
        let (init_src, _stride, init_w, init_h) = vm.frame_rgba();
        let mut rgba = vec![0u8; MAX_FB_WIDTH * MAX_FB_HEIGHT * 4].into_boxed_slice();
        let copy_bytes = (init_h * MAX_FB_WIDTH * 4).min(rgba.len()).min(init_src.len());
        rgba[..copy_bytes].copy_from_slice(&init_src[..copy_bytes]);

        let frame = Arc::new(Mutex::new(JaguarFrameSnapshot {
            rgba,
            width: init_w.max(1),
            height: init_h.max(1),
        }));
        let ctrl = Arc::new((
            Mutex::new(JaguarControl {
                running: false,
                shutdown: false,
                auto_cycle,
                has_bios,
                is_in_intro: false,
                vlm_started: vm.vlm_started(),
                is_editing: false,
                bank_and_effect: (preset.0 as usize, preset.1 as usize),
                cmds: VecDeque::with_capacity(16),
            }),
            Condvar::new(),
        ));

        let ctrl_th = Arc::clone(&ctrl);
        let frame_th = Arc::clone(&frame);
        let thread = std::thread::Builder::new()
            .name("mod4win-vlm".into())
            .spawn(move || {
                Self::worker_loop(vm, pipe, ctrl_th, frame_th);
            })
            .ok();

        Self {
            ctrl,
            frame,
            thread,
        }
    }

    fn worker_loop(
        mut vm: JaguarVm,
        pipe: Arc<VlmAudioPipe>,
        ctrl: Arc<(Mutex<JaguarControl>, Condvar)>,
        frame: Arc<Mutex<JaguarFrameSnapshot>>,
    ) {
        #[cfg(target_os = "linux")]
        {
            unsafe extern "C" {
                fn setpriority(which: std::ffi::c_int, who: u32, prio: std::ffi::c_int) -> std::ffi::c_int;
            }
            // On Linux NPTL, `setpriority(PRIO_PROCESS, 0, -15)` sets `nice -15` on the calling thread (`current`),
            // keeping the 60.05 Hz Jaguar synthesizer ahead of background browser threads (`nice -8`) without
            // starving single-core CFS systems.
            unsafe {
                let _ = setpriority(0, 0, -15);
            }
        }

        let mut next_deadline: Option<Instant> = None;
        let mut pending_preset: Option<(usize, usize)> = None;
        let mut button_hold_frames = [0u8; 21];
        let mut auto_cycle_frames: u32 = 0;
        let mut was_mod_playing = false;
        let mut attract_phase: f64 = 0.0;
        let mut rx_scratch = Vec::with_capacity(1024);
        let mut attract_scratch = Vec::with_capacity(735);
        let mut intro_tx_scratch = Vec::with_capacity(4096);
        let mut local_cmds = Vec::with_capacity(8);

        let publish_frame = |vm: &JaguarVm, frame_mtx: &Mutex<JaguarFrameSnapshot>| {
            let (src, _stride, w, h) = vm.frame_rgba();
            let copy_len = (h * MAX_FB_WIDTH * 4).min(src.len());
            if let Ok(mut dst) = frame_mtx.lock() {
                let n = copy_len.min(dst.rgba.len());
                dst.rgba[..n].copy_from_slice(&src[..n]);
                dst.width = w.max(1);
                dst.height = h.max(1);
            }
        };

        loop {
            let auto_cycle_now = {
                let (lock, cvar) = &*ctrl;
                let mut g = lock.lock().unwrap();
                while !g.shutdown && !g.running && g.cmds.is_empty() {
                    next_deadline = None;
                    g = cvar.wait(g).unwrap();
                }
                if g.shutdown {
                    pipe.intro_active.store(false, Ordering::Release);
                    return;
                }
                if g.cmds.is_empty()
                    && let Some(dl) = next_deadline
                {
                    let now = Instant::now();
                    if dl > now {
                        let (g2, _) = cvar.wait_timeout(g, dl - now).unwrap();
                        g = g2;
                    }
                }
                if g.shutdown {
                    pipe.intro_active.store(false, Ordering::Release);
                    return;
                }
                while let Some(c) = g.cmds.pop_front() {
                    local_cmds.push(c);
                }
                if !g.running && local_cmds.is_empty() {
                    continue;
                }
                g.auto_cycle
            };

            let mut just_booted_intro = false;
            for cmd in local_cmds.drain(..) {
                match cmd {
                    JaguarCmd::RescanBios => {
                        if !vm.has_bios()
                            && let Some(mut fresh) = JaguarVm::try_discover()
                        {
                            fresh.initial_preset = vm.initial_preset;
                            vm = fresh;
                            if let Ok(mut g) = ctrl.0.lock() {
                                g.has_bios = vm.has_bios();
                            }
                        }
                    }
                    JaguarCmd::Boot { with_intro, preset } => {
                        vm.initial_preset = preset;
                        vm.clear_buttons();
                        vm.clear_live_pcm();
                        button_hold_frames = [0; 21];
                        auto_cycle_frames = 0;
                        pending_preset = Some((preset.0 as usize, preset.1 as usize));
                        pipe.clear_intro_tx();
                        if with_intro && vm.has_bios() {
                            vm.boot_with_intro();
                            pipe.intro_active.store(true, Ordering::Release);
                            just_booted_intro = true;
                        } else {
                            vm.boot_direct_vlm();
                            pipe.intro_active.store(false, Ordering::Release);
                        }
                        next_deadline = Some(Instant::now());
                    }
                    JaguarCmd::SelectPreset(b, s) => {
                        vm.initial_preset = (b, s);
                        auto_cycle_frames = 0;
                        if vm.vlm_started() {
                            vm.select_preset(b as usize, s as usize);
                            pending_preset = None;
                        } else {
                            pending_preset = Some((b as usize, s as usize));
                        }
                    }
                    JaguarCmd::PulseButton(btn, hold) => {
                        let idx = btn as usize;
                        button_hold_frames[idx] = button_hold_frames[idx].max(hold.max(1));
                        vm.set_button(btn, true);
                    }
                }
            }

            let is_running = ctrl.0.lock().map(|g| g.running).unwrap_or(false);
            if !is_running {
                publish_frame(&vm, &frame);
                if let Ok(mut g) = ctrl.0.lock() {
                    g.is_in_intro = vm.is_in_intro();
                    g.vlm_started = vm.vlm_started();
                    g.is_editing = vm.is_editing();
                }
                continue;
            }

            let mod_playing = pipe.mod_playing.load(Ordering::Relaxed);
            let active_or_paused = pipe.mod_active_or_paused.load(Ordering::Relaxed);
            let out_rate = pipe.output_sample_rate.load(Ordering::Relaxed).max(8_000);

            // Smart Mid-Intro Cutover: immediately abort startup sound and jump into live VLM-1!
            if active_or_paused && vm.is_in_intro() {
                pipe.clear_intro_tx();
                vm.boot_direct_vlm();
                just_booted_intro = false;
            }

            let started_playing = mod_playing && !was_mod_playing;
            was_mod_playing = mod_playing;

            rx_scratch.clear();
            if let Ok(mut q) = pipe.queues.lock() {
                if mod_playing {
                    while let Some(pair) = q.rx_pcm.pop_front() {
                        rx_scratch.push(pair);
                    }
                } else {
                    q.rx_pcm.clear();
                }
            }
            if mod_playing {
                if started_playing {
                    vm.clear_live_pcm();
                }
                if !rx_scratch.is_empty() {
                    vm.push_live_pcm(&rx_scratch);
                }
            }

            // Pre-roll 12 fields (~145 ms of post-SMODE audio) right on intro boot so `cpal`
            // starts with a comfortable ~62 ms jitter cushion above `prebuf_min` (~83 ms)!
            let steps = if just_booted_intro { 12usize } else { 1usize };
            intro_tx_scratch.clear();

            for _ in 0..steps {
                if !mod_playing && !vm.is_in_intro() {
                    attract_scratch.clear();
                    let ph0 = attract_phase;
                    for i in 0..735 {
                        let t = ph0 + (i as f64) * (1.0 / 44_100.0);
                        let env = 0.55 + 0.45 * (t * 1.35).sin();
                        let bass = (t * std::f64::consts::TAU * 82.0).sin() * 9_500.0 * env;
                        let mid = (t * std::f64::consts::TAU * 392.0).sin() * 6_200.0 * env;
                        let high = (t * std::f64::consts::TAU * 3_300.0).sin() * 4_200.0 * env;
                        let l = (bass + mid + high) as i16;
                        let r = (bass - mid + high) as i16;
                        attract_scratch.push((l, r));
                    }
                    attract_phase = (ph0 + 735.0 / 44_100.0) % (3600.0 * std::f64::consts::TAU);
                    vm.push_live_pcm(&attract_scratch);
                }

                for (i, &btn) in ALL_JAG_BTNS.iter().enumerate() {
                    if button_hold_frames[i] > 0 {
                        button_hold_frames[i] -= 1;
                        if button_hold_frames[i] == 0 {
                            vm.set_button(btn, false);
                        }
                    }
                }

                vm.step_frame();
                if let Some((b, s)) = pending_preset
                    && vm.vlm_started()
                {
                    vm.select_preset(b, s);
                    pending_preset = None;
                }
                if vm.is_in_intro() && !mod_playing && !active_or_paused {
                    vm.drain_intro_audio(out_rate, &mut intro_tx_scratch);
                } else {
                    vm.drain_intro_audio(out_rate, &mut Vec::new());
                }

                if auto_cycle_now && mod_playing && vm.vlm_started() && !vm.is_editing() {
                    auto_cycle_frames += 1;
                    if auto_cycle_frames >= 600 {
                        auto_cycle_frames = 0;
                        // Cycle strictly through the 72 music-reactive VLM-1 presets (Banks 1-8,
                        // effects 1-9), skipping non-audio Bank 9 (ambient/starfields) and Secret
                        // Bank 10 (procedural). Both remain manually selectable anytime.
                        let (cb, cs) = vm.current_bank_and_effect();
                        let next = if cb >= 8 {
                            0
                        } else {
                            let flat = (cb as i32) * 9 + ((cs as i32) - 1);
                            (flat + 1).rem_euclid(72)
                        };
                        vm.select_preset((next / 9) as usize, ((next % 9) + 1) as usize);
                    }
                }
            }

            let in_intro_now = vm.is_in_intro();
            pipe.intro_active
                .store(in_intro_now && !active_or_paused, Ordering::Release);
            if !intro_tx_scratch.is_empty()
                && !active_or_paused
                && let Ok(mut q) = pipe.queues.lock()
            {
                for &pair in &intro_tx_scratch {
                    if q.intro_tx_pcm.len() >= 32768 {
                        q.intro_tx_pcm.pop_front();
                    }
                    q.intro_tx_pcm.push_back(pair);
                }
            }

            publish_frame(&vm, &frame);
            if let Ok(mut g) = ctrl.0.lock() {
                g.has_bios = vm.has_bios();
                g.is_in_intro = in_intro_now;
                g.vlm_started = vm.vlm_started();
                g.is_editing = vm.is_editing();
                if vm.vlm_started() && pending_preset.is_none() {
                    g.bank_and_effect = vm.current_bank_and_effect();
                }
            }

            let field_dur = vm.last_field_duration();
            let now = Instant::now();
            next_deadline = Some(if just_booted_intro {
                now + field_dur
            } else if let Some(dl) = next_deadline {
                let next = dl + field_dur;
                if now.saturating_duration_since(next) > Duration::from_millis(100) {
                    // Resync immediately (`now`, NOT `now + field_dur`) so a transient OS stall
                    // never injects a 16.6 ms dead sleep while catching up!
                    now
                } else {
                    next
                }
            } else {
                now + field_dur
            });
        }
    }

    fn set_running(&self, running: bool) {
        let (lock, cvar) = &*self.ctrl;
        if let Ok(mut g) = lock.lock() {
            g.running = running;
            cvar.notify_one();
        }
    }

    fn set_auto_cycle(&self, auto_cycle: bool) {
        if let Ok(mut g) = self.ctrl.0.lock() {
            g.auto_cycle = auto_cycle;
        }
    }

    fn has_bios(&self) -> bool {
        self.ctrl.0.lock().map(|g| g.has_bios).unwrap_or(false)
    }

    fn is_in_intro(&self) -> bool {
        self.ctrl.0.lock().map(|g| g.is_in_intro).unwrap_or(false)
    }

    fn is_editing(&self) -> bool {
        self.ctrl.0.lock().map(|g| g.is_editing).unwrap_or(false)
    }

    fn bank_and_effect(&self) -> Option<(usize, usize)> {
        let g = self.ctrl.0.lock().ok()?;
        if g.vlm_started && !g.is_in_intro {
            Some(g.bank_and_effect)
        } else {
            None
        }
    }

    fn boot(&self, with_intro: bool, preset: (u8, u8), rescan_bios: bool) {
        let (lock, cvar) = &*self.ctrl;
        if let Ok(mut g) = lock.lock() {
            if rescan_bios && !g.has_bios {
                g.cmds.push_back(JaguarCmd::RescanBios);
            }
            let effective_intro = with_intro && g.has_bios;
            g.is_in_intro = effective_intro;
            g.vlm_started = !effective_intro;
            g.is_editing = false;
            g.bank_and_effect = (preset.0 as usize, preset.1 as usize);
            g.running = true;
            g.cmds.push_back(JaguarCmd::Boot {
                with_intro,
                preset,
            });
            cvar.notify_one();
        }
    }

    fn select_preset(&self, b: u8, s: u8) {
        let (lock, cvar) = &*self.ctrl;
        if let Ok(mut g) = lock.lock() {
            g.bank_and_effect = (b as usize, s as usize);
            g.cmds.push_back(JaguarCmd::SelectPreset(b, s));
            cvar.notify_one();
        }
    }

    fn pulse_button(&self, btn: JagButton, hold: u8) {
        let (lock, cvar) = &*self.ctrl;
        if let Ok(mut g) = lock.lock() {
            g.cmds.push_back(JaguarCmd::PulseButton(btn, hold));
            cvar.notify_one();
        }
    }
}

impl Drop for JaguarWorker {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.ctrl;
            if let Ok(mut g) = lock.lock() {
                g.shutdown = true;
                g.running = false;
                cvar.notify_all();
            }
        }
        if let Some(th) = self.thread.take() {
            let _ = th.join();
        }
    }
}

pub struct VlmState {
    pub jaguar_worker: Option<JaguarWorker>,
    pub avs: Option<AvsEngine>,
    pub vlm_pipe: Arc<VlmAudioPipe>,
    discovered_once: bool,
    saved_preset: (u8, u8), // (bank 0..=9, sub 1..=9)
    explicit_auto_cycle: Option<bool>,
    avs_bank_shadow: usize,
    avs_sub_shadow: usize,
    pub force_avs: bool,
    pub fullscreen: bool,
    pub auto_cycle: bool,
    pub crt_scanlines: bool,
    pub show_osd_always: bool,
    pub custom_size: Option<(u32, u32)>,
    pub osd_until: Instant,

    last_step_instant: Option<Instant>,
    accum_ns: u64,
    auto_cycle_frames: u32,
    pending_preset: Option<(usize, usize)>,
    was_in_intro_ui: bool,
    rx_scratch: Vec<(i16, i16)>,
}

impl Default for VlmState {
    fn default() -> Self {
        Self::new()
    }
}

impl VlmState {
    /// Lightweight zero-I/O constructor — neither `JaguarVm` ROM discovery nor `AvsEngine`
    /// framebuffer allocation runs until the user actually opens the VLM window!
    pub fn new() -> Self {
        Self::with_pipe(Arc::new(VlmAudioPipe::new()))
    }

    pub fn with_pipe(vlm_pipe: Arc<VlmAudioPipe>) -> Self {
        Self {
            jaguar_worker: None,
            avs: None,
            vlm_pipe,
            discovered_once: false,
            saved_preset: (0, 4),
            explicit_auto_cycle: None,
            avs_bank_shadow: 0,
            avs_sub_shadow: 3,
            force_avs: false,
            fullscreen: false,
            auto_cycle: false,
            crt_scanlines: true,
            show_osd_always: false,
            custom_size: None,
            osd_until: Instant::now() + Duration::from_secs(3),
            last_step_instant: None,
            accum_ns: 0,
            auto_cycle_frames: 0,
            pending_preset: None,
            was_in_intro_ui: false,
            rx_scratch: Vec::new(),
        }
    }

    pub fn from_ini(ini: &Mod4WinIniConfig) -> Self {
        Self::from_ini_with_pipe(ini, Arc::new(VlmAudioPipe::new()))
    }

    pub fn from_ini_with_pipe(ini: &Mod4WinIniConfig, vlm_pipe: Arc<VlmAudioPipe>) -> Self {
        let mut s = Self::with_pipe(vlm_pipe);
        let bank = ini.vlm_bank.min(9);
        let sub = ini.vlm_sub.clamp(1, 9);
        s.saved_preset = (bank, sub);
        s.avs_bank_shadow = bank as usize;
        s.avs_sub_shadow = (sub as usize).saturating_sub(1);
        s.explicit_auto_cycle = ini.vlm_auto_cycle;
        s.auto_cycle = ini.vlm_auto_cycle.unwrap_or(false);
        s.crt_scanlines = ini.vlm_crt_scanlines;
        s.force_avs = ini.vlm_force_avs;
        if ini.vlm_width >= 260 && ini.vlm_height >= 210 {
            s.custom_size = Some((
                ini.vlm_width.clamp(260, 1920),
                ini.vlm_height.clamp(210, 1440),
            ));
        }
        s
    }

    pub fn sync_to_ini(&self, ini: &mut Mod4WinIniConfig) {
        let (b, s) = if self.discovered_once && !self.is_in_intro() {
            self.effective_bank_and_effect()
        } else {
            (self.saved_preset.0 as usize, self.saved_preset.1 as usize)
        };
        ini.vlm_bank = b.min(9) as u8;
        ini.vlm_sub = s.clamp(1, 9) as u8;
        ini.vlm_auto_cycle = self.explicit_auto_cycle;
        ini.vlm_crt_scanlines = self.crt_scanlines;
        ini.vlm_force_avs = self.force_avs;
        if let Some((cw, ch)) = self.custom_size {
            ini.vlm_width = cw.clamp(260, 1920);
            ini.vlm_height = ch.clamp(210, 1440);
        } else {
            ini.vlm_width = 0;
            ini.vlm_height = 0;
        }
    }

    /// Lazily performs one-time ROM discovery on first VLM interaction.
    pub fn ensure_initialized(&mut self) {
        if !self.discovered_once {
            self.discovered_once = true;
            if let Some(vm) = JaguarVm::try_discover() {
                if let Some(ac) = self.explicit_auto_cycle {
                    self.auto_cycle = ac;
                }
                self.jaguar_worker = Some(JaguarWorker::spawn(
                    vm,
                    Arc::clone(&self.vlm_pipe),
                    self.saved_preset,
                    self.auto_cycle,
                ));
            } else {
                self.auto_cycle = self.explicit_auto_cycle.unwrap_or(true);
            }
        }
    }

    /// Lazily initializes and pre-warms the built-in Open-Source AVS engine when needed.
    pub fn ensure_avs(&mut self) -> &mut AvsEngine {
        let bank = self.avs_bank_shadow;
        let sub = self.avs_sub_shadow;
        self.avs.get_or_insert_with(|| {
            let mut avs = AvsEngine::new();
            avs.select_preset(bank, sub);
            for _ in 0..10 {
                avs.step_frame(false);
            }
            avs
        })
    }

    #[inline]
    pub fn using_jaguar(&self) -> bool {
        self.jaguar_worker.is_some() && !self.force_avs
    }

    #[inline]
    pub fn is_in_intro(&self) -> bool {
        if self.using_jaguar()
            && let Some(ref w) = self.jaguar_worker
        {
            w.is_in_intro()
        } else {
            false
        }
    }

    #[inline]
    pub fn is_editing(&self) -> bool {
        if self.using_jaguar()
            && let Some(ref w) = self.jaguar_worker
        {
            w.is_editing()
        } else {
            false
        }
    }

    #[inline]
    pub fn touch_osd(&mut self) {
        self.osd_until = Instant::now() + Duration::from_millis(2600);
    }

    /// Parks the background `JaguarWorker` thread (`0.0%` CPU) when the VLM window closes.
    pub fn on_window_closed(&mut self) {
        self.last_step_instant = None;
        self.was_in_intro_ui = false;
        if let Some(ref w) = self.jaguar_worker {
            w.set_running(false);
        }
    }

    /// Invoked whenever the VLM window is opened.
    /// Re-checks disk for newly dropped `jagcd.rom` / `jagbios.bin` if not yet loaded,
    /// and plays the Jaguar Startup Intro (+ audio) ONLY when playback is genuinely stopped
    /// (`allow_intro == true`, i.e. neither playing nor paused)!
    pub fn on_window_opened(&mut self, mod_playing: bool, allow_intro: bool) {
        self.ensure_initialized();
        // Also re-scan if the user initially opened VLM without ROMs (or with only `jagcd.rom`)
        // and later dropped `[BIOS]_Atari_Jaguar_(World).j64` / `jagbios.bin` into the ROM folder!
        if self.jaguar_worker.is_none()
            && let Some(vm) = JaguarVm::try_discover()
        {
            self.jaguar_worker = Some(JaguarWorker::spawn(
                vm,
                Arc::clone(&self.vlm_pipe),
                self.saved_preset,
                self.auto_cycle,
            ));
        } else if self
            .jaguar_worker
            .as_ref()
            .is_some_and(|w| !w.has_bios())
            && let Some(vm) = JaguarVm::try_discover()
            && vm.has_bios()
        {
            self.jaguar_worker = Some(JaguarWorker::spawn(
                vm,
                Arc::clone(&self.vlm_pipe),
                self.saved_preset,
                self.auto_cycle,
            ));
        }

        self.last_step_instant = None;
        self.accum_ns = 0;
        self.auto_cycle_frames = 0;
        self.pending_preset = Some((self.saved_preset.0 as usize, self.saved_preset.1 as usize));
        if let Some(ref mut avs) = self.avs {
            avs.select_preset(
                self.saved_preset.0 as usize,
                (self.saved_preset.1 as usize).saturating_sub(1),
            );
            avs.clear_live_pcm();
        }

        if self.using_jaguar() {
            if let Some(ref w) = self.jaguar_worker {
                w.set_auto_cycle(self.auto_cycle);
                let run_intro = allow_intro && !mod_playing && w.has_bios();
                w.boot(run_intro, self.saved_preset, false);
                self.was_in_intro_ui = run_intro;
                if !run_intro {
                    self.touch_osd();
                }
            }
        } else {
            if let Some(ref w) = self.jaguar_worker {
                w.set_running(false);
            }
            self.was_in_intro_ui = false;
            self.ensure_avs();
            self.touch_osd();
        }
    }

    /// Manually re-trigger the Jaguar Startup Intro (`R` key), only when playback is stopped.
    pub fn trigger_jagcd_intro(&mut self, allow_intro: bool) {
        self.ensure_initialized();
        if !allow_intro {
            self.touch_osd();
            return;
        }
        if !self.using_jaguar() {
            self.ensure_avs().trigger_strobe();
            self.touch_osd();
            return;
        }
        self.on_window_opened(false, true);
    }

    #[inline]
    fn write_bank_code(&self, out: &mut StackStr<16>) {
        if self.is_in_intro() {
            let _ = out.write_str("BOOT");
            return;
        }
        let (bank, eff) = self.effective_bank_and_effect();
        let letter = (b'A' + (bank.min(9) as u8)) as char;
        let _ = write!(out, "{}-{} ({}{})", bank + 1, eff, letter, eff);
    }

    #[inline]
    pub fn bank_code(&self) -> String {
        let mut s = StackStr::<16>::new();
        self.write_bank_code(&mut s);
        s.as_str().to_owned()
    }

    #[inline]
    pub fn effective_bank_and_effect(&self) -> (usize, usize) {
        if self.using_jaguar() {
            if let Some(target) = self.pending_preset {
                target
            } else if let Some(ref w) = self.jaguar_worker
                && let Some(be) = w.bank_and_effect()
            {
                be
            } else {
                (self.saved_preset.0 as usize, self.saved_preset.1 as usize)
            }
        } else if let Some(ref avs) = self.avs {
            (avs.bank, avs.sub + 1)
        } else {
            (self.avs_bank_shadow, self.avs_sub_shadow + 1)
        }
    }

    #[inline]
    pub fn avs_preset_title(&self) -> &'static str {
        if let Some(ref avs) = self.avs {
            avs.preset_title()
        } else {
            AvsEngine::preset_title_for(self.avs_bank_shadow)
        }
    }

    pub fn select_bank_and_sub(&mut self, bank: usize, sub: usize) {
        self.ensure_initialized();
        let b = bank.min(9);
        let s = sub.clamp(1, 9);
        self.saved_preset = (b as u8, s as u8);
        self.avs_bank_shadow = b;
        self.avs_sub_shadow = s - 1;
        self.pending_preset = None;
        if let Some(ref mut avs) = self.avs {
            avs.select_preset(b, s - 1);
        }
        let using_jag = self.using_jaguar();
        if let Some(ref w) = self.jaguar_worker {
            w.set_auto_cycle(self.auto_cycle);
            w.select_preset(b as u8, s as u8);
        }
        if !using_jag {
            self.ensure_avs().select_preset(b, s - 1);
        }
        self.auto_cycle_frames = 0;
        self.touch_osd();
    }

    pub fn select_bank(&mut self, bank_0_to_9: u8) {
        self.auto_cycle = false;
        self.explicit_auto_cycle = Some(false);
        let (_, cur_eff) = self.effective_bank_and_effect();
        self.select_bank_and_sub(bank_0_to_9 as usize, cur_eff);
    }

    pub fn select_sub(&mut self, sub_0_to_8: u8) {
        self.auto_cycle = false;
        self.explicit_auto_cycle = Some(false);
        let (cur_bank, _) = self.effective_bank_and_effect();
        self.select_bank_and_sub(cur_bank, (sub_0_to_8 as usize) + 1);
    }

    /// Steps across all 81 main presets (`Banks 1..9 × 1..9`), or all 90 (`1..10`) if in Bank 10 / AVS.
    pub fn step_preset(&mut self, delta: i32) {
        self.ensure_initialized();
        let (cur_b, cur_s) = self.effective_bank_and_effect();
        let total = if !self.using_jaguar() || cur_b >= 9 {
            90i32
        } else {
            81i32
        };
        let flat = (cur_b as i32) * 9 + ((cur_s as i32) - 1);
        let next = (flat + delta).rem_euclid(total);
        self.select_bank_and_sub((next / 9) as usize, ((next % 9) + 1) as usize);
    }

    pub fn toggle_auto(&mut self) {
        self.auto_cycle = !self.auto_cycle;
        self.explicit_auto_cycle = Some(self.auto_cycle);
        self.auto_cycle_frames = 0;
        if let Some(ref w) = self.jaguar_worker {
            w.set_auto_cycle(self.auto_cycle);
        }
        self.touch_osd();
    }

    /// Toggle between authentic Atari Jaguar `VLM-1` (when `jagcd.rom` is installed) and built-in Winamp AVS (`N` key).
    pub fn toggle_engine_mode(&mut self) {
        let had_jaguar = self.jaguar_worker.is_some();
        if !had_jaguar {
            self.discovered_once = true;
            if let Some(vm) = JaguarVm::try_discover() {
                self.jaguar_worker = Some(JaguarWorker::spawn(
                    vm,
                    Arc::clone(&self.vlm_pipe),
                    self.saved_preset,
                    self.auto_cycle,
                ));
            }
        }
        if self.jaguar_worker.is_some() {
            if !had_jaguar {
                self.force_avs = false;
            } else {
                self.force_avs = !self.force_avs;
            }
        }
        self.auto_cycle_frames = 0;
        let (sb, ss) = (self.saved_preset.0 as usize, self.saved_preset.1 as usize);
        if let Some(ref w) = self.jaguar_worker {
            if self.force_avs {
                self.vlm_pipe.clear_intro_tx();
                w.set_running(false);
            } else {
                w.set_auto_cycle(self.auto_cycle);
                w.select_preset(sb as u8, ss as u8);
                w.set_running(true);
            }
        }
        if !self.using_jaguar() {
            let avs = self.ensure_avs();
            avs.select_preset(sb, ss.saturating_sub(1));
            avs.clear_live_pcm();
        }
        self.touch_osd();
    }

    /// Pulse a native Jaguar controller button (`C` = Strobe, `Pause` = Editor, `Option`, D-Pad)
    /// or trigger the AVS strobe/hue flip when running in built-in AVS mode.
    pub fn pulse_button(&mut self, btn: JagButton, hold_frames: u8) {
        self.ensure_initialized();
        if self.using_jaguar() {
            if let Some(ref w) = self.jaguar_worker {
                w.pulse_button(btn, hold_frames);
            }
        } else if btn == JagButton::C {
            self.ensure_avs().trigger_strobe();
        }
    }

    /// Blits the active engine's RGBA8888 output (`JaguarWorker` or `AvsEngine`) into `(vx, vy, vw, vh)`
    /// of `dst_rgba`, preserving 4:3 aspect ratio in fullscreen with optional CRT scanlines.
    pub fn blit_to_rgba(
        &self,
        dst_rgba: &mut [u8],
        dst_w: u32,
        dst_h: u32,
        vx: i32,
        vy: i32,
        vw: u32,
        vh: u32,
    ) {
        if vw == 0 || vh == 0 || dst_w == 0 || dst_h == 0 {
            return;
        }
        if self.using_jaguar()
            && let Some(ref w) = self.jaguar_worker
            && let Ok(snap) = w.frame.lock()
        {
            Self::blit_raw_rgba(
                &snap.rgba,
                MAX_FB_WIDTH,
                snap.width,
                snap.height,
                self.fullscreen,
                self.crt_scanlines,
                dst_rgba,
                dst_w,
                dst_h,
                vx,
                vy,
                vw,
                vh,
            );
            return;
        }
        if let Some(ref avs) = self.avs {
            let (src_rgba, src_stride, src_w, src_h) = avs.frame_rgba();
            Self::blit_raw_rgba(
                src_rgba,
                src_stride,
                src_w,
                src_h,
                self.fullscreen,
                self.crt_scanlines,
                dst_rgba,
                dst_w,
                dst_h,
                vx,
                vy,
                vw,
                vh,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_raw_rgba(
        src_rgba: &[u8],
        src_stride: usize,
        src_w: usize,
        src_h: usize,
        fullscreen: bool,
        crt_scanlines: bool,
        dst_rgba: &mut [u8],
        dst_w: u32,
        dst_h: u32,
        vx: i32,
        vy: i32,
        vw: u32,
        vh: u32,
    ) {
        if src_w == 0 || src_h == 0 {
            return;
        }

        let (rx, ry, rw, rh) = if fullscreen && dst_w * 3 != dst_h * 4 {
            let target_w_from_h = (vh * 4) / 3;
            if target_w_from_h <= vw {
                let pad_x = ((vw - target_w_from_h) / 2) as i32;
                (vx + pad_x, vy, target_w_from_h.max(1), vh)
            } else {
                let target_h = ((vw * 3) / 4).max(1);
                let pad_y = ((vh - target_h) / 2) as i32;
                (vx, vy + pad_y, vw, target_h)
            }
        } else if !fullscreen && (vw * 15 > vh * 25 || vh * 22 > vw * 17) {
            let target_w_from_h = (vh * 22) / 15;
            if target_w_from_h <= vw {
                let pad_x = ((vw - target_w_from_h) / 2) as i32;
                (vx + pad_x, vy, target_w_from_h.max(1), vh)
            } else {
                let target_h = ((vw * 15) / 22).max(1);
                let pad_y = ((vh - target_h) / 2) as i32;
                (vx, vy + pad_y, vw, target_h)
            }
        } else {
            (vx, vy, vw, vh)
        };

        let scanlines = crt_scanlines && rh >= (src_h as u32) * 2;
        let x_step_fp = (((src_w as u64) << 16) / (rw as u64)).max(1);
        let y_step_fp = (((src_h as u64) << 16) / (rh as u64)).max(1);

        let mut sy_fp = 0u64;
        for dy in 0..rh as i32 {
            let py = ry + dy;
            let sy = ((sy_fp >> 16) as usize).min(src_h - 1);
            sy_fp += y_step_fp;

            if py < 0 || py >= dst_h as i32 {
                continue;
            }

            let dim_256: u32 = if scanlines && (dy & 1) == 1 {
                196
            } else {
                256
            };

            let src_row_off = sy * src_stride * 4;
            let dst_row_off = (py as usize) * (dst_w as usize) * 4;
            let mut sx_fp = 0u64;

            for dx in 0..rw as i32 {
                let px = rx + dx;
                let sx = ((sx_fp >> 16) as usize).min(src_w - 1);
                sx_fp += x_step_fp;

                if px < 0 || px >= dst_w as i32 {
                    continue;
                }
                let si = src_row_off + sx * 4;
                let di = dst_row_off + (px as usize) * 4;
                if di + 4 <= dst_rgba.len() && si + 4 <= src_rgba.len() {
                    if dim_256 == 256 {
                        dst_rgba[di..di + 4].copy_from_slice(&src_rgba[si..si + 4]);
                    } else {
                        dst_rgba[di] = (((src_rgba[si] as u32) * dim_256) >> 8) as u8;
                        dst_rgba[di + 1] = (((src_rgba[si + 1] as u32) * dim_256) >> 8) as u8;
                        dst_rgba[di + 2] = (((src_rgba[si + 2] as u32) * dim_256) >> 8) as u8;
                        dst_rgba[di + 3] = 255;
                    }
                }
            }
        }
    }
}

/// Compact built-in 5×7 vector/LCD glyph bitmap for VLM HUD & main-window button label.
pub fn mini_glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '(' => [0x06, 0x08, 0x08, 0x08, 0x08, 0x08, 0x06],
        ')' => [0x0C, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0C],
        '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        '>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
        _ => [0x00; 7],
    }
}

/// Draws text with `mini_glyph_5x7` directly into an RGBA framebuffer.
pub fn draw_vlm_osd_text(
    frame: &mut [u8],
    dw: u32,
    dh: u32,
    mut x: i32,
    y: i32,
    text: &str,
    col: [u8; 4],
) {
    for ch in text.chars() {
        let glyph = mini_glyph_5x7(ch.to_ascii_uppercase());
        for (r, &bits) in glyph.iter().enumerate() {
            let py = y + r as i32;
            if py < 0 || py >= dh as i32 {
                continue;
            }
            for c in 0..5 {
                if (bits & (1 << (4 - c))) != 0 {
                    let px = x + c;
                    if px >= 0 && px < dw as i32 {
                        let di = ((py as u32 * dw + px as u32) as usize) * 4;
                        if di + 4 <= frame.len() {
                            frame[di..di + 4].copy_from_slice(&col);
                        }
                    }
                }
            }
        }
        x += 6;
    }
}

fn draw_classic_vlm_btn(
    frame: &mut [u8],
    dw: u32,
    dh: u32,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    label: &str,
    active: bool,
) {
    let face = if active {
        [168, 176, 188, 255]
    } else {
        [192, 192, 192, 255]
    };
    fill_rect(frame, dw, dh, x, y, w, h, face);
    draw_frame_3d_1px(frame, dw, dh, x, y, w, h, active);
    let txt_w = (label.chars().count() as i32) * 6 - 1;
    let tx = x + ((w as i32 - txt_w) / 2).max(2);
    let ty = y + ((h as i32 - 7) / 2).max(1);
    let txt_col = if active {
        [0, 56, 148, 255]
    } else {
        [16, 16, 16, 255]
    };
    draw_vlm_osd_text(frame, dw, dh, tx, ty, label, txt_col);
}

impl Mod4WinApp {
    /// Syncs current VLM/AVS preset, options, and custom window size into `MOD4WIN.INI` state.
    pub(crate) fn persist_vlm_to_ini(&mut self) {
        self.vlm_state.sync_to_ini(&mut self.setup_cfg);
        if let Ok(mut st) = self.shared_state.lock() {
            self.vlm_state.sync_to_ini(&mut st.ini_config);
        }
        self.ini_save_dirty = true;
    }

    /// Advances the active visualization backend (`JaguarWorker` state sync or `AvsEngine` 60 Hz step).
    pub(crate) fn step_vlm_if_open(&mut self) {
        if !self.is_window_open(WindowKind::Vlm) {
            self.vlm_state.last_step_instant = None;
            return;
        }
        self.vlm_state.ensure_initialized();

        let (mod_playing, active_or_paused, out_rate) = {
            let mut st = self.shared_state.lock().unwrap();
            st.vlm_open = true;
            (
                st.is_playing && !st.is_paused,
                st.is_playing || st.is_paused,
                st.live_output_sample_rate.max(8_000),
            )
        };
        let pipe = &self.vlm_state.vlm_pipe;
        pipe.vlm_open.store(true, Ordering::Release);
        pipe.mod_playing.store(mod_playing, Ordering::Relaxed);
        pipe.mod_active_or_paused
            .store(active_or_paused, Ordering::Relaxed);
        pipe.output_sample_rate.store(out_rate, Ordering::Relaxed);

        let prev_saved = self.vlm_state.saved_preset;

        if self.vlm_state.using_jaguar() {
            let now_in_intro = self.vlm_state.is_in_intro();
            if self.vlm_state.was_in_intro_ui && !now_in_intro {
                self.vlm_state.touch_osd();
            }
            self.vlm_state.was_in_intro_ui = now_in_intro;

            if let Some(ref w) = self.vlm_state.jaguar_worker {
                w.set_auto_cycle(self.vlm_state.auto_cycle);
                if let Some((cb, cs)) = w.bank_and_effect() {
                    self.vlm_state.pending_preset = None;
                    self.vlm_state.saved_preset = (cb.min(9) as u8, cs.clamp(1, 9) as u8);
                    self.vlm_state.avs_bank_shadow = cb.min(9);
                    self.vlm_state.avs_sub_shadow = cs.clamp(1, 9) - 1;
                }
            }
        } else {
            // Built-in Open-Source Winamp AVS / Geiss Engine (60 Hz on UI thread — ~0.08 ms/frame)
            let now = Instant::now();
            let elapsed_ns = match self.vlm_state.last_step_instant {
                Some(prev) => (now.duration_since(prev).as_nanos() as u64).min(64_000_000),
                None => NTSC_FIELD_NS,
            };
            self.vlm_state.last_step_instant = Some(now);
            self.vlm_state.accum_ns += elapsed_ns;

            let steps_due = (self.vlm_state.accum_ns / NTSC_FIELD_NS).min(3) as u32;
            self.vlm_state.accum_ns %= NTSC_FIELD_NS;
            if steps_due == 0 {
                return;
            }

            self.vlm_state.rx_scratch.clear();
            if let Ok(mut q) = self.vlm_state.vlm_pipe.queues.lock() {
                if mod_playing {
                    while let Some(pair) = q.rx_pcm.pop_front() {
                        self.vlm_state.rx_scratch.push(pair);
                    }
                } else {
                    q.rx_pcm.clear();
                }
            }

            if mod_playing {
                let rx = std::mem::take(&mut self.vlm_state.rx_scratch);
                if !rx.is_empty() {
                    self.vlm_state.ensure_avs().push_live_pcm(&rx);
                }
                self.vlm_state.rx_scratch = rx;
            } else {
                self.vlm_state.ensure_avs().clear_live_pcm();
            }

            for _ in 0..steps_due {
                let (b, s) = {
                    let avs = self.vlm_state.ensure_avs();
                    avs.step_frame(mod_playing);
                    (avs.bank, avs.sub)
                };
                self.vlm_state.avs_bank_shadow = b;
                self.vlm_state.avs_sub_shadow = s;
                self.vlm_state.saved_preset = (b.min(9) as u8, (s + 1).clamp(1, 9) as u8);
                if self.vlm_state.auto_cycle && mod_playing {
                    self.vlm_state.auto_cycle_frames += 1;
                    if self.vlm_state.auto_cycle_frames >= 540 {
                        self.vlm_state.auto_cycle_frames = 0;
                        self.vlm_state.step_preset(1);
                    }
                }
            }
        }

        if self.vlm_state.saved_preset != prev_saved {
            self.persist_vlm_to_ini();
        }
    }

    fn draw_vlm_viewport_osd(
        &self,
        frame: &mut [u8],
        dw: u32,
        dh: u32,
        vx: i32,
        vy: i32,
    ) {
        if self.vlm_state.is_in_intro() {
            return;
        }
        let now = Instant::now();
        if !self.vlm_state.show_osd_always && now > self.vlm_state.osd_until {
            return;
        }
        let mode_tag = if self.vlm_state.is_editing() {
            "EDIT"
        } else if self.vlm_state.auto_cycle {
            "AUTO"
        } else {
            "HOLD"
        };
        let mut code = StackStr::<16>::new();
        self.vlm_state.write_bank_code(&mut code);
        let mut osd = StackStr::<64>::new();
        if self.vlm_state.using_jaguar() {
            let _ = write!(osd, "JAGUAR VLM-1  PRESET {}  [{}]", code.as_str(), mode_tag);
        } else {
            let _ = write!(
                osd,
                "AVS/GEISS  {} {}  [{}]",
                code.as_str(),
                self.vlm_state.avs_preset_title(),
                mode_tag,
            );
        }
        let box_w = (osd.len as u32) * 6 + 8;
        fill_rect(frame, dw, dh, vx + 6, vy + 6, box_w, 13, [8, 12, 18, 255]);
        draw_vlm_osd_text(
            frame,
            dw,
            dh,
            vx + 10,
            vy + 9,
            osd.as_str(),
            [96, 255, 168, 255],
        );
    }

    pub(crate) fn render_vlm_window(
        &self,
        frame: &mut [u8],
        dw: u32,
        dh: u32,
        state: &UiSharedState,
    ) {
        if self.vlm_state.fullscreen {
            fill_rect(frame, dw, dh, 0, 0, dw, dh, [0, 0, 0, 255]);
            self.vlm_state.blit_to_rgba(frame, dw, dh, 0, 0, dw, dh);
            self.draw_vlm_viewport_osd(frame, dw, dh, 8, 8);
            return;
        }

        let is_jag = self.vlm_state.using_jaguar();
        let mut code = StackStr::<16>::new();
        self.vlm_state.write_bank_code(&mut code);
        let mut title = StackStr::<64>::new();

        #[cfg(feature = "retro-win32")]
        let slot5_modern = ("Mode", is_jag);
        #[cfg(not(feature = "retro-win32"))]
        let slot5_modern = ("Full", self.vlm_state.fullscreen);

        #[cfg(feature = "retro-win32")]
        let slot5_classic = ("MODE", is_jag);
        #[cfg(not(feature = "retro-win32"))]
        let slot5_classic = ("FULL", self.vlm_state.fullscreen);

        if self.is_modern_skin(state) {
            if is_jag {
                let _ = write!(title, "Atari Jaguar VLM-1 [{}]", code.as_str());
            } else {
                let _ = write!(
                    title,
                    "MOD4WIN AVS [{} {}]",
                    code.as_str(),
                    self.vlm_state.avs_preset_title()
                );
            }
            draw_modern_window_shell(frame, dw, dh, false, title.as_str(), false, false);
            let vp_w = dw.saturating_sub(16).max(1);
            let vp_h = dh.saturating_sub(58).max(1);
            draw_modern_lcd_box(frame, dw, dh, 6, 26, vp_w + 4, vp_h + 4);
            self.vlm_state
                .blit_to_rgba(frame, dw, dh, 8, 28, vp_w, vp_h);
            self.draw_vlm_viewport_osd(frame, dw, dh, 8, 28);

            let by = (dh as i32) - 24;
            let btns = [
                ("<FX", false),
                ("FX>", false),
                ("Auto", self.vlm_state.auto_cycle),
                ("Strb", false),
                ("CRT", self.vlm_state.crt_scanlines),
                slot5_modern,
            ];
            let avail_w = (dw as i32 - 16).max(36);
            let step_x = (avail_w / 6).max(6);
            let btn_w = (step_x - 3).max(4) as u32;
            for (i, (lbl, on)) in btns.iter().enumerate() {
                let bx = 8 + (i as i32) * step_x;
                draw_modern_hw_btn(frame, dw, dh, bx, by, btn_w, 18, lbl, *on);
            }
            #[cfg(not(feature = "retro-win32"))]
            for k in 0..3i32 {
                fill_rect(
                    frame,
                    dw,
                    dh,
                    dw as i32 - 4 - k * 2,
                    dh as i32 - 4,
                    1,
                    1,
                    [116, 132, 152, 255],
                );
                fill_rect(
                    frame,
                    dw,
                    dh,
                    dw as i32 - 4,
                    dh as i32 - 4 - k * 2,
                    1,
                    1,
                    [116, 132, 152, 255],
                );
            }
        } else {
            fill_rect(frame, dw, dh, 0, 0, dw, dh, [192, 192, 192, 255]);
            draw_frame_3d_1px(frame, dw, dh, 0, 0, dw, dh, false);
            draw_frame_3d_1px(
                frame,
                dw,
                dh,
                1,
                1,
                dw.saturating_sub(2),
                dh.saturating_sub(2),
                false,
            );

            fill_rect(
                frame,
                dw,
                dh,
                4,
                4,
                dw.saturating_sub(8),
                14,
                [0, 0, 128, 255],
            );
            if is_jag {
                let _ = write!(title, "ATARI JAGUAR VLM-1 - {}", code.as_str());
            } else {
                let _ = write!(
                    title,
                    "MOD4WIN AVS - {} {}",
                    code.as_str(),
                    self.vlm_state.avs_preset_title()
                );
            }
            draw_vlm_osd_text(frame, dw, dh, 8, 8, title.as_str(), [255, 255, 255, 255]);
            draw_classic_vlm_btn(frame, dw, dh, dw as i32 - 18, 5, 13, 12, "X", false);

            let vp_w = dw.saturating_sub(24).max(1);
            let vp_h = dh.saturating_sub(48).max(1);
            draw_frame_3d_1px(frame, dw, dh, 10, 21, vp_w + 4, vp_h + 4, true);
            fill_rect(frame, dw, dh, 11, 22, vp_w + 2, vp_h + 2, [0, 0, 0, 255]);
            self.vlm_state
                .blit_to_rgba(frame, dw, dh, 12, 23, vp_w, vp_h);
            self.draw_vlm_viewport_osd(frame, dw, dh, 12, 23);

            let by = (dh as i32) - 21;
            let btns = [
                ("<FX", false),
                ("FX>", false),
                ("AUTO", self.vlm_state.auto_cycle),
                ("STRB", false),
                ("CRT", self.vlm_state.crt_scanlines),
                slot5_classic,
            ];
            let avail_w = (dw as i32 - 20).max(36);
            let step_x = (avail_w / 6).max(6);
            let btn_w = (step_x - 3).max(4) as u32;
            for (i, (lbl, on)) in btns.iter().enumerate() {
                let bx = 10 + (i as i32) * step_x;
                draw_classic_vlm_btn(frame, dw, dh, bx, by, btn_w, 16, lbl, *on);
            }
            #[cfg(not(feature = "retro-win32"))]
            for k in 0..3i32 {
                fill_rect(
                    frame,
                    dw,
                    dh,
                    dw as i32 - 4 - k * 2,
                    dh as i32 - 4,
                    1,
                    1,
                    [96, 96, 96, 255],
                );
                fill_rect(
                    frame,
                    dw,
                    dh,
                    dw as i32 - 4,
                    dh as i32 - 4 - k * 2,
                    1,
                    1,
                    [96, 96, 96, 255],
                );
            }
        }
    }

    pub(crate) fn toggle_vlm_fullscreen(&mut self, window: &Arc<Window>) {
        #[cfg(not(feature = "retro-win32"))]
        {
            self.vlm_state.fullscreen = !self.vlm_state.fullscreen;
            self.vlm_state.touch_osd();
            let enter_fs = self.vlm_state.fullscreen;
            if enter_fs {
                window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            } else {
                window.set_fullscreen(None);
            }
            let st_snap = self.shared_state.lock().unwrap().clone();
            let (ew, eh, _) = self.window_dimensions(WindowKind::Vlm, &st_snap);
            if let Some(&vlm_id) = self.kind_to_id.get(&WindowKind::Vlm)
                && let Some(surf) = self.windows.get_mut(&vlm_id)
            {
                surf.width = ew;
                surf.height = eh;
                let _ = surf.pixels.resize_buffer(ew, eh);
                surf.pixels.set_scaling_mode(super::pixels::ScalingMode::Fill);
            }
        }
        window.request_redraw();
    }

    pub(crate) fn handle_vlm_click(
        &mut self,
        _event_loop: &ActiveEventLoop,
        vx: i32,
        vy: i32,
        dw: u32,
        dh: u32,
        button: MouseButton,
        is_double_click: bool,
        window: &Arc<Window>,
    ) {
        if button == MouseButton::Right {
            if self.vlm_state.fullscreen {
                self.toggle_vlm_fullscreen(window);
            } else {
                self.pending_right_click_close = Some(WindowKind::Vlm);
            }
            return;
        }

        if self.vlm_state.fullscreen {
            if is_double_click {
                self.toggle_vlm_fullscreen(window);
            } else {
                self.vlm_state.auto_cycle = false;
                self.vlm_state.explicit_auto_cycle = Some(false);
                self.vlm_state.step_preset(1);
                self.persist_vlm_to_ini();
            }
            return;
        }

        let is_modern = {
            let st = self.shared_state.lock().unwrap();
            self.is_modern_skin(&st)
        };

        let title_h = if is_modern { 24 } else { 19 };
        if vy < title_h {
            let close_x = if is_modern {
                dw as i32 - 26
            } else {
                dw as i32 - 20
            };
            if vx >= close_x {
                self.close_window(WindowKind::Vlm);
                return;
            }
            if is_double_click {
                self.toggle_vlm_fullscreen(window);
                return;
            }
            self.request_window_drag(window);
            return;
        }

        let bar_top = (dh as i32) - if is_modern { 24 } else { 21 };
        let bar_bot = (dh as i32) - if is_modern { 6 } else { 5 };
        if (bar_top..=bar_bot).contains(&vy) {
            let left_pad = if is_modern { 8 } else { 10 };
            let avail_w = (dw as i32 - left_pad * 2).max(36);
            let step_x = (avail_w / 6).max(6);
            let btn_w = (step_x - 3).max(4);
            let rel_x = vx - left_pad;
            if rel_x >= 0 && rel_x < step_x * 6 && (rel_x % step_x) < btn_w {
                let idx = rel_x / step_x;
                match idx {
                    0 => {
                        self.vlm_state.auto_cycle = false;
                        self.vlm_state.explicit_auto_cycle = Some(false);
                        self.vlm_state.step_preset(-1);
                        self.persist_vlm_to_ini();
                    }
                    1 => {
                        self.vlm_state.auto_cycle = false;
                        self.vlm_state.explicit_auto_cycle = Some(false);
                        self.vlm_state.step_preset(1);
                        self.persist_vlm_to_ini();
                    }
                    2 => {
                        self.vlm_state.toggle_auto();
                        self.persist_vlm_to_ini();
                    }
                    3 => {
                        self.vlm_state.pulse_button(JagButton::C, 4);
                        self.vlm_state.touch_osd();
                    }
                    4 => {
                        self.vlm_state.crt_scanlines = !self.vlm_state.crt_scanlines;
                        self.vlm_state.touch_osd();
                        self.persist_vlm_to_ini();
                    }
                    5 => {
                        #[cfg(feature = "retro-win32")]
                        {
                            self.vlm_state.toggle_engine_mode();
                            if !self.vlm_state.using_jaguar() {
                                self.vlm_state.vlm_pipe.clear_intro_tx();
                            }
                            self.persist_vlm_to_ini();
                        }
                        #[cfg(not(feature = "retro-win32"))]
                        {
                            self.toggle_vlm_fullscreen(window);
                        }
                    }
                    _ => {}
                }
                window.request_redraw();
            }
            return;
        }

        if is_double_click {
            self.toggle_vlm_fullscreen(window);
        } else {
            self.vlm_state.touch_osd();
            self.drag_window_if_allowed(vy, window);
        }
    }

    /// Keyboard routing when the VLM / AVS window has focus:
    /// - `A..J` = Banks `1..10` (`J` = Secret Bank 10 in Jaguar VLM-1 / Overdrive in AVS)
    /// - `1..9` = Sub-Effects `1..9`
    /// - `0` = Toggle Auto-Cycle
    /// - `X` / `Space` = Strobe Flash (`C` button in Jaguar VLM-1)
    /// - `M` / `Tab` = Jaguar `Pause` Button (Minter's built-in interactive VLM Parameter Editor!)
    /// - `L` = Jaguar `Option` Button
    /// - `N` = Switch between Atari Jaguar `VLM-1` (if `jagcd.rom` present) and Built-in `AVS`
    /// - `Z` = Toggle CRT scanlines, `O` = Pin OSD, `W` = Fullscreen
    /// - `R` = Replay Jaguar Startup Intro (only when no MOD is playing!)
    pub(crate) fn handle_vlm_char_or_key(
        &mut self,
        ch_upper: char,
        window: Option<&Arc<Window>>,
    ) -> bool {
        if self.vlm_state.is_editing() {
            match ch_upper {
                'A' => {
                    self.vlm_state.pulse_button(JagButton::A, 3);
                    return true;
                }
                'B' => {
                    self.vlm_state.pulse_button(JagButton::B, 3);
                    return true;
                }
                'C' | ' ' => {
                    self.vlm_state.pulse_button(JagButton::C, 3);
                    return true;
                }
                'M' => {
                    self.vlm_state.pulse_button(JagButton::Pause, 4);
                    self.vlm_state.touch_osd();
                    return true;
                }
                _ => {}
            }
        }

        match ch_upper {
            'A'..='J' => {
                self.vlm_state.select_bank((ch_upper as u8) - b'A');
                self.persist_vlm_to_ini();
                true
            }
            '1'..='9' => {
                self.vlm_state.select_sub((ch_upper as u8) - b'1');
                self.persist_vlm_to_ini();
                true
            }
            '0' => {
                self.vlm_state.toggle_auto();
                self.persist_vlm_to_ini();
                true
            }
            'X' | ' ' => {
                self.vlm_state.pulse_button(JagButton::C, 4);
                true
            }
            'M' => {
                self.vlm_state.pulse_button(JagButton::Pause, 4);
                self.vlm_state.touch_osd();
                true
            }
            'L' => {
                self.vlm_state.pulse_button(JagButton::Option, 4);
                true
            }
            'N' => {
                self.vlm_state.toggle_engine_mode();
                if !self.vlm_state.using_jaguar() {
                    self.vlm_state.vlm_pipe.clear_intro_tx();
                }
                self.persist_vlm_to_ini();
                true
            }
            'Z' => {
                self.vlm_state.crt_scanlines = !self.vlm_state.crt_scanlines;
                self.vlm_state.touch_osd();
                self.persist_vlm_to_ini();
                true
            }
            'O' => {
                self.vlm_state.show_osd_always = !self.vlm_state.show_osd_always;
                self.vlm_state.touch_osd();
                true
            }
            'R' => {
                let allow_intro = {
                    let st = self.shared_state.lock().unwrap();
                    !st.is_playing && !st.is_paused
                };
                if allow_intro {
                    self.vlm_state.vlm_pipe.clear_intro_tx();
                }
                self.vlm_state.trigger_jagcd_intro(allow_intro);
                true
            }
            'W' => {
                if let Some(w) = window {
                    self.toggle_vlm_fullscreen(w);
                }
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vlm_ini_persistence_and_custom_window_scale() {
        let mut ini = Mod4WinIniConfig::default();
        let mut vlm = VlmState::from_ini(&ini);
        vlm.force_avs = true;
        vlm.select_bank_and_sub(6, 8);
        vlm.toggle_auto(); // explicit true or false
        vlm.crt_scanlines = false;
        vlm.custom_size = Some((760, 560));
        vlm.sync_to_ini(&mut ini);

        assert_eq!(ini.vlm_bank, 6);
        assert_eq!(ini.vlm_sub, 8);
        assert!(!ini.vlm_crt_scanlines);
        assert!(ini.vlm_force_avs);
        assert_eq!(ini.vlm_width, 760);
        assert_eq!(ini.vlm_height, 560);

        let tmp_ini = std::env::temp_dir().join(format!(
            "mod4win_vlm_ini_test_{}.ini",
            std::process::id()
        ));
        ini.save_to_file(&tmp_ini).unwrap();
        let reloaded = Mod4WinIniConfig::load_from_file(&tmp_ini);
        let _ = std::fs::remove_file(&tmp_ini);
        let vlm2 = VlmState::from_ini(&reloaded);
        assert_eq!(vlm2.effective_bank_and_effect(), (6, 8));
        assert_eq!(vlm2.bank_code(), "7-8 (G8)");
        assert!(!vlm2.crt_scanlines);
        assert!(vlm2.force_avs);
        assert_eq!(vlm2.custom_size, Some((760, 560)));
    }

    #[test]
    fn test_smart_intro_and_avs_fallback_behavior() {
        let mut vlm = VlmState::new();
        // Lazy init guarantee: zero allocations / zero discovery on construction
        assert!(vlm.jaguar_worker.is_none() && vlm.avs.is_none());

        // 1. Verify built-in AVS fallback mode works with zero external ROMs
        vlm.force_avs = true;
        assert!(!vlm.using_jaguar());
        vlm.select_bank_and_sub(4, 3);
        assert_eq!(vlm.effective_bank_and_effect(), (4, 3));
        assert_eq!(vlm.bank_code(), "5-3 (E3)");

        // 2. If external Jaguar ROMs + BIOS are installed on this machine, also verify Smart Intro rules
        vlm.force_avs = false;
        vlm.ensure_initialized();
        if vlm.using_jaguar()
            && vlm.jaguar_worker.as_ref().is_some_and(|w| w.has_bios())
        {
            vlm.on_window_opened(false, true);
            assert!(
                vlm.is_in_intro(),
                "Expected Jaguar Startup Intro when playback is stopped"
            );
            assert_eq!(vlm.bank_code(), "BOOT");

            // Paused (`mod_playing == false`, `allow_intro == false`) must skip intro!
            vlm.on_window_opened(false, false);
            assert!(
                !vlm.is_in_intro(),
                "Expected direct VLM-1 boot when MOD is paused"
            );

            // Playing (`mod_playing == true`, `allow_intro == false`) must skip intro!
            vlm.on_window_opened(true, false);
            assert!(
                !vlm.is_in_intro(),
                "Expected direct VLM-1 boot when MOD is playing"
            );

            vlm.trigger_jagcd_intro(false);
            assert!(
                !vlm.is_in_intro(),
                "R while playing or paused must not launch intro"
            );

            vlm.trigger_jagcd_intro(true);
            assert!(
                vlm.is_in_intro(),
                "R while stopped must launch Jaguar Startup Intro"
            );
            vlm.on_window_closed();
        }
    }
}
