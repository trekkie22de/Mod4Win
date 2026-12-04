//! Atari Jaguar `Tom` 64-bit Hardware Blitter (`$F02200..$F0229F`).
//!
//! Ported from Virtual Jaguar's scalar Blitter + MMIO reference (`blitter.c` & `blitter_mmio.c`):
//! - Full `A1` (`16.16` base/clip/pixel/fpixel/step/fstep/inc/finc) & `A2` (`16.16` base/mask/pixel/step) generators
//! - `LFU` boolean minterms, `PATDSEL`, `ADDDSEL` (`TOPBEN`/`TOPNEN`), `GOURD`, `GOURZ`, `SRCSHADE`
//! - `BCOMPEN` (1-bpp font/mask expansion), `DCOMPEN` (`CMPDST` + color-key), `CLIPA1`, `BKGWREN`
//! - `1/2/4/8/16/32`-bpp pixel and phrase modes with hardware `SRCDATA..PATTERNDATA` half-swap & `B_I0..3`/`B_Z0..3` mirrors.

pub trait BlitBus {
    fn blit_read_u8(&mut self, addr: u32) -> u8;
    fn blit_read_u16(&mut self, addr: u32) -> u16;
    fn blit_read_u32(&mut self, addr: u32) -> u32;
    fn blit_write_u8(&mut self, addr: u32, val: u8);
    fn blit_write_u16(&mut self, addr: u32, val: u16);
    fn blit_write_u32(&mut self, addr: u32, val: u32);

    /// Optional direct mutable view of the 2 MiB Jaguar DRAM (`$000000..$1FFFFF`).
    #[inline]
    fn dram_mut(&mut self) -> Option<&mut [u8]> {
        None
    }
}

const DRAM_MASK: usize = 0x001F_FFFF;

struct DramBlitSlice<'a>(&'a mut [u8]);

impl BlitBus for DramBlitSlice<'_> {
    #[inline(always)]
    fn blit_read_u8(&mut self, addr: u32) -> u8 {
        self.0[(addr as usize) & DRAM_MASK]
    }

    #[inline(always)]
    fn blit_read_u16(&mut self, addr: u32) -> u16 {
        let a = (addr as usize) & DRAM_MASK;
        if a < DRAM_MASK {
            u16::from_be_bytes([self.0[a], self.0[a + 1]])
        } else {
            u16::from_be_bytes([self.0[a], self.0[0]])
        }
    }

    #[inline(always)]
    fn blit_read_u32(&mut self, addr: u32) -> u32 {
        let a = (addr as usize) & DRAM_MASK;
        if a <= DRAM_MASK - 3 {
            u32::from_be_bytes([self.0[a], self.0[a + 1], self.0[a + 2], self.0[a + 3]])
        } else {
            ((self.blit_read_u16(addr) as u32) << 16)
                | (self.blit_read_u16(addr.wrapping_add(2)) as u32)
        }
    }

    #[inline(always)]
    fn blit_write_u8(&mut self, addr: u32, val: u8) {
        self.0[(addr as usize) & DRAM_MASK] = val;
    }

    #[inline(always)]
    fn blit_write_u16(&mut self, addr: u32, val: u16) {
        let a = (addr as usize) & DRAM_MASK;
        let b = val.to_be_bytes();
        if a < DRAM_MASK {
            self.0[a] = b[0];
            self.0[a + 1] = b[1];
        } else {
            self.0[a] = b[0];
            self.0[0] = b[1];
        }
    }

    #[inline(always)]
    fn blit_write_u32(&mut self, addr: u32, val: u32) {
        let a = (addr as usize) & DRAM_MASK;
        let b = val.to_be_bytes();
        if a <= DRAM_MASK - 3 {
            self.0[a..a + 4].copy_from_slice(&b);
        } else {
            self.blit_write_u16(addr, (val >> 16) as u16);
            self.blit_write_u16(addr.wrapping_add(2), val as u16);
        }
    }
}

const A1_BASE: usize = 0x00;
const A1_FLAGS: usize = 0x04;
const A1_CLIP: usize = 0x08;
const A1_PIXEL: usize = 0x0C;
const A1_STEP: usize = 0x10;
const A1_FSTEP: usize = 0x14;
const A1_FPIXEL: usize = 0x18;
const A1_INC: usize = 0x1C;
const A1_FINC: usize = 0x20;
const A2_BASE: usize = 0x24;
const A2_FLAGS: usize = 0x28;
const A2_MASK: usize = 0x2C;
const A2_PIXEL: usize = 0x30;
const A2_STEP: usize = 0x34;
const COMMAND: usize = 0x38;
const PIXLINECOUNTER: usize = 0x3C;
const SRCDATA: usize = 0x40;
const DSTDATA: usize = 0x48;
const DSTZ: usize = 0x50;
const SRCZINT: usize = 0x58;
const SRCZFRAC: usize = 0x60;
const PATTERNDATA: usize = 0x68;
const INTENSITYINC: usize = 0x70;
const ZINC: usize = 0x74;
const PHRASEINT0: usize = 0x7C;
const PHRASEINT1: usize = 0x80;
const PHRASEINT2: usize = 0x84;
const PHRASEINT3: usize = 0x88;
const PHRASEZ0: usize = 0x8C;
const PHRASEZ1: usize = 0x90;
const PHRASEZ2: usize = 0x94;
const PHRASEZ3: usize = 0x98;

const XADDPHR: u32 = 0;
const XADDPIX: u32 = 1;
const XADD0: u32 = 2;
const XADDINC: u32 = 3;

const STATUS_HUNG_BITS: u32 = 0x0000_1200;

#[inline]
fn z_add_sat(z: u32, inc: i32) -> u32 {
    let r = z.wrapping_add(inc as u32);
    if inc >= 0 && r < z {
        0xFFFF_FFFF
    } else if inc < 0 && r > z {
        0
    } else {
        r
    }
}

pub struct Blitter {
    pub ram: [u8; 0x100],
    in_progress: bool,
    hung: bool,
    hung_icount: u16,
}

impl Default for Blitter {
    fn default() -> Self {
        Self::new()
    }
}

impl Blitter {
    pub fn new() -> Self {
        Self {
            ram: [0; 0x100],
            in_progress: false,
            hung: false,
            hung_icount: 0,
        }
    }

    pub fn reset(&mut self) {
        self.ram.fill(0);
        self.in_progress = false;
        self.hung = false;
        self.hung_icount = 0;
    }

    #[inline]
    fn reg(&self, off: usize) -> u32 {
        u32::from_be_bytes([
            self.ram[off],
            self.ram[off + 1],
            self.ram[off + 2],
            self.ram[off + 3],
        ])
    }

    #[inline]
    fn wreg(&mut self, off: usize, val: u32) {
        let b = val.to_be_bytes();
        self.ram[off..off + 4].copy_from_slice(&b);
    }

    #[inline]
    fn reg16(&self, off: usize) -> u16 {
        u16::from_be_bytes([self.ram[off], self.ram[off + 1]])
    }

