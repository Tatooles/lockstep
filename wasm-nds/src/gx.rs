// The 3D geometry engine: command FIFO and ports, matrix stacks, lighting,
// texture coordinate transforms, primitive assembly, clipping, culling and
// viewport projection into polygon lists for the rasterizer (r3d.rs).
//
// Commands run as soon as they're complete (the engine is infinitely fast),
// so the FIFO is empty except after SWAP_BUFFERS: from then until VBlank the
// real engine stalls, so commands are queued and replayed after the swap.
//
// Everything here is plain data: Sys is built zeroed.

use crate::sys::{Sys, ARM9, IRQ_GXFIFO};

pub type Mtx = [i32; 16];
const IDENT: Mtx = [4096, 0, 0, 0, 0, 4096, 0, 0, 0, 0, 4096, 0, 0, 0, 0, 4096];

pub const MAX_POLYS: usize = 2048;
pub const MAX_VERTS: usize = 6144;
const QUEUE: usize = 0x4_0000;
pub const MAX_PV: usize = 10;

/// A vertex in clip space.
#[derive(Clone, Copy, Default)]
pub struct Vtx {
    pub p: [i32; 4],
    pub c: [u8; 3],
    pub s: i32,
    pub t: i32,
}

/// A vertex after projection: screen position, depth inputs, attributes.
#[derive(Clone, Copy, Default)]
pub struct SVtx {
    pub x: f32,
    pub y: f32,
    /// z/w, -1..1.
    pub z: f32,
    /// Clip w (1.0 = 4096).
    pub w: f32,
    pub c: [f32; 3],
    pub s: f32,
    pub t: f32,
}

#[derive(Clone, Copy)]
pub struct Poly {
    pub v: [SVtx; MAX_PV],
    pub n: u8,
    pub trans: bool,
    pub attr: u32,
    pub tex: u32,
    pub pltt: u32,
    pub ymin: i32,
    pub ymax: i32,
}

pub struct Gx {
    // decoder
    pk: u32,
    cur: u8,
    need: u8,
    got: u8,
    port: bool,
    params: [u32; 32],
    // commands held while a swap is pending: header (cmd | n << 8), params
    q: [u32; QUEUE],
    q_head: usize,
    q_len: usize,
    pub q_cmds: u32,
    pub swap_pending: bool,
    swap_param: u32,
    // matrices
    mode: u8,
    proj: Mtx,
    proj_st: Mtx,
    proj_sp: u8,
    pos: Mtx,
    vec: Mtx,
    pos_st: [Mtx; 32],
    vec_st: [Mtx; 32],
    pos_sp: u8,
    tex: Mtx,
    tex_st: Mtx,
    clip: Mtx,
    clip_dirty: bool,
    stack_err: bool,
    // vertex state
    color: [u8; 3],
    raw_s: i32,
    raw_t: i32,
    s: i32,
    t: i32,
    vtx: [i16; 3],
    attr_next: u32,
    attr: u32,
    teximg: u32,
    pltt: u32,
    dif: [i32; 3],
    amb: [i32; 3],
    spe: [i32; 3],
    emi: [i32; 3],
    shin_en: bool,
    shin: [u8; 128],
    light_vec: [[i32; 3]; 4],
    light_col: [[i32; 3]; 4],
    prim: u8,
    nv: u8,
    strip: [Vtx; 4],
    odd: bool,
    viewport: [i32; 4],
    box_result: bool,
    pos_result: [i32; 4],
    vec_result: [i16; 3],
    // polygon lists: bufs[build] is being filled, bufs[build ^ 1] is drawn
    pub bufs: [[Poly; MAX_POLYS]; 2],
    pub npolys: [usize; 2],
    pub build: usize,
    nverts: usize,
    pub render_param: u32,
    pub render_dirty: bool,
}

