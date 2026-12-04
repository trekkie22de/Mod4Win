//! Atari Jaguar `Tom` Video Controller & Object Processor (`$F00000..$F03FFF`).
//!
//! Ported from Virtual Jaguar's `tom.c` and `op.c`:
//! - Exact `CRY16`, `RGB16`, `MIX16` (`VARMOD`), and `24-bpp` scanline output to RGBA8888
//! - `CLUT` (`$F00400..$F007FF` mirrored A/B) and 720-pixel line buffer (`$F01800..`)
//! - Full Object Processor (`Bitmap`, `Scaled Bitmap`, `GPU Interrupt`, `Branch`, `Stop`)
//!   with `1/2/4/8/16/24`-bpp, `TRANS`, `REFLECT`, `RMW` saturating CRY blend, and DRAM write-back
//! - `TOM` `INT1` CPU interrupt controller and `PIT` programmable timer.

use std::sync::OnceLock;

pub trait OpBus {
    fn op_read_u32(&mut self, addr: u32) -> u32;
    fn op_write_u32(&mut self, addr: u32, val: u32);
    fn op_gpu_irq3_and_wait_obf(&mut self, tom: &mut TomVideo) -> bool;
}

pub const MEMCON1: usize = 0x00;
pub const MEMCON2: usize = 0x02;
pub const HC: usize = 0x04;
pub const VC: usize = 0x06;
pub const OLP: usize = 0x20;
pub const OBF: usize = 0x26;
pub const VMODE: usize = 0x28;
pub const BORD1: usize = 0x2A;
pub const BORD2: usize = 0x2C;
pub const HP: usize = 0x2E;
pub const HBB: usize = 0x30;
pub const HBE: usize = 0x32;
pub const HS: usize = 0x34;
pub const HVS: usize = 0x36;
pub const HDB1: usize = 0x38;
pub const HDB2: usize = 0x3A;
pub const HDE: usize = 0x3C;
pub const VP: usize = 0x3E;
pub const VBB: usize = 0x40;
pub const VBE: usize = 0x42;
pub const VS: usize = 0x44;
pub const VDB: usize = 0x46;
pub const VDE: usize = 0x48;
pub const VEB: usize = 0x4A;
pub const VEE: usize = 0x4C;
pub const VI: usize = 0x4E;
pub const HEQ: usize = 0x54;
pub const BG: usize = 0x58;
pub const INT1: usize = 0xE0;

pub const IRQ_VIDEO: u8 = 0;
pub const IRQ_GPU: u8 = 1;
pub const IRQ_OPFLAG: u8 = 2;
pub const IRQ_TIMER: u8 = 3;
pub const IRQ_DSP: u8 = 4;

// Centered on `HC = 859` (`span = 1408 / 4 = 352 px`) so Jeff Minter's `384`-pixel VLM-1
// split canvas (`x = -8..183` + `x = 184..375`, symmetry axis `lbuf[184]` at `HDB1 = 123`)
// maps `lbuf[184]` to `184 - 8 = 176 = 352 / 2` (exact horizontal center on 4:3 & windowed)!
const DEFAULT_LEFT_VISIBLE_HC: i32 = 155;
const DEFAULT_RIGHT_VISIBLE_HC: i32 = 1563;
const DEFAULT_TOP_VISIBLE_VC: u16 = 31;
const DEFAULT_BOTTOM_VISIBLE_VC: u16 = 511;

pub const MAX_FB_WIDTH: usize = 704;
pub const MAX_FB_HEIGHT: usize = 256;

const PHRASE_WIDTH_PIXELS: [i32; 8] = [64, 32, 16, 8, 4, 2, 0, 0];

#[rustfmt::skip]
const REDCV: [[u8; 16]; 16] = [
    [  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0],
    [ 34, 34, 34, 34, 34, 34, 34, 34, 34, 34, 34, 34, 34, 34, 19,  0],
    [ 68, 68, 68, 68, 68, 68, 68, 68, 68, 68, 68, 68, 64, 43, 21,  0],
    [102,102,102,102,102,102,102,102,102,102,102, 95, 71, 47, 23,  0],
    [135,135,135,135,135,135,135,135,135,135,130,104, 78, 52, 26,  0],
    [169,169,169,169,169,169,169,169,169,170,141,113, 85, 56, 28,  0],
    [203,203,203,203,203,203,203,203,203,183,153,122, 91, 61, 30,  0],
    [237,237,237,237,237,237,237,237,230,197,164,131, 98, 65, 32,  0],
    [255,255,255,255,255,255,255,255,247,214,181,148, 15, 82, 49,  7],
    [255,255,255,255,255,255,255,255,255,235,204,173,143,112, 81, 51],
    [255,255,255,255,255,255,255,255,255,255,227,198,170,141,113, 85],
    [255,255,255,255,255,255,255,255,255,255,249,223,197,171,145,119],
    [255,255,255,255,255,255,255,255,255,255,255,248,224,200,177,153],
    [255,255,255,255,255,255,255,255,255,255,255,255,252,230,208,187],
    [255,255,255,255,255,255,255,255,255,255,255,255,255,255,240,221],
    [255,255,255,255,255,255,255,255,255,255,255,255,255,255,255,255],
];

#[rustfmt::skip]
const GREENCV: [[u8; 16]; 16] = [
    [  0, 17, 34, 51, 68, 85,102,119,136,153,170,187,204,221,238,255],
    [  0, 19, 38, 57, 77, 96,115,134,154,173,192,211,231,250,255,255],
    [  0, 21, 43, 64, 86,107,129,150,172,193,215,236,255,255,255,255],
    [  0, 23, 47, 71, 95,119,142,166,190,214,238,255,255,255,255,255],
    [  0, 26, 52, 78,104,130,156,182,208,234,255,255,255,255,255,255],
    [  0, 28, 56, 85,113,141,170,198,226,255,255,255,255,255,255,255],
    [  0, 30, 61, 91,122,153,183,214,244,255,255,255,255,255,255,255],
    [  0, 32, 65, 98,131,164,197,230,255,255,255,255,255,255,255,255],
    [  0, 32, 65, 98,131,164,197,230,255,255,255,255,255,255,255,255],
    [  0, 30, 61, 91,122,153,183,214,244,255,255,255,255,255,255,255],
    [  0, 28, 56, 85,113,141,170,198,226,255,255,255,255,255,255,255],
    [  0, 26, 52, 78,104,130,156,182,208,234,255,255,255,255,255,255],
    [  0, 23, 47, 71, 95,119,142,166,190,214,238,255,255,255,255,255],
    [  0, 21, 43, 64, 86,107,129,150,172,193,215,236,255,255,255,255],
    [  0, 19, 38, 57, 77, 96,115,134,154,173,192,211,231,250,255,255],
    [  0, 17, 34, 51, 68, 85,102,119,136,153,170,187,204,221,238,255],
];