    pub fn read_u8(&self, offset: u32) -> u8 {
        let off = (offset & 0xFF) as usize;
        if self.hung && (COMMAND..=COMMAND + 3).contains(&off) {
            let status = ((self.hung_icount as u32) << 16) | STATUS_HUNG_BITS;
            return (status >> (8 * (3 - (off - COMMAND)))) as u8;
        }
        match off {
            0x38 => 0x00,
            0x39 => 0x00,
            0x3A => 0x08,
            0x3B => 0x05, // IDLE | inner IDLE | outer IDLE
            0x04..=0x07 => self.ram[off + 0x08], // Jaguar I hardware bug: A1_FLAGS reads A1_PIXEL
            0x2C..=0x2F => self.ram[off + 0x04], // Jaguar I hardware bug: A2_MASK reads A2_PIXEL
            _ => self.ram[off],
        }
    }

    pub fn read_u16(&self, offset: u32) -> u16 {
        let hi = self.read_u8(offset) as u16;
        let lo = self.read_u8(offset.wrapping_add(1)) as u16;
        (hi << 8) | lo
    }

    pub fn read_u32(&self, offset: u32) -> u32 {
        ((self.read_u16(offset) as u32) << 16) | (self.read_u16(offset.wrapping_add(2)) as u32)
    }

    pub fn write_u8(&mut self, offset: u32, data: u8) {
        let off = (offset & 0xFF) as usize;
        if (PHRASEINT0..=PHRASEZ3 + 3).contains(&off) {
            match off {
                x if x == PHRASEINT0 => {}
                x if x == PHRASEINT0 + 1 => self.ram[PATTERNDATA + 7] = data,
                x if x == PHRASEINT0 + 2 => self.ram[SRCDATA + 6] = data,
                x if x == PHRASEINT0 + 3 => self.ram[SRCDATA + 7] = data,

                x if x == PHRASEINT1 => {}
                x if x == PHRASEINT1 + 1 => self.ram[PATTERNDATA + 5] = data,
                x if x == PHRASEINT1 + 2 => self.ram[SRCDATA + 4] = data,
                x if x == PHRASEINT1 + 3 => self.ram[SRCDATA + 5] = data,

                x if x == PHRASEINT2 => {}
                x if x == PHRASEINT2 + 1 => self.ram[PATTERNDATA + 3] = data,
                x if x == PHRASEINT2 + 2 => self.ram[SRCDATA + 2] = data,
                x if x == PHRASEINT2 + 3 => self.ram[SRCDATA + 3] = data,

                x if x == PHRASEINT3 => {}
                x if x == PHRASEINT3 + 1 => self.ram[PATTERNDATA + 1] = data,
                x if x == PHRASEINT3 + 2 => self.ram[SRCDATA] = data,
                x if x == PHRASEINT3 + 3 => self.ram[SRCDATA + 1] = data,

                x if x == PHRASEZ0 => self.ram[SRCZINT + 6] = data,
                x if x == PHRASEZ0 + 1 => self.ram[SRCZINT + 7] = data,
                x if x == PHRASEZ0 + 2 => self.ram[SRCZFRAC + 6] = data,
                x if x == PHRASEZ0 + 3 => self.ram[SRCZFRAC + 7] = data,

                x if x == PHRASEZ1 => self.ram[SRCZINT + 4] = data,
                x if x == PHRASEZ1 + 1 => self.ram[SRCZINT + 5] = data,
                x if x == PHRASEZ1 + 2 => self.ram[SRCZFRAC + 4] = data,
                x if x == PHRASEZ1 + 3 => self.ram[SRCZFRAC + 5] = data,

                x if x == PHRASEZ2 => self.ram[SRCZINT + 2] = data,
                x if x == PHRASEZ2 + 1 => self.ram[SRCZINT + 3] = data,
                x if x == PHRASEZ2 + 2 => self.ram[SRCZFRAC + 2] = data,
                x if x == PHRASEZ2 + 3 => self.ram[SRCZFRAC + 3] = data,

                x if x == PHRASEZ3 => self.ram[SRCZINT] = data,
                x if x == PHRASEZ3 + 1 => self.ram[SRCZINT + 1] = data,
                x if x == PHRASEZ3 + 2 => self.ram[SRCZFRAC] = data,
                x if x == PHRASEZ3 + 3 => self.ram[SRCZFRAC + 1] = data,
                _ => {}
            }
        } else if (SRCDATA..=PATTERNDATA + 7).contains(&off) {
            self.ram[off ^ 4] = data;
        } else {
            self.ram[off] = data;
        }
    }

    /// Fast register-only 16-bit write for offsets guaranteed not to trigger `COMMAND` (`0x3A`).
    #[inline]
    pub fn write_reg_u16(&mut self, offset: u32, data: u16) {
        let off = (offset & 0xFF) as usize;
        if off <= 0x3E && (off & 1) == 0 {
            let b = data.to_be_bytes();
            self.ram[off] = b[0];
            self.ram[off + 1] = b[1];
        } else {
            self.write_u8(offset, (data >> 8) as u8);
            self.write_u8(offset.wrapping_add(1), data as u8);
        }
    }

    /// Fast register-only 32-bit write for offsets guaranteed not to trigger `COMMAND` (`0x38..0x3B`).
    #[inline]
    pub fn write_reg_u32(&mut self, offset: u32, data: u32) {
        let off = (offset & 0xFF) as usize;
        if off <= 0x3C && (off & 3) == 0 {
            self.ram[off..off + 4].copy_from_slice(&data.to_be_bytes());
        } else {
            self.write_reg_u16(offset, (data >> 16) as u16);
            self.write_reg_u16(offset.wrapping_add(2), data as u16);
        }
    }

    pub fn write_u16(&mut self, offset: u32, data: u16, bus: &mut impl BlitBus) {
        self.write_u8(offset, (data >> 8) as u8);
        self.write_u8(offset.wrapping_add(1), data as u8);

        if (offset & 0xFF) == 0x3A {
            if self.in_progress || self.hung {
                return;
            }
            let hb_count = self.reg(PIXLINECOUNTER);
            let hb_cmd = self.reg(COMMAND);
            let dst_a2 = (hb_cmd & 0x0000_0800) != 0;
            let hb_flags = if dst_a2 {
                self.reg(A2_FLAGS)
            } else {
                self.reg(A1_FLAGS)
            };
            let hb_x = if dst_a2 {
                self.reg16(A2_PIXEL + 2) as u32
            } else {
                self.reg16(A1_PIXEL + 2) as u32
            };
            let never_ends = Self::never_ends(hb_count, hb_flags, hb_x);

            self.in_progress = true;
            self.execute_blit(hb_cmd, bus);
            self.in_progress = false;

            if never_ends {
                self.hung = true;
                self.hung_icount = ((hb_count & 0xFFFF).wrapping_sub(hb_x & 1)) as u16;
            }
        }
    }

    pub fn write_u32(&mut self, offset: u32, data: u32, bus: &mut impl BlitBus) {
        self.write_u16(offset, (data >> 16) as u16, bus);
        self.write_u16(offset.wrapping_add(2), data as u16, bus);
    }

