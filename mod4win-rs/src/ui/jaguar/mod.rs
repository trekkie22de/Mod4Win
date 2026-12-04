//! Pure-Safe-Rust Atari Jaguar Hardware Virtual Machine (`JaguarVm`).
//!
//! Executes the genuine Atari Jaguar Boot ROM (`jagbios.bin`, including the
//! `JAGUAR™` claw zoom, 3D tumbling `ATARI` letters, `64×64` `CRY` Jaguar Cube,
//! and `Jerry` `JAGSYN` startup audio) and seamlessly transitions into — or
//! boots directly into — Jeff Minter's standalone Atari Jaguar CD Virtual Light
//! Machine (`vlm.abs`, all 81 + 9 secret presets on `68000` + `Tom` GPU/Blitter/OP
//! + `Jerry` DSP `ians.s` 64-bin FFT).

pub mod blitter;
pub mod jerry;
pub mod op;
pub mod risc;
pub mod wavetable;

use std::fs;
use std::path::{Path, PathBuf};

use m68k::{AddressBus, CpuCore, CpuType};

use self::blitter::{BlitBus, Blitter};
use self::jerry::{JagButton, JerryIo};
use self::op::{IRQ_DSP, IRQ_GPU, IRQ_VIDEO, MAX_FB_HEIGHT, MAX_FB_WIDTH, OpBus, TomVideo};
use self::risc::{BusMaster, RiscBus, RiscCore, RiscKind};

const BIOS_ROM_SIZE: usize = 0x0002_0000; // 128 KB ($E00000..$E1FFFF)
const VLM_PAYLOAD_SIZE: usize = 110_508; // 27,627 longwords in `jagcd.rom` / `cdbios.bin`
const DRAM_SIZE: usize = 0x0020_0000; // 2 MB
const CART_ROM_SIZE: usize = 0x0004_0000; // 256 KB ($800000..$83FFFF)
const CART_ENTRY_ADDR: u32 = 0x0080_2000;
const CART_VLM_OFFSET: usize = 0x0001_0000; // $810000

/// Exact 16-byte entry header of Jeff Minter's `VLM-1` module inside `jagcd.rom` / `cdbios.bin`:
/// `MOVE.W #5, $001AF05E ; MOVEA.L #$001AEFA8, SP ; MOVE.L ...`
const VLM_SIG_BE: [u8; 16] = [
    0x33, 0xFC, 0x00, 0x05, 0x00, 0x1A, 0xF0, 0x5E, 0x2E, 0x7C, 0x00, 0x1A, 0xEF, 0xA8, 0x23, 0xFC,
];
const VLM_SIG_WS: [u8; 16] = [
    0xFC, 0x33, 0x05, 0x00, 0x1A, 0x00, 0x5E, 0xF0, 0x7C, 0x2E, 0x1A, 0x00, 0xA8, 0xEF, 0xFC, 0x23,
];

/// Externally supplied Atari Jaguar / Jaguar CD BIOS ROMs ("Bring Your Own ROMs").
/// Zero proprietary ROM data is embedded in the repository or compiled binary.
#[derive(Clone, Debug)]
pub struct JaguarRomSet {
    pub vlm_abs: Vec<u8>,
    pub jagbios: Option<Vec<u8>>,
}

impl JaguarRomSet {
    /// Returns all OS-native search directories where users can drop standard emulator BIOS files
    /// (`jagcd.rom` / `cdbios.bin`, plus optional `jagbios.bin` / `jagboot.rom` for the Jaguar startup intro).
    pub fn candidate_dirs() -> Vec<PathBuf> {
        let mut dirs = Vec::new();

        if let Ok(explicit) = std::env::var("MOD4WIN_JAGUAR_DIR")
            && !explicit.trim().is_empty()
        {
            dirs.push(PathBuf::from(explicit.trim()));
        }

        if let Ok(exe) = std::env::current_exe()
            && let Some(exe_dir) = exe.parent()
        {
            dirs.push(exe_dir.join("jaguar"));
            dirs.push(exe_dir.join("roms"));
            dirs.push(exe_dir.join("bios"));
            dirs.push(exe_dir.to_path_buf());
            if let Some(parent) = exe_dir.parent() {
                dirs.push(parent.join("jaguar"));
                dirs.push(parent.join("roms"));
                dirs.push(parent.join("bios"));
            }
        }

        if let Ok(cwd) = std::env::current_dir() {
            dirs.push(cwd.join("jaguar"));
            dirs.push(cwd.join("roms"));
            dirs.push(cwd.join("bios"));
            dirs.push(cwd);
        }

        #[cfg(windows)]
        {
            for env_key in ["APPDATA", "LOCALAPPDATA", "ProgramData"] {
                if let Ok(base) = std::env::var(env_key)
                    && !base.trim().is_empty()
                {
                    let app_dir = PathBuf::from(base).join("MOD4WIN");
                    dirs.push(app_dir.join("jaguar"));
                    dirs.push(app_dir.join("roms"));
                }
            }
        }

        #[cfg(not(windows))]
        {
            if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME")
                && !xdg_data.trim().is_empty()
            {
                let base = PathBuf::from(xdg_data).join("mod4win");
                dirs.push(base.join("jaguar"));
                dirs.push(base.join("roms"));
            } else if let Ok(home) = std::env::var("HOME")
                && !home.trim().is_empty()
            {
                let share = PathBuf::from(&home).join(".local").join("share").join("mod4win");
                dirs.push(share.join("jaguar"));
                dirs.push(share.join("roms"));
                let cfg = PathBuf::from(home).join(".config").join("mod4win");
                dirs.push(cfg.join("jaguar"));
                dirs.push(cfg.join("roms"));
            }
            for sys_base in ["/opt/mod4win", "/usr/local/share/mod4win", "/usr/share/mod4win"] {
                let b = PathBuf::from(sys_base);
                dirs.push(b.join("jaguar"));
                dirs.push(b.join("roms"));
            }
        }

        dirs
    }

    /// Extracts the `110,508`-byte `VLM-1` binary directly from any standard 256 KB Jaguar CD BIOS ROM
    /// (`jagcd.rom`, `cdbios.bin`, `[BIOS] Atari Jaguar CD (World).j64`, `VirtualLightMachine.jag`)
    /// or standalone `vlm.abs` (supporting both big-endian and 16-bit word-swapped dumps).
    pub fn extract_vlm_from_bytes(raw: &[u8]) -> Option<Vec<u8>> {
        if raw.len() < VLM_PAYLOAD_SIZE || raw.len() > 4 * 1024 * 1024 {
            return None;
        }
        let max_start = raw.len() - VLM_PAYLOAD_SIZE;
        for off in (0..=max_start).step_by(2) {
            if raw[off..off + 16] == VLM_SIG_BE {
                return Some(raw[off..off + VLM_PAYLOAD_SIZE].to_vec());
            }
            if raw[off..off + 16] == VLM_SIG_WS {
                let mut out = raw[off..off + VLM_PAYLOAD_SIZE].to_vec();
                for pair in out.as_chunks_mut::<2>().0 {
                    pair.swap(0, 1);
                }
                return Some(out);
            }
        }
        None
    }

    /// Validates and normalizes a 128 KB Atari Jaguar console boot ROM (`jagbios.bin` / `jagboot.rom` /
    /// `[BIOS] Atari Jaguar (World).j64`), supporting both big-endian (`SSP = $00000000`, `PC = $00E00008`)
    /// and 16-bit word-swapped dumps.
    pub fn normalize_jagbios_bytes(raw: &[u8]) -> Option<Vec<u8>> {
        if raw.len() != BIOS_ROM_SIZE {
            return None;
        }
        // Note: Genuine Atari Jaguar boot ROM (`[BIOS] Atari Jaguar (World).j64`) has initial
        // SSP = `$00000000` at `$E00000` because DRAM (`MEMCON1` at `$F00000`) is initialized
        // in code at `$E00008` before loading `SP = #$00004000` at `$E0002E`.
        let valid_vectors = |ssp: u32, pc: u32| -> bool {
            ssp <= 0x0020_0000
                && (ssp & 1) == 0
                && (0x00E0_0000..0x00E2_0000).contains(&pc)
                && (pc & 1) == 0
        };
        let ssp_be = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let pc_be = u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]);
        if valid_vectors(ssp_be, pc_be) {
            return Some(raw.to_vec());
        }
        let ssp_ws = u32::from_be_bytes([raw[1], raw[0], raw[3], raw[2]]);
        let pc_ws = u32::from_be_bytes([raw[5], raw[4], raw[7], raw[6]]);
        if valid_vectors(ssp_ws, pc_ws) {
            let mut out = raw.to_vec();
            for pair in out.as_chunks_mut::<2>().0 {
                pair.swap(0, 1);
            }
            return Some(out);
        }
        None
    }

    #[inline]
    fn is_series_k_bios(norm_bios: &[u8]) -> bool {
        norm_bios.len() == BIOS_ROM_SIZE
            && norm_bios[0x100..0x240]
                .windows(4)
                .any(|w| w == [0x00, 0xF0, 0x32, 0xEC])
    }

    fn is_rom_candidate_ext(path: &Path) -> bool {
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            return false;
        };
        let lower = fname.to_ascii_lowercase();
        if lower == "jagbios2.rom" {
            // Series M boot ROM uses a different RSA entry than Series K ($F032EC)
            return false;
        }
        if matches!(
            lower.as_str(),
            "jagcd.rom"
                | "jagcd.bin"
                | "cdbios.bin"
                | "cdbios.rom"
                | "jaguarcd.rom"
                | "jaguarcd.bin"
                | "jagbios.bin"
                | "jagbios.rom"
                | "jagboot.rom"
                | "jaguar.rom"
                | "vlm.abs"
                | "vlm.bin"
        ) {
            return true;
        }
        matches!(
            path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
            Some("rom" | "bin" | "j64" | "jag" | "abs")
        )
    }

    /// Scans all `candidate_dirs()` for a Jaguar CD BIOS (`jagcd.rom` / `cdbios.bin` / `.j64` / `vlm.abs`)
    /// and optional Jaguar console boot ROM (`jagbios.bin` / `jagboot.rom`).
    pub fn discover() -> Option<Self> {
        let mut found_vlm: Option<Vec<u8>> = None;
        let mut found_bios: Option<Vec<u8>> = None;

        for dir in Self::candidate_dirs() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() || !Self::is_rom_candidate_ext(&path) {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                let len = meta.len();
                if !(96 * 1024..=1024 * 1024).contains(&len) {
                    continue;
                }
                let Ok(bytes) = fs::read(&path) else {
                    continue;
                };
                if found_bios
                    .as_ref()
                    .is_none_or(|b| !Self::is_series_k_bios(b))
                    && let Some(bios) = Self::normalize_jagbios_bytes(&bytes)
                {
                    if found_bios.is_none() || Self::is_series_k_bios(&bios) {
                        found_bios = Some(bios);
                    }
                    continue;
                }
                if found_vlm.is_none()
                    && let Some(vlm) = Self::extract_vlm_from_bytes(&bytes)
                {
                    found_vlm = Some(vlm);
                }
                if found_vlm.is_some()
                    && found_bios
                        .as_ref()
                        .is_some_and(|b| Self::is_series_k_bios(b))
                {
                    break;
                }
            }
            if found_vlm.is_some()
                && found_bios
                    .as_ref()
                    .is_some_and(|b| Self::is_series_k_bios(b))
            {
                break;
            }
        }

        let vlm_abs = found_vlm?;
        Some(Self {
            vlm_abs,
            jagbios: found_bios,
        })
    }
}