#[rustfmt::skip]
const BLUECV: [[u8; 16]; 16] = [
    [255,255,255,255,255,255,255,255,255,255,255,255,255,255,255,255],
    [255,255,255,255,255,255,255,255,255,255,255,255,255,255,240,221],
    [255,255,255,255,255,255,255,255,255,255,255,255,252,230,208,187],
    [255,255,255,255,255,255,255,255,255,255,255,248,224,200,177,153],
    [255,255,255,255,255,255,255,255,255,255,249,223,197,171,145,119],
    [255,255,255,255,255,255,255,255,255,255,227,198,170,141,113, 85],
    [255,255,255,255,255,255,255,255,255,235,204,173,143,112, 81, 51],
    [255,255,255,255,255,255,255,255,247,214,181,148,115, 82, 49, 17],
    [237,237,237,237,237,237,237,237,230,197,164,131, 98, 65, 32,  0],
    [203,203,203,203,203,203,203,203,203,183,153,122, 91, 61, 30,  0],
    [169,169,169,169,169,169,169,169,169,170,141,113, 85, 56, 28,  0],
    [135,135,135,135,135,135,135,135,135,135,130,104, 78, 52, 26,  0],
    [102,102,102,102,102,102,102,102,102,102,102, 95, 71, 47, 23,  0],
    [ 68, 68, 68, 68, 68, 68, 68, 68, 68, 68, 68, 68, 64, 43, 21,  0],
    [ 34, 34, 34, 34, 34, 34, 34, 34, 34, 34, 34, 34, 34, 34, 19,  0],
    [  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0],
];

pub struct TomVideo {
    pub ram: [u8; 0x4000],
    pub cry_lut: Vec<[u8; 4]>,
    pub rgb16_lut: Vec<[u8; 4]>,
    pub mix16_lut: Vec<[u8; 4]>,
    pub blend_y: Vec<u8>,
    pub blend_cr: Vec<u8>,

    pub width: usize,
    pub height: usize,
    pub rows_written_cur: usize,
    pub rows_written_last: usize,
    pub frame_rgba: Vec<u8>,

    pub timer_prescaler: u32,
    pub timer_divider: u32,
    pub timer_counter: i64,

    pub jerry_int_pending: u8,
    pub timer_int_pending: u8,
    pub object_int_pending: u8,
    pub gpu_int_pending: u8,
    pub video_int_pending: u8,

    pub obf_written_flag: bool,
    pub hc_rng_counter: u16,
}

impl Default for TomVideo {
    fn default() -> Self {
        Self::new()
    }
}

struct TomLuts {
    cry_lut: Vec<[u8; 4]>,
    rgb16_lut: Vec<[u8; 4]>,
    mix16_lut: Vec<[u8; 4]>,
    blend_y: Vec<u8>,
    blend_cr: Vec<u8>,
}

static TOM_LUTS: OnceLock<TomLuts> = OnceLock::new();

fn shared_tom_luts() -> &'static TomLuts {
    TOM_LUTS.get_or_init(|| {
        let mut cry_lut = vec![[0u8; 4]; 0x10000];
        let mut rgb16_lut = vec![[0u8; 4]; 0x10000];
        let mut mix16_lut = vec![[0u8; 4]; 0x10000];
        for i in 0..0x10000usize {
            let r5 = ((i & 0xF800) >> 8) as u8;
            let g6 = ((i & 0x003F) << 2) as u8;
            let b5 = ((i & 0x07C0) >> 3) as u8;
            let rgb = [r5, g6, b5, 0xFF];
            rgb16_lut[i] = rgb;

            let cyan = (i >> 12) & 0x0F;
            let red = (i >> 8) & 0x0F;
            let y = (i & 0xFF) as u32;
            let r = (((REDCV[cyan][red] as u32) * y) >> 8) as u8;
            let g = (((GREENCV[cyan][red] as u32) * y) >> 8) as u8;
            let b = (((BLUECV[cyan][red] as u32) * y) >> 8) as u8;
            let cry = [r, g, b, 0xFF];
            cry_lut[i] = cry;
            mix16_lut[i] = if (i & 1) != 0 { rgb } else { cry };
        }

        let mut blend_y = vec![0u8; 0x10000];
        let mut blend_cr = vec![0u8; 0x10000];
        for i in 0..0x10000usize {
            let y = ((i >> 8) & 0xFF) as i32;
            let dy = (i as u8 as i8) as i32;
            blend_y[i] = (y + dy).clamp(0, 0xFF) as u8;

            let c1 = ((i >> 8) & 0x0F) as i32;
            let dc1 = (((i as u8) << 4) as i8 >> 4) as i32;
            let c2 = ((i >> 12) & 0x0F) as i32;
            let dc2 = (((i as u8) & 0xF0) as i8 >> 4) as i32;
            let r1 = (c1 + dc1).clamp(0, 0x0F) as u8;
            let r2 = (c2 + dc2).clamp(0, 0x0F) as u8;
            blend_cr[i] = (r2 << 4) | r1;
        }
        TomLuts {
            cry_lut,
            rgb16_lut,
            mix16_lut,
            blend_y,
            blend_cr,
        }
    })
}

impl TomVideo {
    pub fn new() -> Self {
        let luts = shared_tom_luts();
        let mut s = Self {
            ram: [0; 0x4000],
            cry_lut: luts.cry_lut.clone(),
            rgb16_lut: luts.rgb16_lut.clone(),
            mix16_lut: luts.mix16_lut.clone(),
            blend_y: luts.blend_y.clone(),
            blend_cr: luts.blend_cr.clone(),
            width: 352,
            height: 240,
            rows_written_cur: 0,
            rows_written_last: 240,
            frame_rgba: vec![0u8; MAX_FB_WIDTH * MAX_FB_HEIGHT * 4],
            timer_prescaler: 0,
            timer_divider: 0,
            timer_counter: 0,
            jerry_int_pending: 0,
            timer_int_pending: 0,
            object_int_pending: 0,
            gpu_int_pending: 0,
            video_int_pending: 0,
            obf_written_flag: false,
            hc_rng_counter: 0,
        };
        s.reset();
        s
    }

    #[inline]
    pub fn get16(&self, off: usize) -> u16 {
        u16::from_be_bytes([self.ram[off], self.ram[off + 1]])
    }

    #[inline]
    pub fn set16(&mut self, off: usize, val: u16) {
        let b = val.to_be_bytes();
        self.ram[off] = b[0];
        self.ram[off + 1] = b[1];
    }

