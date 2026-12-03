// The ARM7's SPI bus: power management, the firmware flash and the
// touchscreen controller. The firmware image is synthesized (no Nintendo
// firmware is needed or used): a header, unconfigured Wi-Fi slots, and user
// settings with an English language and a simple touchscreen calibration.

use crate::sys::{Sys, ARM7, IRQ_SPI};

pub const FW_SIZE: usize = 0x4_0000;
const USER: usize = 0x3_FE00;

// Touchscreen calibration in the synthesized user settings: two reference
// points, in ADC units and pixels.
const CAL_ADC: [(u16, u16); 2] = [(0x0200, 0x0200), (0x0E00, 0x0800)];
const CAL_PX: [(u8, u8); 2] = [(0x20, 0x20), (0xE0, 0xA0)];

pub struct Spi {
    pub cnt: u16,
    pub data: u8,
    pub fw: [u8; FW_SIZE],
    fw_cmd: u8,
    fw_pos: u32,
    fw_addr: u32,
    /// Flash status: bit 1 write enable latch.
    fw_status: u8,
    pm_index: u8,
    pm_pos: u32,
    pub pm_regs: [u8; 8],
    tsc_out: u16,
    pub pen_down: bool,
    pub touch_x: u16,
    pub touch_y: u16,
}

pub fn crc16(init: u16, data: &[u8]) -> u16 {
    let mut crc = init;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xA001 } else { crc >> 1 };
        }
    }
    crc
}