// Exact symbol addresses in `vlm.abs` (linked at $00192000 via `rln -a 192000`)
pub const VLM_BASE_ADDR: u32 = 0x0019_2000;
pub const VLM_AUDIO_ENTRY: u32 = 0x0019_203E;
pub const VLM_FN_SKIDOO: u32 = 0x0019_5076;
pub const VLM_FN_GM: u32 = 0x0019_6814;
pub const VLM_VAR_ACTION: u32 = 0x001A_E524;
pub const VLM_VAR_SKID: u32 = 0x001A_F05E;
pub const VLM_VAR_IMATRIX: u32 = 0x001A_F068;

const GPU_AUTH_MAGIC: u32 = 0x03D0_DEAD;
const BIOS_RSA_GPU_ENTRY: u32 = 0x00F0_32EC;
const BIOS_ROM_PARK_PC: u32 = 0x00E0_05DC;

/// Shared memory & peripheral fabric accessible to all bus masters without borrow conflicts.
struct SharedFabric {
    dram: Box<[u8]>,
    cart_rom: Box<[u8]>,
    bios_rom: Option<Box<[u8]>>,
    gpu_sram: Box<[u8]>,
    dsp_sram: Box<[u8]>,
    tom: Option<Box<TomVideo>>,
    blitter: Blitter,
    jerry: JerryIo,
    pending_gpu_int0: bool,
    pending_dsp_int0: bool,
    pending_m68k_irq_check: bool,
}

impl SharedFabric {
    fn new(roms: &JaguarRomSet) -> Self {
        let mut cart_rom = vec![0xFFu8; CART_ROM_SIZE].into_boxed_slice();
        Self::build_cart_image(&mut cart_rom, &roms.vlm_abs);
        let bios_rom = roms.jagbios.as_ref().and_then(|b| {
            if b.len() == BIOS_ROM_SIZE {
                Some(b.clone().into_boxed_slice())
            } else {
                None
            }
        });
        Self {
            dram: vec![0u8; DRAM_SIZE].into_boxed_slice(),
            cart_rom,
            bios_rom,
            gpu_sram: vec![0u8; 0x1000].into_boxed_slice(),
            dsp_sram: vec![0u8; 0x2000].into_boxed_slice(),
            tom: Some(Box::new(TomVideo::new())),
            blitter: Blitter::new(),
            jerry: JerryIo::new(),
            pending_gpu_int0: false,
            pending_dsp_int0: false,
            pending_m68k_irq_check: false,
        }
    }

    #[inline]
    fn tom(&self) -> &TomVideo {
        self.tom.as_deref().expect("TomVideo present")
    }

    #[inline]
    fn tom_mut(&mut self) -> &mut TomVideo {
        self.tom.as_deref_mut().expect("TomVideo present")
    }

    fn build_cart_image(cart: &mut [u8], vlm_abs: &[u8]) {
        cart.fill(0x00);

        // Cartridge header at $800400:
        //   $800400 = $04000000 (32-bit ROM bus width)
        //   $800404 = $00802000 (Cartridge entry point)
        //   $800408 = $00000000 (Bit 0 = 0 -> Play full Jaguar Startup Intro!)
        cart[0x0400..0x0404].copy_from_slice(&0x0400_0000u32.to_be_bytes());
        cart[0x0404..0x0408].copy_from_slice(&CART_ENTRY_ADDR.to_be_bytes());
        cart[0x0408..0x040C].copy_from_slice(&0x0000_0000u32.to_be_bytes());

        // Embed extracted `vlm.abs` (`110,508` bytes = `27,627` longwords) at $810000
        let copy_len = vlm_abs.len().min(CART_ROM_SIZE - CART_VLM_OFFSET);
        cart[CART_VLM_OFFSET..CART_VLM_OFFSET + copy_len].copy_from_slice(&vlm_abs[..copy_len]);

        // 68000 handoff loader stub at $802000:
        // Masks interrupts, stops BIOS JAGSYN DSP cleanly, installs a safe RTE default
        // vector at $0100 ($0404), copies `vlm.abs` from $810000 -> $192000, and jumps
        // straight to `audio:` ($0019203E)!
        let long_count_minus_1 = ((copy_len / 4).saturating_sub(1)) as u16; // 0x6BEA (27626)
        let stub_words: [u16; 41] = [
            0x46FC, 0x2700, // MOVE.W #$2700, SR
            0x4FF9, 0x001F, 0xFFF0, // LEA $001FFFF0, SP
            // Stop Jerry DSP & clear DAC holding registers before `ians.s` loads
            0x23FC, 0x0000, 0x0000, 0x00F1, 0xA114, // MOVE.L #0, D_CTRL ($F1A114)
            0x23FC, 0x0000, 0x0000, 0x00F1, 0xA148, // MOVE.L #0, LTXD   ($F1A148)
            0x23FC, 0x0000, 0x0000, 0x00F1, 0xA14C, // MOVE.L #0, RTXD   ($F1A14C)
            // Safe RTE fallback for User Vector 64 ($0100 -> $0404)
            0x31FC, 0x4E73, 0x0404, // MOVE.W #$4E73, ($0404).W
            0x21FC, 0x0000, 0x0404, 0x0100, // MOVE.L #$00000404, ($0100).W
            // Copy `vlm.abs` ($810000 -> $192000)
            0x41F9, 0x0081, 0x0000, // LEA $00810000, A0
            0x43F9, (VLM_BASE_ADDR >> 16) as u16, VLM_BASE_ADDR as u16, // LEA $00192000, A1
            0x303C, long_count_minus_1, // MOVE.W #27626, D0
            0x22D8, // loop: MOVE.L (A0)+, (A1)+
            0x51C8, 0xFFFC, // DBRA D0, loop
            0x4EF9, (VLM_AUDIO_ENTRY >> 16) as u16, VLM_AUDIO_ENTRY as u16, // JMP $0019203E (`audio:`)
        ];
        let mut off = 0x2000usize;
        for w in stub_words {
            let b = w.to_be_bytes();
            cart[off] = b[0];
            cart[off + 1] = b[1];
            off += 2;
        }
    }

    #[inline(always)]
    fn dram_get_u16(&self, addr: u32) -> u16 {
        let a = (addr as usize) & (DRAM_SIZE - 1);
        if a < DRAM_SIZE - 1 {
            u16::from_be_bytes([self.dram[a], self.dram[a + 1]])
        } else {
            u16::from_be_bytes([self.dram[a], self.dram[0]])
        }
    }

    #[inline(always)]
    fn dram_set_u16(&mut self, addr: u32, val: u16) {
        let a = (addr as usize) & (DRAM_SIZE - 1);
        let b = val.to_be_bytes();
        if a < DRAM_SIZE - 1 {
            self.dram[a] = b[0];
            self.dram[a + 1] = b[1];
        } else {
            self.dram[a] = b[0];
            self.dram[0] = b[1];
        }
    }

    #[inline(always)]
    fn dram_get_u32(&self, addr: u32) -> u32 {
        let a = (addr as usize) & (DRAM_SIZE - 1);
        if a <= DRAM_SIZE - 4 {
            u32::from_be_bytes([
                self.dram[a],
                self.dram[a + 1],
                self.dram[a + 2],
                self.dram[a + 3],
            ])
        } else {
            ((self.dram_get_u16(addr) as u32) << 16)
                | (self.dram_get_u16(addr.wrapping_add(2)) as u32)
        }
    }

    #[inline(always)]
    fn dram_set_u32(&mut self, addr: u32, val: u32) {
        let a = (addr as usize) & (DRAM_SIZE - 1);
        let b = val.to_be_bytes();
        if a <= DRAM_SIZE - 4 {
            self.dram[a..a + 4].copy_from_slice(&b);
        } else {
            self.dram_set_u16(addr, (val >> 16) as u16);
            self.dram_set_u16(addr.wrapping_add(2), val as u16);
        }
    }

