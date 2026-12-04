//! Unified 32-bit Atari Jaguar RISC processor core (`Tom` GPU & `Jerry` DSP).
//!
//! Faithfully implements the 64-opcode 16-bit Jaguar RISC ISA, dual 32-register
//! banks with `REGPAGE`/`IMASK` switching and pipeline flag-store retire delay,
//! branch delay slots (`JUMP` / `JR`), systolic matrix multiply (`MMULT`),
//! 32-bit / `16.16` hardware divider (`DIV`), and `Jerry`'s 40-bit signed MAC
//! (`IMULTN` / `IMACN` / `RESMAC` / `SAT32S`) + modulo addressing (`ADDQMOD` / `SUBQMOD`).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RiscKind {
    Gpu,
    Dsp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusMaster {
    M68k,
    Gpu,
    Dsp,
    Blitter,
    Op,
}

pub trait RiscBus {
    fn local_ram(&self, kind: RiscKind) -> &[u8];
    fn local_ram_mut(&mut self, kind: RiscKind) -> &mut [u8];

    fn read_u8(&mut self, addr: u32, who: BusMaster) -> u8;
    fn read_u16(&mut self, addr: u32, who: BusMaster) -> u16;
    fn read_u32(&mut self, addr: u32, who: BusMaster) -> u32;
    fn write_u8(&mut self, addr: u32, val: u8, who: BusMaster);
    fn write_u16(&mut self, addr: u32, val: u16, who: BusMaster);
    fn write_u32(&mut self, addr: u32, val: u32, who: BusMaster);

    /// Notify host when GPU/DSP writes `CPUINT` (bit 1 of `G_CTRL`/`D_CTRL`).
    fn on_risc_cpuint(&mut self, kind: RiscKind);
    /// Notify host when GPU/DSP writes `FORCEINT0` (bit 2 of `G_CTRL`/`D_CTRL`).
    fn on_risc_forceint0(&mut self, kind: RiscKind);
}

const ZERO_FLAG: u32 = 0x00001;
const CARRY_FLAG: u32 = 0x00002;
const NEGA_FLAG: u32 = 0x00004;
const IMASK: u32 = 0x00008;
const CINT04_FLAGS: u32 = 0x03E00;
const CINT5_FLAG: u32 = 0x20000;
const REGPAGE: u32 = 0x04000;

const FLAGS_RETIRE_DELAY: u8 = 2;

const CONVERT_ZERO: [u32; 32] = [
    32, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
    25, 26, 27, 28, 29, 30, 31,
];

const CMPQ_TABLE: [i32; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, -16, -15, -14, -13, -12, -11, -10, -9,
    -8, -7, -6, -5, -4, -3, -2, -1,
];

#[inline]
fn branch_condition(cc: u32, flag_n: u8, flag_c: u8, flag_z: u8) -> bool {
    let flags = ((flag_n as u32) << 2) | ((flag_c as u32) << 1) | (flag_z as u32);
    let j = cc & 0x1F;
    let mut result = true;
    if (j & 1) != 0 && (flags & ZERO_FLAG) != 0 {
        result = false;
    }
    if (j & 2) != 0 && (flags & ZERO_FLAG) == 0 {
        result = false;
    }
    let cn_bit = CARRY_FLAG << (j >> 4);
    if (j & 4) != 0 && (flags & cn_bit) != 0 {
        result = false;
    }
    if (j & 8) != 0 && (flags & cn_bit) == 0 {
        result = false;
    }
    result
}

#[inline]
fn acc40_signed(raw: u64) -> i64 {
    let u = raw & 0xFF_FFFF_FFFF;
    if (u & (1u64 << 39)) != 0 {
        (u | 0xFFFF_FF00_0000_0000) as i64
    } else {
        u as i64
    }
}

#[inline]
fn acc40_wrap_store(v: i64) -> u64 {
    (v as u64) & 0xFF_FFFF_FFFF
}

#[inline]
fn risc_divide(dividend: u32, divisor: u32, offset_16_16: bool, remain: &mut u32) -> u32 {
    if divisor == 0 {
        *remain = dividend;
        return 0xFFFF_FFFF;
    }
    // Netlist-exact 33-bit / 48-bit unsigned restoring/non-restoring division:
    // In 16.16 mode, dividend is shifted left by 16 bits into a 48-bit numerator.
    let mut rem: u64 = if offset_16_16 {
        ((dividend as u64) >> 16) & 0xFFFF
    } else {
        0
    };
    let mut num_bits: u32 = if offset_16_16 {
        dividend << 16
    } else {
        dividend
    };
    let d = divisor as u64;
    let mut quot: u32 = 0;
    for _ in 0..32 {
        rem = (rem << 1) | ((num_bits >> 31) as u64);
        num_bits <<= 1;
        quot <<= 1;
        if rem >= d {
            rem -= d;
            quot |= 1;
        }
    }
    *remain = rem as u32;
    quot
}

pub struct RiscCore {
    pub kind: RiscKind,
    pub ram_base: u32,
    pub ram_size: u32,
    pub ctrl_base: u32,

    pub pc: u32,
    pub acc: u64, // 32-bit used on GPU, 40-bit used on DSP
    pub remain: u32,
    pub hidata_or_modulo: u32, // G_HIDATA on GPU, D_MOD on DSP
    pub flags: u32,
    pub matrix_control: u32,
    pub matrix_ptr: u32,
    pub data_org: u32,
    pub control: u32,
    pub div_control: u32,

    pub flag_z: u8,
    pub flag_c: u8,
    pub flag_n: u8,

    pub regs: [[u32; 32]; 2],
    pub active_bank: u8, // 0 or 1

    pub flags_retire_delay: u8,
    pub irq_recheck_pending: bool,
    pub in_delay_slot: bool,
    pub ds_branch_target: u32,
    pub ds_irq_dispatched: bool,
    pub release_timeslice: bool,
}

impl RiscCore {
    pub fn new(kind: RiscKind) -> Self {
        let (ram_base, ram_size, ctrl_base) = match kind {
            RiscKind::Gpu => (0x00F0_3000, 0x1000, 0x00F0_2100),
            RiscKind::Dsp => (0x00F1_B000, 0x2000, 0x00F1_A100),
        };
        let mut s = Self {
            kind,
            ram_base,
            ram_size,
            ctrl_base,
            pc: ram_base,
            acc: 0,
            remain: 0,
            hidata_or_modulo: 0,
            flags: 0,
            matrix_control: 0,
            matrix_ptr: 0,
            data_org: 0xFFFF_FFFF,
            control: 0,
            div_control: 0,
            flag_z: 0,
            flag_c: 0,
            flag_n: 0,
            regs: [[0; 32]; 2],
            active_bank: 0,
            flags_retire_delay: 0,
            irq_recheck_pending: false,
            in_delay_slot: false,
            ds_branch_target: 0,
            ds_irq_dispatched: false,
            release_timeslice: false,
        };
        s.reset();
        s
    }

