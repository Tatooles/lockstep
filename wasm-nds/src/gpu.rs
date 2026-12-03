// The two 2D engines (A at 0x04000000, B at 0x04001000) and the 3D engine's
// register interface. 3D isn't rendered yet: the geometry FIFO always reports
// empty and idle so games never wait on it, and engine A's BG0 is transparent
// when it is set to show 3D.
//
// Each visible line is drawn at the start of its HBlank: backgrounds and
// sprites into line buffers, then layers are composited by priority (top two
// per pixel, for blending), windows and color effects applied, then master
// brightness, and the result goes to whichever screen POWCNT1 assigns.

use crate::sys::Sys;
use crate::vram::{R_ABG, R_ABGEXT, R_AOBJ, R_AOBJEXT, R_BBG, R_BBGEXT, R_BOBJ, R_BOBJEXT, R_LCDC};

pub const W: usize = 256;
pub const H: usize = 192;
const TRANSPARENT: u16 = 0x8000;

const OBJ_SEMI: u8 = 1;
const OBJ_WIN: u8 = 2;

pub struct Engine {
    /// Internal affine reference points: BG2X, BG2Y, BG3X, BG3Y.
    pub refs: [i32; 4],
    bg: [[u16; W]; 4],
    obj: [u16; W],
    obj_prio: [u8; W],
    obj_flags: [u8; W],
    line: [u16; W],
    /// Alpha of the 3D layer (BG0 on engine A) this line, 0..31.
    bg0a: [u8; W],
}

pub struct Gpu {
    /// Top and bottom screens, RGBA.
    pub top: [u32; W * H],
    pub bottom: [u32; W * H],
    pub render: bool,
    pub gx_cmds: u64,
    pub eng: [Engine; 2],
}

#[inline(always)]
fn rgba(c: u16) -> u32 {
    let r = (c & 31) as u32;
    let g = ((c >> 5) & 31) as u32;
    let b = ((c >> 10) & 31) as u32;
    0xFF00_0000 | ((b << 3 | b >> 2) << 16) | ((g << 3 | g >> 2) << 8) | (r << 3 | r >> 2)
}

#[inline(always)]
fn sext28(v: u32) -> i32 {
    ((v << 4) as i32) >> 4
}

fn blend(a: u16, b: u16, eva: u32, evb: u32) -> u16 {
    let ch = |s: u32| -> u32 {
        let x = ((a as u32 >> s) & 31) * eva + ((b as u32 >> s) & 31) * evb;
        (x >> 4).min(31)
    };
    (ch(0) | ch(5) << 5 | ch(10) << 10) as u16
}

fn blend32(a: u16, b: u16, eva: u32, evb: u32) -> u16 {
    let ch = |s: u32| -> u32 {
        let x = ((a as u32 >> s) & 31) * eva + ((b as u32 >> s) & 31) * evb;
        (x >> 5).min(31)
    };
    (ch(0) | ch(5) << 5 | ch(10) << 10) as u16
}

fn brighten(a: u16, evy: u32) -> u16 {
    let ch = |s: u32| -> u32 {
        let x = (a as u32 >> s) & 31;
        x + (((31 - x) * evy) >> 4)
    };
    (ch(0) | ch(5) << 5 | ch(10) << 10) as u16
}

fn darken(a: u16, evy: u32) -> u16 {
    let ch = |s: u32| -> u32 {
        let x = (a as u32 >> s) & 31;
        x - ((x * evy) >> 4)
    };
    (ch(0) | ch(5) << 5 | ch(10) << 10) as u16
}

const OBJ_SIZE: [[(u32, u32); 4]; 3] = [
    [(8, 8), (16, 16), (32, 32), (64, 64)],
    [(16, 8), (32, 8), (32, 16), (64, 32)],
    [(8, 16), (8, 32), (16, 32), (32, 64)],
];

/// Engine register reads.
struct Regs<'a> {
    io: &'a [u8],
    base: usize,
}