const fn nparams() -> [u8; 256] {
    let mut t = [0u8; 256];
    t[0x10] = 1;
    t[0x12] = 1;
    t[0x13] = 1;
    t[0x14] = 1;
    t[0x16] = 16;
    t[0x17] = 12;
    t[0x18] = 16;
    t[0x19] = 12;
    t[0x1A] = 9;
    t[0x1B] = 3;
    t[0x1C] = 3;
    t[0x20] = 1;
    t[0x21] = 1;
    t[0x22] = 1;
    t[0x23] = 2;
    t[0x24] = 1;
    t[0x25] = 1;
    t[0x26] = 1;
    t[0x27] = 1;
    t[0x28] = 1;
    t[0x29] = 1;
    t[0x2A] = 1;
    t[0x2B] = 1;
    t[0x30] = 1;
    t[0x31] = 1;
    t[0x32] = 1;
    t[0x33] = 1;
    t[0x34] = 32;
    t[0x40] = 1;
    t[0x50] = 1;
    t[0x60] = 1;
    t[0x70] = 3;
    t[0x71] = 2;
    t[0x72] = 1;
    t
}
const NPARAMS: [u8; 256] = nparams();

#[inline(always)]
fn sext(v: u32, bits: u32) -> i32 {
    ((v << (32 - bits)) as i32) >> (32 - bits)
}

fn mul(a: &Mtx, b: &Mtx) -> Mtx {
    let mut r = [0i32; 16];
    for i in 0..4 {
        for j in 0..4 {
            let mut s = 0i64;
            for k in 0..4 {
                s += a[i * 4 + k] as i64 * b[k * 4 + j] as i64;
            }
            r[i * 4 + j] = (s >> 12) as i32;
        }
    }
    r
}

fn rgb5(v: u32) -> [i32; 3] {
    [(v & 31) as i32, ((v >> 5) & 31) as i32, ((v >> 10) & 31) as i32]
}

impl Gx {
    pub fn reset(&mut self) {
        self.proj = IDENT;
        self.pos = IDENT;
        self.vec = IDENT;
        self.tex = IDENT;
        self.clip = IDENT;
        self.viewport = [0, 0, 255, 191];
    }

    fn update_clip(&mut self) {
        if self.clip_dirty {
            self.clip = mul(&self.pos, &self.proj);
            self.clip_dirty = false;
        }
    }

    fn transform(&mut self, x: i32, y: i32, z: i32) -> [i32; 4] {
        self.update_clip();
        let m = &self.clip;
        let mut r = [0i32; 4];
        for i in 0..4 {
            r[i] = ((x as i64 * m[i] as i64 + y as i64 * m[4 + i] as i64 + z as i64 * m[8 + i] as i64 + 4096 * m[12 + i] as i64) >> 12) as i32;
        }
        r
    }

    fn texmode(&self) -> u32 {
        self.teximg >> 30
    }

    fn load(&mut self, m: Mtx) {
        match self.mode {
            0 => self.proj = m,
            1 => self.pos = m,
            2 => {
                self.pos = m;
                self.vec = m;
            }
            _ => self.tex = m,
        }
        self.clip_dirty = true;
    }

    fn mult(&mut self, n: &Mtx) {
        match self.mode {
            0 => self.proj = mul(n, &self.proj),
            1 => self.pos = mul(n, &self.pos),
            2 => {
                self.pos = mul(n, &self.pos);
                self.vec = mul(n, &self.vec);
            }
            _ => self.tex = mul(n, &self.tex),
        }
        self.clip_dirty = true;
    }