    pub fn reset(&mut self) {
        self.pc = self.ram_base;
        self.acc = 0;
        self.remain = 0;
        self.matrix_control = 0;
        self.matrix_ptr = 0;
        self.data_org = 0xFFFF_FFFF;
        self.div_control = 0;
        match self.kind {
            RiscKind::Gpu => {
                self.flags = 0;
                self.control = 0x0000_2800; // TOM Rev 2
                self.hidata_or_modulo = 0;
            }
            RiscKind::Dsp => {
                self.flags = 0x0004_0000;
                self.control = 0x0000_2000; // DSP Version 2
                self.hidata_or_modulo = 0xFFFF_FFFF;
            }
        }
        self.flag_z = 0;
        self.flag_c = 0;
        self.flag_n = 0;
        self.regs = [[0; 32]; 2];
        self.active_bank = 0;
        self.flags_retire_delay = 0;
        self.irq_recheck_pending = false;
        self.in_delay_slot = false;
        self.ds_branch_target = 0;
        self.ds_irq_dispatched = false;
        self.release_timeslice = false;
    }

    #[inline]
    pub fn is_running(&self) -> bool {
        (self.control & 0x01) != 0
    }

    #[inline]
    pub fn can_capture_irq(&self) -> bool {
        self.is_running() && (self.control & 0x08) == 0
    }

    #[inline]
    pub fn op_irq_enabled(&self) -> bool {
        (self.flags & 0x80) != 0
    }

    #[inline]
    fn bus_master(&self) -> BusMaster {
        match self.kind {
            RiscKind::Gpu => BusMaster::Gpu,
            RiscKind::Dsp => BusMaster::Dsp,
        }
    }

    #[inline]
    pub fn update_register_banks(&mut self) {
        let mut bank = if (self.flags & REGPAGE) != 0 { 1 } else { 0 };
        if (self.flags & IMASK) != 0 {
            bank = 0;
        }
        self.active_bank = bank;
    }

    #[inline(always)]
    fn get_reg(&self, idx: usize) -> u32 {
        self.regs[(self.active_bank & 1) as usize][idx & 31]
    }

    #[inline(always)]
    fn set_reg(&mut self, idx: usize, val: u32) {
        self.regs[(self.active_bank & 1) as usize][idx & 31] = val;
    }

    #[inline(always)]
    fn get_alt_reg(&self, idx: usize) -> u32 {
        self.regs[((self.active_bank & 1) ^ 1) as usize][idx & 31]
    }

    #[inline(always)]
    fn set_alt_reg(&mut self, idx: usize, val: u32) {
        self.regs[((self.active_bank & 1) ^ 1) as usize][idx & 31] = val;
    }

    #[inline]
    fn local_read_u16(&self, bus: &impl RiscBus, off: usize) -> u16 {
        let ram = bus.local_ram(self.kind);
        u16::from_be_bytes([ram[off], ram[off + 1]])
    }

    #[inline]
    fn local_read_u32(&self, bus: &impl RiscBus, off: usize) -> u32 {
        let ram = bus.local_ram(self.kind);
        u32::from_be_bytes([ram[off], ram[off + 1], ram[off + 2], ram[off + 3]])
    }

    #[inline]
    fn local_write_u32(&mut self, bus: &mut impl RiscBus, off: usize, val: u32) {
        let b = val.to_be_bytes();
        bus.local_ram_mut(self.kind)[off..off + 4].copy_from_slice(&b);
    }

    pub fn mmio_read_u8(&mut self, addr: u32, bus: &mut impl RiscBus, who: BusMaster) -> u8 {
        if addr >= self.ram_base && addr < self.ram_base + self.ram_size {
            return bus.local_ram(self.kind)[(addr - self.ram_base) as usize];
        }
        let ctrl_end = match self.kind {
            RiscKind::Gpu => self.ctrl_base + 0x20,
            RiscKind::Dsp => self.ctrl_base + 0x24,
        };
        if addr >= self.ctrl_base && addr < ctrl_end {
            let d = self.mmio_read_u32(addr & !3, bus, who);
            return match addr & 3 {
                0 => (d >> 24) as u8,
                1 => (d >> 16) as u8,
                2 => (d >> 8) as u8,
                _ => d as u8,
            };
        }
        bus.read_u8(addr, who)
    }

    pub fn mmio_read_u16(&mut self, addr: u32, bus: &mut impl RiscBus, who: BusMaster) -> u16 {
        if addr >= self.ram_base && addr < self.ram_base + self.ram_size - 1 {
            let off = (addr - self.ram_base) as usize;
            return self.local_read_u16(bus, off);
        }
        let ctrl_end = match self.kind {
            RiscKind::Gpu => self.ctrl_base + 0x20,
            RiscKind::Dsp => self.ctrl_base + 0x24,
        };
        if addr >= self.ctrl_base && addr < ctrl_end {
            if (addr & 1) != 0 {
                let hi = self.mmio_read_u8(addr, bus, who) as u16;
                let lo = self.mmio_read_u8(addr + 1, bus, who) as u16;
                return (hi << 8) | lo;
            }
            let d = self.mmio_read_u32(addr & !3, bus, who);
            return if (addr & 2) != 0 {
                (d & 0xFFFF) as u16
            } else {
                (d >> 16) as u16
            };
        }
        bus.read_u16(addr, who)
    }

    pub fn mmio_read_u32(&mut self, addr: u32, bus: &mut impl RiscBus, who: BusMaster) -> u32 {
        if self.kind == RiscKind::Gpu && (0x00F0_2000..=0x00F0_20FF).contains(&addr) {
            let reg = ((addr & 0xFC) >> 2) as usize;
            return self.regs[(reg >> 5) & 1][reg & 31];
        }
        if addr >= self.ram_base && addr <= self.ram_base + self.ram_size - 4 {
            let off = (addr - self.ram_base) as usize;
            return self.local_read_u32(bus, off);
        }
        let ctrl_end = match self.kind {
            RiscKind::Gpu => self.ctrl_base + 0x1C,
            RiscKind::Dsp => self.ctrl_base + 0x20,
        };
        if addr >= self.ctrl_base && addr <= ctrl_end {
            let reg = addr - self.ctrl_base;
            return match reg {
                0x00 => {
                    let z = u32::from(self.flag_z != 0);
                    let c = u32::from(self.flag_c != 0);
                    let n = u32::from(self.flag_n != 0);
                    self.flags = (self.flags & !7) | (n << 2) | (c << 1) | z;
                    self.flags & 0xFFFF_C1FF
                }
                0x04 => self.matrix_control,
                0x08 => self.matrix_ptr,
                0x0C => self.data_org,
                0x10 => self.pc,
                0x14 => self.control,
                0x18 => self.hidata_or_modulo,
                0x1C => self.remain,
                0x20 if self.kind == RiscKind::Dsp => {
                    let s = acc40_signed(self.acc);
                    ((s >> 32) as i8 as i32) as u32
                }
                _ => 0,
            };
        }
        bus.read_u32(addr, who)
    }