    pub fn reset(&mut self) {
        self.ram.fill(0);
        // NTSC power-on defaults (matches TOMReset in tom.c)
        self.set16(MEMCON1, 0x1861);
        self.set16(MEMCON2, 0x35CC);
        self.set16(HP, 844);
        self.set16(HBB, 1713);
        self.set16(HBE, 125);
        self.set16(HS, 1741);
        self.set16(HVS, 651);
        self.set16(HDB1, 203);
        self.set16(HDB2, 203);
        self.set16(HDE, 1665);
        self.set16(VP, 523);
        self.set16(VBB, 500);
        self.set16(VBE, 24);
        self.set16(VS, 517);
        self.set16(VDB, 38);
        self.set16(VDE, 518);
        self.set16(VEB, 511);
        self.set16(VEE, 6);
        self.set16(HEQ, 784);
        self.set16(BG, 0);
        self.set16(VMODE, 0x06C1);

        self.width = self.calc_mode_width();
        self.height = self.calc_mode_height();
        self.rows_written_cur = 0;
        self.rows_written_last = self.height;
        for px in self.frame_rgba.as_chunks_mut::<4>().0 {
            *px = [0, 0, 0, 0xFF];
        }

        self.timer_prescaler = 0;
        self.timer_divider = 0;
        self.timer_counter = 0;

        self.jerry_int_pending = 0;
        self.timer_int_pending = 0;
        self.object_int_pending = 0;
        self.gpu_int_pending = 0;
        self.video_int_pending = 0;
        self.obf_written_flag = false;
        self.hc_rng_counter = 0;
    }

    #[inline]
    pub fn vp(&self) -> u16 {
        self.get16(VP)
    }

    #[inline]
    pub fn vi(&self) -> u16 {
        self.get16(VI)
    }

    #[inline]
    pub fn irq_enabled(&self, irq: u8) -> bool {
        (self.ram[INT1 + 1] & (1 << irq)) != 0
    }

    #[inline]
    pub fn pending_mask(&self, jerry_active: bool) -> u8 {
        let mut p = (self.timer_int_pending << IRQ_TIMER)
            | (self.object_int_pending << IRQ_OPFLAG)
            | (self.gpu_int_pending << IRQ_GPU)
            | (self.video_int_pending << IRQ_VIDEO);
        if self.jerry_int_pending != 0 || jerry_active {
            p |= 1 << IRQ_DSP;
        }
        p
    }

    #[inline]
    pub fn m68k_irq_active(&self, jerry_active: bool) -> bool {
        (self.pending_mask(jerry_active) & self.ram[INT1 + 1]) != 0
    }

    pub fn clear_pending_irqs(&mut self, clear: u8) {
        if (clear & 0x01) != 0 {
            self.video_int_pending = 0;
        }
        if (clear & 0x02) != 0 {
            self.gpu_int_pending = 0;
        }
        if (clear & 0x04) != 0 {
            self.object_int_pending = 0;
        }
        if (clear & 0x08) != 0 {
            self.timer_int_pending = 0;
        }
        if (clear & 0x10) != 0 {
            self.jerry_int_pending = 0;
        }
    }

    fn reset_pit(&mut self) {
        if self.timer_prescaler != 0 {
            self.timer_counter =
                ((self.timer_prescaler as i64) + 1) * ((self.timer_divider as i64) + 1);
        } else {
            self.timer_counter = 0;
        }
    }

    /// Tick TOM PIT by `sysclks`; returns `(raise_gpu_timer_irq, raise_m68k_irq)`.
    pub fn tick_pit(&mut self, sysclks: i64) -> (bool, bool) {
        if self.timer_prescaler == 0 {
            return (false, false);
        }
        self.timer_counter -= sysclks;
        if self.timer_counter <= 0 {
            let period =
                ((self.timer_prescaler as i64) + 1) * ((self.timer_divider as i64) + 1);
            while self.timer_counter <= 0 {
                self.timer_counter += period.max(1);
            }
            self.timer_int_pending = 1;
            return (true, self.irq_enabled(IRQ_TIMER));
        }
        (false, false)
    }

    fn tom_readable(offset: u32) -> bool {
        let word = (offset & 0xFFFE) as usize;
        if word <= 0x000A
            || (0x0010..=0x0016).contains(&word)
            || word == 0x0020
            || word == 0x0022
            || word == 0x0050
            || word == 0x0052
            || word == 0x00E0
            || word == 0x0200
        {
            return true;
        }
        word >= 0x2000 || (0x0400..0x0800).contains(&word) || (0x1000..0x2000).contains(&word)
    }

    fn read_hc(&mut self) -> u16 {
        let hc = self.get16(HC);
        let ticks = ((self.get16(HP) & 0x03FF) + 1).max(1);
        self.hc_rng_counter = self.hc_rng_counter.wrapping_add(37);
        (hc & 0x0400) | (self.hc_rng_counter % ticks)
    }

    pub fn read_u8(&mut self, offset: u32) -> u8 {
        match offset {
            0x00F0_0050 => ((self.timer_prescaler >> 8) & 0xFF) as u8,
            0x00F0_0051 => (self.timer_prescaler & 0xFF) as u8,
            0x00F0_0052 => ((self.timer_divider >> 8) & 0xFF) as u8,
            0x00F0_0053 => (self.timer_divider & 0xFF) as u8,
            0x00F0_0004 => (self.read_hc() >> 8) as u8,
            0x00F0_0005 => (self.read_hc() & 0xFF) as u8,
            0x00F0_00E0 => 0,
            0x00F0_00E1 => {
                (self.jerry_int_pending << 4)
                    | (self.timer_int_pending << 3)
                    | (self.object_int_pending << 2)
                    | (self.gpu_int_pending << 1)
                    | self.video_int_pending
            }
            _ => {
                if !Self::tom_readable(offset) {
                    self.ram[MEMCON1 + ((offset & 1) as usize)]
                } else {
                    self.ram[(offset & 0x3FFF) as usize]
                }
            }
        }
    }

    pub fn read_u16(&mut self, offset: u32) -> u16 {
        if offset == 0x00F0_00E0 {
            return ((self.jerry_int_pending as u16) << 4)
                | ((self.timer_int_pending as u16) << 3)
                | ((self.object_int_pending as u16) << 2)
                | ((self.gpu_int_pending as u16) << 1)
                | (self.video_int_pending as u16);
        }
        if offset == 0x00F0_0004 {
            return self.read_hc();
        }
        let hi = self.read_u8(offset) as u16;
        let lo = self.read_u8(offset.wrapping_add(1)) as u16;
        (hi << 8) | lo
    }