    fn exec(&mut self, cmd: u8, p: &[u32]) {
        match cmd {
            0x10 => self.mode = (p[0] & 3) as u8,
            0x11 => match self.mode {
                0 => {
                    if self.proj_sp > 0 {
                        self.stack_err = true;
                    }
                    self.proj_st = self.proj;
                    self.proj_sp = 1;
                }
                3 => self.tex_st = self.tex,
                _ => {
                    if self.pos_sp > 30 {
                        self.stack_err = true;
                    }
                    let i = (self.pos_sp & 31) as usize;
                    self.pos_st[i] = self.pos;
                    self.vec_st[i] = self.vec;
                    self.pos_sp = (self.pos_sp + 1) & 63;
                }
            },
            0x12 => {
                match self.mode {
                    0 => {
                        if self.proj_sp == 0 {
                            self.stack_err = true;
                        }
                        self.proj_sp = 0;
                        self.proj = self.proj_st;
                    }
                    3 => self.tex = self.tex_st,
                    _ => {
                        let n = sext(p[0], 6);
                        self.pos_sp = ((self.pos_sp as i32 - n) & 63) as u8;
                        if self.pos_sp > 30 {
                            self.stack_err = true;
                        }
                        let i = (self.pos_sp & 31) as usize;
                        self.pos = self.pos_st[i];
                        self.vec = self.vec_st[i];
                    }
                }
                self.clip_dirty = true;
            }
            0x13 => match self.mode {
                0 => self.proj_st = self.proj,
                3 => self.tex_st = self.tex,
                _ => {
                    let i = (p[0] & 31) as usize;
                    if i == 31 {
                        self.stack_err = true;
                    }
                    self.pos_st[i] = self.pos;
                    self.vec_st[i] = self.vec;
                }
            },
            0x14 => {
                match self.mode {
                    0 => self.proj = self.proj_st,
                    3 => self.tex = self.tex_st,
                    _ => {
                        let i = (p[0] & 31) as usize;
                        if i == 31 {
                            self.stack_err = true;
                        }
                        self.pos = self.pos_st[i];
                        self.vec = self.vec_st[i];
                    }
                }
                self.clip_dirty = true;
            }
            0x15 => self.load(IDENT),
            0x16 => {
                let mut m = [0i32; 16];
                for i in 0..16 {
                    m[i] = p[i] as i32;
                }
                self.load(m);
            }
            0x17 => self.load(Self::m43(p)),
            0x18 => {
                let mut m = [0i32; 16];
                for i in 0..16 {
                    m[i] = p[i] as i32;
                }
                self.mult(&m);
            }
            0x19 => {
                let m = Self::m43(p);
                self.mult(&m);
            }
            0x1A => {
                let mut m = IDENT;
                for r in 0..3 {
                    for c in 0..3 {
                        m[r * 4 + c] = p[r * 3 + c] as i32;
                    }
                }
                self.mult(&m);
            }
            0x1B => {
                let s = [p[0] as i32, p[1] as i32, p[2] as i32];
                let m = match self.mode {
                    0 => &mut self.proj,
                    3 => &mut self.tex,
                    _ => &mut self.pos,
                };
                for r in 0..3 {
                    for c in 0..4 {
                        m[r * 4 + c] = ((m[r * 4 + c] as i64 * s[r] as i64) >> 12) as i32;
                    }
                }
                self.clip_dirty = true;
            }
            0x1C => {
                let v = [p[0] as i32 as i64, p[1] as i32 as i64, p[2] as i32 as i64];
                let tr = |m: &mut Mtx| {
                    for c in 0..4 {
                        m[12 + c] = m[12 + c].wrapping_add(((v[0] * m[c] as i64 + v[1] * m[4 + c] as i64 + v[2] * m[8 + c] as i64) >> 12) as i32);
                    }
                };
                match self.mode {
                    0 => tr(&mut self.proj),
                    1 => tr(&mut self.pos),
                    2 => {
                        tr(&mut self.pos);
                        tr(&mut self.vec);
                    }
                    _ => tr(&mut self.tex),
                }
                self.clip_dirty = true;
            }
            0x20 => {
                let c = rgb5(p[0]);
                self.color = [c[0] as u8, c[1] as u8, c[2] as u8];
            }
            0x21 => self.normal(p[0]),
            0x22 => {
                self.raw_s = sext(p[0], 16);
                self.raw_t = sext(p[0] >> 16, 16);
                if self.texmode() == 1 {
                    let m = &self.tex;
                    let (s, t) = (self.raw_s as i64, self.raw_t as i64);
                    self.s = ((s * m[0] as i64 + t * m[4] as i64 + m[8] as i64 + m[12] as i64) >> 12) as i32;
                    self.t = ((s * m[1] as i64 + t * m[5] as i64 + m[9] as i64 + m[13] as i64) >> 12) as i32;
                } else {
                    self.s = self.raw_s;
                    self.t = self.raw_t;
                }
            }
            0x23 => self.vertex(p[0] as i16, (p[0] >> 16) as i16, p[1] as i16),
            0x24 => self.vertex((sext(p[0], 10) << 6) as i16, (sext(p[0] >> 10, 10) << 6) as i16, (sext(p[0] >> 20, 10) << 6) as i16),
            0x25 => self.vertex(p[0] as i16, (p[0] >> 16) as i16, self.vtx[2]),
            0x26 => self.vertex(p[0] as i16, self.vtx[1], (p[0] >> 16) as i16),
            0x27 => self.vertex(self.vtx[0], p[0] as i16, (p[0] >> 16) as i16),
            0x28 => {
                let v = self.vtx;
                self.vertex(
                    v[0].wrapping_add(sext(p[0], 10) as i16),
                    v[1].wrapping_add(sext(p[0] >> 10, 10) as i16),
                    v[2].wrapping_add(sext(p[0] >> 20, 10) as i16),
                )
            }
            0x29 => self.attr_next = p[0],
            0x2A => self.teximg = p[0],
            0x2B => self.pltt = p[0] & 0x1FFF,
            0x30 => {
                self.dif = rgb5(p[0]);
                self.amb = rgb5(p[0] >> 16);
                if p[0] & 0x8000 != 0 {
                    self.color = [self.dif[0] as u8, self.dif[1] as u8, self.dif[2] as u8];
                }
            }
            0x31 => {
                self.spe = rgb5(p[0]);
                self.emi = rgb5(p[0] >> 16);
                self.shin_en = p[0] & 0x8000 != 0;
            }
            0x32 => {
                let l = [sext(p[0], 10) << 3, sext(p[0] >> 10, 10) << 3, sext(p[0] >> 20, 10) << 3];
                let m = &self.vec;
                let mut r = [0i32; 3];
                for i in 0..3 {
                    r[i] = ((l[0] as i64 * m[i] as i64 + l[1] as i64 * m[4 + i] as i64 + l[2] as i64 * m[8 + i] as i64) >> 12) as i32;
                }
                self.light_vec[(p[0] >> 30) as usize] = r;
            }
            0x33 => self.light_col[(p[0] >> 30) as usize] = rgb5(p[0]),
            0x34 => {
                for i in 0..32 {
                    self.shin[i * 4..i * 4 + 4].copy_from_slice(&p[i].to_le_bytes());
                }
            }
            0x40 => {
                self.prim = (p[0] & 3) as u8;
                self.nv = 0;
                self.odd = false;
                self.attr = self.attr_next;
            }
            0x41 => {}
            0x50 => {
                self.swap_pending = true;
                self.swap_param = p[0] & 3;
            }
            0x60 => {
                self.viewport = [(p[0] & 0xFF) as i32, ((p[0] >> 8) & 0xFF) as i32, ((p[0] >> 16) & 0xFF) as i32, (p[0] >> 24) as i32];
            }
            0x70 => self.box_test(p),
            0x71 => {
                self.vtx = [p[0] as i16, (p[0] >> 16) as i16, p[1] as i16];
                self.pos_result = self.transform(self.vtx[0] as i32, self.vtx[1] as i32, self.vtx[2] as i32);
            }
            0x72 => {
                let n = [sext(p[0], 10) << 3, sext(p[0] >> 10, 10) << 3, sext(p[0] >> 20, 10) << 3];
                let m = &self.vec;
                for i in 0..3 {
                    let v = ((n[0] as i64 * m[i] as i64 + n[1] as i64 * m[4 + i] as i64 + n[2] as i64 * m[8 + i] as i64) >> 12) as i32;
                    self.vec_result[i] = ((v << 16) >> 16) as i16;
                }
            }
            _ => {}
        }
    }