    fn mem_read_u8(&mut self, addr: u32) -> u8 {
        let a = addr & 0x00FF_FFFF;
        match a {
            0x0000_0000..=0x007F_FFFF => self.dram[(a as usize) & (DRAM_SIZE - 1)],
            0x0080_0000..=0x00DF_FEFF => {
                let off = (a - 0x0080_0000) as usize;
                if off < CART_ROM_SIZE {
                    self.cart_rom[off]
                } else {
                    0xFF
                }
            }
            0x00DF_FF00..=0x00DF_FFFF => 0x00, // Butch CD-ROM stub
            0x00E0_0000..=0x00E3_FFFF => {
                if let Some(bios) = self.bios_rom.as_deref() {
                    let off = ((a - 0x00E0_0000) as usize) & (BIOS_ROM_SIZE - 1);
                    bios[off]
                } else {
                    0xFF
                }
            }
            0x00F0_2200..=0x00F0_229F | 0x00F0_A200..=0x00F0_A29F => {
                self.blitter.read_u8(a & 0xFF)
            }
            0x00F0_3000..=0x00F0_3FFF | 0x00F0_B000..=0x00F0_BFFF => {
                self.gpu_sram[(a & 0x0FFF) as usize]
            }
            0x00F0_0000..=0x00F0_FFFF => {
                if let Some(tom) = self.tom.as_deref_mut() {
                    tom.read_u8(a & !0x8000)
                } else {
                    0
                }
            }
            0x00F1_B000..=0x00F1_CFFF => self.dsp_sram[(a - 0x00F1_B000) as usize],
            0x00F1_0000..=0x00F1_FFFF => self.jerry.read_u8(a),
            _ => 0xFF,
        }
    }

    fn mem_read_u16(&mut self, addr: u32) -> u16 {
        let a = addr & 0x00FF_FFFF;
        match a {
            0x0000_0000..=0x007F_FFFF => self.dram_get_u16(a),
            0x0080_0000..=0x00DF_FEFF => {
                let off = (a - 0x0080_0000) as usize;
                if off + 1 < CART_ROM_SIZE {
                    u16::from_be_bytes([self.cart_rom[off], self.cart_rom[off + 1]])
                } else {
                    0xFFFF
                }
            }
            0x00DF_FF00..=0x00DF_FFFF => 0x0000,
            0x00E0_0000..=0x00E3_FFFF => {
                if let Some(bios) = self.bios_rom.as_deref() {
                    let mask = BIOS_ROM_SIZE - 1;
                    let off = ((a - 0x00E0_0000) as usize) & mask;
                    u16::from_be_bytes([bios[off], bios[(off + 1) & mask]])
                } else {
                    0xFFFF
                }
            }
            0x00F0_2200..=0x00F0_229F | 0x00F0_A200..=0x00F0_A29F => {
                self.blitter.read_u16(a & 0xFF)
            }
            0x00F0_3000..=0x00F0_3FFE | 0x00F0_B000..=0x00F0_BFFE => {
                let off = (a & 0x0FFF) as usize;
                u16::from_be_bytes([self.gpu_sram[off], self.gpu_sram[off + 1]])
            }
            0x00F0_0000..=0x00F0_FFFF => {
                if let Some(tom) = self.tom.as_deref_mut() {
                    tom.read_u16(a & !0x8000)
                } else {
                    0
                }
            }
            0x00F1_B000..=0x00F1_CFFE => {
                let off = (a - 0x00F1_B000) as usize;
                u16::from_be_bytes([self.dsp_sram[off], self.dsp_sram[off + 1]])
            }
            0x00F1_0000..=0x00F1_FFFF => self.jerry.read_u16(a),
            _ => 0xFFFF,
        }
    }

    #[inline]
    fn mem_read_u32(&mut self, addr: u32) -> u32 {
        let a = addr & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            return self.dram_get_u32(a);
        }
        ((self.mem_read_u16(a) as u32) << 16) | (self.mem_read_u16(a.wrapping_add(2)) as u32)
    }

    fn mem_write_u8(&mut self, addr: u32, val: u8, who: BusMaster) {
        let a = addr & 0x00FF_FFFF;
        match a {
            0x0000_0000..=0x007F_FFFF => {
                self.dram[(a as usize) & (DRAM_SIZE - 1)] = val;
            }
            0x00F0_2200..=0x00F0_229F | 0x00F0_A200..=0x00F0_A29F => {
                if who != BusMaster::Blitter {
                    self.blitter.write_u8(a & 0xFF, val);
                }
            }
            0x00F0_3000..=0x00F0_3FFF | 0x00F0_B000..=0x00F0_BFFF => {
                self.gpu_sram[(a & 0x0FFF) as usize] = val;
            }
            0x00F0_0000..=0x00F0_FFFF => {
                let norm = a & !0x8000;
                let ja = self.jerry.irq_request_active();
                if let Some(tom) = self.tom.as_deref_mut()
                    && tom.write_u8(norm, val, ja)
                {
                    self.pending_m68k_irq_check = true;
                }
            }
            0x00F1_B000..=0x00F1_CFFF => {
                self.dsp_sram[(a - 0x00F1_B000) as usize] = val;
            }
            0x00F1_0000..=0x00F1_FFFF => {
                self.jerry.write_u8(a, val);
            }
            _ => {}
        }
    }

    fn mem_write_u16(&mut self, addr: u32, val: u16, who: BusMaster) {
        let a = addr & 0x00FF_FFFF;
        match a {
            0x0000_0000..=0x007F_FFFF => {
                self.dram_set_u16(a, val);
            }
            0x00F0_2200..=0x00F0_229F | 0x00F0_A200..=0x00F0_A29F => {
                if who != BusMaster::Blitter {
                    let off = a & 0xFF;
                    if off == 0x3A || off == 0x39 {
                        let mut blitter = std::mem::take(&mut self.blitter);
                        blitter.write_u16(off, val, self);
                        self.blitter = blitter;
                    } else {
                        self.blitter.write_reg_u16(off, val);
                    }
                }
            }
            0x00F0_3000..=0x00F0_3FFE | 0x00F0_B000..=0x00F0_BFFE => {
                let off = (a & 0x0FFE) as usize;
                self.gpu_sram[off..off + 2].copy_from_slice(&val.to_be_bytes());
            }
            0x00F0_0000..=0x00F0_FFFF => {
                let norm = a & !0x8000;
                let ja = self.jerry.irq_request_active();
                if let Some(tom) = self.tom.as_deref_mut()
                    && tom.write_u16(norm, val, ja)
                {
                    self.pending_m68k_irq_check = true;
                }
            }
            0x00F1_B000..=0x00F1_CFFE => {
                let off = ((a & !1) - 0x00F1_B000) as usize;
                self.dsp_sram[off..off + 2].copy_from_slice(&val.to_be_bytes());
            }
            0x00F1_0000..=0x00F1_FFFF => {
                self.jerry.write_u16(a, val);
            }
            _ => {}
        }
    }

    #[inline]
    fn mem_write_u32(&mut self, addr: u32, val: u32, who: BusMaster) {
        let a = addr & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            self.dram_set_u32(a, val);
            return;
        }
        if (0x00F0_2200..=0x00F0_229C).contains(&a) || (0x00F0_A200..=0x00F0_A29C).contains(&a) {
            if who != BusMaster::Blitter {
                let off = a & 0xFF;
                if (0x37..=0x3A).contains(&off) {
                    let mut blitter = std::mem::take(&mut self.blitter);
                    blitter.write_u32(off, val, self);
                    self.blitter = blitter;
                } else {
                    self.blitter.write_reg_u32(off, val);
                }
            }
            return;
        }
        self.mem_write_u16(a, (val >> 16) as u16, who);
        self.mem_write_u16(a.wrapping_add(2), val as u16, who);
    }
}

impl BlitBus for SharedFabric {
    #[inline]
    fn blit_read_u8(&mut self, addr: u32) -> u8 {
        self.mem_read_u8(addr)
    }
    #[inline]
    fn blit_read_u16(&mut self, addr: u32) -> u16 {
        self.mem_read_u16(addr)
    }
    #[inline]
    fn blit_read_u32(&mut self, addr: u32) -> u32 {
        self.mem_read_u32(addr)
    }
    #[inline]
    fn blit_write_u8(&mut self, addr: u32, val: u8) {
        self.mem_write_u8(addr, val, BusMaster::Blitter);
    }
    #[inline]
    fn blit_write_u16(&mut self, addr: u32, val: u16) {
        self.mem_write_u16(addr, val, BusMaster::Blitter);
    }
    #[inline]
    fn blit_write_u32(&mut self, addr: u32, val: u32) {
        self.mem_write_u32(addr, val, BusMaster::Blitter);
    }
    #[inline]
    fn dram_mut(&mut self) -> Option<&mut [u8]> {
        Some(&mut self.dram[..])
    }
}

/// Bus adapter used when stepping one RISC core (`gpu` or `dsp`) while also allowing
/// cross-access to the *other* RISC core's control registers (and live `TomVideo` access
/// during synchronous Object Processor `IRQ3`).
struct RiscBusAdapter<'a> {
    fabric: &'a mut SharedFabric,
    other_risc: &'a mut RiscCore,
    tom_override: Option<&'a mut TomVideo>,
}

impl RiscBusAdapter<'_> {
    #[inline]
    fn is_tom_video_mmio(a: u32) -> bool {
        (0x00F0_0000..=0x00F0_FFFF).contains(&a)
            && !(0x00F0_2200..=0x00F0_229F).contains(&a)
            && !(0x00F0_A200..=0x00F0_A29F).contains(&a)
            && !(0x00F0_3000..=0x00F0_3FFF).contains(&a)
            && !(0x00F0_B000..=0x00F0_BFFF).contains(&a)
    }
}

/// Inner bus when forwarding a cross-RISC control register read/write.
struct FabricOnlyRiscBus<'a>(&'a mut SharedFabric);