    pub fn mmio_write_u8(
        &mut self,
        addr: u32,
        val: u8,
        bus: &mut impl RiscBus,
        who: BusMaster,
    ) {
        if addr >= self.ram_base && addr < self.ram_base + self.ram_size {
            bus.local_ram_mut(self.kind)[(addr - self.ram_base) as usize] = val;
            return;
        }
        if addr >= self.ctrl_base && addr < self.ctrl_base + 0x20 {
            let reg = (addr - self.ctrl_base) & 0x1C;
            let bytenum = addr & 3;
            if reg == 0x1C {
                let shift = (3 - bytenum) * 8;
                self.div_control = (self.div_control & !(0xFF << shift)) | ((val as u32) << shift);
            } else {
                let old = self.mmio_read_u32(addr & !3, bus, who);
                let shift = (3 - bytenum) * 8;
                let next = (old & !(0xFF << shift)) | ((val as u32) << shift);
                self.mmio_write_u32(addr & !3, next, bus, who);
            }
            return;
        }
        bus.write_u8(addr, val, who);
    }

    pub fn mmio_write_u16(
        &mut self,
        addr: u32,
        val: u16,
        bus: &mut impl RiscBus,
        who: BusMaster,
    ) {
        let aligned = if self.kind == RiscKind::Dsp {
            addr & !1
        } else {
            addr
        };
        if aligned >= self.ram_base && aligned <= self.ram_base + self.ram_size - 2 {
            let off = (aligned - self.ram_base) as usize;
            let b = val.to_be_bytes();
            let ram = bus.local_ram_mut(self.kind);
            ram[off] = b[0];
            ram[off + 1] = b[1];
            return;
        }
        if aligned >= self.ctrl_base && aligned <= self.ctrl_base + 0x1E {
            if (aligned & 1) != 0 {
                return;
            }
            let reg = (aligned - self.ctrl_base) & 0x1C;
            if reg == 0x1C {
                if (aligned & 2) != 0 {
                    self.div_control = (self.div_control & 0xFFFF_0000) | (val as u32);
                } else {
                    self.div_control = (self.div_control & 0x0000_FFFF) | ((val as u32) << 16);
                }
            } else {
                let old = self.mmio_read_u32(aligned & !3, bus, who);
                let next = if (aligned & 2) != 0 {
                    (old & 0xFFFF_0000) | (val as u32)
                } else {
                    (old & 0x0000_FFFF) | ((val as u32) << 16)
                };
                self.mmio_write_u32(aligned & !3, next, bus, who);
            }
            return;
        }
        bus.write_u16(addr, val, who);
    }

    pub fn mmio_write_u32(
        &mut self,
        addr: u32,
        val: u32,
        bus: &mut impl RiscBus,
        who: BusMaster,
    ) {
        let aligned = if self.kind == RiscKind::Dsp {
            addr & !3
        } else {
            addr
        };
        if aligned >= self.ram_base && aligned <= self.ram_base + self.ram_size - 4 {
            let off = (aligned - self.ram_base) as usize;
            self.local_write_u32(bus, off, val);
            return;
        }
        if aligned >= self.ctrl_base && aligned <= self.ctrl_base + 0x1C {
            let reg = (aligned - self.ctrl_base) & 0x1F;
            let self_write = who == self.bus_master();
            match reg {
                0x00 => {
                    let was_imask = (self.flags & IMASK) != 0;
                    let imask_cleared = was_imask && (val & IMASK) == 0;
                    self.flags = (val & !IMASK) | if (val & IMASK) != 0 { self.flags & IMASK } else { 0 };
                    self.flag_z = (self.flags & ZERO_FLAG) as u8;
                    self.flag_c = ((self.flags & CARRY_FLAG) >> 1) as u8;
                    self.flag_n = ((self.flags & NEGA_FLAG) >> 2) as u8;
                    self.control &= !((self.flags & CINT04_FLAGS) >> 3);
                    if self.kind == RiscKind::Dsp {
                        self.control &= !((self.flags & CINT5_FLAG) >> 1);
                    }
                    if self_write {
                        self.flags_retire_delay = FLAGS_RETIRE_DELAY;
                        if imask_cleared {
                            self.irq_recheck_pending = true;
                        }
                    } else {
                        let need_irq = imask_cleared || self.irq_recheck_pending;
                        self.flags_retire_delay = 0;
                        self.irq_recheck_pending = false;
                        self.update_register_banks();
                        if need_irq {
                            self.handle_irqs(bus);
                        }
                    }
                }
                0x04 => {
                    self.matrix_control = val;
                }
                0x08 => {
                    self.matrix_ptr = self.ram_base | (val & 0x0FFC);
                }
                0x0C => {
                    self.data_org = val;
                }
                0x10 => {
                    self.pc = val;
                }
                0x14 => {
                    let mut d = val;
                    let ro_mask = match self.kind {
                        RiscKind::Gpu => 0xF7C0,
                        RiscKind::Dsp => 0x1F7C0,
                    };
                    if (d & 0x02) != 0 {
                        bus.on_risc_cpuint(self.kind);
                        self.release_timeslice = true;
                        d &= !0x02;
                    }
                    let force_int0 = (d & 0x04) != 0;
                    d &= !0x06;
                    self.control = (self.control & ro_mask) | (d & !ro_mask);
                    if force_int0 && self.is_running() {
                        self.set_irq_line(0, true, bus);
                        self.release_timeslice = true;
                        bus.on_risc_forceint0(self.kind);
                    }
                }
                0x18 => {
                    self.hidata_or_modulo = val;
                }
                0x1C => {
                    self.div_control = val;
                }
                _ => {}
            }
            return;
        }
        bus.write_u32(addr, val, who);
    }

