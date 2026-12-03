// The 3D rasterizer: draws the swapped polygon list into a 256x192 color,
// alpha and depth buffer that engine A shows as BG0.
//
// Scanline polygon fill with perspective-correct colors and texture
// coordinates, all seven texture formats, modulate/decal/toon/highlight/
// shadow polygon modes, alpha test and blending, translucent polygon IDs,
// Z or W depth buffering, edge marking and fog. Anti-aliasing and the rear
// plane bitmap aren't done.

use crate::gx::{Poly, MAX_POLYS};
use crate::sys::Sys;
use crate::vram::{R_TEX, R_TEXPAL};

pub const W: usize = 256;
pub const H: usize = 192;

const A_EDGE: u32 = 1 << 16;
const A_FOG: u32 = 1 << 17;
const A_TRANS: u32 = 1 << 18;
const A_STENCIL: u32 = 1 << 19;

pub struct R3d {
    /// BGR555 per pixel.
    pub color: [u16; W * H],
    /// 0..31 (0 = nothing drawn).
    pub alpha: [u8; W * H],
    depth: [u32; W * H],
    /// Opaque polygon ID (bits 0-5), translucent polygon ID (bits 8-13), flags.
    attr: [u32; W * H],
    order: [u16; MAX_POLYS],
}

/// Texture memory as it's mapped this frame: 16 KB pages into VRAM.
struct TexMem<'a> {
    mem: &'a [u8],
    tex: [u32; 32],
    pal: [u32; 6],
}

impl TexMem<'_> {
    #[inline(always)]
    fn t8(&self, a: u32) -> u32 {
        let o = self.tex[((a >> 14) & 31) as usize];
        if o == u32::MAX {
            0
        } else {
            self.mem[(o + (a & 0x3FFF)) as usize] as u32
        }
    }
    #[inline(always)]
    fn t16(&self, a: u32) -> u32 {
        self.t8(a) | self.t8(a + 1) << 8
    }
    #[inline(always)]
    fn p16(&self, a: u32) -> u32 {
        let page = ((a >> 14) as usize).min(5);
        let o = self.pal[page];
        if o == u32::MAX {
            0
        } else {
            let i = (o + (a & 0x3FFE)) as usize;
            (self.mem[i] as u32 | (self.mem[i + 1] as u32) << 8) & 0x7FFF
        }
    }
}

struct Tex {
    fmt: u32,
    base: u32,
    pbase: u32,
    w: i32,
    h: i32,
    rep_s: bool,
    rep_t: bool,
    flip_s: bool,
    flip_t: bool,
    c0_trans: bool,
}

#[inline(always)]
fn wrap(v: i32, size: i32, rep: bool, flip: bool) -> i32 {
    if rep {
        if flip && v & size != 0 {
            size - 1 - (v & (size - 1))
        } else {
            v & (size - 1)
        }
    } else {
        v.clamp(0, size - 1)
    }
}

#[inline(always)]
fn mix(c0: u32, c1: u32, w0: u32, w1: u32, d: u32) -> u32 {
    let ch = |s: u32| (((c0 >> s) & 31) * w0 + ((c1 >> s) & 31) * w1) / d;
    ch(0) | ch(5) << 5 | ch(10) << 10
}