    fn m43(p: &[u32]) -> Mtx {
        let mut m = IDENT;
        for r in 0..4 {
            for c in 0..3 {
                m[r * 4 + c] = p[r * 3 + c] as i32;
            }
        }
        m
    }

    fn normal(&mut self, v: u32) {
        let n = [sext(v, 10) << 3, sext(v >> 10, 10) << 3, sext(v >> 20, 10) << 3];
        if self.texmode() == 2 {
            let m = &self.tex;
            let f = |a: usize, raw: i32| -> i32 {
                ((n[0] as i64 * m[a] as i64 + n[1] as i64 * m[4 + a] as i64 + n[2] as i64 * m[8 + a] as i64 + ((raw as i64) << 24)) >> 24) as i32
            };
            self.s = f(0, self.raw_s);
            self.t = f(1, self.raw_t);
        }
        let lights = self.attr & 15;
        if lights == 0 {
            return;
        }
        let m = &self.vec;
        let mut nt = [0i64; 3];
        for i in 0..3 {
            nt[i] = (n[0] as i64 * m[i] as i64 + n[1] as i64 * m[4 + i] as i64 + n[2] as i64 * m[8 + i] as i64) >> 12;
        }
        let mut c = [self.emi[0] as i64 * 4096, self.emi[1] as i64 * 4096, self.emi[2] as i64 * 4096];
        for i in 0..4 {
            if lights & (1 << i) == 0 {
                continue;
            }
            let l = self.light_vec[i];
            let dot = l[0] as i64 * nt[0] + l[1] as i64 * nt[1] + l[2] as i64 * nt[2];
            let diff = (-dot >> 12).clamp(0, 4096);
            // Half vector between the light and the line of sight (0, 0, -1).
            let h = [l[0] as i64 / 2, l[1] as i64 / 2, (l[2] as i64 - 4096) / 2];
            let hd = (-(h[0] * nt[0] + h[1] * nt[1] + h[2] * nt[2]) >> 12).clamp(0, 4096);
            let mut spec = ((2 * hd * hd) >> 12) - 4096;
            spec = spec.clamp(0, 4096);
            if self.shin_en {
                spec = self.shin[((spec >> 5) as usize).min(127)] as i64 * 16;
            }
            let lc = self.light_col[i];
            for k in 0..3 {
                c[k] += lc[k] as i64 * (self.spe[k] as i64 * spec + self.dif[k] as i64 * diff + self.amb[k] as i64 * 4096) / 31;
            }
        }
        for k in 0..3 {
            self.color[k] = (c[k] >> 12).clamp(0, 31) as u8;
        }
    }

