// The game card: ROM transfers (ROMCTRL/command/data registers) and the save
// chip on the AUXSPI bus.
//
// After a direct boot the card is already in its "main data" mode, so the only
// commands that matter are 0xB7 (read) and 0xB8 (chip ID). Their KEY2
// encryption is transparent to software, so it isn't modelled.

use crate::sys::{Sys, ARM7, ARM9, DMA_CART, EV_CART, IRQ_CART};

pub const SAVE_SIZE: usize = 0x8_0000;

pub struct Cart {
    pub romctrl: u32,
    pub cmd: [u8; 8],
    pub auxspicnt: u16,
    pub auxspi_data: u8,
    pub chip_id: u32,
    // Current transfer.
    kind: u8,
    addr: u32,
    pos: u32,
    len: u32,
    // Save chip (512 KB SPI flash, as Pokémon Diamond through White 2 use).
    pub save: [u8; SAVE_SIZE],
    pub save_dirty: bool,
    save_cmd: u8,
    save_pos: u32,
    save_addr: u32,
    save_wren: bool,
}

const K_NONE: u8 = 0;
const K_READ: u8 = 1;
const K_CHIPID: u8 = 2;
const K_HEADER: u8 = 3;

impl Sys {
    pub fn cart_init(&mut self) {
        let mb = (self.rom_len >> 20).max(1);
        self.cart.chip_id = 0xC2 | ((mb - 1) << 8);
        self.cart.save.fill(0xFF);
    }

    pub fn romctrl_write(&mut self, v: u32) {
        let c = &mut self.cart;
        // Bit 23 (data ready) is read-only; bit 29 sticks once set.
        c.romctrl = (v & !0x0080_0000) | (c.romctrl & 0x2000_0000);
        if v & 0x8000_0000 == 0 {
            return;
        }
        let bs = (v >> 24) & 7;
        c.len = match bs {
            0 => 0,
            7 => 4,
            n => 0x100 << n,
        };
        c.pos = 0;
        let cmd = c.cmd;
        c.addr = u32::from_be_bytes([cmd[1], cmd[2], cmd[3], cmd[4]]);
        c.kind = match cmd[0] {
            0xB7 => K_READ,
            0xB8 | 0x90 => K_CHIPID,
            0x00 => K_HEADER,
            _ => K_NONE,
        };
        if c.len == 0 {
            self.cart_finish();
        } else {
            let owner = if self.exmemcnt & 0x800 != 0 { ARM7 } else { ARM9 };
            let at = self.t[owner] + 64;
            self.schedule_at(EV_CART, at);
        }
    }

    fn cart_word_delay(&self) -> u64 {
        // 4 bytes at 5 or 8 ARM7 cycles each.
        if self.cart.romctrl & (1 << 27) != 0 {
            40
        } else {
            64
        }
    }

    /// The next data word is ready.
    pub fn cart_event(&mut self) {
        if self.cart.romctrl & 0x8000_0000 == 0 {
            return;
        }
        self.cart.romctrl |= 0x0080_0000;
        let owner = if self.exmemcnt & 0x800 != 0 { ARM7 } else { ARM9 };
        self.dma_trigger(owner, DMA_CART);
    }

    pub fn cart_read_data(&mut self) -> u32 {
        let rom = self.rom();
        let c = &mut self.cart;
        if c.romctrl & 0x0080_0000 == 0 {
            return 0;
        }
        let v = match c.kind {
            K_READ => {
                let mut addr = c.addr;
                if addr < 0x8000 {
                    addr = 0x8000 + (addr & 0x1FF);
                }
                let a = (addr & !0xFFF) | (addr.wrapping_add(c.pos) & 0xFFF);
                let mask = (rom.len() as u32).next_power_of_two() - 1;
                let mut w = [0xFFu8; 4];
                for (k, b) in w.iter_mut().enumerate() {
                    let i = ((a + k as u32) & mask) as usize;
                    if i < rom.len() {
                        *b = rom[i];
                    }
                }
                u32::from_le_bytes(w)
            }
            K_HEADER => {
                let i = (c.pos & 0xFFF) as usize;
                if i + 4 <= rom.len() {
                    u32::from_le_bytes([rom[i], rom[i + 1], rom[i + 2], rom[i + 3]])
                } else {
                    0xFFFF_FFFF
                }
            }
            K_CHIPID => c.chip_id,
            _ => 0xFFFF_FFFF,
        };
        let c = &mut self.cart;
        c.romctrl &= !0x0080_0000;
        c.pos += 4;
        if c.pos >= c.len {
            self.cart_finish();
        } else {
            let owner = if self.exmemcnt & 0x800 != 0 { ARM7 } else { ARM9 };
            let at = self.t[owner].max(self.now) + self.cart_word_delay();
            self.schedule_at(EV_CART, at);
        }
        v
    }

