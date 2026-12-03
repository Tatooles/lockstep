// VRAM banks A–I and their mapping (VRAMCNT 0x04000240..0x04000249).
//
// Each CPU-visible VRAM region is split into 16 KB pages. A page records the
// banks mapped to it; when one bank is mapped (the usual case) reads and writes
// go straight to it, and overlapping banks are ORed on read and all written.

pub const BANK_SIZE: [u32; 9] = [0x20000, 0x20000, 0x20000, 0x20000, 0x10000, 0x4000, 0x4000, 0x8000, 0x4000];
pub const BANK_OFF: [u32; 9] = [0, 0x20000, 0x40000, 0x60000, 0x80000, 0x90000, 0x94000, 0x98000, 0xA0000];
pub const VRAM_SIZE: usize = 0xA4000;

// Regions (index into `maps`).
pub const R_ABG: usize = 0; // 0x06000000, 512 KB
pub const R_AOBJ: usize = 1; // 0x06400000, 256 KB
pub const R_BBG: usize = 2; // 0x06200000, 128 KB
pub const R_BOBJ: usize = 3; // 0x06600000, 128 KB
pub const R_LCDC: usize = 4; // 0x06800000, 656 KB
pub const R_ARM7: usize = 5; // ARM7 0x06000000, 256 KB
pub const R_TEX: usize = 6; // texture slots, 512 KB
pub const R_TEXPAL: usize = 7; // texture palette slots, 96 KB (6 x 16 KB)
pub const R_ABGEXT: usize = 8; // engine A BG ext palettes, 32 KB
pub const R_AOBJEXT: usize = 9; // engine A OBJ ext palette, 8 KB (one page)
pub const R_BBGEXT: usize = 10;
pub const R_BOBJEXT: usize = 11;
const NREG: usize = 12;
const PAGES: [usize; NREG] = [32, 16, 8, 8, 41, 16, 32, 6, 2, 1, 2, 1];
const PAGE_BASE: [usize; NREG] = {
    let mut b = [0usize; NREG];
    let mut i = 1;
    while i < NREG {
        b[i] = b[i - 1] + PAGES[i - 1];
        i += 1;
    }
    b
};
const NPAGES: usize = 32 + 16 + 8 + 8 + 41 + 16 + 32 + 6 + 2 + 1 + 2 + 1;
const NONE: u32 = u32::MAX;

pub struct Vram {
    pub mem: [u8; VRAM_SIZE],
    pub cnt: [u8; 9],
    /// Banks mapped to each page (bit per bank).
    mask: [u16; NPAGES],
    /// Offset in `mem` of the page, if exactly one bank is mapped.
    off: [u32; NPAGES],
    /// Which banks are mapped to the ARM7 (VRAMSTAT).
    pub stat: u8,
    /// Where each enabled bank starts in its region.
    bank_start: [u32; 9],
}

impl Vram {
    pub fn reset(&mut self) {
        self.cnt = [0; 9];
        self.remap();
    }

    pub fn write_cnt(&mut self, bank: usize, v: u8) {
        let v = if bank == 7 || bank == 8 { v & 0x83 } else { v & 0x9F };
        if self.cnt[bank] != v {
            self.cnt[bank] = v;
            self.remap();
        }
    }

    fn remap(&mut self) {
        self.mask = [0; NPAGES];
        self.stat = 0;
        for bank in 0..9 {
            let c = self.cnt[bank];
            if c & 0x80 == 0 {
                continue;
            }
            let mst = (c & 7) as u32;
            let ofs = ((c >> 3) & 3) as u32;
            let size = BANK_SIZE[bank];
            // (region, byte offset in region)
            let target: Option<(usize, u32)> = match (bank, mst) {
                (_, 0) => Some((R_LCDC, BANK_OFF[bank])),
                (0 | 1 | 2 | 3, 1) => Some((R_ABG, 0x20000 * ofs)),
                (0 | 1, 2) => Some((R_AOBJ, 0x20000 * (ofs & 1))),
                (0..=3, 3) => Some((R_TEX, 0x20000 * ofs)),
                (2 | 3, 2) => {
                    self.stat |= 1 << (bank - 2);
                    Some((R_ARM7, 0x20000 * (ofs & 1)))
                }
                (2, 4) => Some((R_BBG, 0)),
                (3, 4) => Some((R_BOBJ, 0)),
                (4, 1) => Some((R_ABG, 0)),
                (4, 2) => Some((R_AOBJ, 0)),
                (4, 3) => Some((R_TEXPAL, 0)),
                (4, 4) => Some((R_ABGEXT, 0)),
                (5 | 6, 1) => Some((R_ABG, 0x4000 * (ofs & 1) + 0x10000 * (ofs >> 1))),
                (5 | 6, 2) => Some((R_AOBJ, 0x4000 * (ofs & 1) + 0x10000 * (ofs >> 1))),
                (5 | 6, 3) => Some((R_TEXPAL, 0x4000 * ((ofs & 1) + (ofs >> 1) * 4))),
                (5 | 6, 4) => Some((R_ABGEXT, 0x4000 * (ofs & 1))),
                (5 | 6, 5) => Some((R_AOBJEXT, 0)),
                (7, 1) => Some((R_BBG, 0)),
                (7, 2) => Some((R_BBGEXT, 0)),
                (8, 1) => Some((R_BBG, 0x8000)),
                (8, 2) => Some((R_BOBJ, 0)),
                (8, 3) => Some((R_BOBJEXT, 0)),
                _ => None,
            };
            let Some((reg, start)) = target else { continue };
            self.bank_start[bank] = start;
            // Ext palettes only use the first 8 KB of a 16 KB bank for OBJ.
            let mut a = 0;
            while a < size {
                let page = ((start + a) >> 14) as usize;
                if page < PAGES[reg] {
                    let p = PAGE_BASE[reg] + page;
                    self.mask[p] |= 1 << bank;
                    self.off[p] = BANK_OFF[bank] + a;
                }
                a += 0x4000;
            }
        }
        for p in 0..NPAGES {
            if self.mask[p].count_ones() != 1 {
                self.off[p] = NONE;
            }
        }
    }