    fn vertex(&mut self, x: i16, y: i16, z: i16) {
        self.vtx = [x, y, z];
        let p = self.transform(x as i32, y as i32, z as i32);
        if self.texmode() == 3 {
            let m = &self.tex;
            let f = |a: usize, raw: i32| -> i32 {
                ((x as i64 * m[a] as i64 + y as i64 * m[4 + a] as i64 + z as i64 * m[8 + a] as i64 + ((raw as i64) << 24)) >> 24) as i32
            };
            self.s = f(0, self.raw_s);
            self.t = f(1, self.raw_t);
        }
        let v = Vtx { p, c: self.color, s: self.s, t: self.t };
        let k = self.nv as usize;
        self.strip[k.min(3)] = v;
        self.nv += 1;
        match self.prim {
            0 => {
                if self.nv == 3 {
                    let s = self.strip;
                    self.polygon(&s[..3]);
                    self.nv = 0;
                }
            }
            1 => {
                if self.nv == 4 {
                    let s = self.strip;
                    self.polygon(&s[..4]);
                    self.nv = 0;
                }
            }
            2 => {
                if self.nv == 3 {
                    let s = self.strip;
                    if self.odd {
                        self.polygon(&[s[1], s[0], s[2]]);
                    } else {
                        self.polygon(&s[..3]);
                    }
                    self.odd = !self.odd;
                    self.strip[0] = s[1];
                    self.strip[1] = s[2];
                    self.nv = 2;
                }
            }
            _ => {
                if self.nv == 4 {
                    let s = self.strip;
                    self.polygon(&[s[0], s[1], s[3], s[2]]);
                    self.strip[0] = s[2];
                    self.strip[1] = s[3];
                    self.nv = 2;
                }
            }
        }
    }