    pub fn set_irq_line(&mut self, irqline: u8, asserted: bool, bus: &mut impl RiscBus) {
        let mask = match (self.kind, irqline) {
            (RiscKind::Gpu, 0..=4) => 0x0040u32 << irqline,
            (RiscKind::Dsp, 0..=4) => 0x0040u32 << irqline,
            (RiscKind::Dsp, 5) => 0x10000u32,
            _ => return,
        };
        self.control &= !mask;
        if asserted {
            if self.kind == RiscKind::Gpu && !self.can_capture_irq() {
                return;
            }
            self.control |= mask;
            if self.kind == RiscKind::Gpu {
                self.handle_irqs(bus);
            } else {
                // DSP latches now and vectors on the next instruction boundary.
                self.irq_recheck_pending = true;
            }
        }
    }

    fn retire_flags(&mut self, bus: &mut impl RiscBus) {
        self.flags_retire_delay = 0;
        self.update_register_banks();
        if self.irq_recheck_pending {
            self.irq_recheck_pending = false;
            self.handle_irqs(bus);
        }
    }

    pub fn handle_irqs(&mut self, bus: &mut impl RiscBus) {
        if !self.is_running() || (self.control & 0x08) != 0 {
            return;
        }
        if (self.flags & IMASK) != 0 {
            return;
        }
        if self.flags_retire_delay > 0 && self.irq_recheck_pending {
            return;
        }

        let (mut bits, mask) = match self.kind {
            RiscKind::Gpu => ((self.control >> 6) & 0x1F, (self.flags >> 4) & 0x1F),
            RiscKind::Dsp => (
                ((self.control >> 11) & 0x20) | ((self.control >> 6) & 0x1F),
                ((self.flags >> 11) & 0x20) | ((self.flags >> 4) & 0x1F),
            ),
        };
        bits &= mask;
        if bits == 0 {
            return;
        }

        // Highest numbered active bit wins (matches Virtual Jaguar)
        let mut which = 0u32;
        let max_irq = if self.kind == RiscKind::Dsp { 6 } else { 5 };
        for i in 0..max_irq {
            if (bits & (1 << i)) != 0 {
                which = i;
            }
        }

        self.flags |= IMASK;
        self.flags_retire_delay = 0;
        self.irq_recheck_pending = false;
        self.update_register_banks();

        let sp = self.get_reg(31).wrapping_sub(4);
        self.set_reg(31, sp);

        let ret_addr = if self.in_delay_slot {
            self.ds_irq_dispatched = true;
            self.ds_branch_target.wrapping_sub(2)
        } else {
            self.pc.wrapping_sub(2)
        };
        self.set_reg(30, ret_addr);
        let who = self.bus_master();
        self.mmio_write_u32(sp & !3, ret_addr, bus, who);

        let vec_addr = self.ram_base + which * 0x10;
        self.set_reg(30, vec_addr);
        self.pc = vec_addr;
    }

    #[inline]
    fn fetch_opcode(&mut self, pc: u32, bus: &mut impl RiscBus) -> u16 {
        if pc >= self.ram_base && pc < self.ram_base + self.ram_size - 1 {
            let off = (pc - self.ram_base) as usize;
            self.local_read_u16(bus, off)
        } else {
            let who = self.bus_master();
            self.mmio_read_u16(pc, bus, who)
        }
    }