impl RiscBus for FabricOnlyRiscBus<'_> {
    #[inline]
    fn local_ram(&self, kind: RiscKind) -> &[u8] {
        match kind {
            RiscKind::Gpu => &self.0.gpu_sram[..],
            RiscKind::Dsp => &self.0.dsp_sram[..],
        }
    }
    #[inline]
    fn local_ram_mut(&mut self, kind: RiscKind) -> &mut [u8] {
        match kind {
            RiscKind::Gpu => &mut self.0.gpu_sram[..],
            RiscKind::Dsp => &mut self.0.dsp_sram[..],
        }
    }
    #[inline]
    fn read_u8(&mut self, addr: u32, _who: BusMaster) -> u8 {
        self.0.mem_read_u8(addr)
    }
    #[inline]
    fn read_u16(&mut self, addr: u32, _who: BusMaster) -> u16 {
        self.0.mem_read_u16(addr)
    }
    #[inline]
    fn read_u32(&mut self, addr: u32, _who: BusMaster) -> u32 {
        self.0.mem_read_u32(addr)
    }
    #[inline]
    fn write_u8(&mut self, addr: u32, val: u8, who: BusMaster) {
        self.0.mem_write_u8(addr, val, who);
    }
    #[inline]
    fn write_u16(&mut self, addr: u32, val: u16, who: BusMaster) {
        self.0.mem_write_u16(addr, val, who);
    }
    #[inline]
    fn write_u32(&mut self, addr: u32, val: u32, who: BusMaster) {
        self.0.mem_write_u32(addr, val, who);
    }
    fn on_risc_cpuint(&mut self, kind: RiscKind) {
        match kind {
            RiscKind::Gpu => {
                if let Some(tom) = self.0.tom.as_deref_mut() {
                    tom.gpu_int_pending = 1;
                    if tom.irq_enabled(IRQ_GPU) {
                        self.0.pending_m68k_irq_check = true;
                    }
                }
            }
            RiscKind::Dsp => {
                if let Some(tom) = self.0.tom.as_deref_mut() {
                    tom.jerry_int_pending = 1;
                    if tom.irq_enabled(IRQ_DSP) {
                        self.0.pending_m68k_irq_check = true;
                    }
                }
            }
        }
    }
    fn on_risc_forceint0(&mut self, kind: RiscKind) {
        match kind {
            RiscKind::Gpu => self.0.pending_dsp_int0 = true,
            RiscKind::Dsp => self.0.pending_gpu_int0 = true,
        }
    }
}

impl RiscBus for RiscBusAdapter<'_> {
    #[inline(always)]
    fn local_ram(&self, kind: RiscKind) -> &[u8] {
        match kind {
            RiscKind::Gpu => &self.fabric.gpu_sram[..],
            RiscKind::Dsp => &self.fabric.dsp_sram[..],
        }
    }

    #[inline(always)]
    fn local_ram_mut(&mut self, kind: RiscKind) -> &mut [u8] {
        match kind {
            RiscKind::Gpu => &mut self.fabric.gpu_sram[..],
            RiscKind::Dsp => &mut self.fabric.dsp_sram[..],
        }
    }

    #[inline]
    fn read_u8(&mut self, addr: u32, who: BusMaster) -> u8 {
        let a = addr & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            return self.fabric.dram[(a as usize) & (DRAM_SIZE - 1)];
        }
        if self.other_risc.kind == RiscKind::Gpu && (0x00F0_2100..0x00F0_2120).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            return self.other_risc.mmio_read_u8(a, &mut fb, who);
        }
        if self.other_risc.kind == RiscKind::Dsp && (0x00F1_A100..0x00F1_A124).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            return self.other_risc.mmio_read_u8(a, &mut fb, who);
        }
        if Self::is_tom_video_mmio(a)
            && let Some(tom) = self.tom_override.as_deref_mut()
        {
            return tom.read_u8(a & !0x8000);
        }
        self.fabric.mem_read_u8(a)
    }

    #[inline]
    fn read_u16(&mut self, addr: u32, who: BusMaster) -> u16 {
        let a = addr & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            return self.fabric.dram_get_u16(a);
        }
        if self.other_risc.kind == RiscKind::Gpu && (0x00F0_2100..0x00F0_2120).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            return self.other_risc.mmio_read_u16(a, &mut fb, who);
        }
        if self.other_risc.kind == RiscKind::Dsp && (0x00F1_A100..0x00F1_A124).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            return self.other_risc.mmio_read_u16(a, &mut fb, who);
        }
        if Self::is_tom_video_mmio(a)
            && let Some(tom) = self.tom_override.as_deref_mut()
        {
            return tom.read_u16(a & !0x8000);
        }
        self.fabric.mem_read_u16(a)
    }

    #[inline]
    fn read_u32(&mut self, addr: u32, who: BusMaster) -> u32 {
        let a = addr & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            return self.fabric.dram_get_u32(a);
        }
        if self.other_risc.kind == RiscKind::Gpu
            && ((0x00F0_2000..=0x00F0_20FC).contains(&a)
                || (0x00F0_2100..=0x00F0_211C).contains(&a))
        {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            return self.other_risc.mmio_read_u32(a, &mut fb, who);
        }
        if self.other_risc.kind == RiscKind::Dsp && (0x00F1_A100..=0x00F1_A120).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            return self.other_risc.mmio_read_u32(a, &mut fb, who);
        }
        if Self::is_tom_video_mmio(a) && self.tom_override.is_some() {
            return ((self.read_u16(a, who) as u32) << 16)
                | (self.read_u16(a.wrapping_add(2), who) as u32);
        }
        self.fabric.mem_read_u32(a)
    }

    #[inline]
    fn write_u8(&mut self, addr: u32, val: u8, who: BusMaster) {
        let a = addr & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            self.fabric.dram[(a as usize) & (DRAM_SIZE - 1)] = val;
            return;
        }
        if self.other_risc.kind == RiscKind::Gpu && (0x00F0_2100..0x00F0_2120).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            self.other_risc.mmio_write_u8(a, val, &mut fb, who);
            return;
        }
        if self.other_risc.kind == RiscKind::Dsp && (0x00F1_A100..0x00F1_A120).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            self.other_risc.mmio_write_u8(a, val, &mut fb, who);
            return;
        }
        if Self::is_tom_video_mmio(a)
            && let Some(tom) = self.tom_override.as_deref_mut()
        {
            let ja = self.fabric.jerry.irq_request_active();
            if tom.write_u8(a & !0x8000, val, ja) {
                self.fabric.pending_m68k_irq_check = true;
            }
            return;
        }
        self.fabric.mem_write_u8(a, val, who);
    }

    #[inline]
    fn write_u16(&mut self, addr: u32, val: u16, who: BusMaster) {
        let a = addr & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            self.fabric.dram_set_u16(a, val);
            return;
        }
        if self.other_risc.kind == RiscKind::Gpu && (0x00F0_2100..0x00F0_2120).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            self.other_risc.mmio_write_u16(a, val, &mut fb, who);
            return;
        }
        if self.other_risc.kind == RiscKind::Dsp && (0x00F1_A100..0x00F1_A120).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            self.other_risc.mmio_write_u16(a, val, &mut fb, who);
            return;
        }
        if Self::is_tom_video_mmio(a)
            && let Some(tom) = self.tom_override.as_deref_mut()
        {
            let ja = self.fabric.jerry.irq_request_active();
            if tom.write_u16(a & !0x8000, val, ja) {
                self.fabric.pending_m68k_irq_check = true;
            }
            return;
        }
        self.fabric.mem_write_u16(a, val, who);
    }

    #[inline]
    fn write_u32(&mut self, addr: u32, val: u32, who: BusMaster) {
        let a = addr & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            self.fabric.dram_set_u32(a, val);
            return;
        }
        if self.other_risc.kind == RiscKind::Gpu && (0x00F0_2100..=0x00F0_211C).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            self.other_risc.mmio_write_u32(a, val, &mut fb, who);
            return;
        }
        if self.other_risc.kind == RiscKind::Dsp && (0x00F1_A100..=0x00F1_A11C).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            self.other_risc.mmio_write_u32(a, val, &mut fb, who);
            return;
        }
        if Self::is_tom_video_mmio(a) && self.tom_override.is_some() {
            self.write_u16(a, (val >> 16) as u16, who);
            self.write_u16(a.wrapping_add(2), val as u16, who);
            return;
        }
        self.fabric.mem_write_u32(a, val, who);
    }

    fn on_risc_cpuint(&mut self, kind: RiscKind) {
        if let Some(tom) = self.tom_override.as_deref_mut() {
            match kind {
                RiscKind::Gpu => {
                    tom.gpu_int_pending = 1;
                    if tom.irq_enabled(IRQ_GPU) {
                        self.fabric.pending_m68k_irq_check = true;
                    }
                }
                RiscKind::Dsp => {
                    tom.jerry_int_pending = 1;
                    if tom.irq_enabled(IRQ_DSP) {
                        self.fabric.pending_m68k_irq_check = true;
                    }
                }
            }
            return;
        }
        FabricOnlyRiscBus(self.fabric).on_risc_cpuint(kind);
    }

    fn on_risc_forceint0(&mut self, kind: RiscKind) {
        FabricOnlyRiscBus(self.fabric).on_risc_forceint0(kind);
    }
}

/// M68000 `AddressBus` view over the full Jaguar hardware state.
struct M68kBusView<'a> {
    fabric: &'a mut SharedFabric,
    gpu: &'a mut RiscCore,
    dsp: &'a mut RiscCore,
    bios_rsa_armed: &'a mut bool,
    bios_rsa_done: bool,
}