    /// Writes a byte to TOM register/CLUT/LBUF space; returns `true` if `INT1` newly enabled a pending 68K IRQ.
    pub fn write_u8(&mut self, mut offset: u32, data: u8, jerry_active: bool) -> bool {
        if (0x00F0_8000..=0x00F0_BFFF).contains(&offset) {
            offset &= 0xFF7F_FFFF & !0x8000;
        }
        if !(0x00F0_0000..=0x00F0_3FFF).contains(&offset) {
            return false;
        }
        match offset {
            0x00F0_0050 => {
                self.timer_prescaler = (self.timer_prescaler & 0x00FF) | ((data as u32) << 8);
                self.reset_pit();
                return false;
            }
            0x00F0_0051 => {
                self.timer_prescaler = (self.timer_prescaler & 0xFF00) | (data as u32);
                self.reset_pit();
                return false;
            }
            0x00F0_0052 => {
                self.timer_divider = (self.timer_divider & 0x00FF) | ((data as u32) << 8);
                self.reset_pit();
                return false;
            }
            0x00F0_0053 => {
                self.timer_divider = (self.timer_divider & 0xFF00) | (data as u32);
                self.reset_pit();
                return false;
            }
            0x00F0_0400..=0x00F0_07FF => {
                let c = (offset & 0x5FF) as usize;
                self.ram[c] = data;
                self.ram[c + 0x200] = data;
                return false;
            }
            _ => {}
        }

        let off = (offset & 0x3FFF) as usize;
        if off == OBF || off == OBF + 1 {
            self.obf_written_flag = true;
        }
        if off == INT1 {
            self.clear_pending_irqs(data);
        }
        if off == INT1 + 1 {
            let newly_enabled = data & !self.ram[INT1 + 1];
            self.ram[off] = data;
            return (newly_enabled & self.pending_mask(jerry_active)) != 0;
        }
        self.ram[off] = data;
        false
    }

    pub fn write_u16(&mut self, mut offset: u32, mut data: u16, jerry_active: bool) -> bool {
        if (0x00F0_8000..=0x00F0_BFFF).contains(&offset) {
            offset &= !0x8000;
        }
        if !(0x00F0_0000..=0x00F0_3FFF).contains(&offset) {
            return false;
        }
        if offset == 0x00F0_0050 {
            self.timer_prescaler = data as u32;
            self.reset_pit();
            return false;
        }
        if offset == 0x00F0_0052 {
            self.timer_divider = data as u32;
            self.reset_pit();
            return false;
        }
        if offset == 0x00F0_00E0 {
            self.clear_pending_irqs((data >> 8) as u8);
        }
        if (0x00F0_0400..=0x00F0_07FE).contains(&offset) {
            let c = (offset & 0x5FF) as usize;
            self.set16(c, data);
            self.set16(c + 0x200, data);
            return false;
        }

        let off = (offset & 0x3FFF) as usize;
        if (0x30..=0x4E).contains(&off) {
            data &= 0x07FF;
        }
        if off == 0x2E || off == 0x36 || off == 0x54 {
            data &= 0x03FF;
        }
        let r0 = self.write_u8(0x00F0_0000 | (off as u32), (data >> 8) as u8, jerry_active);
        let r1 = self.write_u8(
            0x00F0_0000 | ((off + 1) as u32),
            (data & 0xFF) as u8,
            jerry_active,
        );
        if (0x28..=0x4F).contains(&off) {
            self.width = self.calc_mode_width().min(MAX_FB_WIDTH);
            self.height = self.calc_mode_height().min(MAX_FB_HEIGHT);
        }
        r0 || r1
    }

    fn top_visible(&self) -> u16 {
        let vdb = self.get16(VDB);
        let vp = self.get16(VP);
        if vdb == 0 || vdb == 38 || vp == 0 || vdb > vp {
            DEFAULT_TOP_VISIBLE_VC
        } else {
            vdb
        }
    }

    fn bottom_visible(&self) -> u16 {
        let vdb = self.get16(VDB);
        let vde = self.get16(VDE);
        let vp = self.get16(VP);
        if vde == 0 || (vde == 518 && vdb == 38) || vp == 0 || vde > vp {
            return DEFAULT_BOTTOM_VISIBLE_VC;
        }
        let top = self.top_visible();
        let max_bottom = top.saturating_add((MAX_FB_HEIGHT as u16) * 2);
        let res = vde.min(max_bottom);
        if res <= top {
            DEFAULT_BOTTOM_VISIBLE_VC
        } else {
            res
        }
    }

    fn linear_hc(&self, val: u16) -> i32 {
        let hp = (self.get16(HP) & 0x03FF) as i32;
        if (val & 0x0400) != 0 {
            ((val & 0x03FF) as i32) + hp + 1
        } else {
            (val & 0x03FF) as i32
        }
    }

    fn right_visible_hc(&self) -> i32 {
        let hde = self.get16(HDE);
        let hbb = self.get16(HBB);
        let hp = self.get16(HP) & 0x03FF;
        if hde == 0 || hp == 0 {
            return DEFAULT_RIGHT_VISIBLE_HC;
        }
        let hde_hc = self.linear_hc(hde);
        let hbb_hc = self.linear_hc(hbb);
        if hde_hc <= DEFAULT_LEFT_VISIBLE_HC || (hbb != 0 && hde_hc >= hbb_hc) {
            DEFAULT_RIGHT_VISIBLE_HC
        } else {
            hde_hc.min(DEFAULT_RIGHT_VISIBLE_HC)
        }
    }

    fn calc_mode_width(&self) -> usize {
        let vmode = self.get16(VMODE);
        let pwidth = (((vmode & 0x0E00) >> 9) + 1) as usize;
        let pwidth_scale = if pwidth >= 8 { pwidth / 4 } else { 1 };
        let span = (DEFAULT_RIGHT_VISIBLE_HC - DEFAULT_LEFT_VISIBLE_HC) as usize;
        ((span / pwidth) * pwidth_scale).clamp(64, MAX_FB_WIDTH)
    }

    fn calc_mode_height(&self) -> usize {
        let vdb = self.get16(VDB);
        let vde = self.get16(VDE);
        if vde > vdb {
            let h = ((vde - vdb) / 2) as usize;
            if h > 0 && h <= MAX_FB_HEIGHT {
                return h;
            }
        }
        240
    }

    #[inline]
    pub fn olp(&self) -> u32 {
        (self.get16(OLP) as u32) | ((self.get16(OLP + 2) as u32) << 16)
    }

    fn set_current_object(&mut self, object: u64) {
        self.ram[0x10] = (object >> 8) as u8;
        self.ram[0x11] = object as u8;
        self.ram[0x12] = (object >> 24) as u8;
        self.ram[0x13] = (object >> 16) as u8;
        self.ram[0x14] = (object >> 40) as u8;
        self.ram[0x15] = (object >> 32) as u8;
        self.ram[0x16] = (object >> 56) as u8;
        self.ram[0x17] = (object >> 48) as u8;
    }

    #[inline]
    fn load_phrase(bus: &mut impl OpBus, addr: u32) -> u64 {
        let a = addr & !7;
        ((bus.op_read_u32(a) as u64) << 32) | (bus.op_read_u32(a.wrapping_add(4)) as u64)
    }

    #[inline]
    fn store_phrase(bus: &mut impl OpBus, addr: u32, p: u64) {
        let a = addr & !7;
        bus.op_write_u32(a, (p >> 32) as u32);
        bus.op_write_u32(a.wrapping_add(4), p as u32);
    }