impl Regs<'_> {
    #[inline(always)]
    fn r16(&self, a: usize) -> u32 {
        let i = self.base + a;
        u16::from_le_bytes([self.io[i], self.io[i + 1]]) as u32
    }
    #[inline(always)]
    fn r32(&self, a: usize) -> u32 {
        self.r16(a) | (self.r16(a + 2) << 16)
    }
}

impl Sys {
    fn regs(&self, e: usize) -> Regs<'_> {
        Regs { io: &self.io9, base: e * 0x1000 }
    }

    pub fn gpu_frame_start(&mut self) {
        for e in 0..2 {
            for k in 0..4 {
                let off = 0x28 + (k >> 1) * 0x10 + (k & 1) * 4;
                let v = self.regs(e).r32(off);
                self.gpu.eng[e].refs[k] = sext28(v);
            }
        }
    }

    pub fn gpu_vblank(&mut self) {}

    /// A display register was written (raw value already stored in io9).
    pub fn gpu_io_write(&mut self, a: u32) {
        let e = (a >> 12) as usize & 1;
        let r = a & 0xFFF;
        if (0x28..0x40).contains(&r) && (r & 0xF) >= 8 {
            let k = (((r - 0x28) >> 4) * 2 + ((r & 4) >> 2)) as usize;
            let off = (r & !3) as usize;
            let v = self.regs(e).r32(off);
            self.gpu.eng[e].refs[k] = sext28(v);
        }
    }

    pub fn render_line(&mut self, y: u16) {
        if !self.gpu.render {
            return;
        }
        let y = y as usize;
        for e in 0..2 {
            self.render_engine(e, y);
        }
        let swap = self.powcnt1 & 0x8000 != 0;
        let (top_e, bot_e) = if swap { (0, 1) } else { (1, 0) };
        for x in 0..W {
            self.gpu.top[y * W + x] = rgba(self.gpu.eng[top_e].line[x]);
            self.gpu.bottom[y * W + x] = rgba(self.gpu.eng[bot_e].line[x]);
        }
    }

    fn render_engine(&mut self, e: usize, y: usize) {
        let dispcnt = self.regs(e).r32(0);
        let power = if e == 0 { self.powcnt1 & 2 != 0 } else { self.powcnt1 & 0x200 != 0 };
        let mode = (dispcnt >> 16) & 3;
        if !power {
            self.gpu.eng[e].line = [0; W];
            return;
        }
        match (e, mode) {
            (_, 0) => {
                self.gpu.eng[e].line = [0x7FFF; W];
                return;
            }
            (0, 2) => {
                // Show a VRAM bank (LCDC) directly.
                let bank = (dispcnt >> 18) & 3;
                let base = bank * 0x20000 + (y as u32) * 512;
                for x in 0..W {
                    let c = self.vram.read16(R_LCDC, base + x as u32 * 2);
                    self.gpu.eng[e].line[x] = c & 0x7FFF;
                }
                self.master_bright(e);
                return;
            }
            (0, 3) => {
                self.gpu.eng[e].line = [0; W];
                return;
            }
            _ => {}
        }
        if dispcnt & 0x80 != 0 {
            self.gpu.eng[e].line = [0x7FFF; W];
            return;
        }
        let bgmode = dispcnt & 7;
        for i in 0..4 {
            self.gpu.eng[e].bg[i] = [TRANSPARENT; W];
            if dispcnt & (0x100 << i) == 0 {
                continue;
            }
            match (i, bgmode) {
                (0, _) if e == 0 && dispcnt & 8 != 0 => self.bg_3d(y),
                (0 | 1, _) => self.bg_text(e, i, y, dispcnt),
                (2, 0 | 1 | 3) => self.bg_text(e, i, y, dispcnt),
                (2, 2 | 4) => self.bg_affine(e, i, dispcnt),
                (2, 5) => self.bg_ext(e, i, dispcnt),
                (2, 6) if e == 0 => self.bg_large(e, i),
                (3, 0) => self.bg_text(e, i, y, dispcnt),
                (3, 1 | 2) => self.bg_affine(e, i, dispcnt),
                (3, 3 | 4 | 5) => self.bg_ext(e, i, dispcnt),
                _ => {}
            }
        }
        // Advance the affine reference points by PB/PD.
        for k in 0..2 {
            let r = self.regs(e);
            let pb = r.r16(0x22 + k * 0x10) as i16 as i32;
            let pd = r.r16(0x26 + k * 0x10) as i16 as i32;
            self.gpu.eng[e].refs[k * 2] += pb;
            self.gpu.eng[e].refs[k * 2 + 1] += pd;
        }
        self.gpu.eng[e].obj = [TRANSPARENT; W];
        self.gpu.eng[e].obj_flags = [0; W];
        self.gpu.eng[e].obj_prio = [4; W];
        if dispcnt & 0x1000 != 0 {
            self.render_obj(e, y, dispcnt);
        }
        self.compose(e, y, dispcnt);
        self.master_bright(e);
    }

    /// The 3D layer, scrolled horizontally by BG0HOFS.
    fn bg_3d(&mut self, y: usize) {
        if self.gx.render_dirty {
            self.render_3d();
        }
        let hofs = (self.regs(0).r16(0x10) & 0x1FF) as i32;
        let hofs = if hofs >= 256 { hofs - 512 } else { hofs };
        let eng = &mut self.gpu.eng[0];
        for x in 0..W {
            let sx = x as i32 + hofs;
            if !(0..W as i32).contains(&sx) {
                eng.bg[0][x] = TRANSPARENT;
                continue;
            }
            let i = y * W + sx as usize;
            let a = self.r3d.alpha[i];
            eng.bg0a[x] = a;
            eng.bg[0][x] = if a == 0 { TRANSPARENT } else { self.r3d.color[i] & 0x7FFF };
        }
    }

    #[inline(always)]
    fn pal(&self, e: usize, i: usize) -> u16 {
        let a = e * 0x400 + (i & 0x1FF) * 2;
        u16::from_le_bytes([self.palette[a], self.palette[a + 1]]) & 0x7FFF
    }

    #[inline(always)]
    fn ext_pal(&self, e: usize, obj: bool, slot: u32, index: u32) -> u16 {
        let reg = match (e, obj) {
            (0, false) => R_ABGEXT,
            (0, true) => R_AOBJEXT,
            (_, false) => R_BBGEXT,
            _ => R_BOBJEXT,
        };
        self.vram.read16(reg, slot * 0x2000 + index * 2) & 0x7FFF
    }

    fn bg_region(e: usize) -> usize {
        if e == 0 {
            R_ABG
        } else {
            R_BBG
        }
    }

    fn bg_text(&mut self, e: usize, i: usize, y: usize, dispcnt: u32) {
        let r = self.regs(e);
        let cnt = r.r16(0x08 + i * 2);
        let hofs = r.r16(0x10 + i * 4) & 0x1FF;
        let vofs = r.r16(0x12 + i * 4) & 0x1FF;
        let reg = Self::bg_region(e);
        let (char_base, screen_base) = if e == 0 {
            (((dispcnt >> 24) & 7) * 0x1_0000, ((dispcnt >> 27) & 7) * 0x1_0000)
        } else {
            (0, 0)
        };
        let char_base = char_base + ((cnt >> 2) & 0xF) * 0x4000;
        let screen_base = screen_base + ((cnt >> 8) & 0x1F) * 0x800;
        let bpp8 = cnt & 0x80 != 0;
        let size = cnt >> 14;
        let wide = size & 1 != 0;
        let tall = size & 2 != 0;
        let ext = dispcnt & (1 << 30) != 0;
        let slot = if i < 2 && cnt & 0x2000 != 0 { i as u32 + 2 } else { i as u32 };
        let yy = (y as u32 + vofs) & if tall { 511 } else { 255 };
        let ty = yy >> 3;
        let mut out = [TRANSPARENT; W];
        let mut x = 0usize;
        while x < W {
            let xx = (x as u32 + hofs) & if wide { 511 } else { 255 };
            let tx = xx >> 3;
            let mut sb = screen_base;
            if tx >= 32 {
                sb += 0x800;
            }
            if ty >= 32 {
                sb += if wide { 0x1000 } else { 0x800 };
            }
            let entry = self.vram.read16(reg, sb + ((ty & 31) * 32 + (tx & 31)) * 2) as u32;
            let tile = entry & 0x3FF;
            let hflip = entry & 0x400 != 0;
            let vflip = entry & 0x800 != 0;
            let palno = entry >> 12;
            let row = if vflip { 7 - (yy & 7) } else { yy & 7 };
            let start = xx & 7;
            let n = (8 - start as usize).min(W - x);
            if bpp8 {
                let base = char_base + tile * 64 + row * 8;
                let line = [self.vram.read32(reg, base), self.vram.read32(reg, base + 4)];
                for k in 0..n {
                    let px = start + k as u32;
                    let col = if hflip { 7 - px } else { px };
                    let c = (line[(col >> 2) as usize] >> ((col & 3) * 8)) & 0xFF;
                    if c != 0 {
                        out[x + k] = if ext { self.ext_pal(e, false, slot, palno * 256 + c) } else { self.pal(e, c as usize) };
                    }
                }
            } else {
                let base = char_base + tile * 32 + row * 4;
                let line = self.vram.read32(reg, base);
                for k in 0..n {
                    let px = start + k as u32;
                    let col = if hflip { 7 - px } else { px };
                    let c = (line >> (col * 4)) & 0xF;
                    if c != 0 {
                        out[x + k] = self.pal(e, (palno * 16 + c) as usize);
                    }
                }
            }
            x += n;
        }
        self.gpu.eng[e].bg[i] = out;
    }

    /// Per-pixel affine walk: calls `f(x, tx, ty)` with texture coordinates.
    fn affine_coords(&self, e: usize, i: usize) -> (i32, i32, i32, i32) {
        let k = i - 2;
        let r = self.regs(e);
        let pa = r.r16(0x20 + k * 0x10) as i16 as i32;
        let pc = r.r16(0x24 + k * 0x10) as i16 as i32;
        let x0 = self.gpu.eng[e].refs[k * 2];
        let y0 = self.gpu.eng[e].refs[k * 2 + 1];
        (x0, y0, pa, pc)
    }

    fn bg_affine(&mut self, e: usize, i: usize, dispcnt: u32) {
        let r = self.regs(e);
        let cnt = r.r16(0x08 + i * 2);
        let reg = Self::bg_region(e);
        let (cb, sb) = if e == 0 {
            (((dispcnt >> 24) & 7) * 0x1_0000, ((dispcnt >> 27) & 7) * 0x1_0000)
        } else {
            (0, 0)
        };
        let char_base = cb + ((cnt >> 2) & 0xF) * 0x4000;
        let screen_base = sb + ((cnt >> 8) & 0x1F) * 0x800;
        let size = 128i32 << (cnt >> 14);
        let wrap = cnt & 0x2000 != 0;
        let (mut cx, mut cy, pa, pc) = self.affine_coords(e, i);
        let mut out = [TRANSPARENT; W];
        for o in out.iter_mut() {
            let mut tx = cx >> 8;
            let mut ty = cy >> 8;
            cx += pa;
            cy += pc;
            if wrap {
                tx &= size - 1;
                ty &= size - 1;
            } else if tx < 0 || ty < 0 || tx >= size || ty >= size {
                continue;
            }
            let tile = self.vram.read8(reg, screen_base + ((ty >> 3) * (size >> 3) + (tx >> 3)) as u32) as u32;
            let c = self.vram.read8(reg, char_base + tile * 64 + ((ty & 7) * 8 + (tx & 7)) as u32) as u32;
            if c != 0 {
                *o = self.pal(e, c as usize);
            }
        }
        self.gpu.eng[e].bg[i] = out;
    }

    /// Extended BGs: 16-bit-entry affine tiles, 256-color bitmap, direct-color bitmap.
    fn bg_ext(&mut self, e: usize, i: usize, dispcnt: u32) {
        let r = self.regs(e);
        let cnt = r.r16(0x08 + i * 2);
        let reg = Self::bg_region(e);
        let wrap = cnt & 0x2000 != 0;
        let (mut cx, mut cy, pa, pc) = self.affine_coords(e, i);
        let mut out = [TRANSPARENT; W];
        if cnt & 0x80 == 0 {
            // Affine with 16-bit map entries.
            let (cb, sb) = if e == 0 {
                (((dispcnt >> 24) & 7) * 0x1_0000, ((dispcnt >> 27) & 7) * 0x1_0000)
            } else {
                (0, 0)
            };
            let char_base = cb + ((cnt >> 2) & 0xF) * 0x4000;
            let screen_base = sb + ((cnt >> 8) & 0x1F) * 0x800;
            let size = 128i32 << (cnt >> 14);
            let ext = dispcnt & (1 << 30) != 0;
            for o in out.iter_mut() {
                let mut tx = cx >> 8;
                let mut ty = cy >> 8;
                cx += pa;
                cy += pc;
                if wrap {
                    tx &= size - 1;
                    ty &= size - 1;
                } else if tx < 0 || ty < 0 || tx >= size || ty >= size {
                    continue;
                }
                let entry = self.vram.read16(reg, screen_base + (((ty >> 3) * (size >> 3) + (tx >> 3)) * 2) as u32) as u32;
                let tile = entry & 0x3FF;
                let px = if entry & 0x400 != 0 { 7 - (tx & 7) } else { tx & 7 };
                let py = if entry & 0x800 != 0 { 7 - (ty & 7) } else { ty & 7 };
                let c = self.vram.read8(reg, char_base + tile * 64 + (py * 8 + px) as u32) as u32;
                if c != 0 {
                    *o = if ext { self.ext_pal(e, false, i as u32, (entry >> 12) * 256 + c) } else { self.pal(e, c as usize) };
                }
            }
        } else {
            let (w, h) = match cnt >> 14 {
                0 => (128, 128),
                1 => (256, 256),
                2 => (512, 256),
                _ => (512, 512),
            };
            let base = ((cnt >> 8) & 0x1F) * 0x4000;
            let direct = cnt & 4 != 0;
            for o in out.iter_mut() {
                let mut tx = cx >> 8;
                let mut ty = cy >> 8;
                cx += pa;
                cy += pc;
                if wrap {
                    tx &= w - 1;
                    ty &= h - 1;
                } else if tx < 0 || ty < 0 || tx >= w || ty >= h {
                    continue;
                }
                let idx = (ty * w + tx) as u32;
                if direct {
                    let c = self.vram.read16(reg, base + idx * 2);
                    if c & 0x8000 != 0 {
                        *o = c & 0x7FFF;
                    }
                } else {
                    let c = self.vram.read8(reg, base + idx) as usize;
                    if c != 0 {
                        *o = self.pal(e, c);
                    }
                }
            }
        }
        self.gpu.eng[e].bg[i] = out;
    }

    /// Mode 6: one 512x1024 or 1024x512 256-color bitmap.
    fn bg_large(&mut self, e: usize, i: usize) {
        let cnt = self.regs(e).r16(0x08 + i * 2);
        let (w, h) = if cnt & 0x4000 != 0 { (1024, 512) } else { (512, 1024) };
        let wrap = cnt & 0x2000 != 0;
        let (mut cx, mut cy, pa, pc) = self.affine_coords(e, i);
        let mut out = [TRANSPARENT; W];
        for o in out.iter_mut() {
            let mut tx = cx >> 8;
            let mut ty = cy >> 8;
            cx += pa;
            cy += pc;
            if wrap {
                tx &= w - 1;
                ty &= h - 1;
            } else if tx < 0 || ty < 0 || tx >= w || ty >= h {
                continue;
            }
            let c = self.vram.read8(R_ABG, (ty * w + tx) as u32) as usize;
            if c != 0 {
                *o = self.pal(e, c);
            }
        }
        self.gpu.eng[e].bg[i] = out;
    }

    fn render_obj(&mut self, e: usize, y: usize, dispcnt: u32) {
        let reg = if e == 0 { R_AOBJ } else { R_BOBJ };
        let oam_base = e * 0x400;
        let ext = dispcnt & (1 << 31) != 0;
        let map1d = dispcnt & 0x10 != 0;
        let boundary = 32u32 << ((dispcnt >> 20) & 3);
        let bmp_1d = dispcnt & 0x40 != 0;
        let bmp_boundary = 128u32 << ((dispcnt >> 22) & 1);
        let bmp_wide = dispcnt & 0x20 != 0;
        let oam = |a: usize| -> u32 { u16::from_le_bytes([self.oam[oam_base + a], self.oam[oam_base + a + 1]]) as u32 };
        let mut buf = [TRANSPARENT; W];
        let mut prio = [4u8; W];
        let mut flags = [0u8; W];
        for n in 0..128 {
            let a0 = oam(n * 8);
            let a1 = oam(n * 8 + 2);
            let a2 = oam(n * 8 + 4);
            let affine = a0 & 0x100 != 0;
            if !affine && a0 & 0x200 != 0 {
                continue;
            }
            let shape = (a0 >> 14) as usize;
            if shape == 3 {
                continue;
            }
            let (w, h) = OBJ_SIZE[shape][(a1 >> 14) as usize];
            let double = affine && a0 & 0x200 != 0;
            let (bw, bh) = if double { (w * 2, h * 2) } else { (w, h) };
            let oy = a0 & 0xFF;
            let ly = (y as u32).wrapping_sub(oy) & 0xFF;
            if ly >= bh {
                continue;
            }
            let ox = a1 & 0x1FF;
            let ox = if ox >= 256 { ox as i32 - 512 } else { ox as i32 };
            let mode = (a0 >> 10) & 3;
            let bpp8 = a0 & 0x2000 != 0;
            let tile = a2 & 0x3FF;
            let p = ((a2 >> 10) & 3) as u8;
            let palno = a2 >> 12;
            let (pa, pb, pc, pd) = if affine {
                let g = ((a1 >> 9) & 0x1F) as usize * 32;
                (oam(g + 6) as i16 as i32, oam(g + 14) as i16 as i32, oam(g + 22) as i16 as i32, oam(g + 30) as i16 as i32)
            } else {
                (0x100, 0, 0, 0x100)
            };
            let hflip = !affine && a1 & 0x1000 != 0;
            let vflip = !affine && a1 & 0x2000 != 0;
            for bx in 0..bw as i32 {
                let sx = ox + bx;
                if !(0..W as i32).contains(&sx) {
                    continue;
                }
                let sx = sx as usize;
                // Texture coordinates within the sprite.
                let (tx, ty) = if affine {
                    let cx = bx - bw as i32 / 2;
                    let cy = ly as i32 - bh as i32 / 2;
                    let tx = ((pa * cx + pb * cy) >> 8) + w as i32 / 2;
                    let ty = ((pc * cx + pd * cy) >> 8) + h as i32 / 2;
                    if tx < 0 || ty < 0 || tx >= w as i32 || ty >= h as i32 {
                        continue;
                    }
                    (tx as u32, ty as u32)
                } else {
                    let tx = if hflip { w - 1 - bx as u32 } else { bx as u32 };
                    let ty = if vflip { h - 1 - ly } else { ly };
                    (tx, ty)
                };
                let color = if mode == 3 {
                    // Bitmap sprite.
                    let addr = if bmp_1d {
                        tile * bmp_boundary + (ty * w + tx) * 2
                    } else if bmp_wide {
                        ((tile & 0x1F) * 0x10 + (tile & !0x1F) * 0x80) + (ty * 256 + tx) * 2
                    } else {
                        ((tile & 0x0F) * 0x10 + (tile & !0x0F) * 0x80) + (ty * 128 + tx) * 2
                    };
                    let c = self.vram.read16(reg, addr);
                    if c & 0x8000 == 0 {
                        continue;
                    }
                    c & 0x7FFF
                } else {
                    let (col, row) = (tx >> 3, ty >> 3);
                    let tile_addr = if map1d {
                        tile * boundary + (row * (w >> 3) + col) * if bpp8 { 64 } else { 32 }
                    } else if bpp8 {
                        ((tile & !1) + row * 32 + col * 2) * 32
                    } else {
                        (tile + row * 32 + col) * 32
                    };
                    let (px, py) = (tx & 7, ty & 7);
                    let c = if bpp8 {
                        self.vram.read8(reg, tile_addr + py * 8 + px) as u32
                    } else {
                        let b = self.vram.read8(reg, tile_addr + py * 4 + (px >> 1)) as u32;
                        (b >> ((px & 1) * 4)) & 0xF
                    };
                    if c == 0 {
                        continue;
                    }
                    if mode == 2 {
                        flags[sx] |= OBJ_WIN;
                        continue;
                    }
                    if bpp8 {
                        if ext {
                            self.ext_pal(e, true, 0, palno * 256 + c)
                        } else {
                            self.pal(e, 256 + c as usize)
                        }
                    } else {
                        self.pal(e, 256 + (palno * 16 + c) as usize)
                    }
                };
                if mode == 2 {
                    flags[sx] |= OBJ_WIN;
                    continue;
                }
                if p < prio[sx] || buf[sx] == TRANSPARENT {
                    if buf[sx] == TRANSPARENT || p < prio[sx] {
                        buf[sx] = color;
                        prio[sx] = p;
                        flags[sx] = (flags[sx] & OBJ_WIN) | if mode == 1 { OBJ_SEMI } else { 0 };
                    }
                }
            }
        }
        let eng = &mut self.gpu.eng[e];
        eng.obj = buf;
        eng.obj_prio = prio;
        eng.obj_flags = flags;
    }

    fn compose(&mut self, e: usize, y: usize, dispcnt: u32) {
        let r = self.regs(e);
        let bgcnt = [r.r16(0x08), r.r16(0x0A), r.r16(0x0C), r.r16(0x0E)];
        let bldcnt = r.r16(0x50);
        let bldalpha = r.r16(0x52);
        let bldy = (r.r16(0x54) & 0x1F).min(16);
        let eva = (bldalpha & 0x1F).min(16);
        let evb = ((bldalpha >> 8) & 0x1F).min(16);
        let effect = (bldcnt >> 6) & 3;
        // Windows: per-pixel enable mask (bits 0-3 BG, 4 OBJ, 5 effects).
        let any_win = dispcnt & 0xE000 != 0;
        let mut win = [0x3Fu8; W];
        if any_win {
            let winin = r.r16(0x48);
            let winout = r.r16(0x4A);
            win = [(winout & 0x3F) as u8; W];
            if dispcnt & 0x8000 != 0 {
                for x in 0..W {
                    if self.gpu.eng[e].obj_flags[x] & OBJ_WIN != 0 {
                        win[x] = ((winout >> 8) & 0x3F) as u8;
                    }
                }
            }
            for k in (0..2).rev() {
                if dispcnt & (0x2000 << k) == 0 {
                    continue;
                }
                let h = r.r16(0x40 + k * 2);
                let v = r.r16(0x44 + k * 2);
                let (x1, x2) = ((h >> 8) as usize, (h & 0xFF) as usize);
                let (y1, y2) = ((v >> 8) as usize, (v & 0xFF) as usize);
                let in_y = if y1 <= y2 { y >= y1 && y < y2 } else { y >= y1 || y < y2 };
                if !in_y {
                    continue;
                }
                let bits = ((winin >> (k * 8)) & 0x3F) as u8;
                for (x, w) in win.iter_mut().enumerate() {
                    let in_x = if x1 <= x2 { x >= x1 && x < x2 } else { x >= x1 || x < x2 };
                    if in_x {
                        *w = bits;
                    }
                }
            }
        }
        let backdrop = self.pal(e, 0);
        // BGs in drawing order: by priority, then index.
        let mut order = [0usize, 1, 2, 3];
        order.sort_by_key(|&i| ((bgcnt[i] & 3) as usize, i));
        let eng = &self.gpu.eng[e];
        let mut line = [0u16; W];
        for x in 0..W {
            let w = win[x];
            // Top two layers: (color, layer id 0-3 BG, 4 OBJ, 5 backdrop).
            let mut top = (backdrop, 5u8);
            let mut bot = (backdrop, 5u8);
            let mut found = 0;
            let obj_c = eng.obj[x];
            let obj_ok = obj_c != TRANSPARENT && w & 0x10 != 0;
            let obj_p = eng.obj_prio[x] as u32;
            let mut obj_done = !obj_ok;
            for &i in &order {
                let p = bgcnt[i] & 3;
                if !obj_done && obj_p <= p {
                    if found == 0 {
                        top = (obj_c, 4);
                    } else {
                        bot = (obj_c, 4);
                    }
                    found += 1;
                    obj_done = true;
                    if found == 2 {
                        break;
                    }
                }
                let c = eng.bg[i][x];
                if c != TRANSPARENT && w & (1 << i) != 0 {
                    if found == 0 {
                        top = (c, i as u8);
                    } else {
                        bot = (c, i as u8);
                    }
                    found += 1;
                    if found == 2 {
                        break;
                    }
                }
            }
            if found < 2 && !obj_done {
                if found == 0 {
                    top = (obj_c, 4);
                } else {
                    bot = (obj_c, 4);
                }
            }
            let mut c = top.0;
            let semi = top.1 == 4 && eng.obj_flags[x] & OBJ_SEMI != 0;
            let first = bldcnt & (1 << top.1) != 0;
            let second = bldcnt & (1 << (8 + bot.1)) != 0;
            let is3d = top.1 == 0 && e == 0 && dispcnt & 8 != 0;
            if is3d && second && eng.bg0a[x] < 31 {
                let a = eng.bg0a[x] as u32;
                c = blend32(top.0, bot.0, a + 1, 31 - a);
            } else if semi && second {
                c = blend(top.0, bot.0, eva, evb);
            } else if w & 0x20 != 0 && first {
                match effect {
                    1 if second => c = blend(top.0, bot.0, eva, evb),
                    2 => c = brighten(c, bldy),
                    3 => c = darken(c, bldy),
                    _ => {}
                }
            }
            line[x] = c;
        }
        self.gpu.eng[e].line = line;
    }

    fn master_bright(&mut self, e: usize) {
        let v = self.regs(e).r16(0x6C);
        let f = (v & 0x1F).min(16);
        if f == 0 {
            return;
        }
        let line = &mut self.gpu.eng[e].line;
        match v >> 14 {
            1 => line.iter_mut().for_each(|c| *c = brighten(*c, f)),
            2 => line.iter_mut().for_each(|c| *c = darken(*c, f)),
            _ => {}
        }
    }
}
