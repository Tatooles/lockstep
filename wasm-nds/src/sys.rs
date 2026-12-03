// The DS system: memory maps for both CPUs, IO registers, interrupts, timers,
// DMA, IPC, the divider and square-root units, and display timing.
//
// Time is counted in ARM9 cycles ("ticks", 67.03 MHz). The ARM7 and the timers
// run at half that. Each CPU keeps its own clock (`t[0]`, `t[1]`); `Nds` runs
// them in turn up to the next scheduled event.

use crate::arm::{Bus, Cpu, Swi};
use crate::cart::Cart;
use crate::gpu::Gpu;
use crate::gx::Gx;
use crate::r3d::R3d;
use crate::snd::Snd;
use crate::rtc::Rtc;
use crate::spi::Spi;
use crate::vram::{Vram, R_ARM7};

pub const ARM9: usize = 0;
pub const ARM7: usize = 1;

pub const IRQ_VBLANK: u32 = 1 << 0;
pub const IRQ_HBLANK: u32 = 1 << 1;
pub const IRQ_VCOUNT: u32 = 1 << 2;
pub const IRQ_TIMER0: u32 = 1 << 3;
pub const IRQ_RTC: u32 = 1 << 7;
pub const IRQ_DMA0: u32 = 1 << 8;
pub const IRQ_KEYPAD: u32 = 1 << 12;
pub const IRQ_IPCSYNC: u32 = 1 << 16;
pub const IRQ_IPCSEND: u32 = 1 << 17;
pub const IRQ_IPCRECV: u32 = 1 << 18;
pub const IRQ_CART: u32 = 1 << 19;
pub const IRQ_GXFIFO: u32 = 1 << 21;
pub const IRQ_SPI: u32 = 1 << 23;

pub const LINE_TICKS: u64 = 4260; // 355 dots x 6 ARM7 cycles x 2
pub const HDRAW_TICKS: u64 = 3072; // 256 dots
pub const LINES: u16 = 263;
pub const FRAME_TICKS: u64 = LINE_TICKS * LINES as u64;

// Events.
pub const EV_LCD: usize = 0;
pub const EV_TIMER: usize = 1; // 1..=8: ARM9 timers 0-3, ARM7 timers 0-3
pub const EV_CART: usize = 9;
pub const EV_SPI: usize = 10;
const NEV: usize = 11;
pub const NEVER: u64 = u64::MAX;

// DMA start timings (normalized across CPUs).
pub const DMA_IMM: u8 = 0;
pub const DMA_VBLANK: u8 = 1;
pub const DMA_HBLANK: u8 = 2;
pub const DMA_DISPSTART: u8 = 3;
pub const DMA_MAINDISP: u8 = 4;
pub const DMA_CART: u8 = 5;
pub const DMA_GBA: u8 = 6;
pub const DMA_GXFIFO: u8 = 7;
pub const DMA_WIFI: u8 = 8;

#[derive(Clone, Copy)]
pub struct Timer {
    pub reload: u16,
    pub ctrl: u16,
    /// Counter value at `since`.
    pub base: u16,
    pub since: u64,
}

#[derive(Clone, Copy)]
pub struct Dma {
    pub sad: u32,
    pub dad: u32,
    pub cnt: u32,
    pub src: u32,
    pub dst: u32,
    pub timing: u8,
    pub armed: bool,
}

#[derive(Clone, Copy)]
pub struct Fifo {
    pub buf: [u32; 16],
    pub head: u8,
    pub len: u8,
}

impl Fifo {
    fn push(&mut self, v: u32) {
        let i = (self.head as usize + self.len as usize) & 15;
        self.buf[i] = v;
        self.len += 1;
    }
    fn pop(&mut self) -> u32 {
        let v = self.buf[self.head as usize];
        self.head = (self.head + 1) & 15;
        self.len -= 1;
        v
    }
    fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }
}

#[derive(Clone, Copy)]
pub struct Cp15 {
    pub control: u32,
    pub dtcm_reg: u32,
    pub itcm_reg: u32,
    pub dtcm_base: u32,
    pub dtcm_mask: u32,
    pub itcm_size: u32,
    pub regs: [u32; 16],
}

pub struct Sys {
    // ---- time ----
    pub t: [u64; 2],
    pub now: u64,
    pub events: [u64; NEV],
    pub next_event: u64,
    pub frame_done: bool,
    pub frames: u64,

    // ---- memory ----
    pub main: [u8; 0x40_0000],
    pub wram: [u8; 0x8000],
    pub wram7: [u8; 0x1_0000],
    pub itcm: [u8; 0x8000],
    pub dtcm: [u8; 0x4000],
    pub bios9: [u8; 0x1000],
    pub bios7: [u8; 0x4000],
    pub palette: [u8; 0x800],
    pub oam: [u8; 0x800],
    pub vram: Vram,
    pub wramcnt: u8,
    pub io9: [u8; 0x2000],
    pub io7: [u8; 0x1000],
    /// The ROM, when it lives in our memory; null when the host serves reads
    /// (`rom_page`).
    pub rom: *const u8,
    pub rom_len: u32,
    /// A 4 KB window of the ROM, refilled from the host on demand.
    pub rom_page: [u8; 0x1000],
    pub rom_page_off: u32,
    pub cp15: Cp15,

    // ---- interrupts ----
    pub ime: [bool; 2],
    pub ie: [u32; 2],
    pub if_: [u32; 2],
    pub irq_line: [bool; 2],
    pub halted: [bool; 2],
    pub intr_wait: [bool; 2],
    pub postflg: [u8; 2],

    // ---- timers and DMA ----
    pub timers: [[Timer; 4]; 2],
    pub dma: [[Dma; 4]; 2],
    pub dma_fill: [u32; 4],

    // ---- IPC ----
    pub ipcsync: [u16; 2],
    pub fifocnt: [u16; 2],
    /// fifo[c]: words sent by CPU c.
    pub fifo: [Fifo; 2],
    pub fifo_latch: [u32; 2],

    // ---- display ----
    pub vcount: u16,
    pub dispstat: [u16; 2],
    pub in_hblank: bool,
    pub powcnt1: u16,
    pub gpu: Gpu,
    pub gx: Gx,
    pub r3d: R3d,

    // ---- math ----
    pub divcnt: u16,
    pub div_numer: u64,
    pub div_denom: u64,
    pub div_result: u64,
    pub div_rem: u64,
    pub sqrtcnt: u16,
    pub sqrt_param: u64,
    pub sqrt_result: u32,

    // ---- peripherals ----
    pub cart: Cart,
    pub exmemcnt: u16,
    pub spi: Spi,
    pub rtc: Rtc,
    pub keys: u16,
    pub extkeys: u16,
    pub touch: (u16, u16),
    /// When each sound channel's one-shot sample ends (ARM7 time), or 0.
    pub snd_end: [u64; 16],
    pub snd: Snd,
    pub haltcnt: u8,

    // ---- stats ----
    pub idle_ticks: [u64; 2],
    pub irq_count: [u64; 2],
    pub unknown_swi: u32,
}