    /// Execute one halfline (`vc` including field bit 11). Returns `true` if OP `STOP` raised a 68K IRQ.
    pub fn exec_halfline(&mut self, vc_raw: u16, bus: &mut impl OpBus) -> bool {
        let field2 = (vc_raw & 0x0800) != 0;
        let halfline = vc_raw & 0x07FF;
        let mut raise_68k_irq = false;

        if halfline == 0 {
            if self.rows_written_cur > 0 {
                self.rows_written_last = self.rows_written_cur;
            }
            self.rows_written_cur = 0;
        }

        let hp = self.get16(HP);
        if (halfline & 1) != 0 {
            self.set16(HC, 0x0400 | hp.div_ceil(2));
            return false;
        }
        self.set16(HC, 0);

        let mut start_hl = self.get16(VDB);
        let mut end_hl = self.get16(VDE);
        let mut late_end_hl = 0u16;
        if end_hl > self.get16(VP) {
            start_hl = 0;
            let vis_end = self.bottom_visible();
            if vis_end > 0 && vis_end < end_hl {
                late_end_hl = self.get16(VP);
                end_hl = vis_end;
            }
        }

        let in_active = if halfline >= start_hl && halfline < end_hl {
            // Clear 720-pixel line buffer ($1800..$1DA0) with BG if BGEN is set
            if (self.get16(VMODE) & 0x0080) != 0 {
                let bg_hi = self.ram[BG];
                let bg_lo = self.ram[BG + 1];
                for px in 0..720usize {
                    self.ram[0x1800 + px * 2] = bg_hi;
                    self.ram[0x1800 + px * 2 + 1] = bg_lo;
                }
            }
            raise_68k_irq |= self.process_list(halfline, true, false, bus);
            true
        } else {
            if late_end_hl != 0 && halfline >= end_hl && halfline < late_end_hl {
                raise_68k_irq |= self.process_list(halfline, false, true, bus);
            }
            false
        };

        let top_vis = self.top_visible();
        let bot_vis = self.bottom_visible();
        if halfline >= top_vis && halfline < bot_vis {
            let written_row = if (self.ram[VP + 1] & 1) != 0 {
                ((halfline - top_vis) / 2) as usize
            } else {
                (((halfline - top_vis) / 2) as usize) * 2 + usize::from(!field2)
            };
            if written_row < MAX_FB_HEIGHT {
                if written_row + 1 > self.rows_written_cur {
                    self.rows_written_cur = written_row + 1;
                }
                if in_active {
                    self.render_scanline(written_row);
                } else {
                    let g = self.ram[BORD1];
                    let r = self.ram[BORD1 + 1];
                    let b = self.ram[BORD2 + 1];
                    let row_off = written_row * MAX_FB_WIDTH * 4;
                    let w = self.width.min(MAX_FB_WIDTH);
                    for x in 0..w {
                        let idx = row_off + x * 4;
                        self.frame_rgba[idx..idx + 4].copy_from_slice(&[r, g, b, 0xFF]);
                    }
                }
            }
        }
        raise_68k_irq
    }

    fn render_scanline(&mut self, row: usize) {
        let vmode = self.get16(VMODE);
        let vid_enabled = (vmode & 1) != 0;
        let row_off = row * MAX_FB_WIDTH * 4;
        let total_w = self.width.min(MAX_FB_WIDTH);
        if !vid_enabled {
            for x in 0..total_w {
                let idx = row_off + x * 4;
                self.frame_rgba[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0xFF]);
            }
            return;
        }

        let pwidth = (((vmode & 0x0E00) >> 9) + 1) as i32;
        let pwidth_scale = if pwidth >= 8 { (pwidth / 4) as usize } else { 1 };
        let start_pos = ((self.get16(HDB1) as i32) - DEFAULT_LEFT_VISIBLE_HC) / pwidth;

        let g_bord = self.ram[BORD1];
        let r_bord = self.ram[BORD1 + 1];
        let b_bord = self.ram[BORD2 + 1];
        let bord_rgba = [r_bord, g_bord, b_bord, 0xFF];

        let mode = ((vmode & 0x0100) >> 6) | ((vmode & 0x0006) >> 1);
        let bpp_bytes = if (mode & 3) == 1 { 4usize } else { 2usize };

        let mut lbuf_off: usize = 0x1800;
        let mut out_x: usize = 0;

        if start_pos < 0 {
            lbuf_off = lbuf_off.saturating_add(bpp_bytes * ((-start_pos) as usize));
        } else {
            let disp = ((start_pos as usize) * pwidth_scale).min(total_w);
            while out_x < disp {
                let idx = row_off + out_x * 4;
                self.frame_rgba[idx..idx + 4].copy_from_slice(&bord_rgba);
                out_x += 1;
            }
        }

        while out_x + pwidth_scale <= total_w && lbuf_off + bpp_bytes <= self.ram.len() {
            let px_rgba = match mode & 7 {
                0 => {
                    // 16-bpp CRY
                    let c = ((self.ram[lbuf_off] as usize) << 8) | (self.ram[lbuf_off + 1] as usize);
                    self.cry_lut[c]
                }
                1 | 5 => {
                    // 24-bpp RGB
                    let g = self.ram[lbuf_off];
                    let r = self.ram[lbuf_off + 1];
                    let b = self.ram[lbuf_off + 3];
                    [r, g, b, 0xFF]
                }
                3 | 7 => {
                    // 16-bpp RGB
                    let c = ((self.ram[lbuf_off] as usize) << 8) | (self.ram[lbuf_off + 1] as usize);
                    self.rgb16_lut[c]
                }
                4 => {
                    // 16-bpp VARMOD (mixed CRY/RGB16)
                    let c = ((self.ram[lbuf_off] as usize) << 8) | (self.ram[lbuf_off + 1] as usize);
                    self.mix16_lut[c]
                }
                _ => {
                    let c = ((self.ram[lbuf_off] as usize) << 8) | (self.ram[lbuf_off + 1] as usize);
                    self.cry_lut[c]
                }
            };
            lbuf_off += bpp_bytes;
            for _ in 0..pwidth_scale {
                let idx = row_off + out_x * 4;
                self.frame_rgba[idx..idx + 4].copy_from_slice(&px_rgba);
                out_x += 1;
            }
        }