impl Tex {
    /// (color, alpha 0..31).
    #[inline(always)]
    fn sample(&self, m: &TexMem, s: i32, t: i32) -> (u32, u32) {
        let s = wrap(s, self.w, self.rep_s, self.flip_s);
        let t = wrap(t, self.h, self.rep_t, self.flip_t);
        let i = (t * self.w + s) as u32;
        match self.fmt {
            1 => {
                let b = m.t8(self.base + i);
                let a = b >> 5;
                (m.p16(self.pbase * 16 + (b & 31) * 2), a * 4 + a / 2)
            }
            2 => {
                let b = (m.t8(self.base + i / 4) >> ((i & 3) * 2)) & 3;
                if b == 0 && self.c0_trans {
                    return (0, 0);
                }
                (m.p16(self.pbase * 8 + b * 2), 31)
            }
            3 => {
                let b = (m.t8(self.base + i / 2) >> ((i & 1) * 4)) & 15;
                if b == 0 && self.c0_trans {
                    return (0, 0);
                }
                (m.p16(self.pbase * 16 + b * 2), 31)
            }
            4 => {
                let b = m.t8(self.base + i);
                if b == 0 && self.c0_trans {
                    return (0, 0);
                }
                (m.p16(self.pbase * 16 + b * 2), 31)
            }
            5 => {
                let block = (t as u32 >> 2) * (self.w as u32 >> 2) + (s as u32 >> 2);
                let a = self.base + block * 4;
                let bits = (m.t8(a + (t as u32 & 3)) >> ((s as u32 & 3) * 2)) & 3;
                let slot = a & 0x6_0000;
                let info_a = 0x2_0000 + if slot == 0x4_0000 { 0x1_0000 } else { 0 } + (a & 0x1_FFFF) / 2;
                let info = m.t16(info_a);
                let pa = self.pbase * 16 + (info & 0x3FFF) * 4;
                let mode = info >> 14;
                match (bits, mode) {
                    (0, _) => (m.p16(pa), 31),
                    (1, _) => (m.p16(pa + 2), 31),
                    (2, 0) | (2, 2) => (m.p16(pa + 4), 31),
                    (3, 2) => (m.p16(pa + 6), 31),
                    (3, 0) | (3, 1) => (0, 0),
                    (2, 1) => (mix(m.p16(pa), m.p16(pa + 2), 1, 1, 2), 31),
                    (2, _) => (mix(m.p16(pa), m.p16(pa + 2), 5, 3, 8), 31),
                    _ => (mix(m.p16(pa), m.p16(pa + 2), 3, 5, 8), 31),
                }
            }
            6 => {
                let b = m.t8(self.base + i);
                (m.p16(self.pbase * 16 + (b & 7) * 2), b >> 3)
            }
            _ => {
                let c = m.t16(self.base + i * 2);
                (c & 0x7FFF, if c & 0x8000 != 0 { 31 } else { 0 })
            }
        }
    }
}

/// Values interpolated across a polygon, divided by w (except z).
#[derive(Clone, Copy, Default)]
struct Edge {
    x: f32,
    iw: f32,
    z: f32,
    r: f32,
    g: f32,
    b: f32,
    s: f32,
    t: f32,
}

impl Edge {
    #[inline(always)]
    fn lerp(a: &Edge, b: &Edge, f: f32) -> Edge {
        Edge {
            x: a.x + (b.x - a.x) * f,
            iw: a.iw + (b.iw - a.iw) * f,
            z: a.z + (b.z - a.z) * f,
            r: a.r + (b.r - a.r) * f,
            g: a.g + (b.g - a.g) * f,
            b: a.b + (b.b - a.b) * f,
            s: a.s + (b.s - a.s) * f,
            t: a.t + (b.t - a.t) * f,
        }
    }
}

#[inline(always)]
fn c5(c: u32, s: u32) -> u32 {
    (c >> s) & 31
}

