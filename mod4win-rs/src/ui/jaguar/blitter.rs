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

    #[inline]
    fn pixel_offset_16(x: i32, y: i32, width: i32, pitch: i32) -> u32 {
        let xu = x as u32;
        let yu = y as u32;
        let w = width as u32;
        let p = (1 + pitch) as u32;
        ((((yu >> 16).wrapping_mul(w)).wrapping_add((xu >> 16) & !3)).wrapping_mul(p))
            .wrapping_add((xu >> 16) & 3)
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

    #[inline]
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

    #[inline]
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

    #[inline]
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

    #[inline]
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

    #[inline]
    fn read_rdata(&self, r: usize, x: i32, flags: u32, phrase_mode: bool) -> u32 {
        let xu = x as u32;
        match (flags >> 3) & 7 {
            0 => {
                if phrase_mode {
                    let off = r + (((xu >> 19) & 4) as usize);
                    (self.reg(off) >> ((xu >> 16) & 0x1F)) & 1
                } else {
                    self.reg(r + 4) & 1
                }
            }
            1 => {
                if phrase_mode {
                    let off = r + (((xu >> 18) & 4) as usize);
                    let sh = ((xu >> 15) & 0x3E) & 0x1F;
                    (self.reg(off) >> sh) & 3
                } else {
                    self.reg(r + 4) & 3
                }
            }
            2 => {
                if phrase_mode {
                    let off = r + (((xu >> 17) & 4) as usize);
                    let sh = ((xu >> 14) & 0x1C) & 0x1F;
                    (self.reg(off) >> sh) & 0x0F
                } else {
                    self.reg(r + 4) & 0x0F
                }
            }
            3 => {
                if phrase_mode {
                    let off = r + (((xu >> 16) & 4) as usize);
                    (self.reg(off) >> ((xu >> 13) & 0x18)) & 0xFF
                } else {
                    self.reg(r + 4) & 0xFF
                }
            }
            4 => {
                if phrase_mode {
                    let off = r + (((xu >> 15) & 4) as usize);
                    (self.reg(off) >> ((xu >> 12) & 0x10)) & 0xFFFF
                } else {
                    self.reg(r + 4) & 0xFFFF
                }
            }
            5 => {
                if phrase_mode {
                    let off = r + (((xu >> 14) & 4) as usize);
                    self.reg(off)
                } else {
                    self.reg(r + 4)
                }
            }
            _ => 0,
        }
    }

    fn execute_blit(&mut self, cmd: u32, bus: &mut impl BlitBus) {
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
            while inner_loop > 0 {
                if remaining_ops == 0 {
                    break 'outer;
                }
                remaining_ops -= 1;
                inner_loop -= 1;
                let mut srczdata = 0u32;
                let mut writedata = 0u32;
                let mut inhibit = false;

                if dst_phrase_mode && (gourd || srcshade || gourz) {
                    let dst_x = (if dsta2 { a2_x } else { a1_x }) as u32;
                    colour_index = (3 - ((dst_x >> 16) & 3)) as usize;
                    px_phrase = (dst_x >> 18) as i32;
                }

                if !dsta2 {
                    // A1 <- A2
                    let mut srcdata = if srcen || srcenx {
                        let sd = Self::read_pixel(
                            bus, a2_addr, a2_x, a2_y, a2_width, a2_pitch, a2_flags,
                        );
                        if srcenz {
                            srczdata = Self::read_zdata(
                                bus, a2_addr, a2_x, a2_y, a2_width, a2_pitch, a2_zoffs, a2_flags,
                            );
                        } else if (cmd & 0x0001_C020) != 0 {
                            srczdata = self.read_rdata(SRCZINT, a2_x, a2_flags, a2_phrase_mode);
                        }
                        sd
                    } else {
                        if (cmd & 0x0001_C020) != 0 {
                            srczdata = self.read_rdata(SRCZINT, a2_x, a2_flags, a2_phrase_mode);
                        }
                        self.read_rdata(SRCDATA, a2_x, a2_flags, a2_phrase_mode)
                    };

                    let dstdata = if dsten {
                        Self::read_pixel(bus, a1_addr, a1_x, a1_y, a1_width, a1_pitch, a1_flags)
                    } else {
                        self.read_rdata(DSTDATA, a1_x, a1_flags, a1_phrase_mode)
                    };

                    let dstzdata = if dstenz {
                        Self::read_zdata(
                            bus, a1_addr, a1_x, a1_y, a1_width, a1_pitch, a1_zoffs, a1_flags,
                        )
                    } else {
                        self.read_rdata(DSTZ, a1_x, a1_flags, a1_phrase_mode)
                    };

                    if gourz {
                        srczdata = z_i[colour_index] >> 16;
                    }
                    if (z_inf && srczdata < dstzdata)
                        || (z_equ && srczdata == dstzdata)
                        || (z_sup && srczdata > dstzdata)
                    {
                        inhibit = true;
                    }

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
                                    == self.read_rdata(
                                        PATTERNDATA,
                                        a2_x,
                                        a2_flags,
                                        a2_phrase_mode,
                                    )
                            {
                                inhibit = true;
                            }
                        } else if dstdata
                            == self.read_rdata(PATTERNDATA, a1_x, a1_flags, a1_phrase_mode)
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

                    if !inhibit {
                        if patdsel {
                            writedata =
                                self.read_rdata(PATTERNDATA, a1_x, a1_flags, a1_phrase_mode);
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
                        if gourd {
                            writedata =
                                ((gd_c[colour_index] as u32) << 8) | ((gd_i[colour_index] as u32) >> 16);
                        }
                        if srcshade {
                            let ia = ((gd_ia >> 16) as u8 as i8) as i32;
                            let intensity = ((srcdata & 0xFF) as i32 + ia).clamp(0, 0xFF) as u32;
                            writedata = (srcdata & 0xFF00) | intensity;
                        }
                    } else {
                        writedata = dstdata;
                        srczdata = dstzdata;
                    }

                    if bkgwren || !inhibit {
                        Self::write_pixel(
                            bus, a1_addr, a1_x, a1_y, a1_width, a1_pitch, a1_flags, writedata,
                        );
                        if dstwrz {
                            Self::write_zdata(
                                bus, a1_addr, a1_x, a1_y, a1_width, a1_pitch, a1_zoffs, a1_flags,
                                srczdata,
                            );
                        }
                    }
                } else {
                    // DSTA2: A1 -> A2
                    let mut srcdata = if srcen {
                        let sd = Self::read_pixel(
                            bus, a1_addr, a1_x, a1_y, a1_width, a1_pitch, a1_flags,
                        );
                        if srcenz {
                            srczdata = Self::read_zdata(
                                bus, a1_addr, a1_x, a1_y, a1_width, a1_pitch, a1_zoffs, a1_flags,
                            );
                        } else if (cmd & 0x0001_C020) != 0 {
                            srczdata = self.read_rdata(SRCZINT, a1_x, a1_flags, a1_phrase_mode);
                        }
                        sd
                    } else {
                        if (cmd & 0x0001_C020) != 0 {
                            srczdata = self.read_rdata(SRCZINT, a1_x, a1_flags, a1_phrase_mode);
                        }
                        self.read_rdata(SRCDATA, a1_x, a1_flags, a1_phrase_mode)
                    };

                    let dstdata = if dsten {
                        Self::read_pixel(bus, a2_addr, a2_x, a2_y, a2_width, a2_pitch, a2_flags)
                    } else {
                        self.read_rdata(DSTDATA, a2_x, a2_flags, a2_phrase_mode)
                    };

                    let dstzdata = if dstenz {
                        Self::read_zdata(
                            bus, a2_addr, a2_x, a2_y, a2_width, a2_pitch, a2_zoffs, a2_flags,
                        )
                    } else {
                        self.read_rdata(DSTZ, a2_x, a2_flags, a2_phrase_mode)
                    };

                    if gourz {
                        srczdata = z_i[colour_index] >> 16;
                    }
                    if (z_inf && srczdata < dstzdata)
                        || (z_equ && srczdata == dstzdata)
                        || (z_sup && srczdata > dstzdata)
                    {
                        inhibit = true;
                    }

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
                                    == self.read_rdata(
                                        PATTERNDATA,
                                        a1_x,
                                        a1_flags,
                                        a1_phrase_mode,
                                    )
                            {
                                inhibit = true;
                            }
                        } else if dstdata
                            == self.read_rdata(PATTERNDATA, a2_x, a2_flags, a2_phrase_mode)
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

                    if !inhibit {
                        if patdsel {
                            writedata =
                                self.read_rdata(PATTERNDATA, a2_x, a2_flags, a2_phrase_mode);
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
                        if gourd {
                            writedata =
                                ((gd_c[colour_index] as u32) << 8) | ((gd_i[colour_index] as u32) >> 16);
                        }
                        if srcshade {
                            let ia = ((gd_ia >> 16) as u8 as i8) as i32;
                            let intensity = ((srcdata & 0xFF) as i32 + ia).clamp(0, 0xFF) as u32;
                            writedata = (srcdata & 0xFF00) | intensity;
                        }
                    } else {
                        writedata = dstdata;
                        srczdata = dstzdata;
                    }

                    if bkgwren || !inhibit {
                        Self::write_pixel(
                            bus, a2_addr, a2_x, a2_y, a2_width, a2_pitch, a2_flags, writedata,
                        );
                        if dstwrz {
                            Self::write_zdata(
                                bus, a2_addr, a2_x, a2_y, a2_width, a2_pitch, a2_zoffs, a2_flags,
                                srczdata,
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