    fn polygon(&mut self, vs: &[Vtx]) {
        let b = self.build;
        if self.npolys[b] >= MAX_POLYS || self.nverts + vs.len() > MAX_VERTS {
            return;
        }
        // Clip in homogeneous space (floats from here on).
        let mut a = [[0f32; 9]; MAX_PV + 2];
        let mut n = vs.len();
        let far_clip = self.attr & (1 << 12) != 0;
        for (i, v) in vs.iter().enumerate() {
            if !far_clip && v.p[2] > v.p[3] {
                return;
            }
            a[i] = [
                v.p[0] as f32,
                v.p[1] as f32,
                v.p[2] as f32,
                v.p[3] as f32,
                v.c[0] as f32,
                v.c[1] as f32,
                v.c[2] as f32,
                v.s as f32,
                v.t as f32,
            ];
        }
        let mut tmp = [[0f32; 9]; MAX_PV + 2];
        for plane in 0..6 {
            let axis = plane >> 1;
            let sign = if plane & 1 == 0 { 1.0 } else { -1.0 };
            // inside: w + sign * p[axis] >= 0
            let d = |v: &[f32; 9]| v[3] + sign * v[axis];
            let mut all_in = true;
            for v in &a[..n] {
                if d(v) < 0.0 {
                    all_in = false;
                    break;
                }
            }
            if all_in {
                continue;
            }
            let mut m = 0;
            for i in 0..n {
                let cur = a[i];
                let nxt = a[(i + 1) % n];
                let dc = d(&cur);
                let dn = d(&nxt);
                if dc >= 0.0 {
                    if m < MAX_PV {
                        tmp[m] = cur;
                        m += 1;
                    }
                }
                if (dc >= 0.0) != (dn >= 0.0) {
                    let t = dc / (dc - dn);
                    let mut o = [0f32; 9];
                    for k in 0..9 {
                        o[k] = cur[k] + (nxt[k] - cur[k]) * t;
                    }
                    if m < MAX_PV {
                        tmp[m] = o;
                        m += 1;
                    }
                }
            }
            n = m;
            if n < 3 {
                return;
            }
            a[..n].copy_from_slice(&tmp[..n]);
        }
        // Project.
        let [x1, y1, x2, y2] = self.viewport;
        let vw = (x2 - x1 + 1) as f32;
        let vh = (y2 - y1 + 1) as f32;
        let top = (191 - y2) as f32;
        let mut sv = [SVtx::default(); MAX_PV];
        let mut ymin = i32::MAX;
        let mut ymax = i32::MIN;
        for i in 0..n {
            let v = &a[i];
            let w = if v[3] <= 0.0 { 1.0 } else { v[3] };
            let x = ((v[0] + w) * vw / (2.0 * w) + x1 as f32).floor();
            let y = ((w - v[1]) * vh / (2.0 * w) + top).floor();
            sv[i] = SVtx { x, y, z: v[2] / w, w: w / 4096.0, c: [v[4], v[5], v[6]], s: v[7], t: v[8] };
            ymin = ymin.min(y as i32);
            ymax = ymax.max(y as i32);
        }
        // Cull by screen-space winding (y down: front faces have negative area).
        let mut area = 0f32;
        for i in 0..n {
            let p = &sv[i];
            let q = &sv[(i + 1) % n];
            area += p.x * q.y - q.x * p.y;
        }
        let front = area < 0.0;
        let back = area > 0.0;
        let attr = self.attr;
        if !((front && attr & 0x80 != 0) || (back && attr & 0x40 != 0)) {
            if area != 0.0 {
                return;
            }
        }
        let alpha = (attr >> 16) & 31;
        let fmt = (self.teximg >> 26) & 7;
        let trans = (alpha != 0 && alpha < 31) || fmt == 1 || fmt == 6;
        let k = self.npolys[b];
        let p = &mut self.bufs[b][k];
        p.v = sv;
        p.n = n as u8;
        p.trans = trans;
        p.attr = attr;
        p.tex = self.teximg;
        p.pltt = self.pltt;
        p.ymin = ymin;
        p.ymax = ymax;
        self.npolys[b] = k + 1;
        self.nverts += n;
    }