        // Fill past HDE with border color
        let right_hc = self.right_visible_hc();
        if right_hc > DEFAULT_LEFT_VISIBLE_HC {
            let hde_col = (((right_hc - DEFAULT_LEFT_VISIBLE_HC) / pwidth) as usize) * pwidth_scale;
            for x in hde_col.min(total_w)..total_w {
                let idx = row_off + x * 4;
                self.frame_rgba[idx..idx + 4].copy_from_slice(&bord_rgba);
            }
        }
    }

    fn process_list(
        &mut self,
        halfline: u16,
        render: bool,
        skip_bitmaps: bool,
        bus: &mut impl OpBus,
    ) -> bool {
        let mut op_ptr = self.olp();
        let mut guard = 4096u32;
        let mut raise_68k_irq = false;

        while op_ptr != 0 && guard > 0 {
            guard -= 1;
            let old_opp = op_ptr;
            let p0 = Self::load_phrase(bus, op_ptr);
            op_ptr = op_ptr.wrapping_add(8);

            match (p0 & 7) as u8 {
                0 => {
                    // OBJECT_TYPE_BITMAP
                    let ypos = ((p0 >> 3) & 0x7FF) as u16;
                    let mut height = ((p0 & 0x00FF_C000) >> 14) as u32;
                    if !skip_bitmaps && halfline >= ypos && height > 0 {
                        let p1 = Self::load_phrase(bus, old_opp | 0x08);
                        if render {
                            self.process_fixed_bitmap(p0, p1, bus);
                        }
                        height -= 1;
                        let mut data = (p0 & 0xFFFF_F800_0000_0000) >> 40;
                        let dwidth = (p1 & 0x0FFC_0000) >> 15;
                        data = data.wrapping_add(dwidth);
                        let mut new_p0 = p0 & !0xFFFF_F800_00FF_C000;
                        new_p0 |= (height as u64) << 14;
                        new_p0 |= (data & 0x00FF_FFF8) << 40;
                        Self::store_phrase(bus, old_opp, new_p0);
                    }
                    op_ptr = ((p0 & 0x0000_07FF_FF00_0000) >> 21) as u32;
                    if op_ptr > 0x1F_FFFF && op_ptr < 0x80_0000 {
                        op_ptr &= 0xFF1F_FFFF;
                    }
                }
                1 => {
                    // OBJECT_TYPE_SCALE
                    let ypos = ((p0 >> 3) & 0x7FF) as u16;
                    let mut height = ((p0 & 0x00FF_C000) >> 14) as u32;
                    if !skip_bitmaps && halfline >= ypos && height > 0 {
                        let p1 = Self::load_phrase(bus, op_ptr);
                        let mut p2 = Self::load_phrase(bus, op_ptr.wrapping_add(8));
                        if render {
                            self.process_scaled_bitmap(p0, p1, p2, bus);
                        }
                        let mut remainder = ((p2 >> 16) & 0xFF) as u16;
                        let mut vscale = ((p2 >> 8) & 0xFF) as u16;
                        if vscale == 0 {
                            vscale = 0x20;
                        }
                        if remainder < 0x20 {
                            let mut data = (p0 & 0xFFFF_F800_0000_0000) >> 40;
                            let dwidth = (p1 & 0x0FFC_0000) >> 15;
                            while remainder < 0x20 {
                                remainder += vscale;
                                height = height.saturating_sub(1);
                                data = data.wrapping_add(dwidth);
                            }
                            let mut new_p0 = p0 & !0xFFFF_F800_00FF_C000;
                            new_p0 |= (height as u64) << 14;
                            new_p0 |= (data & 0x00FF_FFF8) << 40;
                            Self::store_phrase(bus, old_opp, new_p0);
                        }
                        remainder = remainder.wrapping_sub(0x20) & 0xFF;
                        p2 = (p2 & !0x00FF_0000) | ((remainder as u64) << 16);
                        Self::store_phrase(bus, old_opp.wrapping_add(16), p2);
                    }
                    op_ptr = ((p0 & 0x0000_07FF_FF00_0000) >> 21) as u32;
                    if op_ptr > 0x1F_FFFF && op_ptr < 0x80_0000 {
                        op_ptr &= 0xFF1F_FFFF;
                    }
                }
                2 => {
                    // OBJECT_TYPE_GPU
                    self.set_current_object(p0);
                    self.obf_written_flag = false;
                    if !bus.op_gpu_irq3_and_wait_obf(self) {
                        break;
                    }
                }
                3 => {
                    // OBJECT_TYPE_BRANCH
                    let ypos = ((p0 >> 3) & 0x7FF) as u16;
                    let cc = ((p0 >> 14) & 7) as u8;
                    let link = ((p0 >> 21) & 0x3F_FFF8) as u32;
                    let take = match cc {
                        0 => halfline == ypos || ypos == 0x7FF,
                        1 => halfline < ypos,
                        2 => halfline > ypos,
                        3 => (self.get16(OBF) & 1) != 0,
                        4 => (self.get16(HC) & 0x0400) != 0,
                        _ => false,
                    };
                    if take {
                        op_ptr = link;
                        if op_ptr > 0x1F_FFFF && op_ptr < 0x80_0000 {
                            op_ptr &= 0xFF1F_FFFF;
                        }
                    }
                }
                4 => {
                    // OBJECT_TYPE_STOP
                    self.set_current_object(p0);
                    if (p0 & 0x08) != 0 && self.irq_enabled(IRQ_OPFLAG) {
                        self.object_int_pending = 1;
                        raise_68k_irq = true;
                    }
                    break;
                }
                _ => {}
            }
        }
        raise_68k_irq
    }

    #[inline]
    fn write_lbuf_clut(&mut self, lbuf_pos: i32, pal_idx: usize, rmw: bool) {
        if !(0..720).contains(&lbuf_pos) {
            return;
        }
        let lb = 0x1800 + (lbuf_pos as usize) * 2;
        let p = 0x0400 + (pal_idx & 0xFF) * 2;
        let p_hi = self.ram[p];
        let p_lo = self.ram[p + 1];
        if !rmw {
            self.ram[lb] = p_hi;
            self.ram[lb + 1] = p_lo;
        } else {
            let d_hi = self.ram[lb];
            let d_lo = self.ram[lb + 1];
            self.ram[lb] = self.blend_cr[((d_hi as usize) << 8) | (p_hi as usize)];
            self.ram[lb + 1] = self.blend_y[((d_lo as usize) << 8) | (p_lo as usize)];
        }
    }

    #[inline]
    fn write_lbuf_16(&mut self, lbuf_pos: i32, hi: u8, lo: u8, rmw: bool) {
        if !(0..720).contains(&lbuf_pos) {
            return;
        }
        let lb = 0x1800 + (lbuf_pos as usize) * 2;
        if !rmw {
            self.ram[lb] = hi;
            self.ram[lb + 1] = lo;
        } else {
            let d_hi = self.ram[lb];
            let d_lo = self.ram[lb + 1];
            self.ram[lb] = self.blend_cr[((d_hi as usize) << 8) | (hi as usize)];
            self.ram[lb + 1] = self.blend_y[((d_lo as usize) << 8) | (lo as usize)];
        }
    }

    fn process_fixed_bitmap(&mut self, p0: u64, p1: u64, bus: &mut impl OpBus) {
        let depth = ((p1 >> 12) & 7) as usize;
        let xpos = ((((p1 as u16) << 4) as i16) >> 4) as i32;
        let mut iwidth = ((p1 >> 28) & 0x3FF) as i32;
        let mut data = ((p0 >> 40) & 0xFF_FFF8) as u32;
        let mut first_pix = (((p1 >> 49) & 0x3F) & 0x3E) as u32;
        let flags = ((p1 >> 45) & 7) as u8;
        let reflect = (flags & 1) != 0;
        let rmw = (flags & 2) != 0;
        let trans = (flags & 4) != 0;
        let index = ((p1 >> 37) & 0xFE) as usize;
        let pitch = (((p1 >> 15) & 7) << 3) as u32;

        if iwidth == 0 {
            iwidth = 1;
        }
        let ppw = PHRASE_WIDTH_PIXELS[depth];
        if ppw <= 0 {
            return;
        }

        let mut start_pos = xpos;
        let end_pos = if !reflect {
            xpos + (ppw * iwidth) - 1
        } else {
            xpos - ((ppw * iwidth) + 1)
        };
        let lbuf_max = 719i32;
        if (!reflect && (end_pos < 0 || start_pos > lbuf_max))
            || (reflect && (start_pos < 0 || end_pos > lbuf_max))
        {
            return;
        }

        let mut phrase_clipped = 0i32;
        let mut data_clipped = 0i32;
        if start_pos < 0 {
            let cw = -start_pos;
            phrase_clipped = cw / ppw;
            data_clipped = phrase_clipped;
            start_pos = -(cw % ppw);
        }
        if end_pos < 0 {
            phrase_clipped = (-end_pos) / ppw;
        }
        if end_pos > lbuf_max {
            phrase_clipped = (end_pos - lbuf_max) / ppw;
        }
        if start_pos > lbuf_max {
            let cw = start_pos - lbuf_max;
            phrase_clipped = cw / ppw;
            data_clipped = phrase_clipped;
            start_pos = lbuf_max + (cw % ppw);
        }

        iwidth -= phrase_clipped;
        if iwidth <= 0 {
            return;
        }
        data = data.wrapping_add((data_clipped as u32).wrapping_mul(pitch));
        if data_clipped > 0 {
            first_pix = 0;
        }

        let delta = if reflect { -1i32 } else { 1i32 };
        let mut pos = start_pos;

        match depth {
            0 => {
                // 1 BPP
                let mut i = first_pix;
                let mut pixels = Self::load_phrase(bus, data) << first_pix;
                for _ in 0..iwidth {
                    while i < 64 {
                        i += 1;
                        let bit = ((pixels >> 63) & 1) as usize;
                        if !(trans && bit == 0) {
                            self.write_lbuf_clut(pos, index | bit, rmw);
                        }
                        pos += delta;
                        pixels <<= 1;
                    }
                    i = 0;
                    data = data.wrapping_add(pitch);
                    pixels = Self::load_phrase(bus, data);
                }
            }
            1 => {
                // 2 BPP
                let idx_base = index & 0xFC;
                first_pix &= 0x3C;
                let mut i = first_pix >> 1;
                for _ in 0..iwidth {
                    let mut pixels = Self::load_phrase(bus, data) << first_pix;
                    data = data.wrapping_add(pitch);
                    while i < 32 {
                        i += 1;
                        let bits = ((pixels >> 62) & 3) as usize;
                        if !(trans && bits == 0) {
                            self.write_lbuf_clut(pos, idx_base | bits, rmw);
                        }
                        pos += delta;
                        pixels <<= 2;
                    }
                    first_pix = 0;
                    i = 0;
                }
            }
            2 => {
                // 4 BPP
                let idx_base = index & 0xF0;
                first_pix &= 0x38;
                let mut i = first_pix >> 2;
                for _ in 0..iwidth {
                    let mut pixels = Self::load_phrase(bus, data) << first_pix;
                    data = data.wrapping_add(pitch);
                    while i < 16 {
                        i += 1;
                        let bits = ((pixels >> 60) & 0x0F) as usize;
                        if !(trans && bits == 0) {
                            self.write_lbuf_clut(pos, idx_base | bits, rmw);
                        }
                        pos += delta;
                        pixels <<= 4;
                    }
                    first_pix = 0;
                    i = 0;
                }
            }
            3 => {
                // 8 BPP
                first_pix &= 0x30;
                let mut i = first_pix >> 3;
                let mut pixels = Self::load_phrase(bus, data) << first_pix;
                for _ in 0..iwidth {
                    while i < 8 {
                        i += 1;
                        let bits = ((pixels >> 56) & 0xFF) as usize;
                        if !(trans && bits == 0) {
                            self.write_lbuf_clut(pos, bits, rmw);
                        }
                        pos += delta;
                        pixels <<= 8;
                    }
                    i = 0;
                    data = data.wrapping_add(pitch);
                    pixels = Self::load_phrase(bus, data);
                }
            }
            4 => {
                // 16 BPP
                first_pix &= 0x30;
                let mut i = first_pix >> 4;
                for _ in 0..iwidth {
                    let mut pixels = Self::load_phrase(bus, data) << first_pix;
                    data = data.wrapping_add(pitch);
                    while i < 4 {
                        i += 1;
                        let hi = (pixels >> 56) as u8;
                        let lo = (pixels >> 48) as u8;
                        if !(trans && (hi | lo) == 0) {
                            self.write_lbuf_16(pos, hi, lo, rmw);
                        }
                        pos += delta;
                        pixels <<= 16;
                    }
                    first_pix = 0;
                    i = 0;
                }
            }
            5 => {
                // 24 BPP
                first_pix &= 0x20;
                let mut i = first_pix >> 5;
                for _ in 0..iwidth {
                    let mut pixels = Self::load_phrase(bus, data) << first_pix;
                    data = data.wrapping_add(pitch);
                    while i < 2 {
                        i += 1;
                        let b3 = (pixels >> 56) as u8;
                        let b2 = (pixels >> 48) as u8;
                        let b1 = (pixels >> 40) as u8;
                        let b0 = (pixels >> 32) as u8;
                        if !(trans && (b3 | b2 | b1 | b0) == 0) && (0..360).contains(&pos) {
                            let lb = 0x1800 + (pos as usize) * 4;
                            if lb + 4 <= self.ram.len() {
                                self.ram[lb..lb + 4].copy_from_slice(&[b3, b2, b1, b0]);
                            }
                        }
                        pos += delta;
                        pixels <<= 32;
                    }
                    first_pix = 0;
                    i = 0;
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn skip_scaled_dest_pixels(
        bus: &mut impl OpBus,
        mut dest_pixels: u32,
        hscale: u16,
        bpp: u32,
        phrase_pixels: i32,
        pitch_bytes: u32,
        data: &mut u32,
        iwidth: &mut i32,
        h_rem: &mut u16,
        pix_count: &mut i32,
        pixels: &mut u64,
    ) {
        while dest_pixels > 0 && *iwidth > 0 {
            dest_pixels -= 1;
            *h_rem += 0x20;
            while *h_rem >= hscale {
                *h_rem -= hscale;
                *pix_count += 1;
                *pixels <<= bpp;
            }
            if *pix_count >= phrase_pixels {
                let skip = (*pix_count / phrase_pixels) as u32;
                let shift = (*pix_count % phrase_pixels) as u32;
                *data = data.wrapping_add(pitch_bytes.wrapping_mul(skip));
                *pixels = Self::load_phrase(bus, *data) << (bpp * shift);
                *iwidth -= skip as i32;
                *pix_count = shift as i32;
            }
        }
    }

    fn process_scaled_bitmap(&mut self, p0: u64, p1: u64, p2: u64, bus: &mut impl OpBus) {
        let hscale = (p2 & 0xFF) as u16;
        if hscale == 0 {
            return;
        }
        let depth = ((p1 >> 12) & 7) as usize;
        let xpos = ((((p1 as u16) << 4) as i16) >> 4) as i32;
        let mut iwidth = ((p1 >> 28) & 0x3FF) as i32;
        if iwidth == 0 {
            iwidth = 1;
        }
        let mut data = ((p0 >> 40) & 0xFF_FFF8) as u32;
        let first_pix = ((p1 >> 49) & 0x3F) as u32;
        let flags = ((p1 >> 45) & 7) as u8;
        let reflect = (flags & 1) != 0;
        let rmw = (flags & 2) != 0;
        let trans = (flags & 4) != 0;
        let index = ((p1 >> 37) & 0xFE) as usize;
        let pitch_bytes = (((p1 >> 15) & 7) << 3) as u32;

        let ppw = PHRASE_WIDTH_PIXELS[depth];
        if ppw <= 0 {
            return;
        }
        let scaled_w = ((iwidth * ppw * (hscale as i32)) >> 5).max(1);
        let mut start_pos = xpos;
        let end_pos = if !reflect {
            xpos + scaled_w - 1
        } else {
            xpos - (scaled_w - 1)
        };
        let lbuf_max = 719i32;
        if (!reflect && (end_pos < 0 || start_pos > lbuf_max))
            || (reflect && (start_pos < 0 || end_pos > lbuf_max))
        {
            return;
        }

        let (mut first_pix_shift, mut first_pix_pixels) = match depth {
            0 => (first_pix & 0x3E, first_pix & 0x3E),
            1 => (first_pix & 0x3C, (first_pix & 0x3C) >> 1),
            2 => (first_pix & 0x38, (first_pix & 0x38) >> 2),
            3 => (first_pix & 0x30, (first_pix & 0x30) >> 3),
            4 => (first_pix & 0x30, (first_pix & 0x30) >> 4),
            _ => (0, 0),
        };

        let scaled_phrase_us = (ppw as u32) * (hscale as u32);
        if scaled_phrase_us == 0 {
            return;
        }

        let mut phrase_clipped = 0i32;
        let mut data_clipped = 0i32;
        let mut clipped_dest_pixels = 0u32;

        if start_pos < 0 {
            let cw_us = ((-start_pos) as u32) << 5;
            phrase_clipped = (cw_us / scaled_phrase_us) as i32;
            data_clipped = phrase_clipped;
            start_pos += ((data_clipped as u32 * scaled_phrase_us) >> 5) as i32;
            if start_pos < 0 {
                clipped_dest_pixels = (-start_pos) as u32;
                start_pos = 0;
            }
        }
        if end_pos < 0 {
            let cw_us = ((-end_pos) as u32) << 5;
            phrase_clipped = (cw_us / scaled_phrase_us) as i32;
        }
        if end_pos > lbuf_max {
            let cw_us = ((end_pos - lbuf_max) as u32) << 5;
            phrase_clipped = (cw_us / scaled_phrase_us) as i32;
        }
        if start_pos > lbuf_max {
            let cw_us = ((start_pos - lbuf_max) as u32) << 5;
            phrase_clipped = (cw_us / scaled_phrase_us) as i32;
            data_clipped = phrase_clipped;
            start_pos = lbuf_max + (((cw_us % scaled_phrase_us) >> 5) as i32);
            if start_pos > lbuf_max {
                clipped_dest_pixels = (start_pos - lbuf_max) as u32;
                start_pos = lbuf_max;
            }
        }

        iwidth -= phrase_clipped;
        if iwidth <= 0 {
            return;
        }
        data = data.wrapping_add((data_clipped as u32).wrapping_mul(pitch_bytes));
        if data_clipped > 0 {
            first_pix_shift = 0;
            first_pix_pixels = 0;
        }

        let (vis_start, vis_end) = if !reflect {
            (start_pos.max(0), end_pos.min(lbuf_max))
        } else {
            (end_pos.max(0), start_pos.min(lbuf_max))
        };
        if vis_end < vis_start {
            return;
        }
        let mut vis_dest_pixels = (vis_end - vis_start + 1) as u32;

        let delta = if reflect { -1i32 } else { 1i32 };
        let mut pos = start_pos;
        let mut h_rem = 0u16;
        let mut pix_count = first_pix_pixels as i32;
        let mut pixels = Self::load_phrase(bus, data) << first_pix_shift;

        let bpp = match depth {
            0 => 1u32,
            1 => 2,
            2 => 4,
            3 => 8,
            4 => 16,
            _ => return,
        };
        let idx_mask = match depth {
            0 => 0xFEusize,
            1 => 0xFC,
            2 => 0xF0,
            _ => 0x00,
        };

        Self::skip_scaled_dest_pixels(
            bus,
            clipped_dest_pixels,
            hscale,
            bpp,
            ppw,
            pitch_bytes,
            &mut data,
            &mut iwidth,
            &mut h_rem,
            &mut pix_count,
            &mut pixels,
        );

        while iwidth > 0 && vis_dest_pixels > 0 {
            vis_dest_pixels -= 1;
            if depth == 4 {
                let hi = (pixels >> 56) as u8;
                let lo = (pixels >> 48) as u8;
                if !(trans && (hi | lo) == 0) {
                    self.write_lbuf_16(pos, hi, lo, rmw);
                }
            } else {
                let bits = (pixels >> (64 - bpp)) as usize & ((1usize << bpp) - 1);
                if !(trans && bits == 0) {
                    self.write_lbuf_clut(pos, (index & idx_mask) | bits, rmw);
                }
            }
            pos += delta;

            h_rem += 0x20;
            while h_rem >= hscale {
                h_rem -= hscale;
                pix_count += 1;
                pixels <<= bpp;
            }
            if pix_count >= ppw {
                let skip = (pix_count / ppw) as u32;
                let shift = (pix_count % ppw) as u32;
                data = data.wrapping_add(pitch_bytes.wrapping_mul(skip));
                pixels = Self::load_phrase(bus, data) << (bpp * shift);
                iwidth -= skip as i32;
                pix_count = shift as i32;
            }
        }
    }
}