    fn never_ends(b_count: u32, dst_flags: u32, dst_x: u32) -> bool {
        let inner = b_count & 0xFFFF;
        let pixsize = (dst_flags >> 3) & 7;
        let phrase_mode = ((dst_flags >> 16) & 3) == 0;
        if !phrase_mode || pixsize >= 3 {
            return false;
        }
        if inner == 0 {
            return false;
        }
        if inner == 1 && (dst_x & 1) != 0 {
            return false;
        }
        true
    }

    #[inline]
    fn pixel_offset_1(x: i32, y: i32, width: i32, pitch: i32) -> u32 {
        let xu = x as u32;
        let yu = y as u32;
        let w = width as u32;
        let p = (1 + pitch) as u32;
        ((((yu >> 16).wrapping_mul(w) / 8).wrapping_add((xu >> 19) & !7)).wrapping_mul(p))
            .wrapping_add((xu >> 19) & 7)
    }

    #[inline]
    fn pixel_offset_2(x: i32, y: i32, width: i32, pitch: i32) -> u32 {
        let xu = x as u32;
        let yu = y as u32;
        let w = width as u32;
        let p = (1 + pitch) as u32;
        ((((yu >> 16).wrapping_mul(w) / 4).wrapping_add((xu >> 18) & !7)).wrapping_mul(p))
            .wrapping_add((xu >> 18) & 7)
    }

    #[inline]
    fn pixel_offset_4(x: i32, y: i32, width: i32, pitch: i32) -> u32 {
        let xu = x as u32;
        let yu = y as u32;
        let w = width as u32;
        let p = (1 + pitch) as u32;
        ((((yu >> 16).wrapping_mul(w / 2)).wrapping_add((xu >> 17) & !7)).wrapping_mul(p))
            .wrapping_add((xu >> 17) & 7)
    }

    #[inline]
    fn pixel_offset_8(x: i32, y: i32, width: i32, pitch: i32) -> u32 {
        let xu = x as u32;
        let yu = y as u32;
        let w = width as u32;
        let p = (1 + pitch) as u32;
        ((((yu >> 16).wrapping_mul(w)).wrapping_add((xu >> 16) & !7)).wrapping_mul(p))
            .wrapping_add((xu >> 16) & 7)
    }

    #[inline(always)]
    fn pixel_offset_16(x: i32, y: i32, width: i32, pitch: i32) -> u32 {
        let xu = (x as u32) >> 16;
        let yu = (y as u32) >> 16;
        let w = width as u32;
        if pitch == 0 {
            yu.wrapping_mul(w).wrapping_add(xu)
        } else {
            let p = (1 + pitch) as u32;
            yu.wrapping_mul(w)
                .wrapping_add(xu & !3)
                .wrapping_mul(p)
                .wrapping_add(xu & 3)
        }
    }

    #[inline]
    fn pixel_offset_32(x: i32, y: i32, width: i32, pitch: i32) -> u32 {
        let xu = x as u32;
        let yu = y as u32;
        let w = width as u32;
        let p = (1 + pitch) as u32;
        ((((yu >> 16).wrapping_mul(w)).wrapping_add((xu >> 16) & !1)).wrapping_mul(p))
            .wrapping_add((xu >> 16) & 1)
    }

    #[inline(always)]
    fn read_pixel(
        bus: &mut impl BlitBus,
        base: u32,
        x: i32,
        y: i32,
        width: i32,
        pitch: i32,
        flags: u32,
    ) -> u32 {
        match (flags >> 3) & 7 {
            0 => {
                let shift = ((!x as u32) >> 16) & 7;
                let off = Self::pixel_offset_1(x, y, width, pitch);
                ((bus.blit_read_u8(base.wrapping_add(off)) >> shift) & 1) as u32
            }
            1 => {
                let shift = ((!x as u32) >> 15) & 6;
                let off = Self::pixel_offset_2(x, y, width, pitch);
                ((bus.blit_read_u8(base.wrapping_add(off)) >> shift) & 3) as u32
            }
            2 => {
                let shift = ((!x as u32) >> 14) & 4;
                let off = Self::pixel_offset_4(x, y, width, pitch);
                ((bus.blit_read_u8(base.wrapping_add(off)) >> shift) & 0x0F) as u32
            }
            3 => {
                let off = Self::pixel_offset_8(x, y, width, pitch);
                bus.blit_read_u8(base.wrapping_add(off)) as u32
            }
            4 => {
                let off = Self::pixel_offset_16(x, y, width, pitch) << 1;
                bus.blit_read_u16(base.wrapping_add(off)) as u32
            }
            5 => {
                let off = Self::pixel_offset_32(x, y, width, pitch) << 2;
                bus.blit_read_u32(base.wrapping_add(off))
            }
            _ => 0,
        }
    }

    #[inline(always)]
    fn write_pixel(
        bus: &mut impl BlitBus,
        base: u32,
        x: i32,
        y: i32,
        width: i32,
        pitch: i32,
        flags: u32,
        d: u32,
    ) {
        match (flags >> 3) & 7 {
            0 => {
                let shift = ((!x as u32) >> 16) & 7;
                let addr = base.wrapping_add(Self::pixel_offset_1(x, y, width, pitch));
                let prev = bus.blit_read_u8(addr);
                let next = (prev & !(1u8 << shift)) | (((d & 1) as u8) << shift);
                bus.blit_write_u8(addr, next);
            }
            1 => {
                let shift = ((!x as u32) >> 15) & 6;
                let addr = base.wrapping_add(Self::pixel_offset_2(x, y, width, pitch));
                let prev = bus.blit_read_u8(addr);
                let next = (prev & !(3u8 << shift)) | (((d & 3) as u8) << shift);
                bus.blit_write_u8(addr, next);
            }
            2 => {
                let shift = ((!x as u32) >> 14) & 4;
                let addr = base.wrapping_add(Self::pixel_offset_4(x, y, width, pitch));
                let prev = bus.blit_read_u8(addr);
                let next = (prev & !(0x0Fu8 << shift)) | (((d & 0x0F) as u8) << shift);
                bus.blit_write_u8(addr, next);
            }
            3 => {
                let addr = base.wrapping_add(Self::pixel_offset_8(x, y, width, pitch));
                bus.blit_write_u8(addr, d as u8);
            }
            4 => {
                let addr = base.wrapping_add(Self::pixel_offset_16(x, y, width, pitch) << 1);
                bus.blit_write_u16(addr, d as u16);
            }
            5 => {
                let addr = base.wrapping_add(Self::pixel_offset_32(x, y, width, pitch) << 2);
                bus.blit_write_u32(addr, d);
            }
            _ => {}
        }
    }

    #[inline(always)]
    fn read_zdata(
        bus: &mut impl BlitBus,
        base: u32,
        x: i32,
        y: i32,
        width: i32,
        pitch: i32,
        zoffs: i32,
        flags: u32,
    ) -> u32 {
        if ((flags >> 3) & 7) == 5 {
            let off = Self::pixel_offset_32(x, y, width, pitch)
                .wrapping_add((zoffs as u32).wrapping_mul(2));
            bus.blit_read_u32(base.wrapping_add(off << 2))
        } else {
            let off = Self::pixel_offset_16(x, y, width, pitch)
                .wrapping_add((zoffs as u32).wrapping_mul(4));
            bus.blit_read_u16(base.wrapping_add(off << 1)) as u32
        }
    }