    fn box_test(&mut self, p: &[u32]) {
        let x = p[0] as i16 as i32;
        let y = (p[0] >> 16) as i16 as i32;
        let z = p[1] as i16 as i32;
        let w = (p[1] >> 16) as i16 as i32;
        let h = p[2] as i16 as i32;
        let d = (p[2] >> 16) as i16 as i32;
        let mut out = [0u8; 6];
        for i in 0..8 {
            let c = self.transform(x + if i & 1 != 0 { w } else { 0 }, y + if i & 2 != 0 { h } else { 0 }, z + if i & 4 != 0 { d } else { 0 });
            for axis in 0..3 {
                if c[axis] > c[3] {
                    out[axis * 2] += 1;
                }
                if c[axis] < -c[3] {
                    out[axis * 2 + 1] += 1;
                }
            }
        }
        self.box_result = !out.iter().any(|&o| o == 8);
    }
}

impl Sys {
    fn gx_submit(&mut self, cmd: u8, n: usize) {
        let _p = crate::prof::time(5);
        let g = &mut self.gx;
        if g.swap_pending {
            if g.q_len + n + 1 > QUEUE {
                return;
            }
            let mut i = (g.q_head + g.q_len) % QUEUE;
            g.q[i] = cmd as u32 | (n as u32) << 8;
            for k in 0..n {
                i = (i + 1) % QUEUE;
                g.q[i] = g.params[k];
            }
            g.q_len += n + 1;
            g.q_cmds += 1;
            return;
        }
        let params = g.params;
        g.exec(cmd, &params[..n]);
    }

    /// GXFIFO (0x04000400): packed commands.
    pub fn gx_fifo_write(&mut self, v: u32) {
        let g = &mut self.gx;
        if g.need > 0 && !g.port {
            g.params[g.got as usize] = v;
            g.got += 1;
            if g.got == g.need {
                g.need = 0;
                let (cmd, n) = (g.cur, g.got as usize);
                self.gx_submit(cmd, n);
                self.gx_unpack();
            }
            return;
        }
        g.port = false;
        g.need = 0;
        g.pk = v;
        self.gx_unpack();
    }

    fn gx_unpack(&mut self) {
        loop {
            let g = &mut self.gx;
            if g.pk == 0 {
                return;
            }
            let cmd = (g.pk & 0xFF) as u8;
            g.pk >>= 8;
            let n = NPARAMS[cmd as usize];
            if n == 0 {
                self.gx_submit(cmd, 0);
            } else {
                g.cur = cmd;
                g.need = n;
                g.got = 0;
                return;
            }
        }
    }

    /// Command ports (0x04000440..0x040005FF).
    pub fn gx_port_write(&mut self, a: u32, v: u32) {
        let cmd = ((a - 0x400) >> 2) as u8;
        let g = &mut self.gx;
        if !g.port || g.need == 0 || g.cur != cmd {
            g.port = true;
            g.cur = cmd;
            g.got = 0;
            g.need = NPARAMS[cmd as usize];
            if g.need == 0 {
                self.gx_submit(cmd, 0);
                return;
            }
        }
        let g = &mut self.gx;
        g.params[g.got as usize] = v;
        g.got += 1;
        if g.got == g.need {
            g.need = 0;
            let n = g.got as usize;
            self.gx_submit(cmd, n);
        }
    }

