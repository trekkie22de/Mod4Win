//! Atari Jaguar `Jerry` Peripheral Controller (`$F10000..$F1FFFF`).
//!
//! Implements:
//! - `JPIT1` & `JPIT2` system-clock programmable interval timers (`26,590,906 Hz` NTSC)
//! - `JINTCTRL` (`$F10020`) 68000 interrupt mask & pending latches
//! - `JOYSTICK` / `JOYBUTS` (`$F14000` / `$F14002`) 21-button Jaguar controller matrix
//! - `I2S` Synchronous Serial Interface (`$F1A148..$F1A157`):
//!   - Master mode (`SMODE & 1 != 0`): `SCLK`-derived DAC capture + linear resampler for BIOS startup audio
//!   - Slave mode (`SMODE & 1 == 0`): exact `44.1 kHz` word clock feeding live stereo PCM into `LRXD`/`RRXD`
//! - Internal 4 KB `WAVETABLE_ROM` (`$F1D000..$F1DFFF`), UART (`ASISTAT` `TBE`), and GPIO5 Paddle stub.

use std::collections::VecDeque;

use super::wavetable::wavetable_rom;

pub const NTSC_SYS_CLOCK: u64 = 26_590_906;

pub const IRQ2_EXTERNAL: u16 = 0x01;
pub const IRQ2_TIMER1: u16 = 0x02;
pub const IRQ2_TIMER2: u16 = 0x04;
pub const IRQ2_ASI: u16 = 0x08;
pub const IRQ2_SSI: u16 = 0x10;

const SMODE_INTERNAL: u16 = 0x0001;

const LTXD_ADDR: u32 = 0xF1A148;
const RTXD_ADDR: u32 = 0xF1A14C;
const SCLK_ADDR: u32 = 0xF1A150;
const SMODE_ADDR: u32 = 0xF1A154;