    pub fn exec(&mut self, mut cycles: i32, bus: &mut impl RiscBus) {
        if !self.is_running() || (self.control & 0x08) != 0 {
            return;
        }
        if self.kind == RiscKind::Gpu {
            self.handle_irqs(bus);
        }
        self.release_timeslice = false;

        let mut check_spin = true;

        while cycles > 0 && self.is_running() {
            if self.kind == RiscKind::Dsp
                && self.irq_recheck_pending
                && self.flags_retire_delay == 0
            {
                self.irq_recheck_pending = false;
                self.handle_irqs(bus);
            }

            // PC escape guard outside valid RAM/ROM/local-SRAM
            let local_off = self.pc.wrapping_sub(self.ram_base);
            let in_local_sram = local_off < self.ram_size;
            if !in_local_sram && self.pc > 0x00E3_FFFF {
                break;
            }

            let pc_this = self.pc;
            let opcode = if in_local_sram && local_off < self.ram_size - 1 {
                self.local_read_u16(bus, local_off as usize)
            } else {
                let who = self.bus_master();
                self.mmio_read_u16(pc_this, bus, who)
            };
            self.pc = pc_this.wrapping_add(2);

            let mut index = (opcode >> 10) as u8;
            let mut imm1 = ((opcode >> 5) & 0x1F) as usize;
            let mut imm2 = (opcode & 0x1F) as usize;

            // Only probe idle-wait patterns on `exec()` entry or right after a backward/indirect branch!
            if check_spin {
                check_spin = false;
                if self.flags_retire_delay == 0 && !self.irq_recheck_pending && !self.in_delay_slot
                {
                    if imm2 == 0
                        && ((index == 53 && imm1 == 0x1F)
                            || (index == 52 && self.get_reg(imm1) == pc_this))
                        && (self.fetch_opcode(self.pc, bus) >> 10) == 57
                    {
                        self.pc = pc_this;
                        break;
                    }

                    if in_local_sram && local_off + 8 <= self.ram_size {
                        let off = local_off as usize;
                        if cycles >= 2
                            && (((index == 10 || index == 9) && imm1 == imm2)
                                || index == 30
                                || index == 31
                                || index == 13)
                        {
                            let op1 = self.local_read_u16(bus, off + 2);
                            let op2 = self.local_read_u16(bus, off + 4);
                            if (op1 & 0xFFE0) == 0xD7C0 && (op2 >> 10) == 57 {
                                self.exec_non_branch(index, imm1, imm2, bus);
                                cycles -= 1;
                                if branch_condition(
                                    (op1 & 0x1F) as u32,
                                    self.flag_n,
                                    self.flag_c,
                                    self.flag_z,
                                ) {
                                    self.pc = if (cycles & 1) != 0 {
                                        pc_this
                                    } else {
                                        pc_this.wrapping_add(2)
                                    };
                                    break;
                                }
                                continue;
                            }
                        }

                        if cycles >= 3 && index == 30 && imm1 != imm2 {
                            let w1 = self.local_read_u16(bus, off + 2);
                            let w2 = self.local_read_u16(bus, off + 4);
                            let w3 = self.local_read_u16(bus, off + 6);
                            let rc = (w3 & 31) as usize;
                            let ds_ok = (w3 >> 10) == 57
                                || ((w3 >> 10) == 3 && rc != imm1 && rc != imm2);
                            if (w1 >> 10) == 37
                                && ((w1 & 31) as usize) == imm2
                                && w2 == 0xD7A2
                                && ds_ok
                            {
                                let rm_val = self.get_reg(imm1);
                                let ra = ((w1 >> 5) & 31) as usize;
                                if self.get_reg(imm2) == rm_val && self.get_alt_reg(ra) == rm_val {
                                    let iters = (cycles as u32) / 3;
                                    self.flag_z = 1;
                                    self.flag_n = 0;
                                    self.flag_c = 0;
                                    if (w3 >> 10) == 3 {
                                        let step = CONVERT_ZERO[((w3 >> 5) & 31) as usize];
                                        self.set_reg(
                                            rc,
                                            self.get_reg(rc).wrapping_add(iters.wrapping_mul(step)),
                                        );
                                    }
                                    cycles -= (iters * 3) as i32;
                                    if cycles == 0 {
                                        self.pc = pc_this;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Single-copy dispatch (delay slot reuses the exact same jump table -> half the L1 I-cache footprint!)
            loop {
                match index {
                    52 => {
                        if branch_condition(imm2 as u32, self.flag_n, self.flag_c, self.flag_z) {
                            let target = self.get_reg(imm1);
                            if self.in_delay_slot {
                                self.ds_branch_target = target;
                                break;
                            }
                            if self.flags_retire_delay > 0 {
                                self.flags_retire_delay = 0;
                                self.update_register_banks();
                            }
                            let ds_op = self.fetch_opcode(self.pc, bus);
                            self.pc = self.pc.wrapping_add(2);
                            self.in_delay_slot = true;
                            self.ds_branch_target = target;
                            self.ds_irq_dispatched = false;
                            check_spin = true;
                            index = (ds_op >> 10) as u8;
                            imm1 = ((ds_op >> 5) & 0x1F) as usize;
                            imm2 = (ds_op & 0x1F) as usize;
                            continue;
                        }
                        break;
                    }
                    53 => {
                        if branch_condition(imm2 as u32, self.flag_n, self.flag_c, self.flag_z) {
                            let off = if (imm1 & 0x10) != 0 {
                                check_spin = true;
                                (imm1 as i32) | -16
                            } else {
                                imm1 as i32
                            };
                            let target = self.pc.wrapping_add((off * 2) as u32);
                            if self.in_delay_slot {
                                self.ds_branch_target = target;
                                break;
                            }
                            if self.flags_retire_delay > 0 {
                                self.flags_retire_delay = 0;
                                self.update_register_banks();
                            }
                            let ds_op = self.fetch_opcode(self.pc, bus);
                            self.pc = self.pc.wrapping_add(2);
                            self.in_delay_slot = true;
                            self.ds_branch_target = target;
                            self.ds_irq_dispatched = false;
                            index = (ds_op >> 10) as u8;
                            imm1 = ((ds_op >> 5) & 0x1F) as usize;
                            imm2 = (ds_op & 0x1F) as usize;
                            continue;
                        }
                        break;
                    }
                    _ => {
                        self.exec_non_branch(index, imm1, imm2, bus);
                        break;
                    }
                }
            }

            if self.in_delay_slot {
                self.in_delay_slot = false;
                if !self.ds_irq_dispatched {
                    self.pc = self.ds_branch_target;
                }
                if self.flags_retire_delay > 0 || self.irq_recheck_pending {
                    if self.kind == RiscKind::Gpu {
                        self.retire_flags(bus);
                    } else if self.flags_retire_delay > 0 {
                        self.flags_retire_delay = 0;
                        self.update_register_banks();
                    }
                }
            } else if self.flags_retire_delay > 0 {
                self.flags_retire_delay -= 1;
                if self.flags_retire_delay == 0 {
                    self.retire_flags(bus);
                }
            }

            cycles -= 1;

            if (self.control & 0x08) != 0 || self.release_timeslice {
                break;
            }
        }
    }

    #[inline]
    fn set_zn(&mut self, r: u32) {
        self.flag_z = u8::from(r == 0);
        self.flag_n = ((r >> 31) & 1) as u8;
    }

    #[inline]
    fn set_znc_add(&mut self, a: u32, b: u32, r: u32) {
        self.set_zn(r);
        self.flag_c = u8::from(b > !a);
    }

    #[inline]
    fn set_znc_sub(&mut self, a: u32, b: u32, r: u32) {
        self.set_zn(r);
        self.flag_c = u8::from(b > a);
    }

    #[inline(always)]
    fn exec_non_branch(
        &mut self,
        index: u8,
        imm1: usize,
        imm2: usize,
        bus: &mut impl RiscBus,
    ) {
        let who = self.bus_master();
        match index {
            0 => {
                // ADD
                let rm = self.get_reg(imm1);
                let rn = self.get_reg(imm2);
                let res = rn.wrapping_add(rm);
                self.set_znc_add(rn, rm, res);
                self.set_reg(imm2, res);
            }
            1 => {
                // ADDC
                let rm = self.get_reg(imm1) as u64;
                let rn = self.get_reg(imm2) as u64;
                let res = rn + rm + (self.flag_c as u64);
                self.flag_c = ((res >> 32) & 1) as u8;
                let r32 = res as u32;
                self.set_zn(r32);
                self.set_reg(imm2, r32);
            }
            2 => {
                // ADDQ
                let r1 = CONVERT_ZERO[imm1];
                let rn = self.get_reg(imm2);
                let res = rn.wrapping_add(r1);
                self.set_znc_add(rn, r1, res);
                self.set_reg(imm2, res);
            }
            3 => {
                // ADDQT
                let r1 = CONVERT_ZERO[imm1];
                let rn = self.get_reg(imm2);
                self.set_reg(imm2, rn.wrapping_add(r1));
            }
            4 => {
                // SUB
                let rm = self.get_reg(imm1);
                let rn = self.get_reg(imm2);
                let res = rn.wrapping_sub(rm);
                self.set_znc_sub(rn, rm, res);
                self.set_reg(imm2, res);
            }
            5 => {
                // SUBC (two's complement with inverted carry)
                let rm = self.get_reg(imm1) as u64;
                let rn = self.get_reg(imm2) as u64;
                let res = rn + (rm ^ 0xFFFF_FFFF) + ((self.flag_c ^ 1) as u64);
                self.flag_c = (((res >> 32) & 1) as u8) ^ 1;
                let r32 = res as u32;
                self.set_zn(r32);
                self.set_reg(imm2, r32);
            }
            6 => {
                // SUBQ
                let r1 = CONVERT_ZERO[imm1];
                let rn = self.get_reg(imm2);
                let res = rn.wrapping_sub(r1);
                self.set_znc_sub(rn, r1, res);
                self.set_reg(imm2, res);
            }
            7 => {
                // SUBQT
                let r1 = CONVERT_ZERO[imm1];
                let rn = self.get_reg(imm2);
                self.set_reg(imm2, rn.wrapping_sub(r1));
            }
            8 => {
                // NEG
                let rn = self.get_reg(imm2);
                let res = 0u32.wrapping_sub(rn);
                self.set_znc_sub(0, rn, res);
                self.set_reg(imm2, res);
            }
            9 => {
                // AND
                let res = self.get_reg(imm2) & self.get_reg(imm1);
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            10 => {
                // OR
                let res = self.get_reg(imm2) | self.get_reg(imm1);
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            11 => {
                // XOR
                let res = self.get_reg(imm2) ^ self.get_reg(imm1);
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            12 => {
                // NOT
                let res = !self.get_reg(imm2);
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            13 => {
                // BTST
                let rn = self.get_reg(imm2);
                self.flag_z = ((!rn >> imm1) & 1) as u8;
            }
            14 => {
                // BSET
                let res = self.get_reg(imm2) | (1u32 << imm1);
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            15 => {
                // BCLR
                let res = self.get_reg(imm2) & !(1u32 << imm1);
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            16 => {
                // MULT (unsigned 16x16)
                let rm = self.get_reg(imm1) & 0xFFFF;
                let rn = self.get_reg(imm2) & 0xFFFF;
                let res = rm.wrapping_mul(rn);
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            17 => {
                // IMULT (signed 16x16)
                let rm = (self.get_reg(imm1) as i16) as i32;
                let rn = (self.get_reg(imm2) as i16) as i32;
                let res = rm.wrapping_mul(rn) as u32;
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            18 => {
                // IMULTN
                let rm = (self.get_reg(imm1) as i16) as i32;
                let rn = (self.get_reg(imm2) as i16) as i32;
                let prod = rm.wrapping_mul(rn);
                match self.kind {
                    RiscKind::Gpu => self.acc = (prod as u32) as u64,
                    RiscKind::Dsp => self.acc = acc40_wrap_store(prod as i64),
                }
                self.set_zn(prod as u32);
            }
            19 => {
                // RESMAC
                self.set_reg(imm2, self.acc as u32);
            }
            20 => {
                // IMACN
                let rm = (self.get_reg(imm1) as i16) as i32;
                let rn = (self.get_reg(imm2) as i16) as i32;
                let prod = rm.wrapping_mul(rn);
                match self.kind {
                    RiscKind::Gpu => {
                        self.acc = (self.acc as u32).wrapping_add(prod as u32) as u64;
                    }
                    RiscKind::Dsp => {
                        let cur = acc40_signed(self.acc);
                        self.acc = acc40_wrap_store(cur.wrapping_add(prod as i64));
                    }
                }
            }
            21 => {
                // DIV
                let rm = self.get_reg(imm1);
                let rn = self.get_reg(imm2);
                let mut rem = self.remain;
                let q = risc_divide(rn, rm, (self.div_control & 1) != 0, &mut rem);
                self.remain = rem;
                self.set_reg(imm2, q);
            }
            22 => {
                // ABS
                let rn = self.get_reg(imm2);
                if rn == 0x8000_0000 {
                    self.flag_n = 1;
                    self.flag_c = 1;
                    self.flag_z = 0;
                } else {
                    self.flag_c = (rn >> 31) as u8;
                    let res = if self.flag_c != 0 {
                        0u32.wrapping_sub(rn)
                    } else {
                        rn
                    };
                    self.flag_n = 0;
                    self.flag_z = u8::from(res == 0);
                    self.set_reg(imm2, res);
                }
            }
            23 => {
                // SH (logical shift: negative RM = left, positive RM = right)
                let rm = self.get_reg(imm1) as i32;
                let rn = self.get_reg(imm2);
                let res = if rm < 0 {
                    self.flag_c = (rn >> 31) as u8;
                    if rm <= -32 { 0 } else { rn << (-rm as u32) }
                } else {
                    self.flag_c = (rn & 1) as u8;
                    if rm >= 32 { 0 } else { rn >> (rm as u32) }
                };
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            24 => {
                // SHLQ (shift count is 32 - imm1)
                let r1 = 32 - (imm1 as u32);
                let rn = self.get_reg(imm2);
                let res = if r1 >= 32 { 0 } else { rn << r1 };
                self.flag_c = (rn >> 31) as u8;
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            25 => {
                // SHRQ
                let r1 = CONVERT_ZERO[imm1];
                let rn = self.get_reg(imm2);
                let res = if r1 >= 32 { 0 } else { rn >> r1 };
                self.flag_c = (rn & 1) as u8;
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            26 => {
                // SHA (arithmetic shift)
                let rm = self.get_reg(imm1) as i32;
                let rn = self.get_reg(imm2);
                let res = if rm < 0 {
                    self.flag_c = (rn >> 31) as u8;
                    if rm <= -32 { 0 } else { rn << (-rm as u32) }
                } else {
                    self.flag_c = (rn & 1) as u8;
                    if rm >= 32 {
                        ((rn as i32) >> 31) as u32
                    } else {
                        ((rn as i32) >> (rm as u32)) as u32
                    }
                };
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            27 => {
                // SHARQ
                let r1 = CONVERT_ZERO[imm1];
                let rn = self.get_reg(imm2);
                let res = if r1 >= 32 {
                    ((rn as i32) >> 31) as u32
                } else {
                    ((rn as i32) >> r1) as u32
                };
                self.flag_c = (rn & 1) as u8;
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            28 => {
                // ROR
                let r1 = self.get_reg(imm1) & 0x1F;
                let rn = self.get_reg(imm2);
                let res = rn.rotate_right(r1);
                self.flag_c = (rn >> 31) as u8;
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            29 => {
                // RORQ
                let r1 = CONVERT_ZERO[imm1] & 0x1F;
                let rn = self.get_reg(imm2);
                let res = rn.rotate_right(r1);
                self.flag_c = (rn >> 31) as u8;
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            30 => {
                // CMP
                let rm = self.get_reg(imm1);
                let rn = self.get_reg(imm2);
                let res = rn.wrapping_sub(rm);
                self.set_znc_sub(rn, rm, res);
            }
            31 => {
                // CMPQ
                let r1 = CMPQ_TABLE[imm1] as u32;
                let rn = self.get_reg(imm2);
                let res = rn.wrapping_sub(r1);
                self.set_znc_sub(rn, r1, res);
            }
            32 => match self.kind {
                RiscKind::Gpu => {
                    // SAT8
                    let rn = self.get_reg(imm2) as i32;
                    let res = rn.clamp(0, 0xFF) as u32;
                    self.set_zn(res);
                    self.set_reg(imm2, res);
                }
                RiscKind::Dsp => {
                    // SUBQMOD
                    let r1 = CONVERT_ZERO[imm1];
                    let r2 = self.get_reg(imm2);
                    let mut res = r2.wrapping_sub(r1);
                    res = (res & !self.hidata_or_modulo) | (r2 & self.hidata_or_modulo);
                    self.set_znc_sub(r2, r1, res);
                    self.set_reg(imm2, res);
                }
            },
            33 => match self.kind {
                RiscKind::Gpu => {
                    // SAT16
                    let rn = self.get_reg(imm2) as i32;
                    let res = rn.clamp(0, 0xFFFF) as u32;
                    self.set_zn(res);
                    self.set_reg(imm2, res);
                }
                RiscKind::Dsp => {
                    // SAT16S
                    let rn = self.get_reg(imm2) as i32;
                    let res = rn.clamp(-32768, 32767) as u32;
                    self.set_zn(res);
                    self.set_reg(imm2, res);
                }
            },
            34 => {
                // MOVE
                let rm = self.get_reg(imm1);
                self.set_reg(imm2, rm);
            }
            35 => {
                // MOVEQ
                self.set_reg(imm2, imm1 as u32);
            }
            36 => {
                // MOVETA
                let rm = self.get_reg(imm1);
                self.set_alt_reg(imm2, rm);
            }
            37 => {
                // MOVEFA
                let alt = self.get_alt_reg(imm1);
                self.set_reg(imm2, alt);
            }
            38 => {
                // MOVEI (32-bit immediate in LSW, MSW order)
                let val = if self.pc >= self.ram_base
                    && self.pc <= self.ram_base + self.ram_size - 4
                {
                    let off = (self.pc - self.ram_base) as usize;
                    let lsw = self.local_read_u16(bus, off) as u32;
                    let msw = self.local_read_u16(bus, off + 2) as u32;
                    lsw | (msw << 16)
                } else {
                    let lsw = self.mmio_read_u16(self.pc, bus, who) as u32;
                    let msw = self.mmio_read_u16(self.pc.wrapping_add(2), bus, who) as u32;
                    lsw | (msw << 16)
                };
                self.pc = self.pc.wrapping_add(4);
                self.set_reg(imm2, val);
            }
            39 => {
                // LOADB
                let rm = self.get_reg(imm1);
                let val = if rm >= self.ram_base && rm < self.ram_base + self.ram_size {
                    self.mmio_read_u32(rm & !3, bus, who)
                } else {
                    bus.read_u8(rm, who) as u32
                };
                self.set_reg(imm2, val);
            }
            40 => {
                // LOADW
                let rm = self.get_reg(imm1);
                let val = if rm >= self.ram_base && rm < self.ram_base + self.ram_size {
                    self.mmio_read_u32(rm & !3, bus, who)
                } else if self.kind == RiscKind::Dsp {
                    bus.read_u16(rm & !1, who) as u32
                } else {
                    bus.read_u16(rm, who) as u32
                };
                self.set_reg(imm2, val);
            }
            41 => {
                // LOAD
                let a = self.get_reg(imm1) & !3;
                let off = a.wrapping_sub(self.ram_base);
                let val = if off <= self.ram_size - 4 {
                    self.local_read_u32(bus, off as usize)
                } else {
                    self.mmio_read_u32(a, bus, who)
                };
                self.set_reg(imm2, val);
            }
            42 => match self.kind {
                RiscKind::Gpu => {
                    // LOADP
                    let rm = self.get_reg(imm1);
                    if rm >= self.ram_base && rm < self.ram_base + self.ram_size {
                        let a = rm & !7;
                        self.hidata_or_modulo = self.mmio_read_u32(a, bus, who);
                        let lo = self.mmio_read_u32(a + 4, bus, who);
                        self.set_reg(imm2, lo);
                    } else {
                        self.hidata_or_modulo = self.mmio_read_u32(rm, bus, who);
                        let lo = self.mmio_read_u32(rm.wrapping_add(4), bus, who);
                        self.set_reg(imm2, lo);
                    }
                }
                RiscKind::Dsp => {
                    // SAT32S
                    let r2 = self.get_reg(imm2);
                    let temp = (acc40_signed(self.acc) >> 32) as i32;
                    let res = if temp < -1 {
                        0x8000_0000
                    } else if temp > 0 {
                        0x7FFF_FFFF
                    } else {
                        r2
                    };
                    self.set_zn(res);
                    self.set_reg(imm2, res);
                }
            },
            43 => {
                // LOAD (R14 + n)
                let base = if self.kind == RiscKind::Dsp {
                    self.get_reg(14) & !3
                } else {
                    self.get_reg(14)
                };
                let addr = base.wrapping_add(CONVERT_ZERO[imm1] << 2);
                let off = addr.wrapping_sub(self.ram_base);
                let val = if off < self.ram_size {
                    self.local_read_u32(bus, (off & !3) as usize)
                } else {
                    self.mmio_read_u32(addr, bus, who)
                };
                self.set_reg(imm2, val);
            }
            44 => {
                // LOAD (R15 + n)
                let base = if self.kind == RiscKind::Dsp {
                    self.get_reg(15) & !3
                } else {
                    self.get_reg(15)
                };
                let addr = base.wrapping_add(CONVERT_ZERO[imm1] << 2);
                let off = addr.wrapping_sub(self.ram_base);
                let val = if off < self.ram_size {
                    self.local_read_u32(bus, (off & !3) as usize)
                } else {
                    self.mmio_read_u32(addr, bus, who)
                };
                self.set_reg(imm2, val);
            }
            45 => {
                // STOREB
                let rm = self.get_reg(imm1);
                let rn = self.get_reg(imm2);
                if rm >= self.ram_base && rm < self.ram_base + self.ram_size {
                    self.mmio_write_u32(rm & !3, rn & 0xFF, bus, who);
                } else {
                    bus.write_u8(rm, rn as u8, who);
                }
            }
            46 => {
                // STOREW
                let rm = self.get_reg(imm1);
                let rn = self.get_reg(imm2);
                if rm >= self.ram_base && rm < self.ram_base + self.ram_size {
                    self.mmio_write_u32(rm & !3, rn & 0xFFFF, bus, who);
                } else if self.kind == RiscKind::Dsp {
                    bus.write_u16(rm & !1, rn as u16, who);
                } else {
                    bus.write_u16(rm, rn as u16, who);
                }
            }
            47 => {
                // STORE
                let rm = self.get_reg(imm1);
                let rn = self.get_reg(imm2);
                let off = rm.wrapping_sub(self.ram_base);
                if off < self.ram_size {
                    self.local_write_u32(bus, (off & !3) as usize, rn);
                } else {
                    let a = if self.kind == RiscKind::Dsp { rm & !3 } else { rm };
                    self.mmio_write_u32(a, rn, bus, who);
                }
            }
            48 => match self.kind {
                RiscKind::Gpu => {
                    // STOREP
                    let rm = self.get_reg(imm1) & !7;
                    let rn = self.get_reg(imm2);
                    let hi = self.hidata_or_modulo;
                    self.mmio_write_u32(rm, hi, bus, who);
                    self.mmio_write_u32(rm + 4, rn, bus, who);
                }
                RiscKind::Dsp => {
                    // MIRROR
                    let res = self.get_reg(imm2).reverse_bits();
                    self.set_zn(res);
                    self.set_reg(imm2, res);
                }
            },
            49 => {
                // STORE (R14 + n)
                let base = if self.kind == RiscKind::Dsp {
                    self.get_reg(14) & !3
                } else {
                    self.get_reg(14)
                };
                let addr = base.wrapping_add(CONVERT_ZERO[imm1] << 2);
                let rn = self.get_reg(imm2);
                let off = addr.wrapping_sub(self.ram_base);
                if off < self.ram_size {
                    self.local_write_u32(bus, (off & !3) as usize, rn);
                } else {
                    self.mmio_write_u32(addr, rn, bus, who);
                }
            }
            50 => {
                // STORE (R15 + n)
                let base = if self.kind == RiscKind::Dsp {
                    self.get_reg(15) & !3
                } else {
                    self.get_reg(15)
                };
                let addr = base.wrapping_add(CONVERT_ZERO[imm1] << 2);
                let rn = self.get_reg(imm2);
                let off = addr.wrapping_sub(self.ram_base);
                if off < self.ram_size {
                    self.local_write_u32(bus, (off & !3) as usize, rn);
                } else {
                    self.mmio_write_u32(addr, rn, bus, who);
                }
            }
            51 => {
                // MOVE PC, Rn
                self.set_reg(imm2, self.pc.wrapping_sub(2));
            }
            54 => {
                // MMULT (systolic matrix multiply — vector always in secondary bank 1!)
                let count = (self.matrix_control & 0x0F) as usize;
                let col_step = (self.matrix_control & 0x10) != 0;
                let mut m_off = (self.matrix_ptr & 0x0FFC) as usize;
                let step = if col_step { 4 * count } else { 4 };
                let mut accum: i64 = 0;
                let ram = bus.local_ram(self.kind);
                for i in 0..count {
                    let vreg = (imm1 + (i >> 1)) & 31;
                    let packed = self.regs[1][vreg];
                    let a = if (i & 1) != 0 {
                        ((packed >> 16) as i16) as i64
                    } else {
                        (packed as i16) as i64
                    };
                    let b = (u16::from_be_bytes([ram[m_off + 2], ram[m_off + 3]]) as i16) as i64;
                    accum += a * b;
                    m_off = (m_off + step) & 0x0FFC;
                }
                self.matrix_ptr = self.ram_base | (m_off as u32);
                let res = accum as i32 as u32;
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            55 => {
                // MTOI
                let rm = self.get_reg(imm1);
                let res = ((((rm as i32) >> 8) as u32) & 0xFF80_0000) | (rm & 0x007F_FFFF);
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            56 => {
                // NORMI
                let mut rm = self.get_reg(imm1);
                let res = if rm == 0 {
                    (-32i32) as u32
                } else {
                    let mut r: i32 = -23;
                    while {
                        rm >>= 1;
                        rm != 0
                    } {
                        r += 1;
                    }
                    r as u32
                };
                self.set_zn(res);
                self.set_reg(imm2, res);
            }
            57 => {
                // NOP
            }
            58 => {
                // LOAD (R14 + Rm)
                let addr = self.get_reg(14).wrapping_add(self.get_reg(imm1));
                let off = addr.wrapping_sub(self.ram_base);
                let val = if off < self.ram_size {
                    self.local_read_u32(bus, (off & !3) as usize)
                } else {
                    let a = if self.kind == RiscKind::Dsp { addr & !3 } else { addr };
                    self.mmio_read_u32(a, bus, who)
                };
                self.set_reg(imm2, val);
            }
            59 => {
                // LOAD (R15 + Rm)
                let addr = self.get_reg(15).wrapping_add(self.get_reg(imm1));
                let off = addr.wrapping_sub(self.ram_base);
                let val = if off < self.ram_size {
                    self.local_read_u32(bus, (off & !3) as usize)
                } else {
                    let a = if self.kind == RiscKind::Dsp { addr & !3 } else { addr };
                    self.mmio_read_u32(a, bus, who)
                };
                self.set_reg(imm2, val);
            }
            60 => {
                // STORE (R14 + Rm)
                let addr = self.get_reg(14).wrapping_add(self.get_reg(imm1));
                let rn = self.get_reg(imm2);
                let off = addr.wrapping_sub(self.ram_base);
                if off < self.ram_size {
                    self.local_write_u32(bus, (off & !3) as usize, rn);
                } else {
                    let a = if self.kind == RiscKind::Dsp { addr & !3 } else { addr };
                    self.mmio_write_u32(a, rn, bus, who);
                }
            }
            61 => {
                // STORE (R15 + Rm)
                let addr = self.get_reg(15).wrapping_add(self.get_reg(imm1));
                let rn = self.get_reg(imm2);
                let off = addr.wrapping_sub(self.ram_base);
                if off < self.ram_size {
                    self.local_write_u32(bus, (off & !3) as usize, rn);
                } else {
                    let a = if self.kind == RiscKind::Dsp { addr & !3 } else { addr };
                    self.mmio_write_u32(a, rn, bus, who);
                }
            }
            62 => {
                if self.kind == RiscKind::Gpu {
                    // SAT24
                    let rn = self.get_reg(imm2) as i32;
                    let res = rn.clamp(0, 0x00FF_FFFF) as u32;
                    self.set_zn(res);
                    self.set_reg(imm2, res);
                }
            }
            63 => match self.kind {
                RiscKind::Gpu => {
                    // PACK / UNPACK
                    let val = self.get_reg(imm2);
                    let res = if imm1 == 0 {
                        ((val >> 10) & 0x0000_F000)
                            | ((val >> 5) & 0x0000_0F00)
                            | (val & 0x0000_00FF)
                    } else {
                        ((val & 0x0000_F000) << 10)
                            | ((val & 0x0000_0F00) << 5)
                            | (val & 0x0000_00FF)
                    };
                    self.set_reg(imm2, res);
                }
                RiscKind::Dsp => {
                    // ADDQMOD
                    let r1 = CONVERT_ZERO[imm1];
                    let r2 = self.get_reg(imm2);
                    let mut res = r2.wrapping_add(r1);
                    res = (res & !self.hidata_or_modulo) | (r2 & self.hidata_or_modulo);
                    self.set_znc_add(r2, r1, res);
                    self.set_reg(imm2, res);
                }
            },
            _ => {}
        }
    }
}