impl Spi {
    /// Build the firmware image.
    pub fn init(&mut self) {
        let fw = &mut self.fw;
        fw.fill(0);
        fw[0x08..0x0C].copy_from_slice(b"MACP");
        fw[0x1D] = 0xFF; // Nintendo DS
        let user_off = (USER / 8) as u16;
        fw[0x20..0x22].copy_from_slice(&user_off.to_le_bytes());
        // Wi-Fi config: length, a made-up locally administered MAC, CRC.
        fw[0x2C..0x2E].copy_from_slice(&0x138u16.to_le_bytes());
        fw[0x36..0x3C].copy_from_slice(&[0x02, 0x4C, 0x53, 0x54, 0x45, 0x50]);
        fw[0x3C..0x3E].copy_from_slice(&0x3FFEu16.to_le_bytes()); // enabled channels
        let crc = crc16(0, &fw[0x2C..0x2C + 0x138]);
        fw[0x2A..0x2C].copy_from_slice(&crc.to_le_bytes());
        // Wi-Fi access points: unconfigured.
        for ap in 0..3 {
            let base = 0x3_FA00 + ap * 0x100;
            fw[base + 0xE7] = 0xFF;
            let crc = crc16(0, &fw[base..base + 0xFE]);
            fw[base + 0xFE..base + 0x100].copy_from_slice(&crc.to_le_bytes());
        }
        // User settings, twice.
        let mut u = [0u8; 0x100];
        u[0x00] = 5;
        u[0x02] = 0x0B; // favorite color
        u[0x03] = 1; // birthday: January 1
        u[0x04] = 1;
        let name: Vec<u16> = "Player".encode_utf16().collect();
        for (i, c) in name.iter().enumerate() {
            u[0x06 + i * 2..0x08 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        u[0x1A] = name.len() as u8;
        let mut p = 0x58;
        for k in 0..2 {
            u[p..p + 2].copy_from_slice(&CAL_ADC[k].0.to_le_bytes());
            u[p + 2..p + 4].copy_from_slice(&CAL_ADC[k].1.to_le_bytes());
            u[p + 4] = CAL_PX[k].0;
            u[p + 5] = CAL_PX[k].1;
            p += 6;
        }
        // English, backlight max, all settings entered.
        let flags: u16 = 1 | (3 << 4) | 0xFC00;
        u[0x64..0x66].copy_from_slice(&flags.to_le_bytes());
        u[0x66] = 0; // year (2000 + this) last set
        for copy in 0..2 {
            let mut b = u;
            b[0x70..0x72].copy_from_slice(&(copy as u16).to_le_bytes());
            let crc = crc16(0xFFFF, &b[..0x70]);
            b[0x72..0x74].copy_from_slice(&crc.to_le_bytes());
            fw[USER + copy * 0x100..USER + copy * 0x100 + 0x100].copy_from_slice(&b);
        }
        self.pm_regs = [0; 8];
        self.pen_down = false;
    }

    /// The user settings as the BIOS copies them to 0x027FFC80.
    pub fn user_settings(&self) -> &[u8] {
        &self.fw[USER + 0x100..USER + 0x100 + 0x70]
    }

    fn fw_byte(&mut self, v: u8) -> u8 {
        if self.fw_pos == 0 {
            self.fw_cmd = v;
            self.fw_pos = 1;
            self.fw_addr = 0;
            match v {
                0x06 => self.fw_status |= 2,
                0x04 => self.fw_status &= !2,
                _ => {}
            }
            return 0;
        }
        let pos = self.fw_pos;
        self.fw_pos += 1;
        match self.fw_cmd {
            0x03 | 0x0B => {
                if pos <= 3 {
                    self.fw_addr = (self.fw_addr << 8) | v as u32;
                    return 0;
                }
                if self.fw_cmd == 0x0B && pos == 4 {
                    return 0;
                }
                let r = self.fw[self.fw_addr as usize & (FW_SIZE - 1)];
                self.fw_addr += 1;
                r
            }
            0x05 => self.fw_status,
            0x9F => [0x20, 0x40, 0x12][((pos - 1) % 3) as usize],
            // Page write / page program / page erase / sector erase (with the write latch).
            0x0A | 0x02 | 0xDB | 0xD8 => {
                if pos <= 3 {
                    self.fw_addr = (self.fw_addr << 8) | v as u32;
                    if pos == 3 && self.fw_status & 2 != 0 {
                        let a = self.fw_addr as usize & (FW_SIZE - 1);
                        match self.fw_cmd {
                            0xDB => self.fw[a & !0xFF..(a & !0xFF) + 0x100].fill(0xFF),
                            0xD8 => self.fw[a & !0xFFFF..(a & !0xFFFF) + 0x10000].fill(0xFF),
                            _ => {}
                        }
                    }
                    return 0;
                }
                if self.fw_status & 2 != 0 {
                    let a = self.fw_addr as usize & (FW_SIZE - 1);
                    match self.fw_cmd {
                        0x0A => self.fw[a] = v,
                        0x02 => self.fw[a] &= v,
                        _ => {}
                    }
                    // Wraps within the 256-byte page.
                    self.fw_addr = (self.fw_addr & !0xFF) | ((self.fw_addr + 1) & 0xFF);
                }
                0
            }
            _ => 0,
        }
    }

    fn pm_byte(&mut self, v: u8) -> u8 {
        if self.pm_pos == 0 {
            self.pm_index = v;
            self.pm_pos = 1;
            return 0;
        }
        self.pm_pos += 1;
        let reg = (self.pm_index & 7) as usize;
        if self.pm_index & 0x80 != 0 {
            self.pm_regs[reg]
        } else {
            self.pm_regs[reg] = v;
            0
        }
    }

    fn tsc_byte(&mut self, v: u8) -> u8 {
        let out = (self.tsc_out >> 8) as u8;
        self.tsc_out <<= 8;
        if v & 0x80 != 0 {
            let value: u16 = match (v >> 4) & 7 {
                1 => {
                    if self.pen_down {
                        self.adc(self.touch_y, 1)
                    } else {
                        0xFFF
                    }
                }
                5 => {
                    if self.pen_down {
                        self.adc(self.touch_x, 0)
                    } else {
                        0
                    }
                }
                3 => {
                    if self.pen_down {
                        0x100
                    } else {
                        0
                    }
                }
                4 => {
                    if self.pen_down {
                        0xE00
                    } else {
                        0xFFF
                    }
                }
                _ => 0x800,
            };
            self.tsc_out = value << 3;
        }
        out
    }

    /// Pixel -> ADC value through the calibration points.
    fn adc(&self, px: u16, axis: usize) -> u16 {
        let (a1, a2, p1, p2) = if axis == 0 {
            (CAL_ADC[0].0 as i32, CAL_ADC[1].0 as i32, CAL_PX[0].0 as i32, CAL_PX[1].0 as i32)
        } else {
            (CAL_ADC[0].1 as i32, CAL_ADC[1].1 as i32, CAL_PX[0].1 as i32, CAL_PX[1].1 as i32)
        };
        let v = a1 + (px as i32 - p1) * (a2 - a1) / (p2 - p1);
        v.clamp(0, 0xFFF) as u16
    }

    fn release(&mut self, device: u16) {
        match device {
            0 => self.pm_pos = 0,
            1 => {
                // A write or erase ends when the chip is deselected.
                if matches!(self.fw_cmd, 0x0A | 0x02 | 0xDB | 0xD8) && self.fw_pos > 3 {
                    self.fw_status &= !2;
                }
                self.fw_pos = 0
            }
            _ => {}
        }
    }
}

impl Sys {
    pub fn spi_write(&mut self, v: u8) {
        let s = &mut self.spi;
        if s.cnt & 0x8000 == 0 {
            return;
        }
        let device = (s.cnt >> 8) & 3;
        s.data = match device {
            0 => s.pm_byte(v),
            1 => s.fw_byte(v),
            2 => s.tsc_byte(v),
            _ => 0,
        };
        if s.cnt & 0x800 == 0 {
            s.release(device);
        }
        if s.cnt & 0x4000 != 0 {
            self.request_irq(ARM7, IRQ_SPI);
        }
    }

    pub fn spi_event(&mut self) {}
}