    #[inline(always)]
    fn page(reg: usize, addr: u32) -> usize {
        let pages = PAGES[reg];
        // LCDC (656 KB) isn't a power of two: take the offset from 0x06800000.
        let a = if reg == R_LCDC { addr & 0xF_FFFF } else { addr };
        PAGE_BASE[reg] + ((a >> 14) as usize % pages)
    }

    /// Byte offset into `mem` for a region address, if one bank is mapped.
    #[inline(always)]
    pub fn index(&self, reg: usize, addr: u32) -> Option<usize> {
        let o = self.off[Self::page(reg, addr)];
        if o == NONE {
            None
        } else {
            Some((o + (addr & 0x3FFF)) as usize)
        }
    }

    #[inline]
    pub fn read8(&self, reg: usize, addr: u32) -> u8 {
        if let Some(i) = self.index(reg, addr) {
            return self.mem[i];
        }
        self.read_slow(reg, addr, 1) as u8
    }

    #[inline]
    pub fn read16(&self, reg: usize, addr: u32) -> u16 {
        let addr = addr & !1;
        if let Some(i) = self.index(reg, addr) {
            return u16::from_le_bytes([self.mem[i], self.mem[i + 1]]);
        }
        self.read_slow(reg, addr, 2) as u16
    }

    #[inline]
    pub fn read32(&self, reg: usize, addr: u32) -> u32 {
        let addr = addr & !3;
        if let Some(i) = self.index(reg, addr) {
            return u32::from_le_bytes([self.mem[i], self.mem[i + 1], self.mem[i + 2], self.mem[i + 3]]);
        }
        self.read_slow(reg, addr, 4)
    }

    fn read_slow(&self, reg: usize, addr: u32, n: u32) -> u32 {
        let p = Self::page(reg, addr);
        let m = self.mask[p];
        if m == 0 {
            return 0;
        }
        let mut v = 0u32;
        for bank in 0..9 {
            if m & (1 << bank) == 0 {
                continue;
            }
            let base = self.bank_offset(bank, reg, addr);
            for k in 0..n {
                v |= (self.mem[base + k as usize] as u32) << (8 * k);
            }
        }
        v
    }

    /// Where `addr` lands in `bank` (which is known to be mapped to its page).
    fn bank_offset(&self, bank: usize, reg: usize, addr: u32) -> usize {
        let a = if reg == R_LCDC { addr & 0xF_FFFF } else { addr } % (PAGES[reg] as u32 * 0x4000);
        (BANK_OFF[bank] + (a.wrapping_sub(self.bank_start[bank]) % BANK_SIZE[bank])) as usize
    }

    #[inline]
    pub fn write8(&mut self, reg: usize, addr: u32, v: u8) {
        if let Some(i) = self.index(reg, addr) {
            self.mem[i] = v;
        } else {
            self.write_slow(reg, addr, v as u32, 1);
        }
    }

    #[inline]
    pub fn write16(&mut self, reg: usize, addr: u32, v: u16) {
        let addr = addr & !1;
        if let Some(i) = self.index(reg, addr) {
            self.mem[i..i + 2].copy_from_slice(&v.to_le_bytes());
        } else {
            self.write_slow(reg, addr, v as u32, 2);
        }
    }

    #[inline]
    pub fn write32(&mut self, reg: usize, addr: u32, v: u32) {
        let addr = addr & !3;
        if let Some(i) = self.index(reg, addr) {
            self.mem[i..i + 4].copy_from_slice(&v.to_le_bytes());
        } else {
            self.write_slow(reg, addr, v, 4);
        }
    }

    fn write_slow(&mut self, reg: usize, addr: u32, v: u32, n: u32) {
        let p = Self::page(reg, addr);
        let m = self.mask[p];
        for bank in 0..9 {
            if m & (1 << bank) == 0 {
                continue;
            }
            let base = self.bank_offset(bank, reg, addr);
            for k in 0..n {
                self.mem[base + k as usize] = (v >> (8 * k)) as u8;
            }
        }
    }

    /// Region for an ARM9 address in 0x06000000..0x06FFFFFF.
    #[inline(always)]
    pub fn region9(addr: u32) -> usize {
        match (addr >> 21) & 7 {
            0 => R_ABG,
            1 => R_BBG,
            2 => R_AOBJ,
            3 => R_BOBJ,
            _ => R_LCDC,
        }
    }
}