#[inline(always)]
fn rd16(m: &[u8], i: usize) -> u32 {
    u16::from_le_bytes([m[i], m[i + 1]]) as u32
}
#[inline(always)]
fn rd32(m: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([m[i], m[i + 1], m[i + 2], m[i + 3]])
}
#[inline(always)]
fn wr16(m: &mut [u8], i: usize, v: u16) {
    m[i..i + 2].copy_from_slice(&v.to_le_bytes());
}
#[inline(always)]
fn wr32(m: &mut [u8], i: usize, v: u32) {
    m[i..i + 4].copy_from_slice(&v.to_le_bytes());
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
extern "C" {
    /// Host import: copy `len` bytes of the ROM at `off` to `dst`.
    fn nds_rom_read(off: u32, dst: *mut u8, len: u32);
}

impl Sys {
    pub fn rom(&self) -> &'static [u8] {
        if self.rom.is_null() {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(self.rom, self.rom_len as usize) }
        }
    }

    /// Copy ROM bytes at `off` into `dst` (0xFF past the end).
    pub fn rom_read(&mut self, off: u32, dst: &mut [u8]) {
        let len = self.rom_len;
        if !self.rom.is_null() {
            let rom = self.rom();
            for (i, b) in dst.iter_mut().enumerate() {
                *b = rom.get(off as usize + i).copied().unwrap_or(0xFF);
            }
            return;
        }
        let avail = len.saturating_sub(off).min(dst.len() as u32) as usize;
        dst[avail..].fill(0xFF);
        #[cfg(target_arch = "wasm32")]
        if avail > 0 {
            unsafe { nds_rom_read(off, dst.as_mut_ptr(), avail as u32) }
        }
    }

    /// One ROM word through the 4 KB page cache.
    #[inline]
    pub fn rom_word(&mut self, off: u32) -> u32 {
        if !self.rom.is_null() {
            let rom = self.rom();
            let i = off as usize;
            return if i + 4 <= rom.len() {
                u32::from_le_bytes([rom[i], rom[i + 1], rom[i + 2], rom[i + 3]])
            } else {
                0xFFFF_FFFF
            };
        }
        let page = off & !0xFFF;
        if self.rom_page_off != page {
            let mut buf = [0u8; 0x1000];
            self.rom_read(page, &mut buf);
            self.rom_page = buf;
            self.rom_page_off = page;
        }
        let i = (off & 0xFFC) as usize;
        u32::from_le_bytes([self.rom_page[i], self.rom_page[i + 1], self.rom_page[i + 2], self.rom_page[i + 3]])
    }

    // ---- scheduler ----

    #[inline]
    pub fn schedule_at(&mut self, ev: usize, at: u64) {
        self.events[ev] = at;
        self.update_next();
    }

    pub fn cancel(&mut self, ev: usize) {
        self.events[ev] = NEVER;
        self.update_next();
    }

    #[inline]
    fn update_next(&mut self) {
        let mut m = self.events[0];
        for &e in &self.events[1..] {
            m = m.min(e);
        }
        self.next_event = m;
    }

    pub fn run_events(&mut self) {
        let _p = crate::prof::time(2);
        while self.next_event <= self.now {
            let mut ev = 0;
            for i in 1..NEV {
                if self.events[i] < self.events[ev] {
                    ev = i;
                }
            }
            let at = self.events[ev];
            self.events[ev] = NEVER;
            self.update_next();
            match ev {
                EV_LCD => self.lcd_event(at),
                EV_CART => self.cart_event(),
                EV_SPI => self.spi_event(),
                _ => {
                    let i = ev - EV_TIMER;
                    self.timer_overflow(i >> 2, i & 3, at);
                }
            }
        }
    }

    // ---- interrupts ----

    pub fn request_irq(&mut self, cpu: usize, bits: u32) {
        self.if_[cpu] |= bits;
        self.update_irq(cpu);
    }

    #[inline]
    pub fn update_irq(&mut self, cpu: usize) {
        let pending = self.ie[cpu] & self.if_[cpu] != 0;
        self.irq_line[cpu] = self.ime[cpu] && pending;
        if pending {
            self.halted[cpu] = false;
        }
    }

    // ---- display timing ----

    pub fn lcd_event(&mut self, at: u64) {
        if !self.in_hblank {
            // HBlank starts.
            self.in_hblank = true;
            if self.vcount < 192 {
                self.render_line(self.vcount);
                self.dma_trigger(ARM9, DMA_HBLANK);
            }
            for c in 0..2 {
                self.dispstat[c] |= 2;
                if self.dispstat[c] & 0x10 != 0 {
                    self.request_irq(c, IRQ_HBLANK);
                }
            }
            self.schedule_at(EV_LCD, at + LINE_TICKS - HDRAW_TICKS);
        } else {
            self.in_hblank = false;
            self.vcount += 1;
            if self.vcount == LINES {
                self.vcount = 0;
            }
            for c in 0..2 {
                self.dispstat[c] &= !2;
            }
            if self.vcount == 192 {
                for c in 0..2 {
                    self.dispstat[c] |= 1;
                    if self.dispstat[c] & 8 != 0 {
                        self.request_irq(c, IRQ_VBLANK);
                    }
                    self.dma_trigger(c, DMA_VBLANK);
                }
                self.gpu_vblank();
                self.gx_vblank();
                self.frame_done = true;
                self.frames += 1;
            } else if self.vcount == 262 {
                for c in 0..2 {
                    self.dispstat[c] &= !1;
                }
            }
            if self.vcount == 0 {
                self.gpu_frame_start();
            }
            for c in 0..2 {
                let target = (self.dispstat[c] >> 8) | ((self.dispstat[c] & 0x80) << 1);
                if self.vcount == target {
                    self.dispstat[c] |= 4;
                    if self.dispstat[c] & 0x20 != 0 {
                        self.request_irq(c, IRQ_VCOUNT);
                    }
                } else {
                    self.dispstat[c] &= !4;
                }
            }
            self.schedule_at(EV_LCD, at + HDRAW_TICKS);
        }
    }

    // ---- ARM9 memory ----

    #[inline(always)]
    pub fn shared9(&self, addr: u32) -> Option<usize> {
        match self.wramcnt & 3 {
            0 => Some((addr & 0x7FFF) as usize),
            1 => Some(0x4000 + (addr & 0x3FFF) as usize),
            2 => Some((addr & 0x3FFF) as usize),
            _ => None,
        }
    }

    #[inline(always)]
    pub fn shared7(&self, addr: u32) -> Option<usize> {
        match self.wramcnt & 3 {
            0 => None,
            1 => Some((addr & 0x3FFF) as usize),
            2 => Some(0x4000 + (addr & 0x3FFF) as usize),
            _ => Some((addr & 0x7FFF) as usize),
        }
    }

    #[inline(always)]
    fn in_itcm(&self, addr: u32) -> bool {
        addr < self.cp15.itcm_size
    }

    #[inline(always)]
    fn in_dtcm(&self, addr: u32) -> bool {
        addr & self.cp15.dtcm_mask == self.cp15.dtcm_base
    }

    pub fn read9_32(&mut self, addr: u32, code: bool) -> u32 {
        let addr = addr & !3;
        if self.in_itcm(addr) {
            return rd32(&self.itcm, (addr & 0x7FFF) as usize);
        }
        if !code && self.in_dtcm(addr) {
            return rd32(&self.dtcm, (addr & 0x3FFF) as usize);
        }
        match addr >> 24 {
            0x02 => rd32(&self.main, (addr & 0x3F_FFFF) as usize),
            0x03 => match self.shared9(addr) {
                Some(i) => rd32(&self.wram, i),
                None => 0,
            },
            0x04 => self.io9_read32(addr),
            0x05 => rd32(&self.palette, (addr & 0x7FF) as usize),
            0x06 => self.vram.read32(Vram::region9(addr), addr),
            0x07 => rd32(&self.oam, (addr & 0x7FF) as usize),
            0x08 | 0x09 | 0x0A => 0xFFFF_FFFF,
            0xFF if addr >= 0xFFFF_0000 => rd32(&self.bios9, (addr & 0xFFF) as usize),
            _ => 0,
        }
    }

    pub fn read9_16(&mut self, addr: u32) -> u32 {
        let addr = addr & !1;
        if self.in_itcm(addr) {
            return rd16(&self.itcm, (addr & 0x7FFF) as usize);
        }
        if self.in_dtcm(addr) {
            return rd16(&self.dtcm, (addr & 0x3FFF) as usize);
        }
        match addr >> 24 {
            0x02 => rd16(&self.main, (addr & 0x3F_FFFF) as usize),
            0x03 => match self.shared9(addr) {
                Some(i) => rd16(&self.wram, i),
                None => 0,
            },
            0x04 => self.io9_read16(addr) as u32,
            0x05 => rd16(&self.palette, (addr & 0x7FF) as usize),
            0x06 => self.vram.read16(Vram::region9(addr), addr) as u32,
            0x07 => rd16(&self.oam, (addr & 0x7FF) as usize),
            0x08 | 0x09 | 0x0A => 0xFFFF,
            0xFF if addr >= 0xFFFF_0000 => rd16(&self.bios9, (addr & 0xFFF) as usize),
            _ => 0,
        }
    }

    pub fn read9_8(&mut self, addr: u32) -> u32 {
        if self.in_itcm(addr) {
            return self.itcm[(addr & 0x7FFF) as usize] as u32;
        }
        if self.in_dtcm(addr) {
            return self.dtcm[(addr & 0x3FFF) as usize] as u32;
        }
        match addr >> 24 {
            0x02 => self.main[(addr & 0x3F_FFFF) as usize] as u32,
            0x03 => match self.shared9(addr) {
                Some(i) => self.wram[i] as u32,
                None => 0,
            },
            0x04 => self.io9_read8(addr) as u32,
            0x05 => self.palette[(addr & 0x7FF) as usize] as u32,
            0x06 => self.vram.read8(Vram::region9(addr), addr) as u32,
            0x07 => self.oam[(addr & 0x7FF) as usize] as u32,
            0x08 | 0x09 | 0x0A => 0xFF,
            0xFF if addr >= 0xFFFF_0000 => self.bios9[(addr & 0xFFF) as usize] as u32,
            _ => 0,
        }
    }

    pub fn write9_32(&mut self, addr: u32, v: u32) {
        let addr = addr & !3;
        if self.in_itcm(addr) {
            crate::jit::note_itcm(addr);
            return wr32(&mut self.itcm, (addr & 0x7FFF) as usize, v);
        }
        if self.in_dtcm(addr) {
            return wr32(&mut self.dtcm, (addr & 0x3FFF) as usize, v);
        }
        match addr >> 24 {
            0x02 => {
                crate::jit::note_main(addr);
                wr32(&mut self.main, (addr & 0x3F_FFFF) as usize, v)
            }
            0x03 => {
                if let Some(i) = self.shared9(addr) {
                    {
                        crate::jit::note_shared(i);
                        wr32(&mut self.wram, i, v)
                    }
                }
            }
            0x04 => self.io9_write32(addr, v),
            0x05 => wr32(&mut self.palette, (addr & 0x7FF) as usize, v),
            0x06 => self.vram.write32(Vram::region9(addr), addr, v),
            0x07 => wr32(&mut self.oam, (addr & 0x7FF) as usize, v),
            _ => {}
        }
    }

    pub fn write9_16(&mut self, addr: u32, v: u16) {
        let addr = addr & !1;
        if self.in_itcm(addr) {
            crate::jit::note_itcm(addr);
            return wr16(&mut self.itcm, (addr & 0x7FFF) as usize, v);
        }
        if self.in_dtcm(addr) {
            return wr16(&mut self.dtcm, (addr & 0x3FFF) as usize, v);
        }
        match addr >> 24 {
            0x02 => {
                crate::jit::note_main(addr);
                wr16(&mut self.main, (addr & 0x3F_FFFF) as usize, v)
            }
            0x03 => {
                if let Some(i) = self.shared9(addr) {
                    {
                        crate::jit::note_shared(i);
                        wr16(&mut self.wram, i, v)
                    }
                }
            }
            0x04 => self.io9_write16(addr, v),
            0x05 => wr16(&mut self.palette, (addr & 0x7FF) as usize, v),
            0x06 => self.vram.write16(Vram::region9(addr), addr, v),
            0x07 => wr16(&mut self.oam, (addr & 0x7FF) as usize, v),
            _ => {}
        }
    }

    pub fn write9_8(&mut self, addr: u32, v: u8) {
        if self.in_itcm(addr) {
            crate::jit::note_itcm(addr);
            self.itcm[(addr & 0x7FFF) as usize] = v;
            return;
        }
        if self.in_dtcm(addr) {
            self.dtcm[(addr & 0x3FFF) as usize] = v;
            return;
        }
        match addr >> 24 {
            0x02 => {
                crate::jit::note_main(addr);
                self.main[(addr & 0x3F_FFFF) as usize] = v
            }
            0x03 => {
                if let Some(i) = self.shared9(addr) {
                    {
                        crate::jit::note_shared(i);
                        self.wram[i] = v
                    }
                }
            }
            0x04 => self.io9_write8(addr, v),
            // Byte writes to palette, VRAM and OAM are ignored on the ARM9.
            _ => {}
        }
    }

    // ---- ARM7 memory ----

    pub fn read7_32(&mut self, addr: u32) -> u32 {
        let addr = addr & !3;
        match addr >> 24 {
            0x00 => {
                if addr < 0x4000 {
                    rd32(&self.bios7, addr as usize)
                } else {
                    0
                }
            }
            0x02 => rd32(&self.main, (addr & 0x3F_FFFF) as usize),
            0x03 => {
                if addr & 0x80_0000 == 0 {
                    if let Some(i) = self.shared7(addr) {
                        return rd32(&self.wram, i);
                    }
                }
                rd32(&self.wram7, (addr & 0xFFFF) as usize)
            }
            0x04 => {
                if addr >= 0x0480_0000 {
                    0
                } else {
                    self.io7_read32(addr)
                }
            }
            0x06 => self.vram.read32(R_ARM7, addr),
            0x08 | 0x09 | 0x0A => 0xFFFF_FFFF,
            _ => 0,
        }
    }

    pub fn read7_16(&mut self, addr: u32) -> u32 {
        let addr = addr & !1;
        match addr >> 24 {
            0x00 => {
                if addr < 0x4000 {
                    rd16(&self.bios7, addr as usize)
                } else {
                    0
                }
            }
            0x02 => rd16(&self.main, (addr & 0x3F_FFFF) as usize),
            0x03 => {
                if addr & 0x80_0000 == 0 {
                    if let Some(i) = self.shared7(addr) {
                        return rd16(&self.wram, i);
                    }
                }
                rd16(&self.wram7, (addr & 0xFFFF) as usize)
            }
            0x04 => {
                if addr >= 0x0480_0000 {
                    0
                } else {
                    self.io7_read16(addr) as u32
                }
            }
            0x06 => self.vram.read16(R_ARM7, addr) as u32,
            0x08 | 0x09 | 0x0A => 0xFFFF,
            _ => 0,
        }
    }

    pub fn read7_8(&mut self, addr: u32) -> u32 {
        match addr >> 24 {
            0x00 => {
                if addr < 0x4000 {
                    self.bios7[addr as usize] as u32
                } else {
                    0
                }
            }
            0x02 => self.main[(addr & 0x3F_FFFF) as usize] as u32,
            0x03 => {
                if addr & 0x80_0000 == 0 {
                    if let Some(i) = self.shared7(addr) {
                        return self.wram[i] as u32;
                    }
                }
                self.wram7[(addr & 0xFFFF) as usize] as u32
            }
            0x04 => {
                if addr >= 0x0480_0000 {
                    0
                } else {
                    self.io7_read8(addr) as u32
                }
            }
            0x06 => self.vram.read8(R_ARM7, addr) as u32,
            0x08 | 0x09 | 0x0A => 0xFF,
            _ => 0,
        }
    }

    pub fn write7_32(&mut self, addr: u32, v: u32) {
        let addr = addr & !3;
        match addr >> 24 {
            0x02 => {
                crate::jit::note_main(addr);
                wr32(&mut self.main, (addr & 0x3F_FFFF) as usize, v)
            }
            0x03 => {
                if addr & 0x80_0000 == 0 {
                    if let Some(i) = self.shared7(addr) {
                        return {
                        crate::jit::note_shared(i);
                        wr32(&mut self.wram, i, v)
                    };
                    }
                }
                {
                    crate::jit::note_wram7(addr);
                    wr32(&mut self.wram7, (addr & 0xFFFF) as usize, v)
                }
            }
            0x04 => {
                if addr < 0x0480_0000 {
                    self.io7_write32(addr, v)
                }
            }
            0x06 => self.vram.write32(R_ARM7, addr, v),
            _ => {}
        }
    }

    pub fn write7_16(&mut self, addr: u32, v: u16) {
        let addr = addr & !1;
        match addr >> 24 {
            0x02 => {
                crate::jit::note_main(addr);
                wr16(&mut self.main, (addr & 0x3F_FFFF) as usize, v)
            }
            0x03 => {
                if addr & 0x80_0000 == 0 {
                    if let Some(i) = self.shared7(addr) {
                        return {
                        crate::jit::note_shared(i);
                        wr16(&mut self.wram, i, v)
                    };
                    }
                }
                {
                    crate::jit::note_wram7(addr);
                    wr16(&mut self.wram7, (addr & 0xFFFF) as usize, v)
                }
            }
            0x04 => {
                if addr < 0x0480_0000 {
                    self.io7_write16(addr, v)
                }
            }
            0x06 => self.vram.write16(R_ARM7, addr, v),
            _ => {}
        }
    }

    pub fn write7_8(&mut self, addr: u32, v: u8) {
        match addr >> 24 {
            0x02 => {
                crate::jit::note_main(addr);
                self.main[(addr & 0x3F_FFFF) as usize] = v
            }
            0x03 => {
                if addr & 0x80_0000 == 0 {
                    if let Some(i) = self.shared7(addr) {
                        {
                        crate::jit::note_shared(i);
                        self.wram[i] = v
                    };
                        return;
                    }
                }
                {
                    crate::jit::note_wram7(addr);
                    self.wram7[(addr & 0xFFFF) as usize] = v
                }
            }
            0x04 => {
                if addr < 0x0480_0000 {
                    self.io7_write8(addr, v)
                }
            }
            0x06 => self.vram.write8(R_ARM7, addr, v),
            _ => {}
        }
    }

    /// Read on behalf of a CPU (used by DMA and the HLE BIOS).
    pub fn read32(&mut self, cpu: usize, addr: u32) -> u32 {
        if cpu == ARM9 {
            self.read9_32(addr, false)
        } else {
            self.read7_32(addr)
        }
    }
    pub fn read16(&mut self, cpu: usize, addr: u32) -> u32 {
        if cpu == ARM9 {
            self.read9_16(addr)
        } else {
            self.read7_16(addr)
        }
    }
    pub fn read8(&mut self, cpu: usize, addr: u32) -> u32 {
        if cpu == ARM9 {
            self.read9_8(addr)
        } else {
            self.read7_8(addr)
        }
    }
    pub fn write32(&mut self, cpu: usize, addr: u32, v: u32) {
        if cpu == ARM9 {
            self.write9_32(addr, v)
        } else {
            self.write7_32(addr, v)
        }
    }
    pub fn write16(&mut self, cpu: usize, addr: u32, v: u16) {
        if cpu == ARM9 {
            self.write9_16(addr, v)
        } else {
            self.write7_16(addr, v)
        }
    }
    pub fn write8(&mut self, cpu: usize, addr: u32, v: u8) {
        if cpu == ARM9 {
            self.write9_8(addr, v)
        } else {
            self.write7_8(addr, v)
        }
    }

    // ---- IO: shared between CPUs ----

    /// Registers both CPUs have at the same address. Returns None if `addr`
    /// isn't one of them.
    fn io_common_read16(&mut self, cpu: usize, addr: u32) -> Option<u16> {
        let a = addr & 0xFF_FFFF;
        Some(match a {
            0x004 => self.dispstat[cpu],
            0x006 => self.vcount,
            0x0B0..=0x0DF => {
                let ch = ((a - 0xB0) / 12) as usize;
                let d = &self.dma[cpu][ch];
                match (a - 0xB0) % 12 {
                    0 => d.sad as u16,
                    2 => (d.sad >> 16) as u16,
                    4 => d.dad as u16,
                    6 => (d.dad >> 16) as u16,
                    8 => d.cnt as u16,
                    _ => (d.cnt >> 16) as u16,
                }
            }
            0x100..=0x10F => {
                let i = ((a - 0x100) >> 2) as usize;
                if a & 2 == 0 {
                    self.timer_counter(cpu, i)
                } else {
                    self.timers[cpu][i].ctrl
                }
            }
            0x130 => self.keys,
            0x132 => 0,
            0x180 => {
                let other = cpu ^ 1;
                (self.ipcsync[cpu] & 0x4F00) | ((self.ipcsync[other] >> 8) & 0xF)
            }
            0x184 => self.fifocnt_read(cpu),
            0x1A0 => self.cart.auxspicnt,
            0x1A2 => self.cart.auxspi_data as u16,
            0x1A4 => self.cart.romctrl as u16,
            0x1A6 => (self.cart.romctrl >> 16) as u16,
            0x204 => self.exmemcnt,
            0x208 => self.ime[cpu] as u16,
            0x210 => self.ie[cpu] as u16,
            0x212 => (self.ie[cpu] >> 16) as u16,
            0x214 => self.if_[cpu] as u16,
            0x216 => (self.if_[cpu] >> 16) as u16,
            0x300 => self.postflg[cpu] as u16 | if cpu == ARM7 { (self.haltcnt as u16) << 8 } else { 0 },
            _ => return None,
        })
    }

    fn io_common_write16(&mut self, cpu: usize, addr: u32, v: u16) -> bool {
        let a = addr & 0xFF_FFFF;
        match a {
            0x004 => {
                self.dispstat[cpu] = (self.dispstat[cpu] & 7) | (v & !7);
            }
            0x0B0..=0x0DF => {
                let ch = ((a - 0xB0) / 12) as usize;
                let d = &mut self.dma[cpu][ch];
                match (a - 0xB0) % 12 {
                    0 => d.sad = (d.sad & 0xFFFF_0000) | v as u32,
                    2 => d.sad = (d.sad & 0xFFFF) | ((v as u32) << 16),
                    4 => d.dad = (d.dad & 0xFFFF_0000) | v as u32,
                    6 => d.dad = (d.dad & 0xFFFF) | ((v as u32) << 16),
                    8 => d.cnt = (d.cnt & 0xFFFF_0000) | v as u32,
                    _ => {
                        let c = (d.cnt & 0xFFFF) | ((v as u32) << 16);
                        self.dma_write_cnt(cpu, ch, c);
                    }
                }
            }
            0x100..=0x10F => {
                let i = ((a - 0x100) >> 2) as usize;
                if a & 2 == 0 {
                    self.timers[cpu][i].reload = v;
                } else {
                    self.timer_write_ctrl(cpu, i, v);
                }
            }
            0x132 => {}
            0x180 => {
                let other = cpu ^ 1;
                self.ipcsync[cpu] = v & 0x4F00;
                if v & 0x2000 != 0 && self.ipcsync[other] & 0x4000 != 0 {
                    self.request_irq(other, IRQ_IPCSYNC);
                }
            }
            0x184 => self.fifocnt_write(cpu, v),
            0x1A0 => {
                if self.cart_owner() == cpu {
                    self.cart.auxspicnt = v;
                }
            }
            0x1A2 => {
                if self.cart_owner() == cpu {
                    self.auxspi_write(v as u8);
                }
            }
            0x1A4 => {
                if self.cart_owner() == cpu {
                    let c = (self.cart.romctrl & 0xFFFF_0000) | v as u32;
                    self.cart.romctrl = c;
                }
            }
            0x1A6 => {
                if self.cart_owner() == cpu {
                    let c = (self.cart.romctrl & 0xFFFF) | ((v as u32) << 16);
                    self.romctrl_write(c);
                }
            }
            0x1A8..=0x1AF => {
                if self.cart_owner() == cpu {
                    let i = (a - 0x1A8) as usize;
                    self.cart.cmd[i] = v as u8;
                    self.cart.cmd[i + 1] = (v >> 8) as u8;
                }
            }
            0x1B0..=0x1BB => {}
            0x204 => {
                if cpu == ARM9 {
                    self.exmemcnt = v;
                } else {
                    self.exmemcnt = (self.exmemcnt & !0x7F) | (v & 0x7F);
                }
            }
            0x208 => {
                self.ime[cpu] = v & 1 != 0;
                self.update_irq(cpu);
            }
            0x20A => {}
            0x210 => {
                self.ie[cpu] = (self.ie[cpu] & 0xFFFF_0000) | v as u32;
                self.update_irq(cpu);
            }
            0x212 => {
                self.ie[cpu] = (self.ie[cpu] & 0xFFFF) | ((v as u32) << 16);
                self.update_irq(cpu);
            }
            0x214 => {
                self.if_[cpu] &= !(v as u32);
                self.update_irq(cpu);
            }
            0x216 => {
                self.if_[cpu] &= !((v as u32) << 16);
                self.update_irq(cpu);
                if cpu == ARM9 {
                    self.gx_irq_check();
                }
            }
            _ => return false,
        }
        true
    }

    fn cart_owner(&self) -> usize {
        if self.exmemcnt & 0x800 != 0 {
            ARM7
        } else {
            ARM9
        }
    }

    // ---- IO: ARM9 ----

    pub fn io9_read32(&mut self, addr: u32) -> u32 {
        match addr {
            0x0410_0000 => self.fifo_recv(ARM9),
            0x0410_0010 => {
                if self.cart_owner() == ARM9 {
                    self.cart_read_data()
                } else {
                    0
                }
            }
            0x0400_0600..=0x0400_06A3 => self.gx_read32(addr & 0xFFF),
            _ => self.io9_read16(addr) as u32 | ((self.io9_read16(addr + 2) as u32) << 16),
        }
    }

    pub fn io9_read16(&mut self, addr: u32) -> u16 {
        if addr >= 0x0410_0000 {
            return match addr {
                0x0410_0000 => self.fifo_recv(ARM9) as u16,
                0x0410_0010 => self.cart_read_data() as u16,
                _ => 0,
            };
        }
        if let Some(v) = self.io_common_read16(ARM9, addr) {
            return v;
        }
        let a = addr & 0xFF_FFFF;
        match a {
            0x0E0..=0x0EF => {
                let i = ((a - 0xE0) >> 2) as usize;
                (self.dma_fill[i] >> ((a & 2) * 8)) as u16
            }
            0x240..=0x249 => {
                let i = (a - 0x240) as usize;
                let lo = if i == 7 { self.wramcnt } else if i < 7 { self.vram.cnt[i] } else { self.vram.cnt[i - 1] };
                let hi_i = i + 1;
                let hi = if hi_i == 7 { self.wramcnt } else if hi_i < 7 { self.vram.cnt[hi_i] } else if hi_i <= 9 { self.vram.cnt[hi_i - 1] } else { 0 };
                lo as u16 | ((hi as u16) << 8)
            }
            0x280 => self.divcnt,
            0x290..=0x2AF => {
                let v = match a & !7 {
                    0x290 => self.div_numer,
                    0x298 => self.div_denom,
                    0x2A0 => self.div_result,
                    _ => self.div_rem,
                };
                (v >> ((a & 6) * 8)) as u16
            }
            0x2B0 => self.sqrtcnt,
            0x2B4 => self.sqrt_result as u16,
            0x2B6 => (self.sqrt_result >> 16) as u16,
            0x2B8..=0x2BF => (self.sqrt_param >> ((a & 6) * 8)) as u16,
            0x304 => self.powcnt1,
            0x600 => self.gx_stat() as u16,
            0x602 => (self.gx_stat() >> 16) as u16,
            0x320..=0x6FF => self.gx_read16(a),
            _ => {
                if (a as usize) < self.io9.len() {
                    rd16(&self.io9, a as usize) as u16
                } else {
                    0
                }
            }
        }
    }

    pub fn io9_read8(&mut self, addr: u32) -> u8 {
        let v = self.io9_read16(addr & !1);
        (v >> ((addr & 1) * 8)) as u8
    }

    pub fn io9_write32(&mut self, addr: u32, v: u32) {
        let a = addr & 0xFF_FFFF;
        match a {
            0x188 => self.fifo_send(ARM9, v),
            0x1A8 | 0x1AC => {
                if self.cart_owner() == ARM9 {
                    let i = (a - 0x1A8) as usize;
                    self.cart.cmd[i..i + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
            0x1A4 => {
                if self.cart_owner() == ARM9 {
                    self.romctrl_write(v);
                }
            }
            0x400..=0x5FF => self.gx_write32(a, v),
            _ => {
                self.io9_write16(addr, v as u16);
                self.io9_write16(addr + 2, (v >> 16) as u16);
            }
        }
    }

    pub fn io9_write16(&mut self, addr: u32, v: u16) {
        let a = addr & 0xFF_FFFF;
        if (a as usize) < self.io9.len() {
            wr16(&mut self.io9, a as usize, v);
        }
        if self.io_common_write16(ARM9, addr, v) {
            return;
        }
        match a {
            0x0E0..=0x0EF => {
                let i = ((a - 0xE0) >> 2) as usize;
                let sh = (a & 2) * 8;
                self.dma_fill[i] = (self.dma_fill[i] & !(0xFFFF << sh)) | ((v as u32) << sh);
            }
            0x188 | 0x18A => self.fifo_send(ARM9, v as u32),
            0x240..=0x249 => {
                self.io9_write8(addr, v as u8);
                self.io9_write8(addr + 1, (v >> 8) as u8);
            }
            0x280 => {
                self.divcnt = v & 3;
                self.div_run();
            }
            0x290..=0x29F => {
                let sh = (a & 6) * 8;
                let m = !(0xFFFFu64 << sh);
                if a < 0x298 {
                    self.div_numer = (self.div_numer & m) | ((v as u64) << sh);
                } else {
                    self.div_denom = (self.div_denom & m) | ((v as u64) << sh);
                }
                self.div_run();
            }
            0x2B0 => {
                self.sqrtcnt = v & 1;
                self.sqrt_run();
            }
            0x2B8..=0x2BF => {
                let sh = (a & 6) * 8;
                self.sqrt_param = (self.sqrt_param & !(0xFFFFu64 << sh)) | ((v as u64) << sh);
                self.sqrt_run();
            }
            0x300 => {
                self.postflg[ARM9] = (self.postflg[ARM9] & 1) | (v as u8 & 3);
            }
            0x304 => self.powcnt1 = v & 0x820F,
            0x320..=0x6FF => self.gx_write16(a, v),
            _ => self.gpu_io_write(a),
        }
    }

    /// Byte writes to the cartridge registers, which live in `cart` rather than IO RAM.
    fn cart_write8(&mut self, cpu: usize, a: u32, v: u8) -> bool {
        if !(0x1A0..=0x1AF).contains(&a) {
            return false;
        }
        if self.cart_owner() != cpu {
            return true;
        }
        match a {
            0x1A0 | 0x1A1 => {
                let sh = (a & 1) * 8;
                self.cart.auxspicnt = (self.cart.auxspicnt & !(0xFF << sh)) | ((v as u16) << sh);
            }
            0x1A2 => self.auxspi_write(v),
            0x1A4..=0x1A7 => {
                let sh = (a & 3) * 8;
                let c = (self.cart.romctrl & !(0xFF << sh)) | ((v as u32) << sh);
                if a == 0x1A7 {
                    // The byte with the start bit.
                    self.romctrl_write(c);
                } else {
                    // Settings only: a running transfer keeps its busy and data-ready bits.
                    self.cart.romctrl = (c & !0x8080_0000) | (self.cart.romctrl & 0x8080_0000);
                }
            }
            0x1A8..=0x1AF => self.cart.cmd[(a - 0x1A8) as usize] = v,
            _ => {}
        }
        true
    }

    pub fn io9_write8(&mut self, addr: u32, v: u8) {
        let a = addr & 0xFF_FFFF;
        if self.cart_write8(ARM9, a, v) {
            return;
        }
        match a {
            0x240..=0x246 => self.vram.write_cnt((a - 0x240) as usize, v),
            0x247 => {
                if self.wramcnt != v & 3 {
                    crate::jit::flush_all();
                }
                self.wramcnt = v & 3
            }
            0x248 | 0x249 => self.vram.write_cnt((a - 0x241) as usize, v),
            0x214..=0x217 => {
                self.if_[ARM9] &= !((v as u32) << ((a - 0x214) * 8));
                self.update_irq(ARM9);
                self.gx_irq_check();
            }
            0x208 => {
                self.ime[ARM9] = v & 1 != 0;
                self.update_irq(ARM9);
            }
            0x300 => self.postflg[ARM9] = (self.postflg[ARM9] & 1) | (v & 3),
            _ => {
                if (a as usize) < self.io9.len() {
                    let cur = rd16(&self.io9, (a & !1) as usize) as u16;
                    let sh = (a & 1) * 8;
                    let nv = (cur & !(0xFF << sh)) | ((v as u16) << sh);
                    self.io9_write16(addr & !1, nv);
                }
            }
        }
    }

    // ---- IO: ARM7 ----

    pub fn io7_read32(&mut self, addr: u32) -> u32 {
        match addr {
            0x0410_0000 => self.fifo_recv(ARM7),
            0x0410_0010 => {
                if self.cart_owner() == ARM7 {
                    self.cart_read_data()
                } else {
                    0
                }
            }
            _ => self.io7_read16(addr) as u32 | ((self.io7_read16(addr + 2) as u32) << 16),
        }
    }

    pub fn io7_read16(&mut self, addr: u32) -> u16 {
        if addr >= 0x0410_0000 {
            return match addr {
                0x0410_0000 => self.fifo_recv(ARM7) as u16,
                _ => 0,
            };
        }
        if let Some(v) = self.io_common_read16(ARM7, addr) {
            return v;
        }
        let a = addr & 0xFF_FFFF;
        match a {
            0x136 => self.extkeys,
            0x402..=0x4FF if a & 0xF == 2 => {
                self.sound_poll(((a - 0x400) >> 4) as usize);
                rd16(&self.io7, a as usize) as u16
            }
            0x138 => self.rtc.read() as u16,
            0x1C0 => self.spi.cnt,
            0x1C2 => self.spi.data as u16,
            0x240 => self.vram.stat as u16 | ((self.wramcnt as u16) << 8),
            0x304 => rd16(&self.io7, 0x304) as u16,
            _ => {
                if (a as usize) < self.io7.len() {
                    rd16(&self.io7, a as usize) as u16
                } else {
                    0
                }
            }
        }
    }

    pub fn io7_read8(&mut self, addr: u32) -> u8 {
        let a = addr & 0xFF_FFFF;
        match a {
            0x241 => self.wramcnt,
            0x240 => self.vram.stat,
            _ => {
                let v = self.io7_read16(addr & !1);
                (v >> ((addr & 1) * 8)) as u8
            }
        }
    }

    pub fn io7_write32(&mut self, addr: u32, v: u32) {
        let a = addr & 0xFF_FFFF;
        match a {
            0x188 => self.fifo_send(ARM7, v),
            0x1A4 => {
                if self.cart_owner() == ARM7 {
                    self.romctrl_write(v);
                }
            }
            _ => {
                self.io7_write16(addr, v as u16);
                self.io7_write16(addr + 2, (v >> 16) as u16);
            }
        }
    }

    pub fn io7_write16(&mut self, addr: u32, v: u16) {
        let a = addr & 0xFF_FFFF;
        if (0x400..0x520).contains(&a) {
            self.snd_sync();
        }
        if (a as usize) < self.io7.len() {
            wr16(&mut self.io7, a as usize, v);
        }
        if self.io_common_write16(ARM7, addr, v) {
            return;
        }
        match a {
            0x138 => self.rtc.write(v as u8),
            0x188 | 0x18A => self.fifo_send(ARM7, v as u32),
            0x402..=0x4FF if a & 0xF == 2 => {
                let ch = ((a - 0x400) >> 4) as usize;
                self.sound_start(ch);
                self.snd_start(ch);
            }
            0x1C0 => self.spi.cnt = (self.spi.cnt & 0x80) | (v & 0xCF03),
            0x1C2 => self.spi_write(v as u8),
            0x300 => {
                self.io7_write8(addr, v as u8);
                self.io7_write8(addr + 1, (v >> 8) as u8);
            }
            _ => {}
        }
    }

    pub fn io7_write8(&mut self, addr: u32, v: u8) {
        let a = addr & 0xFF_FFFF;
        if self.cart_write8(ARM7, a, v) {
            return;
        }
        match a {
            0x138 => self.rtc.write(v),
            0x1C2 => self.spi_write(v),
            0x214..=0x217 => {
                self.if_[ARM7] &= !((v as u32) << ((a - 0x214) * 8));
                self.update_irq(ARM7);
            }
            0x208 => {
                self.ime[ARM7] = v & 1 != 0;
                self.update_irq(ARM7);
            }
            0x300 => self.postflg[ARM7] = (self.postflg[ARM7] & 1) | (v & 1),
            0x301 => {
                self.haltcnt = v;
                match v >> 6 {
                    2 => self.halted[ARM7] = true,
                    3 => self.halted[ARM7] = true, // sleep
                    _ => {}
                }
            }
            _ => {
                if (a as usize) < self.io7.len() {
                    let cur = rd16(&self.io7, (a & !1) as usize) as u16;
                    let sh = (a & 1) * 8;
                    let nv = (cur & !(0xFF << sh)) | ((v as u16) << sh);
                    self.io7_write16(addr & !1, nv);
                }
            }
        }
    }

    // ---- sound channel status ----
    // Sound isn't mixed yet, but the ARM7's driver watches each channel's busy
    // bit to know when a one-shot sample has finished, so time those.

    fn sound_start(&mut self, ch: usize) {
        let base = 0x400 + ch * 0x10;
        let cnt = rd32(&self.io7, base);
        if cnt & 0x8000_0000 == 0 {
            self.snd_end[ch] = 0;
            return;
        }
        let tmr = rd16(&self.io7, base + 8);
        let pnt = rd16(&self.io7, base + 0xA);
        let len = rd32(&self.io7, base + 0xC) & 0x3F_FFFF;
        let words = (pnt + len) as u64;
        let samples = match (cnt >> 29) & 3 {
            0 => words * 4,
            1 => words * 2,
            2 => words.saturating_sub(1) * 8,
            _ => 0,
        };
        let one_shot = (cnt >> 27) & 3 == 2;
        self.snd_end[ch] = if one_shot && samples != 0 {
            self.t[ARM7] + samples * (0x1_0000 - tmr as u64) * 4
        } else {
            0
        };
    }

    fn sound_poll(&mut self, ch: usize) {
        let end = self.snd_end[ch];
        if end != 0 && self.t[ARM7] >= end {
            self.snd_end[ch] = 0;
            let i = 0x400 + ch * 0x10 + 3;
            self.io7[i] &= 0x7F;
        }
    }

    // ---- IPC ----

    fn fifocnt_read(&self, cpu: usize) -> u16 {
        let send = &self.fifo[cpu];
        let recv = &self.fifo[cpu ^ 1];
        let mut v = self.fifocnt[cpu] & 0xC404;
        if send.len == 0 {
            v |= 1;
        }
        if send.len == 16 {
            v |= 2;
        }
        if recv.len == 0 {
            v |= 0x100;
        }
        if recv.len == 16 {
            v |= 0x200;
        }
        v
    }

    fn fifocnt_write(&mut self, cpu: usize, v: u16) {
        let old = self.fifocnt[cpu];
        if v & 8 != 0 {
            self.fifo[cpu].clear();
        }
        let mut n = (old & 0x4000) | (v & 0x8404);
        if v & 0x4000 != 0 {
            n &= !0x4000;
        }
        self.fifocnt[cpu] = n;
        if v & 4 != 0 && old & 4 == 0 && self.fifo[cpu].len == 0 {
            self.request_irq(cpu, IRQ_IPCSEND);
        }
        if v & 0x400 != 0 && old & 0x400 == 0 && self.fifo[cpu ^ 1].len != 0 {
            self.request_irq(cpu, IRQ_IPCRECV);
        }
    }

    fn fifo_send(&mut self, cpu: usize, v: u32) {
        if self.fifocnt[cpu] & 0x8000 == 0 {
            return;
        }
        let other = cpu ^ 1;
        if self.fifo[cpu].len == 16 {
            self.fifocnt[cpu] |= 0x4000;
            return;
        }
        let was_empty = self.fifo[cpu].len == 0;
        #[cfg(feature = "trace")]
        if std::env::var_os("NDS_TRACE_IPC").is_some() {
            eprintln!("f{} ipc {} -> {:08X}", self.frames, if cpu == 0 { "arm9" } else { "arm7" }, v);
        }
        self.fifo[cpu].push(v);
        if was_empty && self.fifocnt[other] & 0x400 != 0 {
            self.request_irq(other, IRQ_IPCRECV);
        }
    }

    fn fifo_recv(&mut self, cpu: usize) -> u32 {
        let other = cpu ^ 1;
        if self.fifocnt[cpu] & 0x8000 == 0 {
            return self.fifo[other].buf[self.fifo[other].head as usize];
        }
        if self.fifo[other].len == 0 {
            self.fifocnt[cpu] |= 0x4000;
            return self.fifo_latch[cpu];
        }
        let v = self.fifo[other].pop();
        self.fifo_latch[cpu] = v;
        if self.fifo[other].len == 0 && self.fifocnt[other] & 4 != 0 {
            self.request_irq(other, IRQ_IPCSEND);
        }
        v
    }

    // ---- math ----

    fn div_run(&mut self) {
        let mode = self.divcnt & 3;
        let denom_zero = self.div_denom == 0;
        let (q, r): (i64, i64) = match mode {
            0 => {
                let n = self.div_numer as u32 as i32;
                let d = self.div_denom as u32 as i32;
                if d == 0 {
                    // +-1 with the upper word of the quotient inverted.
                    let q: i64 = if n < 0 { 0xFFFF_FFFF_0000_0001u64 as i64 } else { 0x0000_0000_FFFF_FFFF };
                    (q, n as i64)
                } else if n == i32::MIN && d == -1 {
                    (0x8000_0000i64, 0)
                } else {
                    ((n / d) as i64, (n % d) as i64)
                }
            }
            1 | 3 => {
                let n = self.div_numer as i64;
                let d = self.div_denom as u32 as i32 as i64;
                if d == 0 {
                    (if n < 0 { 1 } else { -1 }, n)
                } else if n == i64::MIN && d == -1 {
                    (i64::MIN, 0)
                } else {
                    (n / d, n % d)
                }
            }
            _ => {
                let n = self.div_numer as i64;
                let d = self.div_denom as i64;
                if d == 0 {
                    (if n < 0 { 1 } else { -1 }, n)
                } else if n == i64::MIN && d == -1 {
                    (i64::MIN, 0)
                } else {
                    (n / d, n % d)
                }
            }
        };
        self.div_result = q as u64;
        self.div_rem = r as u64;
        if denom_zero {
            self.divcnt |= 0x4000;
        } else {
            self.divcnt &= !0x4000;
        }
    }

    fn sqrt_run(&mut self) {
        let v = if self.sqrtcnt & 1 != 0 { self.sqrt_param } else { self.sqrt_param as u32 as u64 };
        self.sqrt_result = v.isqrt() as u32;
    }

    // ---- keys ----

    pub fn set_keys(&mut self, mask: u32) {
        // mask: bit0 A, 1 B, 2 Select, 3 Start, 4 Right, 5 Left, 6 Up, 7 Down,
        // 8 R, 9 L, 10 X, 11 Y (pressed = 1).
        self.keys = !(mask as u16) & 0x3FF;
        let mut ext = 0x7F;
        if mask & (1 << 10) != 0 {
            ext &= !1;
        }
        if mask & (1 << 11) != 0 {
            ext &= !2;
        }
        if self.spi.pen_down {
            ext &= !0x40;
        }
        self.extkeys = ext;
    }

    pub fn set_touch(&mut self, down: bool, x: u16, y: u16) {
        self.spi.pen_down = down;
        self.spi.touch_x = x.min(255);
        self.spi.touch_y = y.min(191);
        if down {
            self.extkeys &= !0x40;
        } else {
            self.extkeys |= 0x40;
        }
    }

    // ---- timers ----

    #[inline]
    fn timer_period(ctrl: u16) -> u64 {
        [2, 128, 512, 2048][(ctrl & 3) as usize]
    }

    fn timer_running(&self, cpu: usize, i: usize) -> bool {
        let c = self.timers[cpu][i].ctrl;
        c & 0x80 != 0 && !(i > 0 && c & 4 != 0)
    }

    fn timer_counter(&self, cpu: usize, i: usize) -> u16 {
        let t = &self.timers[cpu][i];
        if self.timer_running(cpu, i) {
            let now = self.t[cpu].max(t.since);
            let ticks = (now - t.since) / Self::timer_period(t.ctrl);
            (t.base as u64 + ticks) as u16
        } else {
            t.base
        }
    }

    fn timer_schedule(&mut self, cpu: usize, i: usize) {
        let ev = EV_TIMER + cpu * 4 + i;
        if self.timer_running(cpu, i) {
            let t = &self.timers[cpu][i];
            let at = t.since + (0x1_0000 - t.base as u64) * Self::timer_period(t.ctrl);
            self.schedule_at(ev, at);
        } else {
            self.cancel(ev);
        }
    }

    fn timer_write_ctrl(&mut self, cpu: usize, i: usize, v: u16) {
        let now = self.t[cpu];
        let cur = self.timer_counter(cpu, i);
        let old = self.timers[cpu][i].ctrl;
        let t = &mut self.timers[cpu][i];
        t.base = cur;
        t.since = now;
        t.ctrl = v & 0xC7;
        if v & 0x80 != 0 && old & 0x80 == 0 {
            t.base = t.reload;
            // Counting starts a couple of cycles later.
            t.since = now + 2;
        }
        self.timer_schedule(cpu, i);
    }

    fn timer_overflow(&mut self, cpu: usize, i: usize, at: u64) {
        let t = &mut self.timers[cpu][i];
        t.base = t.reload;
        t.since = at;
        self.timer_overflowed(cpu, i);
        self.timer_schedule(cpu, i);
    }

    fn timer_overflowed(&mut self, cpu: usize, i: usize) {
        if self.timers[cpu][i].ctrl & 0x40 != 0 {
            self.request_irq(cpu, IRQ_TIMER0 << i);
        }
        if i < 3 {
            let n = i + 1;
            let c = self.timers[cpu][n].ctrl;
            if c & 0x84 == 0x84 {
                let t = &mut self.timers[cpu][n];
                let (v, o) = t.base.overflowing_add(1);
                t.base = v;
                if o {
                    t.base = t.reload;
                    self.timer_overflowed(cpu, n);
                }
            }
        }
    }

    // ---- DMA ----

    fn dma_write_cnt(&mut self, cpu: usize, ch: usize, c: u32) {
        let old = self.dma[cpu][ch].cnt;
        let d = &mut self.dma[cpu][ch];
        d.cnt = c;
        if c & 0x8000_0000 == 0 {
            d.armed = false;
            return;
        }
        d.timing = if cpu == ARM9 {
            ((c >> 27) & 7) as u8
        } else {
            match (c >> 28) & 3 {
                0 => DMA_IMM,
                1 => DMA_VBLANK,
                2 => DMA_CART,
                _ => DMA_WIFI,
            }
        };
        if old & 0x8000_0000 == 0 {
            d.src = d.sad & if cpu == ARM9 { 0x0FFF_FFFE } else { 0x0FFF_FFFE };
            d.dst = d.dad & 0x0FFF_FFFE;
        }
        d.armed = true;
        match d.timing {
            DMA_IMM | DMA_GXFIFO => self.dma_run(cpu, ch),
            DMA_CART => {
                if self.cart.romctrl & 0x80_0000 != 0 {
                    self.dma_run(cpu, ch);
                }
            }
            _ => {}
        }
    }

    pub fn dma_trigger(&mut self, cpu: usize, timing: u8) {
        for ch in 0..4 {
            let d = &self.dma[cpu][ch];
            if d.armed && d.timing == timing {
                self.dma_run(cpu, ch);
            }
        }
    }

    fn dma_run(&mut self, cpu: usize, ch: usize) {
        let _p = crate::prof::time(6);
        let d = self.dma[cpu][ch];
        let wide = d.cnt & (1 << 26) != 0;
        let mut count = if cpu == ARM9 {
            d.cnt & 0x1F_FFFF
        } else if ch == 3 {
            d.cnt & 0xFFFF
        } else {
            d.cnt & 0x3FFF
        };
        if count == 0 {
            count = if cpu == ARM9 { 0x20_0000 } else if ch == 3 { 0x1_0000 } else { 0x4000 };
        }
        let unit = if wide { 4 } else { 2 };
        let step = |ctl: u32| -> i32 {
            match ctl {
                0 | 3 => unit,
                1 => -unit,
                _ => 0,
            }
        };
        let dctl = (d.cnt >> 21) & 3;
        let sctl = (d.cnt >> 23) & 3;
        let ds = step(dctl);
        let ss = step(sctl);
        let (mut src, mut dst) = (d.src, d.dst);
        if wide {
            for _ in 0..count {
                let v = self.read32(cpu, src & !3);
                self.write32(cpu, dst & !3, v);
                src = src.wrapping_add(ss as u32);
                dst = dst.wrapping_add(ds as u32);
            }
        } else {
            for _ in 0..count {
                let v = self.read16(cpu, src & !1);
                self.write16(cpu, dst & !1, v as u16);
                src = src.wrapping_add(ss as u32);
                dst = dst.wrapping_add(ds as u32);
            }
        }
        // Roughly 1 cycle per unit for the ARM9's bus, 2 for the ARM7's.
        self.t[cpu] += count as u64 * 2;
        let dd = &mut self.dma[cpu][ch];
        dd.src = src;
        dd.dst = if dctl == 3 { dd.dad & 0x0FFF_FFFE } else { dst };
        let repeat = d.cnt & (1 << 25) != 0 && d.timing != DMA_IMM;
        if !repeat {
            dd.cnt &= !0x8000_0000;
            dd.armed = false;
        }
        if d.cnt & (1 << 30) != 0 {
            self.request_irq(cpu, IRQ_DMA0 << ch);
        }
    }

    // ---- CP15 ----

    pub fn cp15_write(&mut self, reg: u32, v: u32) {
        match reg {
            0x100 => {
                self.cp15.control = (self.cp15.control & !0x000F_F085) | (v & 0x000F_F085) | 0x78;
                self.cp15_update();
            }
            0x910 => {
                self.cp15.dtcm_reg = v;
                self.cp15_update();
            }
            0x911 => {
                self.cp15.itcm_reg = v;
                self.cp15_update();
            }
            0x704 | 0x782 => self.halted[ARM9] = true,
            _ => {
                self.cp15.regs[((reg >> 8) & 0xF) as usize] = v;
            }
        }
    }

    pub fn cp15_read(&self, reg: u32) -> u32 {
        match reg {
            0x000 => 0x4105_9461,
            0x001 => 0x0F0D_2112,
            0x100 => self.cp15.control,
            0x910 => self.cp15.dtcm_reg,
            0x911 => self.cp15.itcm_reg,
            _ => self.cp15.regs[((reg >> 8) & 0xF) as usize],
        }
    }

    pub fn cp15_update(&mut self) {
        let old = (self.cp15.itcm_size, self.cp15.dtcm_mask, self.cp15.dtcm_base);
        let c = self.cp15.control;
        if c & (1 << 16) != 0 && c & (1 << 17) == 0 {
            let size = 512u32 << ((self.cp15.dtcm_reg >> 1) & 0x1F).min(22);
            let size = size.max(0x1000);
            self.cp15.dtcm_mask = !(size - 1);
            self.cp15.dtcm_base = self.cp15.dtcm_reg & self.cp15.dtcm_mask;
        } else {
            // Disabled: a mask no address matches.
            self.cp15.dtcm_mask = 0;
            self.cp15.dtcm_base = 1;
        }
        if c & (1 << 18) != 0 && c & (1 << 19) == 0 {
            self.cp15.itcm_size = 512u32 << ((self.cp15.itcm_reg >> 1) & 0x1F).min(22);
        } else {
            self.cp15.itcm_size = 0;
        }
        // Compiled ARM9 code has the TCM layout baked in.
        if (self.cp15.itcm_size, self.cp15.dtcm_mask, self.cp15.dtcm_base) != old {
            crate::jit::flush(ARM9);
        }
    }

    pub fn dtcm_base(&self) -> u32 {
        self.cp15.dtcm_reg & !0xFFF
    }
}

// ---- the two buses ----

pub struct Bus9<'a>(pub &'a mut Sys);
pub struct Bus7<'a>(pub &'a mut Sys);