impl Sys {
    pub fn render_3d(&mut self) {
        let _p = crate::prof::time(4);
        self.gx.render_dirty = false;
        let disp = u16::from_le_bytes([self.io9[0x60], self.io9[0x61]]) as u32;
        let r16 = |io: &[u8], a: usize| u16::from_le_bytes([io[a], io[a + 1]]) as u32;
        let io = &self.io9;
        let clear = r16(io, 0x350) | r16(io, 0x352) << 16;
        let clear_depth = r16(io, 0x354) & 0x7FFF;
        let mut toon = [0u32; 32];
        for i in 0..32 {
            toon[i] = r16(io, 0x380 + i * 2) & 0x7FFF;
        }
        let alpha_ref = r16(io, 0x340) & 31;
        let mut tm = TexMem { mem: &self.vram.mem, tex: [u32::MAX; 32], pal: [u32::MAX; 6] };
        for p in 0..32 {
            tm.tex[p] = self.vram.index(R_TEX, p as u32 * 0x4000).map(|i| i as u32).unwrap_or(u32::MAX);
        }
        for p in 0..6 {
            tm.pal[p] = self.vram.index(R_TEXPAL, p as u32 * 0x4000).map(|i| i as u32).unwrap_or(u32::MAX);
        }
        let r = &mut self.r3d;
        // Clear.
        let cc = (clear & 0x7FFF) as u16;
        let ca = ((clear >> 16) & 31) as u8;
        let cattr = ((clear >> 24) & 63) | if clear & 0x8000 != 0 { A_FOG } else { 0 };
        let cd = clear_depth * 0x200 + if clear_depth == 0x7FFF { 0x1FF } else { 0 };
        r.color.fill(cc);
        r.alpha.fill(ca);
        r.depth.fill(cd);
        r.attr.fill(cattr);

        let b = self.gx.build ^ 1;
        let n = self.gx.npolys[b];
        let polys = &self.gx.bufs[b];
        let wbuf = self.gx.render_param & 2 != 0;
        let manual = self.gx.render_param & 1 != 0;
        // Opaque polygons first, then translucent ones (sorted by Y unless manual).
        let mut k = 0;
        for i in 0..n {
            if !polys[i].trans {
                r.order[k] = i as u16;
                k += 1;
            }
        }
        let opaque = k;
        for i in 0..n {
            if polys[i].trans {
                r.order[k] = i as u16;
                k += 1;
            }
        }
        if !manual {
            r.order[opaque..k].sort_by_key(|&i| (polys[i as usize].ymax, polys[i as usize].ymin));
        }
        let ctx = Ctx { disp, toon, alpha_ref, wbuf };
        let mut last_mask = false;
        for j in 0..k {
            let p = &polys[r.order[j] as usize];
            let is_mask = (p.attr >> 4) & 3 == 3 && (p.attr >> 24) & 63 == 0;
            if is_mask && !last_mask {
                for a in r.attr.iter_mut() {
                    *a &= !A_STENCIL;
                }
            }
            last_mask = is_mask;
            draw_poly(r, &tm, p, &ctx);
        }
        if disp & 0x20 != 0 {
            let mut edge = [0u32; 8];
            for i in 0..8 {
                edge[i] = r16(&self.io9, 0x330 + i * 2) & 0x7FFF;
            }
            edge_mark(r, &edge, cattr & 63, cd);
        }
        if disp & 0x80 != 0 {
            let io = &self.io9;
            let fog_color = r16(io, 0x358) | r16(io, 0x35A) << 16;
            let fog_off = r16(io, 0x35C) & 0x7FFF;
            let mut table = [0u32; 32];
            for i in 0..32 {
                table[i] = io[0x360 + i] as u32 & 0x7F;
            }
            fog(r, disp, fog_color, fog_off, &table);
        }
    }
}

struct Ctx {
    disp: u32,
    toon: [u32; 32],
    alpha_ref: u32,
    wbuf: bool,
}