const I2S_RING_SIZE: usize = 16384;
const I2S_RING_MASK: usize = I2S_RING_SIZE - 1;
const RX_QUEUE_MAX: usize = 16384;

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JagButton {
    Up = 0,
    Down = 1,
    Left = 2,
    Right = 3,
    Star = 4,
    Num7 = 5,
    Num4 = 6,
    Num1 = 7,
    Num0 = 8,
    Num8 = 9,
    Num5 = 10,
    Num2 = 11,
    Hash = 12,
    Num9 = 13,
    Num6 = 14,
    Num3 = 15,
    A = 16,
    B = 17,
    C = 18,
    Option = 19,
    Pause = 20,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct JerryTickEvents {
    pub dsp_ssi_irq: bool,
    pub dsp_timer0_irq: bool,
    pub dsp_timer1_irq: bool,
    pub cpu_irq_edge: bool,
}

pub struct JerryIo {
    ram: Box<[u8; 0x10000]>,

    // Programmable Interval Timers (tick at full NTSC_SYS_CLOCK)
    pit1_prescaler: u16,
    pit1_divider: u16,
    pit1_counter: i64,

    pit2_prescaler: u16,
    pit2_divider: u16,
    pit2_counter: i64,

    // JERRY -> TOM (INT1 bit 4) -> 68000 interrupt controller ($F10020)
    int_mask: u16,
    int_pending: u16,

    // UART registers ($F10030..$F10035)
    asidata: u16,
    asictrl: u16,
    asiclk: u16,

    // Controller matrix ($F14000..$F14003)
    joy_ram: [u8; 4],
    joysticks_enabled: bool,
    pub audio_enabled: bool,
    pub pad0_buttons: [bool; 21],

    // I2S / DAC registers ($F1A148..$F1A157)
    pub ltxd: i16,
    pub rtxd: i16,
    pub lrxd: u16,
    pub rrxd: u16,
    pub sclk: u8,
    pub smode: u16,
    pub sstat: u16,

    // Master/Slave I2S timing
    master_counter: i64,
    slave_phase: u64,

    // Captured I2S TX ring for resampling Jaguar Startup Intro audio to host rate
    tx_ring_l: Box<[i16; I2S_RING_SIZE]>,
    tx_ring_r: Box<[i16; I2S_RING_SIZE]>,
    tx_write_pos: u64,
    tx_read_phase: f64,
    pub tx_nonzero_samples: u64,

    // Live post-mixer stereo PCM stream (44.1 kHz equivalent) fed into LRXD/RRXD
    rx_pcm: VecDeque<(i16, i16)>,
}

impl JerryIo {
    pub fn new() -> Self {
        let mut s = Self {
            ram: Box::new([0; 0x10000]),
            pit1_prescaler: 0xFFFF,
            pit1_divider: 0xFFFF,
            pit1_counter: 0,
            pit2_prescaler: 0xFFFF,
            pit2_divider: 0xFFFF,
            pit2_counter: 0,
            int_mask: 0,
            int_pending: 0,
            asidata: 0,
            asictrl: 0,
            asiclk: 0,
            joy_ram: [0; 4],
            joysticks_enabled: false,
            audio_enabled: false,
            pad0_buttons: [false; 21],
            ltxd: 0,
            rtxd: 0,
            lrxd: 0,
            rrxd: 0,
            sclk: 19,
            smode: 0,
            sstat: 1,
            master_counter: 64 * 20,
            slave_phase: 0,
            tx_ring_l: Box::new([0; I2S_RING_SIZE]),
            tx_ring_r: Box::new([0; I2S_RING_SIZE]),
            tx_write_pos: 0,
            tx_read_phase: 0.0,
            tx_nonzero_samples: 0,
            rx_pcm: VecDeque::with_capacity(4096),
        };
        s.reset();
        s
    }

    pub fn reset(&mut self) {
        self.ram[..0xD000].fill(0);
        self.ram[0xD000..0xE000].copy_from_slice(wavetable_rom());
        self.ram[0xE000..].fill(0);

        self.pit1_prescaler = 0xFFFF;
        self.pit1_divider = 0xFFFF;
        self.pit1_counter = 0;

        self.pit2_prescaler = 0xFFFF;
        self.pit2_divider = 0xFFFF;
        self.pit2_counter = 0;

        self.int_mask = 0;
        self.int_pending = 0;

        self.asidata = 0;
        self.asictrl = 0;
        self.asiclk = 0;

        self.joy_ram = [0; 4];
        self.joysticks_enabled = false;
        self.audio_enabled = false;
        self.pad0_buttons = [false; 21];

        self.ltxd = 0;
        self.rtxd = 0;
        self.lrxd = 0;
        self.rrxd = 0;
        self.sclk = 19;
        self.smode = 0;
        self.sstat = 1;

        self.master_counter = self.master_period_clks();
        self.slave_phase = 0;

        self.tx_ring_l.fill(0);
        self.tx_ring_r.fill(0);
        self.tx_write_pos = 0;
        self.tx_read_phase = 0.0;
        self.tx_nonzero_samples = 0;
        self.rx_pcm.clear();
    }

    /// Post-BIOS HLE register defaults (when booting `vlm.abs` directly without BIOS).
    pub fn init_post_bios(&mut self) {
        self.reset();
        self.ram[0x0010..0x0016].copy_from_slice(&[0x00, 0x01, 0x00, 0x03, 0x00, 0x01]);
    }

    #[inline]
    pub fn irq_request_active(&self) -> bool {
        (self.int_pending & self.int_mask) != 0
    }

    #[inline]
    pub fn set_button(&mut self, btn: JagButton, pressed: bool) {
        self.pad0_buttons[btn as usize] = pressed;
    }

    pub fn clear_buttons(&mut self) {
        self.pad0_buttons = [false; 21];
    }

    pub fn push_live_pcm(&mut self, samples: &[(i16, i16)]) {
        for &pair in samples {
            if self.rx_pcm.len() >= RX_QUEUE_MAX {
                self.rx_pcm.pop_front();
            }
            self.rx_pcm.push_back(pair);
        }
    }

    pub fn clear_live_pcm(&mut self) {
        self.rx_pcm.clear();
        self.lrxd = 0;
        self.rrxd = 0;
    }

    #[inline]
    fn master_period_clks(&self) -> i64 {
        64 * ((self.sclk as i64) + 1)
    }

    #[inline]
    pub fn current_i2s_rate_hz(&self) -> f64 {
        if (self.smode & SMODE_INTERNAL) != 0 {
            (NTSC_SYS_CLOCK as f64) / (64.0 * ((self.sclk as f64) + 1.0))
        } else {
            44_100.0
        }
    }

    #[inline]
    fn capture_tx_sample(&mut self, left: i16, right: i16) {
        let idx = (self.tx_write_pos as usize) & I2S_RING_MASK;
        self.tx_ring_l[idx] = left;
        self.tx_ring_r[idx] = right;
        self.tx_write_pos += 1;
        if left != 0 || right != 0 {
            self.tx_nonzero_samples += 1;
        }
        if self.tx_write_pos >= (2 * I2S_RING_SIZE) as u64
            && self.tx_read_phase >= I2S_RING_SIZE as f64
        {
            self.tx_write_pos -= I2S_RING_SIZE as u64;
            self.tx_read_phase -= I2S_RING_SIZE as f64;
        }
    }

    /// Resample all newly captured `LTXD`/`RTXD` samples into `out` at `dst_rate_hz`.
    pub fn drain_tx_resampled(&mut self, dst_rate_hz: u32, out: &mut Vec<(i16, i16)>) {
        if dst_rate_hz == 0 || self.tx_write_pos < 2 {
            return;
        }
        let ratio = (self.current_i2s_rate_hz() / (dst_rate_hz as f64)).clamp(0.01, 16.0);
        let write_f = self.tx_write_pos as f64;

        // Resync if read cursor drifted excessively behind or ahead
        let lag = write_f - self.tx_read_phase;
        if lag < 0.0 || lag > 4096.0 {
            self.tx_read_phase = (write_f - 2.0).max(0.0);
        }

        while (write_f - self.tx_read_phase) > 1.0 {
            let idx0 = self.tx_read_phase as u64;
            let frac = self.tx_read_phase - (idx0 as f64);
            let idx1 = (idx0 + 1).min(self.tx_write_pos - 1);

            let s0_l = self.tx_ring_l[(idx0 as usize) & I2S_RING_MASK] as f64;
            let s1_l = self.tx_ring_l[(idx1 as usize) & I2S_RING_MASK] as f64;
            let s0_r = self.tx_ring_r[(idx0 as usize) & I2S_RING_MASK] as f64;
            let s1_r = self.tx_ring_r[(idx1 as usize) & I2S_RING_MASK] as f64;

            let l = (s0_l + (s1_l - s0_l) * frac).round().clamp(-32768.0, 32767.0) as i16;
            let r = (s0_r + (s1_r - s0_r) * frac).round().clamp(-32768.0, 32767.0) as i16;
            out.push((l, r));

            self.tx_read_phase += ratio;
        }
    }

    pub fn discard_tx_audio(&mut self) {
        self.tx_read_phase = (self.tx_write_pos as f64 - 1.0).max(0.0);
    }

    #[inline]
    fn reset_pit1(&mut self) {
        if (self.pit1_prescaler | self.pit1_divider) != 0 {
            self.pit1_counter =
                ((self.pit1_prescaler as i64) + 1) * ((self.pit1_divider as i64) + 1);
        } else {
            self.pit1_counter = 0;
        }
    }

    #[inline]
    fn reset_pit2(&mut self) {
        if (self.pit2_prescaler | self.pit2_divider) != 0 {
            self.pit2_counter =
                ((self.pit2_prescaler as i64) + 1) * ((self.pit2_divider as i64) + 1);
        } else {
            self.pit2_counter = 0;
        }
    }

    /// Advance `JPIT1`, `JPIT2`, and `I2S` word clock by `sysclks` (`26.59 MHz` cycles).
    pub fn tick(&mut self, sysclks: u32) -> JerryTickEvents {
        let mut ev = JerryTickEvents::default();
        let clks = sysclks as i64;

        // 1. JPIT1 -> DSPIRQ_TIMER0 & JINTCTRL IRQ2_TIMER1
        if (self.pit1_prescaler | self.pit1_divider) != 0 && self.pit1_counter > 0 {
            self.pit1_counter -= clks;
            if self.pit1_counter <= 0 {
                let period =
                    ((self.pit1_prescaler as i64) + 1) * ((self.pit1_divider as i64) + 1);
                while self.pit1_counter <= 0 {
                    self.pit1_counter += period.max(1);
                }
                ev.dsp_timer0_irq = true;
                if (self.int_mask & IRQ2_TIMER1) != 0 {
                    self.int_pending |= IRQ2_TIMER1;
                    ev.cpu_irq_edge = true;
                }
            }
        }

        // 2. JPIT2 -> DSPIRQ_TIMER1 & JINTCTRL IRQ2_TIMER2
        if (self.pit2_prescaler | self.pit2_divider) != 0 && self.pit2_counter > 0 {
            self.pit2_counter -= clks;
            if self.pit2_counter <= 0 {
                let period =
                    ((self.pit2_prescaler as i64) + 1) * ((self.pit2_divider as i64) + 1);
                while self.pit2_counter <= 0 {
                    self.pit2_counter += period.max(1);
                }
                ev.dsp_timer1_irq = true;
                if (self.int_mask & IRQ2_TIMER2) != 0 {
                    self.int_pending |= IRQ2_TIMER2;
                    ev.cpu_irq_edge = true;
                }
            }
        }

        // 3. I2S Word Clock (Master vs External 44.1 kHz Slave)
        if (self.smode & SMODE_INTERNAL) != 0 {
            let period = self.master_period_clks().max(64);
            self.master_counter -= clks;
            while self.master_counter <= 0 {
                self.master_counter += period;
                self.capture_tx_sample(self.ltxd, self.rtxd);
                self.sstat = 1;
                ev.dsp_ssi_irq = true;
                if (self.int_mask & IRQ2_SSI) != 0 {
                    self.int_pending |= IRQ2_SSI;
                    ev.cpu_irq_edge = true;
                }
            }
        } else {
            self.slave_phase += (sysclks as u64) * 44_100;
            while self.slave_phase >= NTSC_SYS_CLOCK {
                self.slave_phase -= NTSC_SYS_CLOCK;
                if let Some((l, r)) = self.rx_pcm.pop_front() {
                    self.lrxd = l as u16;
                    self.rrxd = r as u16;
                } else {
                    self.lrxd = 0;
                    self.rrxd = 0;
                }
                self.capture_tx_sample(self.ltxd, self.rtxd);
                self.sstat = 1;
                ev.dsp_ssi_irq = true;
                if (self.int_mask & IRQ2_SSI) != 0 {
                    self.int_pending |= IRQ2_SSI;
                    ev.cpu_irq_edge = true;
                }
            }
        }

        ev
    }

    #[inline]
    fn decode_port0_row(nibble: u8) -> Option<usize> {
        match nibble & 0x0F {
            0x0E => Some(0),
            0x0D => Some(1),
            0x0B => Some(2),
            0x07 => Some(3),
            _ => None,
        }
    }

    fn joystick_read_u16(&self, offset: u32) -> u16 {
        let off = offset & 0x03;
        if off == 0 {
            if !self.joysticks_enabled {
                return 0xFFFF;
            }
            let mut data: u16 = 0xFFFF;
            if let Some(row) = Self::decode_port0_row(self.joy_ram[1]) {
                const MASK: [u16; 4] = [0xFEFF, 0xFDFF, 0xFBFF, 0xF7FF];
                const MSK2: [u16; 4] = [0xFFFF, 0xFFFD, 0xFFFB, 0xFFF7];
                let base = row * 4;
                for i in 0..4 {
                    if self.pad0_buttons[base + i] {
                        data &= MASK[i];
                    }
                }
                data &= MSK2[row];
            }
            data
        } else if off == 2 {
            // NTSC ID bit 4 = 1, bit 7 = 0 -> 0xFF7F idle
            let mut data: u16 = 0xFF7F;
            if !self.joysticks_enabled {
                return data;
            }
            if let Some(row) = Self::decode_port0_row(self.joy_ram[1]) {
                match row {
                    0 => {
                        if self.pad0_buttons[JagButton::A as usize] {
                            data &= 0xFFFD;
                        }
                        if self.pad0_buttons[JagButton::Pause as usize] {
                            data &= 0xFFFE;
                        }
                    }
                    1 => {
                        if self.pad0_buttons[JagButton::B as usize] {
                            data &= 0xFFFD;
                        }
                    }
                    2 => {
                        if self.pad0_buttons[JagButton::C as usize] {
                            data &= 0xFFFD;
                        }
                    }
                    3 => {
                        if self.pad0_buttons[JagButton::Option as usize] {
                            data &= 0xFFFD;
                        }
                    }
                    _ => {}
                }
            }
            data
        } else {
            0xFFFF
        }
    }

    fn joystick_write_u16(&mut self, offset: u32, data: u16) {
        let off = (offset & 0x02) as usize;
        self.joy_ram[off] = (data >> 8) as u8;
        self.joy_ram[off + 1] = (data & 0xFF) as u8;
        if off == 0 {
            self.audio_enabled = (data & 0x0100) != 0;
            self.joysticks_enabled = (data & 0x8000) != 0;
        }
    }

    fn dac_read_u16(&self, addr: u32) -> u16 {
        match addr {
            a if a == LTXD_ADDR || a == RTXD_ADDR => 0x0000,
            a if a == LTXD_ADDR + 2 => self.lrxd,
            a if a == RTXD_ADDR + 2 => self.rrxd,
            a if a == SCLK_ADDR => 0x0000,
            a if a == SCLK_ADDR + 2 => self.sstat & 0x03,
            _ => 0xFFFF,
        }
    }

    fn dac_write_u16(&mut self, addr: u32, data: u16) {
        if addr == LTXD_ADDR + 2 {
            self.ltxd = data as i16;
        } else if addr == RTXD_ADDR + 2 {
            self.rtxd = data as i16;
        } else if addr == SCLK_ADDR + 2 {
            self.sclk = (data & 0xFF) as u8;
            self.master_counter = self.master_period_clks();
        } else if addr == SMODE_ADDR + 2 {
            self.smode = data;
            if (self.smode & SMODE_INTERNAL) != 0 {
                self.master_counter = self.master_period_clks();
            }
        }
    }

    fn uart_read_u16(&self, addr: u32) -> u16 {
        match addr & !1 {
            0xF10030 => self.asidata & 0x00FF,
            0xF10032 => (self.asictrl & 0x001F) | 0x0100, // TBE (Transmit Buffer Empty) = 1
            0xF10034 => self.asiclk,
            _ => 0,
        }
    }

    fn uart_write_u16(&mut self, addr: u32, data: u16) {
        match addr & !1 {
            0xF10030 => self.asidata = data & 0x00FF,
            0xF10032 => self.asictrl = data,
            0xF10034 => self.asiclk = data,
            _ => {}
        }
    }

    pub fn read_u8(&self, addr: u32) -> u8 {
        if (0xF1A148..=0xF1A153).contains(&addr) {
            let w = self.dac_read_u16(addr & !1);
            return if (addr & 1) != 0 {
                (w & 0xFF) as u8
            } else {
                (w >> 8) as u8
            };
        }
        if (0xF10030..=0xF10035).contains(&addr) {
            let w = self.uart_read_u16(addr & !1);
            return if (addr & 1) != 0 {
                (w & 0xFF) as u8
            } else {
                (w >> 8) as u8
            };
        }
        if (0xF10036..=0xF1003D).contains(&addr) {
            let w = match addr & !1 {
                0xF10036 => self.pit1_prescaler,
                0xF10038 => self.pit1_divider,
                0xF1003A => self.pit2_prescaler,
                0xF1003C => self.pit2_divider,
                _ => 0,
            };
            return if (addr & 1) != 0 {
                (w & 0xFF) as u8
            } else {
                (w >> 8) as u8
            };
        }
        if addr == 0xF10020 {
            return (self.int_pending >> 8) as u8;
        }
        if addr == 0xF10021 {
            return (self.int_pending & 0xFF) as u8;
        }
        if (0xF14000..=0xF14003).contains(&addr) {
            let w = if (addr & !1) == 0xF14000 {
                self.joystick_read_u16(0) & 0xFFFE
            } else {
                self.joystick_read_u16(2)
            };
            return if (addr & 1) != 0 {
                (w & 0xFF) as u8
            } else {
                (w >> 8) as u8
            };
        }
        if (0xF17C00..=0xF17FFF).contains(&addr) {
            return if (addr & 1) != 0 { 0xFF } else { 0x00 };
        }
        if (0xF14000..=0xF1A0FF).contains(&addr) {
            return 0x00; // EEPROM idle
        }
        if (0xF1D000..=0xF1DFFF).contains(&addr) {
            return wavetable_rom()[(addr - 0xF1D000) as usize];
        }
        self.ram[(addr & 0xFFFF) as usize]
    }

    pub fn read_u16(&self, addr: u32) -> u16 {
        if (0xF1A148..=0xF1A153).contains(&addr) {
            return self.dac_read_u16(addr);
        }
        if (0xF10030..=0xF10035).contains(&addr) {
            return self.uart_read_u16(addr);
        }
        if (0xF10036..=0xF1003D).contains(&addr) {
            return match addr & !1 {
                0xF10036 => self.pit1_prescaler,
                0xF10038 => self.pit1_divider,
                0xF1003A => self.pit2_prescaler,
                0xF1003C => self.pit2_divider,
                _ => 0,
            };
        }
        if addr == 0xF10020 {
            return self.int_pending;
        }
        if addr == 0xF14000 {
            return self.joystick_read_u16(0) & 0xFFFE;
        }
        if addr == 0xF14002 {
            return self.joystick_read_u16(2);
        }
        if (0xF17C00..=0xF17FFF).contains(&addr) {
            return 0x00FF;
        }
        if (0xF14000..=0xF1A0FF).contains(&addr) {
            return 0x0000;
        }
        if (0xF1D000..=0xF1DFFE).contains(&addr) {
            let off = (addr - 0xF1D000) as usize;
            let rom = wavetable_rom();
            return u16::from_be_bytes([rom[off], rom[off + 1]]);
        }
        let off = (addr & 0xFFFF) as usize;
        let hi = self.ram[off];
        let lo = self.ram[(off + 1) & 0xFFFF];
        u16::from_be_bytes([hi, lo])
    }

    pub fn write_u8(&mut self, addr: u32, data: u8) {
        if (0xF1A148..=0xF1A157).contains(&addr) {
            if addr == SCLK_ADDR + 3 {
                self.dac_write_u16(SCLK_ADDR + 2, data as u16);
            } else if addr == SMODE_ADDR + 3 {
                self.dac_write_u16(SMODE_ADDR + 2, data as u16);
            }
            return;
        }
        if (0xF10000..=0xF10007).contains(&addr) {
            return;
        }
        if (0xF10030..=0xF10035).contains(&addr) {
            let base = addr & !1;
            if (base == 0xF10030 || base == 0xF10032) && (addr & 1) == 0 {
                return;
            }
            if base == 0xF10034 {
                let cur = self.uart_read_u16(base);
                let v = if (addr & 1) != 0 {
                    (cur & 0xFF00) | (data as u16)
                } else {
                    (cur & 0x00FF) | ((data as u16) << 8)
                };
                self.uart_write_u16(base, v);
            } else {
                self.uart_write_u16(base, data as u16);
            }
            return;
        }
        if addr == 0xF10020 {
            self.int_pending &= !(data as u16);
            return;
        }
        if addr == 0xF10021 {
            self.int_mask = data as u16;
            return;
        }
        if (0xF14000..=0xF14003).contains(&addr) {
            self.joystick_write_u16(addr & 0x02, data as u16);
            return;
        }
        if (0xF14000..=0xF1A0FF).contains(&addr) {
            return;
        }
        if (0xF1D000..=0xF1DFFF).contains(&addr) {
            return; // Protect Wavetable ROM
        }
        self.ram[(addr & 0xFFFF) as usize] = data;
    }

    pub fn write_u16(&mut self, addr: u32, data: u16) {
        if (0xF1A148..=0xF1A156).contains(&addr) {
            self.dac_write_u16(addr, data);
            return;
        }
        if (0xF10030..=0xF10035).contains(&addr) {
            self.uart_write_u16(addr & !1, data);
            return;
        }
        if (0xF10000..=0xF10007).contains(&addr) {
            match addr & 0x07 {
                0 => {
                    self.pit1_prescaler = data;
                    self.reset_pit1();
                }
                2 => {
                    self.pit1_divider = data;
                    self.reset_pit1();
                }
                4 => {
                    self.pit2_prescaler = data;
                    self.reset_pit2();
                }
                6 => {
                    self.pit2_divider = data;
                    self.reset_pit2();
                }
                _ => {}
            }
            return;
        }
        if addr == 0xF10020 {
            self.int_mask = data & 0x00FF;
            self.int_pending &= !(data >> 8);
            return;
        }
        if (0xF14000..0xF14004).contains(&addr) {
            self.joystick_write_u16(addr & 0x02, data);
            return;
        }
        if (0xF14000..=0xF1A0FF).contains(&addr) {
            return;
        }
        if (0xF1D000..=0xF1DFFF).contains(&addr) {
            return; // Protect Wavetable ROM
        }
        let off = (addr & 0xFFFF) as usize;
        self.ram[off] = (data >> 8) as u8;
        self.ram[(off + 1) & 0xFFFF] = (data & 0xFF) as u8;
    }
}