impl Bus for Bus9<'_> {
    const V5: bool = true;
    #[inline(always)]
    fn read8(&mut self, addr: u32, _seq: bool) -> u32 {
        self.0.t[ARM9] += 1;
        self.0.read9_8(addr)
    }
    #[inline(always)]
    fn read16(&mut self, addr: u32, _seq: bool) -> u32 {
        self.0.t[ARM9] += 1;
        self.0.read9_16(addr)
    }
    #[inline(always)]
    fn read32(&mut self, addr: u32, _seq: bool) -> u32 {
        self.0.t[ARM9] += 1;
        self.0.read9_32(addr, false)
    }
    #[inline(always)]
    fn write8(&mut self, addr: u32, v: u8, _seq: bool) {
        self.0.t[ARM9] += 1;
        self.0.write9_8(addr, v)
    }
    #[inline(always)]
    fn write16(&mut self, addr: u32, v: u16, _seq: bool) {
        self.0.t[ARM9] += 1;
        self.0.write9_16(addr, v)
    }
    #[inline(always)]
    fn write32(&mut self, addr: u32, v: u32, _seq: bool) {
        self.0.t[ARM9] += 1;
        self.0.write9_32(addr, v)
    }
    #[inline(always)]
    fn fetch16(&mut self, addr: u32, _seq: bool) -> u32 {
        self.0.t[ARM9] += 1;
        let s = &mut *self.0;
        if addr >> 24 == 2 {
            return rd16(&s.main, (addr & 0x3F_FFFE) as usize);
        }
        if s.in_itcm(addr) {
            return rd16(&s.itcm, (addr & 0x7FFE) as usize);
        }
        let v = s.read9_32(addr & !3, true);
        if addr & 2 != 0 {
            v >> 16
        } else {
            v & 0xFFFF
        }
    }
    #[inline(always)]
    fn fetch32(&mut self, addr: u32, _seq: bool) -> u32 {
        self.0.t[ARM9] += 1;
        let s = &mut *self.0;
        if addr >> 24 == 2 {
            return rd32(&s.main, (addr & 0x3F_FFFC) as usize);
        }
        s.read9_32(addr, true)
    }
    #[inline(always)]
    fn idle(&mut self) {
        self.0.t[ARM9] += 1;
    }
    fn swi(&mut self, cpu: &mut Cpu, n: u32) -> Swi {
        self.0.hle_swi(ARM9, cpu, n)
    }
    fn peek16(&mut self, addr: u32) -> u32 {
        self.0.read9_16(addr)
    }
    fn skip_idle(&mut self) {
        let s = &mut *self.0;
        if s.t[ARM9] < s.next_event {
            s.idle_ticks[ARM9] += s.next_event - s.t[ARM9];
            s.t[ARM9] = s.next_event;
        }
    }
    #[inline(always)]
    fn vector_base(&self) -> u32 {
        if self.0.cp15.control & (1 << 13) != 0 {
            0xFFFF_0000
        } else {
            0
        }
    }
    fn cp15_read(&mut self, reg: u32) -> u32 {
        self.0.cp15_read(reg)
    }
    fn cp15_write(&mut self, reg: u32, v: u32) {
        self.0.cp15_write(reg, v)
    }
}