impl AddressBus for M68kBusView<'_> {
    #[inline]
    fn read_byte(&mut self, address: u32) -> u8 {
        let a = address & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            return self.fabric.dram[(a as usize) & (DRAM_SIZE - 1)];
        }
        let norm_tom = if (0x00F0_8000..=0x00F0_BFFF).contains(&a) {
            a & !0x8000
        } else {
            a
        };
        if (0x00F0_2100..0x00F0_2120).contains(&norm_tom) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            return self.gpu.mmio_read_u8(norm_tom, &mut fb, BusMaster::M68k);
        }
        if (0x00F1_A100..0x00F1_A124).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            return self.dsp.mmio_read_u8(a, &mut fb, BusMaster::M68k);
        }
        self.fabric.mem_read_u8(a)
    }

    #[inline]
    fn read_word(&mut self, address: u32) -> u16 {
        let a = address & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            return self.fabric.dram_get_u16(a);
        }
        let norm_tom = if (0x00F0_8000..=0x00F0_BFFF).contains(&a) {
            a & !0x8000
        } else {
            a
        };
        if (0x00F0_2100..0x00F0_2120).contains(&norm_tom) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            return self.gpu.mmio_read_u16(norm_tom, &mut fb, BusMaster::M68k);
        }
        if (0x00F1_A100..0x00F1_A124).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            return self.dsp.mmio_read_u16(a, &mut fb, BusMaster::M68k);
        }
        self.fabric.mem_read_u16(a)
    }

    #[inline]
    fn read_long(&mut self, address: u32) -> u32 {
        let a = address & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            return self.fabric.dram_get_u32(a);
        }
        let norm_tom = if (0x00F0_8000..=0x00F0_BFFF).contains(&a) {
            a & !0x8000
        } else {
            a
        };
        if (0x00F0_2000..=0x00F0_20FC).contains(&norm_tom)
            || (0x00F0_2100..=0x00F0_211C).contains(&norm_tom)
        {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            return self.gpu.mmio_read_u32(norm_tom, &mut fb, BusMaster::M68k);
        }
        if (0x00F1_A100..=0x00F1_A120).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            return self.dsp.mmio_read_u32(a, &mut fb, BusMaster::M68k);
        }
        self.fabric.mem_read_u32(a)
    }

    #[inline]
    fn write_byte(&mut self, address: u32, value: u8) {
        let a = address & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            self.fabric.dram[(a as usize) & (DRAM_SIZE - 1)] = value;
            return;
        }
        let norm_tom = if (0x00F0_8000..=0x00F0_BFFF).contains(&a) {
            a & !0x8000
        } else {
            a
        };
        if (0x00F0_2100..0x00F0_2120).contains(&norm_tom) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            self.gpu
                .mmio_write_u8(norm_tom, value, &mut fb, BusMaster::M68k);
            return;
        }
        if (0x00F1_A100..0x00F1_A120).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            self.dsp.mmio_write_u8(a, value, &mut fb, BusMaster::M68k);
            return;
        }
        self.fabric.mem_write_u8(a, value, BusMaster::M68k);
    }

    #[inline]
    fn write_word(&mut self, address: u32, value: u16) {
        let a = address & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            self.fabric.dram_set_u16(a, value);
            return;
        }
        let norm_tom = if (0x00F0_8000..=0x00F0_BFFF).contains(&a) {
            a & !0x8000
        } else {
            a
        };
        if (0x00F0_2100..0x00F0_2120).contains(&norm_tom) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            self.gpu
                .mmio_write_u16(norm_tom, value, &mut fb, BusMaster::M68k);
            if !self.bios_rsa_done && self.gpu.pc == BIOS_RSA_GPU_ENTRY {
                *self.bios_rsa_armed = true;
            }
            return;
        }
        if (0x00F1_A100..0x00F1_A120).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            self.dsp.mmio_write_u16(a, value, &mut fb, BusMaster::M68k);
            return;
        }
        self.fabric.mem_write_u16(a, value, BusMaster::M68k);
    }

    #[inline]
    fn write_long(&mut self, address: u32, value: u32) {
        let a = address & 0x00FF_FFFF;
        if a < 0x0080_0000 {
            self.fabric.dram_set_u32(a, value);
            return;
        }
        let norm_tom = if (0x00F0_8000..=0x00F0_BFFF).contains(&a) {
            a & !0x8000
        } else {
            a
        };
        if (0x00F0_2100..=0x00F0_211C).contains(&norm_tom) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            self.gpu
                .mmio_write_u32(norm_tom, value, &mut fb, BusMaster::M68k);
            if !self.bios_rsa_done && norm_tom == 0x00F0_2110 && value == BIOS_RSA_GPU_ENTRY {
                *self.bios_rsa_armed = true;
            }
            return;
        }
        if (0x00F1_A100..=0x00F1_A11C).contains(&a) {
            let mut fb = FabricOnlyRiscBus(self.fabric);
            self.dsp.mmio_write_u32(a, value, &mut fb, BusMaster::M68k);
            return;
        }
        self.fabric.mem_write_u32(a, value, BusMaster::M68k);
    }

    fn interrupt_acknowledge(&mut self, level: u8) -> u32 {
        if level == 2 {
            64 // User Vector #0 ($000100) driven by Tom on IPL2 IACK!
        } else {
            0xFFFF_FFFF
        }
    }
}

/// Object Processor bus adapter (including synchronous GPU IRQ3 `OBF` handshake!).
struct OpBusAdapter<'a> {
    fabric: &'a mut SharedFabric,
    gpu: &'a mut RiscCore,
    dsp: &'a mut RiscCore,
}

impl OpBus for OpBusAdapter<'_> {
    #[inline]
    fn op_read_u32(&mut self, addr: u32) -> u32 {
        self.fabric.mem_read_u32(addr)
    }

    #[inline]
    fn op_write_u32(&mut self, addr: u32, val: u32) {
        self.fabric.mem_write_u32(addr, val, BusMaster::Op);
    }

    fn op_gpu_irq3_and_wait_obf(&mut self, tom: &mut TomVideo) -> bool {
        if !self.gpu.can_capture_irq() || !self.gpu.op_irq_enabled() {
            return false;
        }
        tom.obf_written_flag = false;
        {
            let mut bus = RiscBusAdapter {
                fabric: self.fabric,
                other_risc: self.dsp,
                tom_override: Some(tom),
            };
            self.gpu.set_irq_line(3, true, &mut bus);
            // Run GPU in small chunks until its OP ISR writes `OBF` ($F00026)
            for _ in 0..32 {
                self.gpu.exec(64, &mut bus);
                let obf_done = bus
                    .tom_override
                    .as_deref()
                    .is_some_and(|t| t.obf_written_flag);
                if obf_done || !self.gpu.is_running() {
                    break;
                }
            }
        }
        true
    }
}

pub struct JaguarVm {
    cpu: CpuCore,
    fabric: SharedFabric,
    gpu: RiscCore,
    dsp: RiscCore,
    vc: u16,
    lower_field: bool,
    bios_rsa_armed: bool,
    bios_rsa_done: bool,
    booted_with_intro: bool,
    need_initial_gm: bool,
    pub initial_preset: (u8, u8),
    pub frame_count: u64,
    pub last_field_sysclks: u32,
}