    /// At VBlank: swap polygon lists if requested, then run what was queued.
    pub fn gx_vblank(&mut self) {
        let g = &mut self.gx;
        if !g.swap_pending {
            return;
        }
        g.swap_pending = false;
        g.render_param = g.swap_param;
        g.build ^= 1;
        g.render_dirty = true;
        let b = g.build;
        g.npolys[b] = 0;
        g.nverts = 0;
        while g.q_len > 0 && !g.swap_pending {
            let h = g.q[g.q_head];
            let cmd = (h & 0xFF) as u8;
            let n = ((h >> 8) & 0xFF) as usize;
            let mut p = [0u32; 32];
            for k in 0..n {
                p[k] = g.q[(g.q_head + 1 + k) % QUEUE];
            }
            g.q_head = (g.q_head + n + 1) % QUEUE;
            g.q_len -= n + 1;
            g.q_cmds -= 1;
            g.exec(cmd, &p[..n]);
        }
        self.gx_irq_check();
    }

    pub fn gx_stat(&self) -> u32 {
        let g = &self.gx;
        let n = g.q_cmds.min(256);
        let mut v = (g.box_result as u32) << 1;
        v |= ((g.pos_sp & 31) as u32) << 8;
        v |= ((g.proj_sp & 1) as u32) << 13;
        v |= (g.stack_err as u32) << 15;
        v |= n << 16;
        if n >= 256 {
            v |= 1 << 24;
        }
        if n < 128 {
            v |= 1 << 25;
        }
        if n == 0 {
            v |= 1 << 26;
        }
        if g.swap_pending || n > 0 {
            v |= 1 << 27;
        }
        v | ((self.io9[0x603] as u32 & 0xC0) << 24)
    }

    /// The geometry FIFO IRQ is level-triggered.
    pub fn gx_irq_check(&mut self) {
        let mode = self.io9[0x603] >> 6;
        let n = self.gx.q_cmds;
        if (mode == 1 && n < 128) || (mode == 2 && n == 0) {
            self.request_irq(ARM9, IRQ_GXFIFO);
        }
    }

    pub fn gx_read32(&mut self, a: u32) -> u32 {
        let g = &mut self.gx;
        match a {
            0x600 => self.gx_stat(),
            0x604 => g.npolys[g.build] as u32 | (g.nverts as u32) << 16,
            0x620..=0x62F => g.pos_result[((a - 0x620) >> 2) as usize] as u32,
            0x630..=0x637 => {
                let i = ((a - 0x630) >> 1) as usize;
                let lo = g.vec_result.get(i).copied().unwrap_or(0) as u16 as u32;
                let hi = g.vec_result.get(i + 1).copied().unwrap_or(0) as u16 as u32;
                lo | hi << 16
            }
            0x640..=0x67F => {
                g.update_clip();
                g.clip[((a - 0x640) >> 2) as usize] as u32
            }
            0x680..=0x6A3 => {
                let i = ((a - 0x680) >> 2) as usize;
                g.vec[(i / 3) * 4 + i % 3] as u32
            }
            _ => u32::from_le_bytes([self.io9[a as usize], self.io9[a as usize + 1], self.io9[a as usize + 2], self.io9[a as usize + 3]]),
        }
    }

    pub fn gx_read16(&mut self, a: u32) -> u16 {
        let v = self.gx_read32(a & !3);
        (v >> ((a & 2) * 8)) as u16
    }

    pub fn gx_write16(&mut self, a: u32, v: u16) {
        match a {
            0x600 => {
                if v & 0x8000 != 0 {
                    self.gx.stack_err = false;
                }
            }
            0x602 => self.gx_irq_check(),
            _ => {}
        }
    }

    pub fn gx_write32(&mut self, a: u32, v: u32) {
        if a < 0x440 {
            self.gx_fifo_write(v);
        } else {
            self.gx_port_write(a, v);
        }
    }
}