fn draw_poly(r: &mut R3d, tm: &TexMem, p: &Poly, ctx: &Ctx) {
    let n = p.n as usize;
    if n < 3 {
        return;
    }
    let attr = p.attr;
    let mode = (attr >> 4) & 3;
    let id = (attr >> 24) & 63;
    let palpha = (attr >> 16) & 31;
    let wire = palpha == 0;
    let palpha = if wire { 31 } else { palpha };
    let depth_eq = attr & (1 << 14) != 0;
    let trans_depth = attr & (1 << 11) != 0;
    let fog_on = attr & (1 << 15) != 0;
    let fmt = (p.tex >> 26) & 7;
    let textured = fmt != 0 && ctx.disp & 1 != 0;
    let tex = Tex {
        fmt,
        base: (p.tex & 0xFFFF) * 8,
        pbase: p.pltt,
        w: 8 << ((p.tex >> 20) & 7),
        h: 8 << ((p.tex >> 23) & 7),
        rep_s: p.tex & (1 << 16) != 0,
        rep_t: p.tex & (1 << 17) != 0,
        flip_s: p.tex & (1 << 18) != 0,
        flip_t: p.tex & (1 << 19) != 0,
        c0_trans: p.tex & (1 << 29) != 0,
    };
    let blend = ctx.disp & 8 != 0;
    let alpha_test = ctx.disp & 4 != 0;
    let highlight = ctx.disp & 2 != 0;

    let mut ev = [Edge::default(); 10];
    for i in 0..n {
        let v = &p.v[i];
        let iw = 1.0 / v.w;
        ev[i] = Edge { x: v.x, iw, z: v.z, r: v.c[0] * iw, g: v.c[1] * iw, b: v.c[2] * iw, s: v.s * iw, t: v.t * iw };
    }
    let y0 = p.ymin.max(0);
    let y1 = p.ymax.min(H as i32);
    let single_line = p.ymin == p.ymax;
    for y in y0..y1.max(y0 + single_line as i32) {
        if y >= H as i32 {
            break;
        }
        let yc = y as f32 + 0.5;
        let mut l: Option<Edge> = None;
        let mut rr: Option<Edge> = None;
        for i in 0..n {
            let a = &p.v[i];
            let bv = &p.v[(i + 1) % n];
            let (ya, yb) = (a.y, bv.y);
            let hit = if single_line { true } else { (ya <= yc && yc < yb) || (yb <= yc && yc < ya) };
            if !hit {
                continue;
            }
            let e = if ya == yb {
                // Flat (single-line polygon): both ends.
                for e in [ev[i], ev[(i + 1) % n]] {
                    if l.map_or(true, |le| e.x < le.x) {
                        l = Some(e);
                    }
                    if rr.map_or(true, |re| e.x > re.x) {
                        rr = Some(e);
                    }
                }
                continue;
            } else {
                let f = (yc - ya) / (yb - ya);
                Edge::lerp(&ev[i], &ev[(i + 1) % n], f)
            };
            if l.map_or(true, |le| e.x < le.x) {
                l = Some(e);
            }
            if rr.map_or(true, |re| e.x > re.x) {
                rr = Some(e);
            }
        }
        let (Some(le), Some(re)) = (l, rr) else { continue };
        let xs = (le.x - 0.5).ceil().max(0.0) as i32;
        let mut xe = (re.x - 0.5).ceil() as i32;
        if xe <= xs {
            xe = xs + 1; // at least one pixel for slivers
        }
        let xe = xe.min(W as i32);
        if xs >= xe {
            continue;
        }
        let span = (re.x - le.x).max(1e-6);
        let edge_row = y == y0 || y == y1 - 1;
        for x in xs..xe {
            let f = ((x as f32 + 0.5 - le.x) / span).clamp(0.0, 1.0);
            let e = Edge::lerp(&le, &re, f);
            let is_edge = edge_row || x == xs || x == xe - 1;
            if wire && !is_edge {
                continue;
            }
            let i = y as usize * W + x as usize;
            let w = 1.0 / e.iw;
            let depth = if ctx.wbuf {
                ((w * 4096.0) as u32).min(0xFF_FFFF)
            } else {
                ((e.z * 16384.0 + 16383.0) * 512.0).clamp(0.0, 16777215.0) as u32
            };
            let dst_depth = r.depth[i];
            let pass = if depth_eq { (depth as i32 - dst_depth as i32).abs() <= 0x200 } else { depth < dst_depth };
            let dattr = r.attr[i];
            if mode == 3 {
                if id == 0 {
                    // Shadow mask: mark where the shadow volume is behind what's drawn.
                    if !pass {
                        r.attr[i] = dattr | A_STENCIL;
                    }
                    continue;
                }
                if dattr & A_STENCIL == 0 || (dattr & 63) == id {
                    continue;
                }
                r.attr[i] = dattr & !A_STENCIL;
            }
            if !pass {
                continue;
            }
            let vr = (e.r * w).clamp(0.0, 31.0) as u32;
            let vg = (e.g * w).clamp(0.0, 31.0) as u32;
            let vb = (e.b * w).clamp(0.0, 31.0) as u32;
            let (mut cr, mut cg, mut cb, ca);
            let (vr, vg, vb) = if mode == 2 {
                let t = ctx.toon[vr as usize];
                if highlight {
                    (vr, vg, vb)
                } else {
                    (c5(t, 0), c5(t, 5), c5(t, 10))
                }
            } else {
                (vr, vg, vb)
            };
            if textured {
                let s = (e.s * w) as i32 >> 4;
                let t = (e.t * w) as i32 >> 4;
                let (tc, ta) = tex.sample(tm, s, t);
                let (tr, tg, tb) = (c5(tc, 0), c5(tc, 5), c5(tc, 10));
                if mode == 1 {
                    match ta {
                        0 => {
                            cr = vr;
                            cg = vg;
                            cb = vb;
                        }
                        31 => {
                            cr = tr;
                            cg = tg;
                            cb = tb;
                        }
                        _ => {
                            cr = (tr * ta + vr * (31 - ta)) >> 5;
                            cg = (tg * ta + vg * (31 - ta)) >> 5;
                            cb = (tb * ta + vb * (31 - ta)) >> 5;
                        }
                    }
                    ca = palpha;
                } else {
                    cr = ((tr + 1) * (vr + 1) - 1) >> 5;
                    cg = ((tg + 1) * (vg + 1) - 1) >> 5;
                    cb = ((tb + 1) * (vb + 1) - 1) >> 5;
                    ca = ((ta + 1) * (palpha + 1) - 1) >> 5;
                }
            } else {
                cr = vr;
                cg = vg;
                cb = vb;
                ca = palpha;
            }
            if mode == 2 && highlight {
                let t = ctx.toon[(e.r * w).clamp(0.0, 31.0) as usize];
                cr = (cr + c5(t, 0)).min(31);
                cg = (cg + c5(t, 5)).min(31);
                cb = (cb + c5(t, 10)).min(31);
            }
            if ca == 0 || (alpha_test && ca <= ctx.alpha_ref) {
                continue;
            }
            let trans = ca < 31 || p.trans;
            if trans {
                if dattr & A_TRANS != 0 && (dattr >> 8) & 63 == id {
                    continue;
                }
                let da = r.alpha[i] as u32;
                let mut out_a = ca;
                if blend && da != 0 && ca < 31 {
                    let dc = r.color[i] as u32;
                    cr = (cr * (ca + 1) + c5(dc, 0) * (31 - ca)) >> 5;
                    cg = (cg * (ca + 1) + c5(dc, 5) * (31 - ca)) >> 5;
                    cb = (cb * (ca + 1) + c5(dc, 10) * (31 - ca)) >> 5;
                    out_a = ca.max(da);
                }
                r.color[i] = (cr | cg << 5 | cb << 10) as u16;
                r.alpha[i] = out_a as u8;
                if trans_depth {
                    r.depth[i] = depth;
                }
                let fog = if dattr & A_FOG != 0 && fog_on { A_FOG } else { 0 };
                r.attr[i] = (dattr & (63 | A_EDGE | A_STENCIL)) | id << 8 | A_TRANS | fog;
            } else {
                r.color[i] = (cr | cg << 5 | cb << 10) as u16;
                r.alpha[i] = 31;
                r.depth[i] = depth;
                r.attr[i] = id | if fog_on { A_FOG } else { 0 } | if is_edge { A_EDGE } else { 0 };
            }
        }
    }
}