impl Bus7<'_> {
    #[inline(always)]
    fn cost(&mut self, addr: u32) {
        // Main RAM is slower for the ARM7; everything else is about 1 cycle.
        self.0.t[ARM7] += if addr >> 24 == 2 { 4 } else { 2 };
    }
}

impl Bus for Bus7<'_> {
    const V5: bool = false;
    #[inline(always)]
    fn read8(&mut self, addr: u32, _seq: bool) -> u32 {
        self.cost(addr);
        self.0.read7_8(addr)
    }
    #[inline(always)]
    fn read16(&mut self, addr: u32, _seq: bool) -> u32 {
        self.cost(addr);
        self.0.read7_16(addr)
    }
    #[inline(always)]
    fn read32(&mut self, addr: u32, _seq: bool) -> u32 {
        self.cost(addr);
        self.0.read7_32(addr)
    }
    #[inline(always)]
    fn write8(&mut self, addr: u32, v: u8, _seq: bool) {
        self.cost(addr);
        self.0.write7_8(addr, v)
    }
    #[inline(always)]
    fn write16(&mut self, addr: u32, v: u16, _seq: bool) {
        self.cost(addr);
        self.0.write7_16(addr, v)
    }
    #[inline(always)]
    fn write32(&mut self, addr: u32, v: u32, _seq: bool) {
        self.cost(addr);
        self.0.write7_32(addr, v)
    }
    #[inline(always)]
    fn fetch16(&mut self, addr: u32, _seq: bool) -> u32 {
        self.cost(addr);
        self.0.read7_16(addr)
    }
    #[inline(always)]
    fn fetch32(&mut self, addr: u32, _seq: bool) -> u32 {
        self.cost(addr);
        self.0.read7_32(addr)
    }
    #[inline(always)]
    fn idle(&mut self) {
        self.0.t[ARM7] += 2;
    }
    fn swi(&mut self, cpu: &mut Cpu, n: u32) -> Swi {
        self.0.hle_swi(ARM7, cpu, n)
    }
    fn peek16(&mut self, addr: u32) -> u32 {
        self.0.read7_16(addr)
    }
    fn skip_idle(&mut self) {
        let s = &mut *self.0;
        if s.t[ARM7] < s.next_event {
            s.idle_ticks[ARM7] += s.next_event - s.t[ARM7];
            s.t[ARM7] = s.next_event;
        }
    }
}