    #[inline(always)]
    fn write_zdata(
        bus: &mut impl BlitBus,
        base: u32,
        x: i32,
        y: i32,
        width: i32,
        pitch: i32,
        zoffs: i32,
        flags: u32,
        d: u32,
    ) {
        if ((flags >> 3) & 7) == 5 {
            let off = Self::pixel_offset_32(x, y, width, pitch)
                .wrapping_add((zoffs as u32).wrapping_mul(2));
            bus.blit_write_u32(base.wrapping_add(off << 2), d);
        } else {
            let off = Self::pixel_offset_16(x, y, width, pitch)
                .wrapping_add((zoffs as u32).wrapping_mul(4));
            bus.blit_write_u16(base.wrapping_add(off << 1), d as u16);
        }
    }

    #[inline(always)]
    fn eval_rdata(pair: [u32; 2], x: i32, depth: u32, phrase_mode: bool) -> u32 {
        let xu = x as u32;
        match depth {
            0 => {
                if phrase_mode {
                    (pair[((xu >> 21) & 1) as usize] >> ((xu >> 16) & 0x1F)) & 1
                } else {
                    pair[1] & 1
                }
            }
            1 => {
                if phrase_mode {
                    let sh = ((xu >> 15) & 0x3E) & 0x1F;
                    (pair[((xu >> 20) & 1) as usize] >> sh) & 3
                } else {
                    pair[1] & 3
                }
            }
            2 => {
                if phrase_mode {
                    let sh = ((xu >> 14) & 0x1C) & 0x1F;
                    (pair[((xu >> 19) & 1) as usize] >> sh) & 0x0F
                } else {
                    pair[1] & 0x0F
                }
            }
            3 => {
                if phrase_mode {
                    (pair[((xu >> 18) & 1) as usize] >> ((xu >> 13) & 0x18)) & 0xFF
                } else {
                    pair[1] & 0xFF
                }
            }
            4 => {
                if phrase_mode {
                    (pair[((xu >> 17) & 1) as usize] >> ((xu >> 12) & 0x10)) & 0xFFFF
                } else {
                    pair[1] & 0xFFFF
                }
            }
            5 => {
                if phrase_mode {
                    pair[((xu >> 16) & 1) as usize]
                } else {
                    pair[1]
                }
            }
            _ => 0,
        }
    }

    fn execute_blit(&mut self, cmd: u32, bus: &mut impl BlitBus) {
        let a1_addr = (self.reg(A1_BASE) & !7) & 0x00FF_FFFF;
        let a2_addr = (self.reg(A2_BASE) & !7) & 0x00FF_FFFF;
        if a1_addr < 0x0060_0000
            && (!((cmd & 0x0000_0005) != 0 || (cmd & 0x0000_0800) != 0) || a2_addr < 0x0060_0000)
            && let Some(dram) = bus.dram_mut()
        {
            let mut fast_bus = DramBlitSlice(dram);
            self.execute_blit_inner(cmd, &mut fast_bus);
            return;
        }
        self.execute_blit_inner(cmd, bus);
    }