fn edge_mark(r: &mut R3d, colors: &[u32; 8], clear_id: u32, clear_depth: u32) {
    let id_at = |r: &R3d, x: i32, y: i32| -> (u32, u32) {
        if x < 0 || y < 0 || x >= W as i32 || y >= H as i32 {
            (clear_id, clear_depth)
        } else {
            let i = y as usize * W + x as usize;
            (r.attr[i] & 63, r.depth[i])
        }
    };
    for y in 0..H as i32 {
        for x in 0..W as i32 {
            let i = y as usize * W + x as usize;
            let a = r.attr[i];
            if a & A_EDGE == 0 {
                continue;
            }
            let id = a & 63;
            let d = r.depth[i];
            let mut mark = false;
            for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                let (nid, nd) = id_at(r, x + dx, y + dy);
                if nid != id && d < nd {
                    mark = true;
                    break;
                }
            }
            if mark {
                r.color[i] = colors[(id >> 3) as usize] as u16;
            }
        }
    }
}

fn fog(r: &mut R3d, disp: u32, color: u32, offset: u32, table: &[u32; 32]) {
    let shift = (disp >> 8) & 15;
    let step = (0x400 >> shift).max(1) as u32;
    let alpha_only = disp & 0x40 != 0;
    let fa = (color >> 16) & 31;
    for i in 0..W * H {
        if r.attr[i] & A_FOG == 0 {
            continue;
        }
        let d = r.depth[i] >> 9;
        let den = if d < offset {
            table[0]
        } else {
            let k = (d - offset) / step;
            if k >= 31 {
                table[31]
            } else {
                let f = (d - offset) % step;
                (table[k as usize] * (step - f) + table[k as usize + 1] * f) / step
            }
        };
        let den = if den >= 127 { 128 } else { den };
        let c = r.color[i] as u32;
        if !alpha_only {
            let ch = |s: u32| (c5(color, s) * den + c5(c, s) * (128 - den)) >> 7;
            r.color[i] = (ch(0) | ch(5) << 5 | ch(10) << 10) as u16;
        }
        let a = r.alpha[i] as u32;
        r.alpha[i] = ((fa * den + a * (128 - den)) >> 7) as u8;
    }
}