    fn cart_finish(&mut self) {
        self.cart.romctrl &= !0x8080_0000;
        if self.cart.auxspicnt & 0x4000 != 0 {
            let owner = if self.exmemcnt & 0x800 != 0 { ARM7 } else { ARM9 };
            self.request_irq(owner, IRQ_CART);
        }
    }

    // ---- save chip ----

    pub fn auxspi_write(&mut self, v: u8) {
        let c = &mut self.cart;
        if c.auxspicnt & 0x2000 == 0 {
            return;
        }
        c.auxspi_data = c.flash_byte(v);
        if std::env::var_os("NDS_TRACE_SPI").is_some() {
            eprintln!("auxspi cnt={:04X} out={:02X} in={:02X} owner={}", c.auxspicnt, v, c.auxspi_data, self.exmemcnt >> 11 & 1);
        }
        if c.auxspicnt & 0x40 == 0 {
            c.flash_release();
        }
    }
}

impl Cart {
    fn flash_byte(&mut self, v: u8) -> u8 {
        if self.save_pos == 0 {
            self.save_cmd = v;
            self.save_pos = 1;
            self.save_addr = 0;
            match v {
                0x06 => self.save_wren = true,
                0x04 => self.save_wren = false,
                _ => {}
            }
            return 0xFF;
        }
        let pos = self.save_pos;
        self.save_pos += 1;
        match self.save_cmd {
            0x05 => {
                if self.save_wren {
                    2
                } else {
                    0
                }
            }
            0x9F => [0x20, 0x40, 0x13][((pos - 1) % 3) as usize],
            0x03 | 0x0B | 0x0A | 0x02 | 0xDB | 0xD8 => {
                if pos <= 3 {
                    self.save_addr = (self.save_addr << 8) | v as u32;
                    if pos == 3 {
                        match self.save_cmd {
                            0xDB if self.save_wren => {
                                let a = (self.save_addr as usize & (SAVE_SIZE - 1)) & !0xFF;
                                self.save[a..a + 0x100].fill(0xFF);
                                self.save_dirty = true;
                            }
                            0xD8 if self.save_wren => {
                                let a = (self.save_addr as usize & (SAVE_SIZE - 1)) & !0xFFFF;
                                self.save[a..a + 0x1_0000].fill(0xFF);
                                self.save_dirty = true;
                            }
                            _ => {}
                        }
                    }
                    return 0xFF;
                }
                if self.save_cmd == 0x0B && pos == 4 {
                    return 0xFF;
                }
                let a = self.save_addr as usize & (SAVE_SIZE - 1);
                match self.save_cmd {
                    0x03 | 0x0B => {
                        self.save_addr += 1;
                        self.save[a]
                    }
                    0x0A | 0x02 => {
                        if self.save_wren {
                            if self.save_cmd == 0x0A {
                                self.save[a] = v;
                            } else {
                                self.save[a] &= v;
                            }
                            self.save_dirty = true;
                        }
                        // Page writes wrap within the 256-byte page.
                        self.save_addr = (self.save_addr & !0xFF) | ((self.save_addr + 1) & 0xFF);
                        0xFF
                    }
                    _ => 0xFF,
                }
            }
            _ => 0xFF,
        }
    }

    fn flash_release(&mut self) {
        if matches!(self.save_cmd, 0x0A | 0x02 | 0xDB | 0xD8) && self.save_pos > 1 {
            self.save_wren = false;
        }
        self.save_pos = 0;
    }
}