    fn execute_blit_inner(&mut self, cmd: u32, bus: &mut impl BlitBus) {
        const PITCH_VAL: [i32; 4] = [0, 1, 3, 2];

        let a1_flags = self.reg(A1_FLAGS);
        let a2_flags = self.reg(A2_FLAGS);

        let a1_addr = self.reg(A1_BASE) & !7;
        let a2_addr = self.reg(A2_BASE) & !7;

        let a1_zoffs = ((a1_flags >> 6) & 7) as i32;
        let a2_zoffs = ((a2_flags >> 6) & 7) as i32;

        let xadd_a1_ctrl = (a1_flags >> 16) & 3;
        let xadd_a2_ctrl = (a2_flags >> 16) & 3;

        let a1_pitch = PITCH_VAL[(a1_flags & 3) as usize];
        let a2_pitch = PITCH_VAL[(a2_flags & 3) as usize];

        let count_reg = self.reg(PIXLINECOUNTER);
        let n_pixels = count_reg & 0xFFFF;
        let mut outer_loop = (count_reg >> 16) & 0xFFFF;

        let a1_pixel = self.reg(A1_PIXEL);
        let a1_fpixel = self.reg(A1_FPIXEL);
        let mut a1_x = ((a1_pixel << 16) | (a1_fpixel & 0xFFFF)) as i32;
        let mut a1_y = ((a1_pixel & 0xFFFF_0000) | (a1_fpixel >> 16)) as i32;

        let m1 = (a1_flags >> 9) & 3;
        let e1 = (a1_flags >> 11) & 0x0F;
        let a1_width = (((4 | m1) << e1) >> 2) as i32;

        let a2_pixel = self.reg(A2_PIXEL);
        let mut a2_x = ((a2_pixel & 0xFFFF) << 16) as i32;
        let mut a2_y = (a2_pixel & 0xFFFF_0000) as i32;

        let m2 = (a2_flags >> 9) & 3;
        let e2 = (a2_flags >> 11) & 0x0F;
        let a2_width = (((4 | m2) << e2) >> 2) as i32;

        let a2_mask_reg = self.reg(A2_MASK);
        let (a2_mask_x, a2_mask_y) = if (a2_flags & 0x8000) != 0 {
            (
                (((a2_mask_reg & 0xFFFF) << 16) | 0xFFFF) as i32,
                ((a2_mask_reg & 0xFFFF_0000) | 0xFFFF) as i32,
            )
        } else {
            (-1i32, -1i32)
        };

        let mut a1_phrase_mode = false;
        let mut a2_phrase_mode = false;

        // Hardware quirk: A2's yadd bit is tied to A1's!
        let yadd_base = if (a1_flags & 0x04_0000) != 0 {
            1i32 << 16
        } else {
            0
        };
        let mut a1_yadd = if (a1_flags & 0x10_0000) != 0 {
            -yadd_base
        } else {
            yadd_base
        };
        let a2_yadd = if (a2_flags & 0x10_0000) != 0 {
            -yadd_base
        } else {
            yadd_base
        };

        let mut a1_xadd = match xadd_a1_ctrl {
            XADDPHR => {
                a1_phrase_mode = true;
                1i32 << 16
            }
            XADDPIX => 1i32 << 16,
            XADD0 => 0,
            XADDINC => {
                let inc = self.reg(A1_INC);
                let finc = self.reg(A1_FINC);
                a1_yadd = ((inc & 0xFFFF_0000) | (finc >> 16)) as i32;
                ((inc << 16) | (finc & 0xFFFF)) as i32
            }
            _ => 0,
        };
        if xadd_a1_ctrl != XADDINC && (a1_flags & 0x08_0000) != 0 {
            a1_xadd = -a1_xadd;
        } else if xadd_a1_ctrl == XADDINC && (a1_flags & 0x08_0000) != 0 {
            // Note: XSIGNSUB does not invert XADDINC in hardware? Wait: blitter.c line 1326
            // applies if (XSIGNSUB_A1) a1_xadd = -a1_xadd unconditionally! Match blitter.c:
            a1_xadd = a1_xadd.wrapping_neg();
        }

        let mut a2_xadd = match xadd_a2_ctrl {
            XADDPHR => {
                a2_phrase_mode = true;
                1i32 << 16
            }
            XADDPIX => 1i32 << 16,
            _ => 0,
        };
        if (a2_flags & 0x08_0000) != 0 {
            a2_xadd = a2_xadd.wrapping_neg();
        }

        let mut a1_step_x: i32 = 0;
        let mut a1_step_y: i32 = 0;
        let mut a2_step_x: i32 = 0;
        let mut a2_step_y: i32 = 0;

        if (cmd & 0x0000_0100) != 0 {
            // UPDA1F
            let fs = self.reg(A1_FSTEP);
            a1_step_x = (fs & 0xFFFF) as i32;
            a1_step_y = (fs >> 16) as i32;
        }
        if (cmd & 0x0000_0200) != 0 {
            // UPDA1
            let st = self.reg(A1_STEP);
            a1_step_x |= ((st & 0xFFFF) << 16) as i32;
            a1_step_y |= (st & 0xFFFF_0000) as i32;
        }
        if (cmd & 0x0000_0400) != 0 {
            // UPDA2
            let st = self.reg(A2_STEP);
            a2_step_x = ((st & 0xFFFF) << 16) as i32;
            a2_step_y = (st & 0xFFFF_0000) as i32;
        }

        let clip_a1 = (cmd & 0x0000_0040) != 0;
        let (a1_clip_x, a1_clip_y) = if clip_a1 {
            let c = self.reg(A1_CLIP);
            ((c & 0x7FFF) as i32, ((c >> 16) & 0x7FFF) as i32)
        } else {
            (0, 0)
        };

        let a1_psize = 1u32 << ((a1_flags >> 3) & 7);
        let a2_psize = 1u32 << ((a2_flags >> 3) & 7);

        let srcen = (cmd & 0x0000_0001) != 0;
        let srcenz = (cmd & 0x0000_0002) != 0;
        let srcenx = (cmd & 0x0000_0004) != 0;
        let dsten = (cmd & 0x0000_0008) != 0;
        let dstenz = (cmd & 0x0000_0010) != 0;
        let dstwrz = (cmd & 0x0000_0020) != 0;
        let dsta2 = (cmd & 0x0000_0800) != 0;
        let gourd = (cmd & 0x0000_1000) != 0;
        let gourz = (cmd & 0x0000_2000) != 0;
        let topben = (cmd & 0x0000_4000) != 0;
        let topnen = (cmd & 0x0000_8000) != 0;
        let patdsel = (cmd & 0x0001_0000) != 0;
        let adddsel = (cmd & 0x0002_0000) != 0;
        let z_inf = (cmd & 0x0004_0000) != 0;
        let z_equ = (cmd & 0x0008_0000) != 0;
        let z_sup = (cmd & 0x0010_0000) != 0;
        let lfu_nan = (cmd & 0x0020_0000) != 0;
        let lfu_na = (cmd & 0x0040_0000) != 0;
        let lfu_an = (cmd & 0x0080_0000) != 0;
        let lfu_a = (cmd & 0x0100_0000) != 0;
        let cmpdst = (cmd & 0x0200_0000) != 0;
        let bcompen = (cmd & 0x0400_0000) != 0;
        let dcompen = (cmd & 0x0800_0000) != 0;
        let bkgwren = (cmd & 0x1000_0000) != 0;
        let srcshade = (cmd & 0x4000_0000) != 0;

        let mut z_i = [0u32; 4];
        let zadd = self.reg(ZINC) as i32;
        if gourz {
            for v in 0..4 {
                let b = 6 - (v * 2);
                z_i[v] = ((self.ram[SRCZINT + b] as u32) << 24)
                    | ((self.ram[SRCZINT + b + 1] as u32) << 16)
                    | ((self.ram[SRCZFRAC + b] as u32) << 8)
                    | (self.ram[SRCZFRAC + b + 1] as u32);
            }
        }

        let mut gd_c = [0i32; 4];
        let mut gd_i = [0i32; 4];
        let mut gd_ia: i32 = 0;
        let mut gd_ca: i32 = 0;
        if gourd || gourz || srcshade {
            for v in 0..4 {
                let b = 6 - (v * 2);
                gd_c[v] = self.ram[PATTERNDATA + b] as i32;
                gd_i[v] = (((self.ram[PATTERNDATA + b + 1] as u32) << 16)
                    | ((self.ram[SRCDATA + b] as u32) << 8)
                    | (self.ram[SRCDATA + b + 1] as u32)) as i32;
            }
            let g_add = self.reg(INTENSITYINC);
            let ia_raw = g_add & 0x00FF_FFFF;
            gd_ia = if (ia_raw & 0x0080_0000) != 0 {
                (0xFF00_0000 | ia_raw) as i32
            } else {
                ia_raw as i32
            };
            gd_ca = ((g_add >> 24) as u8 as i8) as i32;
        }

        let bpp_src = if dsta2 { a1_psize } else { a2_psize };
        let dst_phrase_mode = if dsta2 { a2_phrase_mode } else { a1_phrase_mode };
        let src_phrase_mode = if dsta2 { a1_phrase_mode } else { a2_phrase_mode };
        let dst_flags = if dsta2 { a2_flags } else { a1_flags };
        let src_flags = if dsta2 { a1_flags } else { a2_flags };
        let dst_depth = (dst_flags >> 3) & 7;
        let src_depth = (src_flags >> 3) & 7;
        let dst_addr = if dsta2 { a2_addr } else { a1_addr };
        let src_addr = if dsta2 { a1_addr } else { a2_addr };
        let dst_width = if dsta2 { a2_width } else { a1_width };
        let src_width = if dsta2 { a1_width } else { a2_width };
        let dst_pitch = if dsta2 { a2_pitch } else { a1_pitch };
        let src_pitch = if dsta2 { a1_pitch } else { a2_pitch };
        let dst_zoffs = if dsta2 { a2_zoffs } else { a1_zoffs };
        let src_zoffs = if dsta2 { a1_zoffs } else { a2_zoffs };
        let src_fetch_en = if dsta2 { srcen } else { srcen || srcenx };

        let r_srcdata = [self.reg(SRCDATA), self.reg(SRCDATA + 4)];
        let r_dstdata = [self.reg(DSTDATA), self.reg(DSTDATA + 4)];
        let r_dstz = [self.reg(DSTZ), self.reg(DSTZ + 4)];
        let r_srczint = [self.reg(SRCZINT), self.reg(SRCZINT + 4)];
        let r_patdata = [self.reg(PATTERNDATA), self.reg(PATTERNDATA + 4)];

        let z_cmp_any = z_inf || z_equ || z_sup;
        let lfu_mode = ((cmd >> 21) & 0x0F) as u8;
        let need_dstdata = dsten
            || bkgwren
            || (dcompen && cmpdst)
            || (!patdsel && !gourd && (adddsel || (lfu_mode != 0x0 && lfu_mode != 0xC && lfu_mode != 0x3 && lfu_mode != 0xF)));
        let need_dstz = dstenz || z_cmp_any || (bkgwren && dstwrz);
        let need_srczint = !gourz && !srcenz && (z_cmp_any || dstwrz || (cmd & 0x0001_C020) != 0);

        let fast_16_2d = dst_depth == 4
            && (!src_fetch_en || src_depth == 4)
            && !gourd
            && !gourz
            && !srcenz
            && !dstenz
            && !dstwrz
            && !z_cmp_any
            && !bcompen
            && !bkgwren;
        let fast_16_3d_gour = !dsta2
            && dst_depth == 4
            && !src_fetch_en
            && !dsten
            && gourd
            && !srcshade
            && !dcompen
            && !bcompen
            && !bkgwren;
        let zoff_words = (dst_zoffs as u32).wrapping_mul(4);
        let shade_ia = ((gd_ia >> 16) as u8 as i8) as i32;

        let mut colour_index: usize = 0;
        let mut px_phrase: i32 = 0;
        let mut remaining_ops: u64 = 4_194_304;

        'outer: while outer_loop > 0 {
            outer_loop -= 1;
            let a1_start = a1_x as u32;
            let a2_start = a2_x as u32;
            let mut bit_pos: u32 = 0;
            if bcompen && srcenx && n_pixels < bpp_src {
                bit_pos = bpp_src - n_pixels;
            }

            let mut inner_loop = n_pixels;
            if fast_16_2d {
                while inner_loop > 0 {
                    if remaining_ops == 0 {
                        break 'outer;
                    }
                    remaining_ops -= 1;
                    inner_loop -= 1;

                    let (src_x, src_y, dst_x, dst_y) = if dsta2 {
                        (a1_x, a1_y, a2_x, a2_y)
                    } else {
                        (a2_x, a2_y, a1_x, a1_y)
                    };
                    if dst_phrase_mode && srcshade {
                        let dxu = dst_x as u32;
                        colour_index = (3 - ((dxu >> 16) & 3)) as usize;
                        px_phrase = (dxu >> 18) as i32;
                    }

                    let mut inhibit = clip_a1 && {
                        let cx = a1_x >> 16;
                        let cy = a1_y >> 16;
                        !(cx >= 0 && cx < a1_clip_x && cy >= 0 && cy < a1_clip_y)
                    };

                    let srcdata = if src_fetch_en {
                        let soff = Self::pixel_offset_16(src_x, src_y, src_width, src_pitch);
                        bus.blit_read_u16(src_addr.wrapping_add(soff << 1)) as u32
                    } else {
                        Self::eval_rdata(r_srcdata, src_x, src_depth, src_phrase_mode)
                    };

                    let dst_off = Self::pixel_offset_16(dst_x, dst_y, dst_width, dst_pitch);
                    let dstdata = if dsten {
                        bus.blit_read_u16(dst_addr.wrapping_add(dst_off << 1)) as u32
                    } else if need_dstdata {
                        Self::eval_rdata(r_dstdata, dst_x, 4, dst_phrase_mode)
                    } else {
                        0
                    };

                    if dcompen && !inhibit {
                        if !cmpdst {
                            if srcdata == 0
                                || srcdata == Self::eval_rdata(r_patdata, src_x, 4, src_phrase_mode)
                            {
                                inhibit = true;
                            }
                        } else if dstdata == Self::eval_rdata(r_patdata, dst_x, 4, dst_phrase_mode)
                        {
                            inhibit = true;
                        }
                    }

                    if !inhibit {
                        let mut writedata = if patdsel {
                            Self::eval_rdata(r_patdata, dst_x, 4, dst_phrase_mode)
                        } else if adddsel {
                            let mut w = (srcdata & 0xFF) + (dstdata & 0xFF);
                            if !topben {
                                let s = ((srcdata & 0xFF) as u8 as i8) as i16;
                                let d = (dstdata & 0xFF) as i16;
                                w = (s + d).clamp(0, 0xFF) as u32;
                            } else {
                                w &= 0xFF;
                            }
                            let nib_lo = (srcdata & 0xF00) + (dstdata & 0xF00);
                            w |= if !topnen && nib_lo > 0xF00 {
                                0xF00
                            } else {
                                nib_lo & 0xF00
                            };
                            w | ((srcdata & 0xF000).wrapping_add(dstdata & 0xF000) & 0xF000)
                        } else {
                            match lfu_mode {
                                0x0 => 0,
                                0xC => srcdata,
                                0xA => dstdata,
                                0x6 => srcdata ^ dstdata,
                                0xE => srcdata | dstdata,
                                0x8 => srcdata & dstdata,
                                0xF => 0xFFFF,
                                _ => {
                                    let mut w = 0u32;
                                    if lfu_nan {
                                        w |= !srcdata & !dstdata;
                                    }
                                    if lfu_na {
                                        w |= !srcdata & dstdata;
                                    }
                                    if lfu_an {
                                        w |= srcdata & !dstdata;
                                    }
                                    if lfu_a {
                                        w |= srcdata & dstdata;
                                    }
                                    w
                                }
                            }
                        };
                        if srcshade {
                            let intensity =
                                ((srcdata & 0xFF) as i32 + shade_ia).clamp(0, 0xFF) as u32;
                            writedata = (srcdata & 0xFF00) | intensity;
                        }
                        bus.blit_write_u16(dst_addr.wrapping_add(dst_off << 1), writedata as u16);
                    }

                    a1_x = a1_x.wrapping_add(a1_xadd);
                    a1_y = a1_y.wrapping_add(a1_yadd);
                    a2_x = a2_x.wrapping_add(a2_xadd) & a2_mask_x;
                    a2_y = a2_y.wrapping_add(a2_yadd) & a2_mask_y;

                    if srcshade {
                        if dst_phrase_mode {
                            let next_dx = (if dsta2 { a2_x } else { a1_x }) as u32;
                            if inner_loop == 0 || ((next_dx >> 18) as i32) != px_phrase {
                                for v in 0..4 {
                                    gd_i[v] = (gd_i[v] + gd_ia).clamp(0, 0x00FF_FFFF);
                                    gd_c[v] = (gd_c[v] + gd_ca).clamp(0, 0xFF);
                                }
                            }
                        } else {
                            gd_i[colour_index] =
                                (gd_i[colour_index] + gd_ia).clamp(0, 0x00FF_FFFF);
                            gd_c[colour_index] = (gd_c[colour_index] + gd_ca).clamp(0, 0xFF);
                        }
                    }
                }
            } else if fast_16_3d_gour {
                while inner_loop > 0 {
                    if remaining_ops == 0 {
                        break 'outer;
                    }
                    remaining_ops -= 1;
                    inner_loop -= 1;

                    if dst_phrase_mode {
                        let dxu = a1_x as u32;
                        colour_index = (3 - ((dxu >> 16) & 3)) as usize;
                        px_phrase = (dxu >> 18) as i32;
                    }

                    let srczdata = if gourz {
                        z_i[colour_index] >> 16
                    } else if need_srczint {
                        Self::eval_rdata(r_srczint, a2_x, src_depth, src_phrase_mode)
                    } else {
                        0
                    };

                    let dst_off = Self::pixel_offset_16(a1_x, a1_y, dst_width, dst_pitch);
                    let mut inhibit = clip_a1 && {
                        let cx = a1_x >> 16;
                        let cy = a1_y >> 16;
                        !(cx >= 0 && cx < a1_clip_x && cy >= 0 && cy < a1_clip_y)
                    };

                    if !inhibit && z_cmp_any {
                        let dstzdata = if dstenz {
                            bus.blit_read_u16(
                                dst_addr.wrapping_add(dst_off.wrapping_add(zoff_words) << 1),
                            ) as u32
                        } else {
                            Self::eval_rdata(r_dstz, a1_x, 4, dst_phrase_mode)
                        };
                        if (z_inf && srczdata < dstzdata)
                            || (z_equ && srczdata == dstzdata)
                            || (z_sup && srczdata > dstzdata)
                        {
                            inhibit = true;
                        }
                    }

                    if !inhibit {
                        let writedata = ((gd_c[colour_index] as u32) << 8)
                            | ((gd_i[colour_index] as u32) >> 16);
                        bus.blit_write_u16(dst_addr.wrapping_add(dst_off << 1), writedata as u16);
                        if dstwrz {
                            bus.blit_write_u16(
                                dst_addr.wrapping_add(dst_off.wrapping_add(zoff_words) << 1),
                                srczdata as u16,
                            );
                        }
                    }

                    a1_x = a1_x.wrapping_add(a1_xadd);
                    a1_y = a1_y.wrapping_add(a1_yadd);
                    a2_x = a2_x.wrapping_add(a2_xadd) & a2_mask_x;
                    a2_y = a2_y.wrapping_add(a2_yadd) & a2_mask_y;

                    if dst_phrase_mode {
                        if inner_loop == 0 || (((a1_x as u32) >> 18) as i32) != px_phrase {
                            for v in 0..4 {
                                if gourz {
                                    z_i[v] = z_add_sat(z_i[v], zadd);
                                }
                                gd_i[v] = (gd_i[v] + gd_ia).clamp(0, 0x00FF_FFFF);
                                gd_c[v] = (gd_c[v] + gd_ca).clamp(0, 0xFF);
                            }
                        }
                    } else {
                        if gourz {
                            z_i[colour_index] = z_add_sat(z_i[colour_index], zadd);
                        }
                        gd_i[colour_index] = (gd_i[colour_index] + gd_ia).clamp(0, 0x00FF_FFFF);
                        gd_c[colour_index] = (gd_c[colour_index] + gd_ca).clamp(0, 0xFF);
                    }
                }
            } else {
            while inner_loop > 0 {
                if remaining_ops == 0 {
                    break 'outer;
                }
                remaining_ops -= 1;
                inner_loop -= 1;

                let (src_x, src_y, dst_x, dst_y) = if dsta2 {
                    (a1_x, a1_y, a2_x, a2_y)
                } else {
                    (a2_x, a2_y, a1_x, a1_y)
                };

                if dst_phrase_mode && (gourd || srcshade || gourz) {
                    let dxu = dst_x as u32;
                    colour_index = (3 - ((dxu >> 16) & 3)) as usize;
                    px_phrase = (dxu >> 18) as i32;
                }

                let mut srczdata = if gourz {
                    z_i[colour_index] >> 16
                } else if need_srczint {
                    Self::eval_rdata(r_srczint, src_x, src_depth, src_phrase_mode)
                } else {
                    0
                };

                let mut srcdata = if src_fetch_en {
                    let sd = if src_depth == 4 {
                        let off = Self::pixel_offset_16(src_x, src_y, src_width, src_pitch);
                        if srcenz {
                            let zoff = off.wrapping_add((src_zoffs as u32).wrapping_mul(4));
                            srczdata = bus.blit_read_u16(src_addr.wrapping_add(zoff << 1)) as u32;
                        }
                        bus.blit_read_u16(src_addr.wrapping_add(off << 1)) as u32
                    } else {
                        if srcenz {
                            srczdata = Self::read_zdata(
                                bus, src_addr, src_x, src_y, src_width, src_pitch, src_zoffs,
                                src_flags,
                            );
                        }
                        Self::read_pixel(
                            bus, src_addr, src_x, src_y, src_width, src_pitch, src_flags,
                        )
                    };
                    if gourz {
                        srczdata = z_i[colour_index] >> 16;
                    }
                    sd
                } else if !gourd || bcompen || dcompen || srcshade {
                    Self::eval_rdata(r_srcdata, src_x, src_depth, src_phrase_mode)
                } else {
                    0
                };

                // Precompute 16-bpp destination pixel offset ONCE and share across read/Z-read/write/Z-write!
                let dst_off_16 = if dst_depth == 4 {
                    Self::pixel_offset_16(dst_x, dst_y, dst_width, dst_pitch)
                } else {
                    0
                };

                let dstdata = if dsten {
                    if dst_depth == 4 {
                        bus.blit_read_u16(dst_addr.wrapping_add(dst_off_16 << 1)) as u32
                    } else {
                        Self::read_pixel(
                            bus, dst_addr, dst_x, dst_y, dst_width, dst_pitch, dst_flags,
                        )
                    }
                } else if need_dstdata {
                    Self::eval_rdata(r_dstdata, dst_x, dst_depth, dst_phrase_mode)
                } else {
                    0
                };

                let dstzdata = if dstenz {
                    if dst_depth == 4 {
                        let zoff = dst_off_16.wrapping_add((dst_zoffs as u32).wrapping_mul(4));
                        bus.blit_read_u16(dst_addr.wrapping_add(zoff << 1)) as u32
                    } else {
                        Self::read_zdata(
                            bus, dst_addr, dst_x, dst_y, dst_width, dst_pitch, dst_zoffs,
                            dst_flags,
                        )
                    }
                } else if need_dstz {
                    Self::eval_rdata(r_dstz, dst_x, dst_depth, dst_phrase_mode)
                } else {
                    0
                };

                let mut inhibit = (z_inf && srczdata < dstzdata)
                    || (z_equ && srczdata == dstzdata)
                    || (z_sup && srczdata > dstzdata);

                if dcompen || bcompen {
                    if bcompen {
                        let pix_shift = (!bit_pos) & (bpp_src.saturating_sub(1));
                        srcdata = (srcdata >> pix_shift) & 1;
                        bit_pos = bit_pos.wrapping_add(1);
                    }
                    if !cmpdst {
                        if bcompen {
                            if srcdata == 0 {
                                inhibit = true;
                            }
                        } else if srcdata == 0
                            || srcdata
                                == Self::eval_rdata(r_patdata, src_x, src_depth, src_phrase_mode)
                        {
                            inhibit = true;
                        }
                    } else if dstdata
                        == Self::eval_rdata(r_patdata, dst_x, dst_depth, dst_phrase_mode)
                    {
                        inhibit = true;
                    }
                }

                if clip_a1 {
                    let cx = a1_x >> 16;
                    let cy = a1_y >> 16;
                    if !(cx >= 0 && cx < a1_clip_x && cy >= 0 && cy < a1_clip_y) {
                        inhibit = true;
                    }
                }

                let mut writedata = 0u32;
                if !inhibit {
                    if gourd && !srcshade {
                        writedata = ((gd_c[colour_index] as u32) << 8)
                            | ((gd_i[colour_index] as u32) >> 16);
                    } else {
                        if patdsel {
                            writedata =
                                Self::eval_rdata(r_patdata, dst_x, dst_depth, dst_phrase_mode);
                        } else if adddsel {
                            writedata = (srcdata & 0xFF) + (dstdata & 0xFF);
                            if !topben {
                                let s = ((srcdata & 0xFF) as u8 as i8) as i16;
                                let d = (dstdata & 0xFF) as i16;
                                writedata = (s + d).clamp(0, 0xFF) as u32;
                            } else {
                                writedata &= 0xFF;
                            }
                            let nib_lo = (srcdata & 0xF00) + (dstdata & 0xF00);
                            writedata |= if !topnen && nib_lo > 0xF00 {
                                0xF00
                            } else {
                                nib_lo & 0xF00
                            };
                            writedata |= (srcdata & 0xF000).wrapping_add(dstdata & 0xF000) & 0xF000;
                        } else {
                            match lfu_mode {
                                0x0 => writedata = 0,
                                0xC => writedata = srcdata,
                                0xA => writedata = dstdata,
                                0x6 => writedata = srcdata ^ dstdata,
                                0xE => writedata = srcdata | dstdata,
                                0x8 => writedata = srcdata & dstdata,
                                0xF => writedata = !0,
                                _ => {
                                    if lfu_nan {
                                        writedata |= !srcdata & !dstdata;
                                    }
                                    if lfu_na {
                                        writedata |= !srcdata & dstdata;
                                    }
                                    if lfu_an {
                                        writedata |= srcdata & !dstdata;
                                    }
                                    if lfu_a {
                                        writedata |= srcdata & dstdata;
                                    }
                                }
                            }
                        }
                        if gourd {
                            writedata = ((gd_c[colour_index] as u32) << 8)
                                | ((gd_i[colour_index] as u32) >> 16);
                        }
                        if srcshade {
                            let ia = ((gd_ia >> 16) as u8 as i8) as i32;
                            let intensity = ((srcdata & 0xFF) as i32 + ia).clamp(0, 0xFF) as u32;
                            writedata = (srcdata & 0xFF00) | intensity;
                        }
                    }
                } else {
                    writedata = dstdata;
                    srczdata = dstzdata;
                }

                if bkgwren || !inhibit {
                    if dst_depth == 4 {
                        bus.blit_write_u16(
                            dst_addr.wrapping_add(dst_off_16 << 1),
                            writedata as u16,
                        );
                        if dstwrz {
                            let zoff = dst_off_16.wrapping_add((dst_zoffs as u32).wrapping_mul(4));
                            bus.blit_write_u16(
                                dst_addr.wrapping_add(zoff << 1),
                                srczdata as u16,
                            );
                        }
                    } else {
                        Self::write_pixel(
                            bus, dst_addr, dst_x, dst_y, dst_width, dst_pitch, dst_flags, writedata,
                        );
                        if dstwrz {
                            Self::write_zdata(
                                bus, dst_addr, dst_x, dst_y, dst_width, dst_pitch, dst_zoffs,
                                dst_flags, srczdata,
                            );
                        }
                    }
                }

                // Inner-loop coordinate step
                if !bcompen {
                    a1_x = a1_x.wrapping_add(a1_xadd);
                    a1_y = a1_y.wrapping_add(a1_yadd);
                    a2_x = a2_x.wrapping_add(a2_xadd) & a2_mask_x;
                    a2_y = a2_y.wrapping_add(a2_yadd) & a2_mask_y;
                } else {
                    a1_y = a1_y.wrapping_add(a1_yadd);
                    a2_y = a2_y.wrapping_add(a2_yadd) & a2_mask_y;
                    if !dsta2 {
                        a1_x = a1_x.wrapping_add(a1_xadd);
                        if bpp_src > 0 && bit_pos.is_multiple_of(bpp_src) {
                            a2_x = a2_x.wrapping_add(a2_xadd) & a2_mask_x;
                        }
                    } else {
                        a2_x = a2_x.wrapping_add(a2_xadd) & a2_mask_x;
                        if bpp_src > 0 && bit_pos.is_multiple_of(bpp_src) {
                            a1_x = a1_x.wrapping_add(a1_xadd);
                        }
                    }
                }

                if gourd || srcshade || gourz {
                    let advance_lane = |v: usize,
                                        z_i: &mut [u32; 4],
                                        gd_i: &mut [i32; 4],
                                        gd_c: &mut [i32; 4]| {
                        if gourz {
                            z_i[v] = z_add_sat(z_i[v], zadd);
                        }
                        if gourd || srcshade {
                            gd_i[v] = (gd_i[v] + gd_ia).clamp(0, 0x00FF_FFFF);
                            gd_c[v] = (gd_c[v] + gd_ca).clamp(0, 0xFF);
                        }
                    };
                    if dst_phrase_mode {
                        let dst_x = (if dsta2 { a2_x } else { a1_x }) as u32;
                        if inner_loop == 0 || ((dst_x >> 18) as i32) != px_phrase {
                            for v in 0..4 {
                                advance_lane(v, &mut z_i, &mut gd_i, &mut gd_c);
                            }
                        }
                    } else {
                        advance_lane(colour_index, &mut z_i, &mut gd_i, &mut gd_c);
                    }
                }
            }
            }

            if a1_phrase_mode && a1_psize <= 64 {
                let size = 64 / a1_psize;
                if size > 0 {
                    if a2_phrase_mode && dsta2 {
                        let extra = (a2_start >> 16) % size;
                        a1_x = a1_x.wrapping_add((extra << 16) as i32);
                    }
                    let pix_mask = ((size - 1) << 16) as i32;
                    a1_x = a1_x.wrapping_add(pix_mask) & !pix_mask;
                }
            }
            if a2_phrase_mode && a2_psize <= 64 {
                let size = 64 / a2_psize;
                if size > 0 {
                    if a1_phrase_mode && !dsta2 {
                        let extra = (a1_start >> 16) % size;
                        a2_x = a2_x.wrapping_add((extra << 16) as i32);
                    }
                    let pix_mask = ((size - 1) << 16) as i32;
                    a2_x = a2_x.wrapping_add(pix_mask) & !pix_mask;
                }
            }

            a1_x = a1_x.wrapping_add(a1_step_x);
            a1_y = a1_y.wrapping_add(a1_step_y);
            a2_x = a2_x.wrapping_add(a2_step_x);
            a2_y = a2_y.wrapping_add(a2_step_y);
        }

        self.wreg(
            A1_PIXEL,
            ((a1_y as u32) & 0xFFFF_0000) | (((a1_x as u32) >> 16) & 0xFFFF),
        );
        self.wreg(
            A1_FPIXEL,
            ((a1_y as u32) << 16) | ((a1_x as u32) & 0xFFFF),
        );
        self.wreg(
            A2_PIXEL,
            ((a2_y as u32) & 0xFFFF_0000) | (((a2_x as u32) >> 16) & 0xFFFF),
        );
    }
}