impl JaguarVm {
    pub fn from_roms(roms: &JaguarRomSet) -> Self {
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68000);
        let mut vm = Self {
            cpu,
            fabric: SharedFabric::new(roms),
            gpu: RiscCore::new(RiscKind::Gpu),
            dsp: RiscCore::new(RiscKind::Dsp),
            vc: 0,
            lower_field: false,
            bios_rsa_armed: false,
            bios_rsa_done: false,
            booted_with_intro: false,
            need_initial_gm: true,
            initial_preset: (0, 4),
            frame_count: 0,
            last_field_sysclks: 524 * 845,
        };
        vm.boot_direct_vlm();
        vm
    }

    pub fn try_discover() -> Option<Self> {
        let roms = JaguarRomSet::discover()?;
        Some(Self::from_roms(&roms))
    }

    #[inline]
    pub fn has_bios(&self) -> bool {
        self.fabric.bios_rom.is_some()
    }

    fn reset_common(&mut self) {
        self.fabric.dram.fill(0);
        self.fabric.gpu_sram.fill(0);
        self.fabric.dsp_sram.fill(0);
        self.fabric.tom_mut().reset();
        self.fabric.blitter.reset();
        self.fabric.jerry.reset();
        self.fabric.pending_gpu_int0 = false;
        self.fabric.pending_dsp_int0 = false;
        self.fabric.pending_m68k_irq_check = false;

        self.gpu.reset();
        self.dsp.reset();
        self.vc = 0;
        self.lower_field = false;
        self.need_initial_gm = true;
        self.frame_count = 0;
        self.last_field_sysclks = 524 * 845;
    }

    /// Exact crystal duration (`last_field_sysclks / 26,590,906 Hz`) of the most recently executed
    /// video field, ensuring `JaguarWorker` pacing matches `Jerry` I2S sample synthesis (`VP = 514`
    /// in `jagbios.bin` = `16.3656 ms`, `VP = 523` in `VLM-1` = `16.6516 ms`) with zero clock drift!
    #[inline]
    pub fn last_field_duration(&self) -> std::time::Duration {
        let clks = self.last_field_sysclks.clamp(169_000, 1_014_000) as u128;
        let ns = ((clks * 1_000_000_000) / (jerry::NTSC_SYS_CLOCK as u128)) as u64;
        std::time::Duration::from_nanos(ns)
    }

    /// Cold-boot the genuine Atari Jaguar Startup ROM (`jagbios.bin` if installed alongside `jagcd.rom`),
    /// playing the full Jaguar Startup animation + `Jerry` audio (Roar -> Flying ATARI -> *"Have you
    /// played Atari today?"* jingle) before seamlessly launching `VLM-1`!
    /// If no console boot ROM (`jagbios.bin`) is present, boots straight into `VLM-1`.
    pub fn boot_with_intro(&mut self) {
        let Some(bios_head) = self.fabric.bios_rom.as_deref().map(|b| {
            let mut h = [0u8; 8];
            h.copy_from_slice(&b[0..8]);
            h
        }) else {
            self.boot_direct_vlm();
            return;
        };

        self.reset_common();
        self.bios_rsa_armed = false;
        self.bios_rsa_done = false;
        self.booted_with_intro = true;

        // Copy SSP + Reset PC from `jagbios.bin` ($E00000..$E00007) to DRAM $000000..$000007
        self.fabric.dram[0..8].copy_from_slice(&bios_head);
        // Park unset exception vectors 2..=255 at Series K BIOS ROM park loop ($E005DC)
        for v in 2..=255u32 {
            self.fabric.dram_set_u32(v * 4, BIOS_ROM_PARK_PC);
        }

        let mut bus = M68kBusView {
            fabric: &mut self.fabric,
            gpu: &mut self.gpu,
            dsp: &mut self.dsp,
            bios_rsa_armed: &mut self.bios_rsa_armed,
            bios_rsa_done: self.bios_rsa_done,
        };
        self.cpu.reset(&mut bus);
    }

    /// Skip the Jaguar Startup Intro and boot directly into Jeff Minter's live
    /// audio-reactive `VLM-1` (`vlm.abs` `audio:` entry point)!
    pub fn boot_direct_vlm(&mut self) {
        self.reset_common();
        self.bios_rsa_armed = false;
        self.bios_rsa_done = true;
        self.booted_with_intro = false;

        // HLE post-BIOS state matching Virtual Jaguar's `JaguarReset`
        self.fabric.dram_set_u32(0x0000, 0x0000_4000); // SSP
        self.fabric.dram_set_u32(0x0004, CART_ENTRY_ADDR); // Reset PC -> $802000 loader stub

        // Exception stubs: $0400 = ADDQ.L #8,SP / RTE; $0404 = RTE
        self.fabric.dram_set_u16(0x0400, 0x508F);
        self.fabric.dram_set_u16(0x0402, 0x4E73);
        self.fabric.dram_set_u16(0x0404, 0x4E73);
        self.fabric.dram_set_u32(0x0008, 0x0000_0400);
        self.fabric.dram_set_u32(0x000C, 0x0000_0400);
        for v in 4..=255u32 {
            self.fabric.dram_set_u32(v * 4, 0x0000_0404);
        }
        self.fabric.dram_set_u32(0x0804, 0x0000_0001);

        // OP STOP list at $1000
        self.fabric.dram_set_u32(0x1000, 0x0000_0000);
        self.fabric.dram_set_u32(0x1004, 0x0000_0004);
        let vde = self.fabric.tom().get16(op::VDE);
        let tom = self.fabric.tom_mut();
        tom.set16(op::OLP, 0x1000);
        tom.set16(op::OLP + 2, 0x0000);
        tom.set16(op::BORD1, 0x0000);
        tom.set16(op::BORD2, 0x0000);
        tom.set16(op::VI, vde.wrapping_add(1));

        // Big-endian GPU/DSP + GPU auth magic
        self.gpu.data_org = 0x0007_0007;
        self.dsp.data_org = 0x0007_0007;
        self.fabric.gpu_sram[0..4].copy_from_slice(&GPU_AUTH_MAGIC.to_be_bytes());

        self.fabric.jerry.init_post_bios();
        self.fabric.jerry.write_u16(0x00F1_0014, 0x0004);
        self.fabric.jerry.write_u16(0x00F1_0012, 0x00B5);

        let mut bus = M68kBusView {
            fabric: &mut self.fabric,
            gpu: &mut self.gpu,
            dsp: &mut self.dsp,
            bios_rsa_armed: &mut self.bios_rsa_armed,
            bios_rsa_done: self.bios_rsa_done,
        };
        self.cpu.reset(&mut bus);
    }

    /// Returns `true` while the Jaguar Startup Intro (`jagbios.bin`) is still executing
    /// and has not yet handed control over to `vlm.abs` (`PC >= $00192000`).
    #[inline]
    pub fn is_in_intro(&self) -> bool {
        if !self.booted_with_intro {
            return false;
        }
        let pc = self.cpu.pc & 0x00FF_FFFF;
        // Stay `true` throughout `jagbios.bin` until our `$802000` handoff triggers `boot_direct_vlm()`.
        !(VLM_BASE_ADDR..0x001C_0000).contains(&pc)
    }

    #[inline]
    pub fn vlm_started(&self) -> bool {
        !self.is_in_intro()
            && self.fabric.dram_get_u32(0x0000_0100) >= VLM_BASE_ADDR
            && self.fabric.dram_get_u32(VLM_VAR_ACTION) != 0xFFFF_FFFF
    }

    /// Returns `true` if Jeff Minter's built-in interactive VLM parameter editor (`editing` at `$1AE028`) is active.
    #[inline]
    pub fn is_editing(&self) -> bool {
        self.vlm_started() && self.fabric.dram_get_u16(0x001A_E028) != 0
    }

    /// Returns current `(bank_0_to_9, sub_effect_1_to_9)` directly from `vlm.abs` RAM!
    #[inline]
    pub fn current_bank_and_effect(&self) -> (usize, usize) {
        let bank = (self.fabric.dram_get_u16(VLM_VAR_IMATRIX) as usize).min(9);
        let eff = (self.fabric.dram_get_u16(VLM_VAR_SKID) as usize).clamp(1, 9);
        (bank, eff)
    }

    /// Directly select any of Jeff Minter's 10 banks (`0..=9`, where `9` = Secret Bank 10!)
    /// and 9 sub-effects (`1..=9`) using `vlm.abs`'s native `action` dispatch (`gm` / `skidoo`).
    pub fn select_preset(&mut self, bank: usize, sub_effect: usize) {
        let b = bank.min(9) as u16;
        let s = sub_effect.clamp(1, 9) as u16;
        self.initial_preset = (b as u8, s as u8);
        if !self.vlm_started() {
            self.need_initial_gm = true;
            return;
        }
        let was_unactivated = self.need_initial_gm;
        self.need_initial_gm = false;
        let cur_b = self.fabric.dram_get_u16(VLM_VAR_IMATRIX);
        self.fabric.dram_set_u16(VLM_VAR_IMATRIX, b);
        self.fabric.dram_set_u16(VLM_VAR_SKID, s);
        if was_unactivated || b != cur_b {
            self.fabric.dram_set_u32(VLM_VAR_ACTION, VLM_FN_GM);
        } else {
            self.fabric.dram_set_u32(VLM_VAR_ACTION, VLM_FN_SKIDOO);
        }
    }

    #[inline]
    pub fn set_button(&mut self, btn: JagButton, pressed: bool) {
        self.fabric.jerry.set_button(btn, pressed);
    }

    #[inline]
    pub fn clear_buttons(&mut self) {
        self.fabric.jerry.clear_buttons();
    }

    /// Feed live stereo `44.1 kHz` PCM samples into `Jerry`'s I2S receiver (`LRXD`/`RRXD`).
    #[inline]
    pub fn push_live_pcm(&mut self, samples: &[(i16, i16)]) {
        self.fabric.jerry.push_live_pcm(samples);
    }

    #[inline]
    pub fn clear_live_pcm(&mut self) {
        self.fabric.jerry.clear_live_pcm();
    }

    /// Drain newly synthesized Jaguar Startup Intro audio resampled to `dst_rate_hz`.
    #[inline]
    pub fn drain_intro_audio(&mut self, dst_rate_hz: u32, out: &mut Vec<(i16, i16)>) {
        if self.is_in_intro() {
            self.fabric.jerry.drain_tx_resampled(dst_rate_hz, out);
        } else {
            self.fabric.jerry.discard_tx_audio();
        }
    }

    /// Current rendered RGBA8888 framebuffer (`MAX_FB_WIDTH` stride, active `width × height`).
    #[inline]
    pub fn frame_rgba(&self) -> (&[u8], usize, usize, usize) {
        let tom = self.fabric.tom();
        let h = if tom.rows_written_last > 0 {
            tom.rows_written_last.min(MAX_FB_HEIGHT)
        } else {
            tom.height.min(MAX_FB_HEIGHT)
        };
        (
            &tom.frame_rgba,
            MAX_FB_WIDTH,
            tom.width.min(MAX_FB_WIDTH),
            h.max(1),
        )
    }

    #[inline]
    fn sync_m68k_irq(&mut self) {
        let jerry_active = self.fabric.jerry.irq_request_active();
        if self.fabric.tom().m68k_irq_active(jerry_active) {
            self.cpu.set_irq(2);
        } else {
            self.cpu.set_irq(0);
        }
        self.fabric.pending_m68k_irq_check = false;
    }

    fn dispatch_cross_risc_irqs(&mut self) {
        if self.fabric.pending_gpu_int0 {
            self.fabric.pending_gpu_int0 = false;
            let mut bus = RiscBusAdapter {
                fabric: &mut self.fabric,
                other_risc: &mut self.dsp,
                tom_override: None,
            };
            self.gpu.set_irq_line(0, true, &mut bus);
        }
        if self.fabric.pending_dsp_int0 {
            self.fabric.pending_dsp_int0 = false;
            let mut bus = RiscBusAdapter {
                fabric: &mut self.fabric,
                other_risc: &mut self.gpu,
                tom_override: None,
            };
            self.dsp.set_irq_line(0, true, &mut bus);
        }
    }

    /// Execute one complete NTSC video field (`~60.05 Hz`, `524` halflines).
    pub fn step_frame(&mut self) {
        // Once `vlm.abs` takes over from `jagbios.bin`, latch `booted_with_intro = false`
        // so `is_in_intro()` never flickers if an ISR runs in low RAM.
        if self.booted_with_intro && !self.is_in_intro() {
            self.booted_with_intro = false;
            self.fabric.jerry.discard_tx_audio();
        } else if self.booted_with_intro && self.frame_count > 600 {
            // Safety watchdog (~10s): if a non-Series-K boot ROM fails RSA handoff,
            // cut straight over to Jeff Minter's `VLM-1` instead of staying on a red cube.
            self.boot_direct_vlm();
        }

        let vp_raw = self.fabric.tom().vp() & 0x07FF;
        let field_halflines = if (200..=1200).contains(&(vp_raw + 1)) {
            vp_raw + 1
        } else {
            524
        };

        // NTSC halfline = 31.7777 us = ~845 RISC clocks (26.59 MHz) / ~422 M68000 clocks (13.295 MHz).
        // Subdivide each halfline into 2 quanta (423 + 422 RISC clocks < 603-clock 44.1 kHz I2S period)
        // so I2S word strobes and 68K<->GPU/DSP mailbox syncs interleave cleanly without losing interrupts!
        const SUB_RISC: [u32; 2] = [423, 422];
        const SUB_M68K: [u32; 2] = [211, 211];
        let mut halflines_run = 0u32;

        for _ in 0..field_halflines {
            halflines_run += 1;
            // 1. Advance VC and check Vertical Interrupt (`VI`)
            self.vc = self.vc.wrapping_add(1);
            if (self.vc & 0x07FF) > vp_raw && vp_raw > 0 {
                self.lower_field = !self.lower_field;
                self.vc = if self.lower_field { 0x0800 } else { 0x0000 };
            }

            if (self.vc & 0x07FF) == self.fabric.tom().vi() {
                self.fabric.tom_mut().video_int_pending = 1;
                if self.fabric.tom().irq_enabled(IRQ_VIDEO) {
                    self.cpu.set_irq(2);
                }
                {
                    let mut bus = RiscBusAdapter {
                        fabric: &mut self.fabric,
                        other_risc: &mut self.dsp,
                        tom_override: None,
                    };
                    self.gpu.set_irq_line(4, true, &mut bus); // GPUIRQ_VIDEO
                }
            }

            // 2. Run Object Processor for this halfline
            let op_irq = {
                let mut tom = self.fabric.tom.take().expect("TomVideo present");
                let irq = {
                    let mut op_bus = OpBusAdapter {
                        fabric: &mut self.fabric,
                        gpu: &mut self.gpu,
                        dsp: &mut self.dsp,
                    };
                    tom.exec_halfline(self.vc, &mut op_bus)
                };
                self.fabric.tom = Some(tom);
                irq
            };
            if op_irq {
                self.cpu.set_irq(2);
            }

            // 3. Run 2 interleaved CPU / GPU / DSP / Timer / I2S sub-slices
            for s in 0..2 {
                let r_clks = SUB_RISC[s];
                let m_clks = SUB_M68K[s];

                // 3a. Tick TOM PIT
                let (tom_gpu_pit, tom_cpu_pit) = self.fabric.tom_mut().tick_pit(r_clks as i64);
                if tom_gpu_pit {
                    let mut bus = RiscBusAdapter {
                        fabric: &mut self.fabric,
                        other_risc: &mut self.dsp,
                        tom_override: None,
                    };
                    self.gpu.set_irq_line(2, true, &mut bus); // GPUIRQ_TIMER
                }
                if tom_cpu_pit {
                    self.cpu.set_irq(2);
                }

                // 3b. Tick JERRY PIT1/PIT2 & I2S Word Clock
                let jev = self.fabric.jerry.tick(r_clks);
                if jev.dsp_ssi_irq || jev.dsp_timer0_irq || jev.dsp_timer1_irq {
                    let mut bus = RiscBusAdapter {
                        fabric: &mut self.fabric,
                        other_risc: &mut self.gpu,
                        tom_override: None,
                    };
                    if jev.dsp_ssi_irq {
                        self.dsp.set_irq_line(1, true, &mut bus); // DSPIRQ_SSI
                    }
                    if jev.dsp_timer0_irq {
                        self.dsp.set_irq_line(2, true, &mut bus); // DSPIRQ_TIMER0
                    }
                    if jev.dsp_timer1_irq {
                        self.dsp.set_irq_line(3, true, &mut bus); // DSPIRQ_TIMER1
                    }
                }
                if jev.cpu_irq_edge && self.fabric.tom().irq_enabled(IRQ_DSP) {
                    self.cpu.set_irq(2);
                }

                // 3c. Step M68000
                self.sync_m68k_irq();
                {
                    let mut bus = M68kBusView {
                        fabric: &mut self.fabric,
                        gpu: &mut self.gpu,
                        dsp: &mut self.dsp,
                        bios_rsa_armed: &mut self.bios_rsa_armed,
                        bios_rsa_done: self.bios_rsa_done,
                    };
                    self.cpu.execute(&mut bus, m_clks as i32);
                }
                if self.booted_with_intro {
                    let pc24 = self.cpu.pc & 0x00FF_FFFF;
                    if (CART_ENTRY_ADDR..CART_ENTRY_ADDR + 0x100).contains(&pc24) {
                        // `jagbios.bin` has completed the Jaguar Startup Intro and jumped to `$802000`:
                        // perform a clean hardware handoff into `VLM-1` (zeroing BIOS DRAM/SRAM/Blitter residue).
                        let saved_tx_nz = self.fabric.jerry.tx_nonzero_samples;
                        self.boot_direct_vlm();
                        self.fabric.jerry.tx_nonzero_samples = saved_tx_nz;
                        self.frame_count += 1;
                        return;
                    }
                }
                if self.fabric.pending_m68k_irq_check {
                    self.sync_m68k_irq();
                }

                // 3d. Step Tom GPU
                if self.gpu.is_running() {
                    let mut bus = RiscBusAdapter {
                        fabric: &mut self.fabric,
                        other_risc: &mut self.dsp,
                        tom_override: None,
                    };
                    self.gpu.exec(r_clks as i32, &mut bus);
                    if !self.gpu.is_running() && self.bios_rsa_armed && !self.bios_rsa_done {
                        self.bios_rsa_armed = false;
                        self.bios_rsa_done = true;
                        self.fabric.gpu_sram[0..4]
                            .copy_from_slice(&GPU_AUTH_MAGIC.to_be_bytes());
                    }
                }
                self.dispatch_cross_risc_irqs();
                if self.fabric.pending_m68k_irq_check {
                    self.sync_m68k_irq();
                }

                // 3e. Step Jerry DSP
                if self.dsp.is_running() {
                    if (self.fabric.jerry.smode & 0x1F) == 0x14
                        && self.fabric.dsp_sram[0x0C58..0x0C5C] == [0x37, 0xDE, 0xD4, 0xA2]
                    {
                        self.fabric.dsp_sram[0x0C58..0x0C5C]
                            .copy_from_slice(&0x37DE_D4A0u32.to_be_bytes());
                        self.fabric.dsp_sram[0x0E04..0x0E08]
                            .copy_from_slice(&0x0000_7FFFu32.to_be_bytes());
                    }
                    let mut bus = RiscBusAdapter {
                        fabric: &mut self.fabric,
                        other_risc: &mut self.gpu,
                        tom_override: None,
                    };
                    self.dsp.exec(r_clks as i32, &mut bus);
                }
                self.dispatch_cross_risc_irqs();
                if self.fabric.pending_m68k_irq_check {
                    self.sync_m68k_irq();
                }
            }

            if (self.vc & 0x07FF) == 0 {
                break;
            }
        }

        self.last_field_sysclks = halflines_run * 845;

        if self.need_initial_gm && self.vlm_started() {
            let (b, s) = self.initial_preset;
            self.select_preset(b as usize, s as usize);
        }

        self.frame_count += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count_lit_pixels(rgba: &[u8], stride: usize, w: usize, h: usize) -> (usize, [u64; 3]) {
        let mut lit = 0usize;
        let mut sum = [0u64; 3];
        for y in 0..h {
            let row = &rgba[y * stride * 4..(y * stride + w) * 4];
            for px in row.as_chunks::<4>().0 {
                if px[0] > 8 || px[1] > 8 || px[2] > 8 {
                    lit += 1;
                    sum[0] += px[0] as u64;
                    sum[1] += px[1] as u64;
                    sum[2] += px[2] as u64;
                }
            }
        }
        (lit, sum)
    }

    fn dump_bmp_if_requested(name: &str, rgba: &[u8], stride: usize, w: usize, h: usize) {
        let Ok(dir) = std::env::var("JAG_DUMP_DIR") else {
            return;
        };
        let row_bytes = (w * 3 + 3) & !3;
        let img_size = row_bytes * h;
        let file_size = 54 + img_size;
        let mut buf = Vec::with_capacity(file_size);
        buf.extend_from_slice(b"BM");
        buf.extend_from_slice(&(file_size as u32).to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&54u32.to_le_bytes());
        buf.extend_from_slice(&40u32.to_le_bytes());
        buf.extend_from_slice(&(w as i32).to_le_bytes());
        buf.extend_from_slice(&(h as i32).to_le_bytes()); // bottom-up
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&24u16.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&(img_size as u32).to_le_bytes());
        buf.extend_from_slice(&2835i32.to_le_bytes());
        buf.extend_from_slice(&2835i32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        for y in (0..h).rev() {
            let src = &rgba[y * stride * 4..(y * stride + w) * 4];
            for px in src.as_chunks::<4>().0 {
                buf.push(px[2]); // B
                buf.push(px[1]); // G
                buf.push(px[0]); // R
            }
            while (buf.len() - 54) % row_bytes != 0 {
                buf.push(0);
            }
        }
        let path = std::path::Path::new(&dir).join(format!("{name}.bmp"));
        let _ = std::fs::write(path, buf);
    }

    #[test]
    fn verify_procedural_wavetable_rom_synthesis() {
        let rom = wavetable::wavetable_rom();
        assert_eq!(rom.len(), 4096);
        // ROM_SINE peak at index 31 (quarter wave = +32767) and index 95 (-32767)
        let peak_pos = i32::from_be_bytes(rom[512 + 31 * 4..512 + 32 * 4].try_into().unwrap());
        let peak_neg = i32::from_be_bytes(rom[512 + 95 * 4..512 + 96 * 4].try_into().unwrap());
        assert_eq!(peak_pos, 32767);
        assert_eq!(peak_neg, -32767);
        // ROM_DELTA impulse peak at index 63 (+32767)
        let delta_peak =
            i32::from_be_bytes(rom[6 * 512 + 63 * 4..6 * 512 + 64 * 4].try_into().unwrap());
        assert_eq!(delta_peak, 0x7FFF);
    }

    #[test]
    fn verify_nointro_j64_bios_header_and_wordswap_normalization() {
        // Exact 8-byte reset vector of `[BIOS] Atari Jaguar (World).j64` (`SSP = $00000000`, `PC = $00E00008`)
        let mut fake_bios = vec![0u8; BIOS_ROM_SIZE];
        fake_bios[0..8].copy_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x00, 0xE0, 0x00, 0x08]);
        fake_bios[0x188..0x18C].copy_from_slice(&[0x00, 0xF0, 0x32, 0xEC]);

        let norm_be = JaguarRomSet::normalize_jagbios_bytes(&fake_bios)
            .expect("No-Intro `[BIOS] Atari Jaguar (World).j64` with SSP=0 must be accepted");
        assert_eq!(&norm_be[0..8], &[0x00, 0x00, 0x00, 0x00, 0x00, 0xE0, 0x00, 0x08]);
        assert!(JaguarRomSet::is_series_k_bios(&norm_be));

        // 16-bit word-swapped dump must normalize to identical big-endian bytes
        let mut swapped = fake_bios.clone();
        for pair in swapped.as_chunks_mut::<2>().0 {
            pair.swap(0, 1);
        }
        let norm_ws = JaguarRomSet::normalize_jagbios_bytes(&swapped)
            .expect("Word-swapped Jaguar BIOS must normalize cleanly");
        assert_eq!(norm_ws, norm_be);
    }

    #[test]
    fn verify_jagbios_intro_video_audio_and_handoff() {
        let any_128k_on_disk = JaguarRomSet::candidate_dirs().into_iter().any(|dir| {
            std::fs::read_dir(dir).ok().is_some_and(|entries| {
                entries.flatten().any(|e| {
                    let p = e.path();
                    p.is_file()
                        && JaguarRomSet::is_rom_candidate_ext(&p)
                        && e.metadata().is_ok_and(|m| m.len() == BIOS_ROM_SIZE as u64)
                })
            })
        });
        let Some(mut vm) = JaguarVm::try_discover() else {
            // Clean CI / fresh checkout without external BYOR ROMs: skip gracefully
            return;
        };
        if any_128k_on_disk {
            assert!(
                vm.has_bios(),
                "128 KB Jaguar BIOS found on disk, so vm.has_bios() must be true!"
            );
        }
        if !vm.has_bios() {
            return;
        }
        vm.boot_with_intro();
        assert!(vm.is_in_intro());

        let mut intro_audio = Vec::new();
        let mut peak_lit_pixels = 0usize;
        let mut post_intro_lit_pixels = 0usize;
        let mut transitioned_frame = None;

        for f in 1..=520 {
            if transitioned_frame.is_some() {
                let mut pcm = Vec::with_capacity(735);
                for i in 0..735 {
                    let t = ((f * 735 + i) as f64) / 44_100.0;
                    let bass = (t * std::f64::consts::TAU * 85.0).sin() * 14_000.0;
                    let mid = (t * std::f64::consts::TAU * 440.0).sin() * 9_000.0;
                    let high = (t * std::f64::consts::TAU * 3_500.0).sin() * 6_000.0;
                    let l = (bass + mid + high) as i16;
                    let r = (bass - mid + high) as i16;
                    pcm.push((l, r));
                }
                vm.push_live_pcm(&pcm);
            }
            vm.step_frame();
            vm.drain_intro_audio(44_100, &mut intro_audio);
            let (rgba, stride, w, h) = vm.frame_rgba();
            let (lit, sum) = count_lit_pixels(rgba, stride, w, h);
            if transitioned_frame.is_none() {
                if lit > peak_lit_pixels {
                    peak_lit_pixels = lit;
                }
            } else if lit > post_intro_lit_pixels {
                post_intro_lit_pixels = lit;
            }
            if matches!(f, 75 | 140 | 210 | 330) {
                dump_bmp_if_requested(&format!("intro_f{f:03}"), rgba, stride, w, h);
            }
            if std::env::var("JAG_TEST_TRACE").is_ok() && (f % 30 == 0 || transitioned_frame.is_some()) {
                eprintln!(
                    "[INTRO f={:03}] pc=${:06X} in_intro={} vlm_started={} w={}x{} lit={} rgb_sum={:?}",
                    f,
                    vm.cpu.pc,
                    vm.is_in_intro(),
                    vm.vlm_started(),
                    w,
                    h,
                    lit,
                    sum,
                );
            }
            if !vm.is_in_intro() && transitioned_frame.is_none() {
                transitioned_frame = Some(f);
            }
            if let Some(tf) = transitioned_frame
                && f >= tf + 45
            {
                break;
            }
        }

        let max_amp = intro_audio
            .iter()
            .map(|&(l, r)| (l as i32).abs().max((r as i32).abs()))
            .max()
            .unwrap_or(0);

        assert!(
            peak_lit_pixels > 1500,
            "Expected Jaguar BIOS intro graphics, got peak_lit_pixels={peak_lit_pixels}"
        );
        assert!(
            max_amp > 1000 && vm.fabric.jerry.tx_nonzero_samples > 20_000,
            "Expected authentic Jerry startup audio (roar + whoosh + jingle), got max_amp={max_amp}, nz={}",
            vm.fabric.jerry.tx_nonzero_samples
        );
        assert!(
            transitioned_frame.is_some(),
            "Expected jagbios.bin to finish intro and jump into vlm.abs, stuck at PC=${:06X} BG=${:04X}",
            vm.cpu.pc,
            vm.fabric.tom().get16(op::BG)
        );
        assert!(
            post_intro_lit_pixels > 500,
            "Expected VLM-1 to render live visuals immediately after Jaguar Intro handoff, got post_intro_lit_pixels={post_intro_lit_pixels}"
        );
    }

    #[test]
    fn verify_direct_vlm_audio_reactive_presets() {
        let Some(mut vm) = JaguarVm::try_discover() else {
            return;
        };
        vm.boot_direct_vlm();
        assert!(!vm.is_in_intro());

        let mut phase = 0.0f64;
        let mut pcm_chunk = Vec::with_capacity(735);

        let mut peak_lit = 0usize;
        let mut peak_fft_nz = 0usize;
        for f in 1..=150 {
            pcm_chunk.clear();
            for i in 0..735 {
                let t = phase + (i as f64) / 44_100.0;
                // Rich multi-band signal (sub-bass kick + mid synth + hi-hat) for ians.s 64-bin FFT
                let bass = (t * std::f64::consts::TAU * 85.0).sin() * 14_000.0;
                let mid = (t * std::f64::consts::TAU * 440.0).sin() * 9_000.0;
                let high = (t * std::f64::consts::TAU * 3_500.0).sin() * 6_000.0;
                let l = (bass + mid + high) as i16;
                let r = (bass - mid + high) as i16;
                pcm_chunk.push((l, r));
            }
            phase += 735.0 / 44_100.0;
            vm.push_live_pcm(&pcm_chunk);
            vm.step_frame();

            if f == 20 {
                assert!(vm.vlm_started(), "Expected vlm.abs started by frame 20");
            }
            if f == 45 {
                let (rgba, stride, w, h) = vm.frame_rgba();
                dump_bmp_if_requested("vlm_b1_e4_f045", rgba, stride, w, h);
                vm.select_preset(2, 7); // Bank 3 - Effect 7
            }
            if f == 95 {
                let (rgba, stride, w, h) = vm.frame_rgba();
                dump_bmp_if_requested("vlm_b3_e7_f095", rgba, stride, w, h);
                vm.select_preset(9, 5); // Secret Bank 10 - Effect 5!
            }
            if f == 145 {
                let (rgba, stride, w, h) = vm.frame_rgba();
                dump_bmp_if_requested("vlm_b10_e5_f145", rgba, stride, w, h);
            }

            let fft_nz = vm.fabric.dsp_sram[0x34..0x134]
                .iter()
                .filter(|&&b| b != 0)
                .count();
            peak_fft_nz = peak_fft_nz.max(fft_nz);

            let (rgba, stride, w, h) = vm.frame_rgba();
            let (lit, _sum) = count_lit_pixels(rgba, stride, w, h);
            peak_lit = peak_lit.max(lit);
            if std::env::var("JAG_TEST_TRACE").is_ok() && f % 30 == 0 {
                let cobuf_nz = vm.fabric.dram[0x1E_8274..0x1E_8474]
                    .iter()
                    .filter(|&&b| b != 0)
                    .count();
                eprintln!(
                    "[VLM f={:03}] bank_eff={:?} tx_nz={} fft_nz={} cobuf_nz={} lit={}",
                    f,
                    vm.current_bank_and_effect(),
                    vm.fabric.jerry.tx_nonzero_samples,
                    fft_nz,
                    cobuf_nz,
                    lit,
                );
            }
        }

        assert_eq!(vm.current_bank_and_effect(), (9, 5));
        assert!(
            peak_fft_nz > 64,
            "Expected non-zero 64-bin FFT spectrum from Jerry DSP `ians.s`, got peak_fft_nz={peak_fft_nz}"
        );
        assert!(
            peak_lit > 1000,
            "Expected live audio-reactive VLM-1 pixels rendered by Tom GPU/Blitter/OP, got peak_lit={peak_lit}"
        );
    }
}
