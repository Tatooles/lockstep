// A minimal WebAssembly binary encoder: just what the translator emits.

pub const I32: u8 = 0x7F;
pub const I64: u8 = 0x7E;
pub const VOID: u8 = 0x40;

fn leb_u(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn leb_s(out: &mut Vec<u8>, mut v: i64) {
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if (v == 0 && b & 0x40 == 0) || (v == -1 && b & 0x40 != 0) {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn name(out: &mut Vec<u8>, s: &str) {
    leb_u(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn section(out: &mut Vec<u8>, id: u8, body: &[u8]) {
    out.push(id);
    leb_u(out, body.len() as u64);
    out.extend_from_slice(body);
}

/// A label for structured control flow (an index into the open-block stack).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Label(usize);

/// One function body under construction.
pub struct Func {
    pub code: Vec<u8>,
    /// Locals beyond the parameters, by type, in declaration order.
    locals: Vec<u8>,
    nparams: u32,
    /// Open blocks: each entry is the label id (monotonic) so `br` depths can be computed.
    stack: Vec<usize>,
    /// Ids of open value-only `if`s (see if_v).
    pure: Vec<usize>,
    next_label: usize,
    /// Set by the translator while cycles are counted but not yet added to
    /// the time local. Control flow then would charge them on one path only,
    /// so it marks the function `bad` (and the translation is dropped).
    pub pending: bool,
    pub bad: bool,
}

impl Func {
    pub fn new(nparams: u32) -> Func {
        Func { code: Vec::with_capacity(4096), locals: Vec::new(), nparams, stack: Vec::new(), pure: Vec::new(), next_label: 0, pending: false, bad: false }
    }

    pub fn clear(&mut self, nparams: u32) {
        self.code.clear();
        self.locals.clear();
        self.nparams = nparams;
        self.stack.clear();
        self.pure.clear();
        self.next_label = 0;
        self.pending = false;
        self.bad = false;
    }

    /// True inside a value-only `if` (if_v), where no cycles may be counted.
    pub fn in_pure(&self) -> bool {
        !self.pure.is_empty()
    }

    fn top_is_pure(&self) -> bool {
        self.pure.last().is_some() && self.pure.last() == self.stack.last()
    }

    #[inline(always)]
    fn flow(&mut self) {
        if self.pending {
            self.bad = true;
            debug_assert!(false, "control flow with uncharged cycles");
        }
    }

    pub fn local(&mut self, ty: u8) -> u32 {
        self.locals.push(ty);
        self.nparams + self.locals.len() as u32 - 1
    }

    fn op(&mut self, b: u8) -> &mut Self {
        self.code.push(b);
        self
    }

    fn open(&mut self, opcode: u8, ty: u8) -> Label {
        self.flow();
        self.code.push(opcode);
        self.code.push(ty);
        let id = self.next_label;
        self.next_label += 1;
        self.stack.push(id);
        Label(id)
    }

    pub fn block(&mut self) -> Label {
        self.open(0x02, VOID)
    }
    pub fn loop_(&mut self) -> Label {
        self.open(0x03, VOID)
    }
    pub fn if_(&mut self) -> Label {
        self.open(0x04, VOID)
    }
    /// `if` with a result value.
    pub fn if_t(&mut self, ty: u8) -> Label {
        self.open(0x04, ty)
    }
    /// A value-only `if` (both arms just compute a result: no cycles, no
    /// exits), so uncharged cycles may stay pending across it.
    pub fn if_v(&mut self, ty: u8) -> Label {
        self.code.push(0x04);
        self.code.push(ty);
        let id = self.next_label;
        self.next_label += 1;
        self.stack.push(id);
        self.pure.push(id);
        Label(id)
    }
    pub fn else_(&mut self) {
        if !self.top_is_pure() {
            self.flow();
        }
        self.code.push(0x05);
    }
    pub fn end(&mut self) {
        if self.top_is_pure() {
            self.pure.pop();
        } else {
            self.flow();
        }
        self.stack.pop().expect("end without block");
        self.code.push(0x0B);
    }

    fn depth(&self, l: Label) -> u32 {
        let pos = self.stack.iter().rposition(|&x| x == l.0).expect("branch to a closed label");
        (self.stack.len() - 1 - pos) as u32
    }

    pub fn br(&mut self, l: Label) {
        self.flow();
        let d = self.depth(l);
        self.code.push(0x0C);
        leb_u(&mut self.code, d as u64);
    }
    pub fn br_if(&mut self, l: Label) {
        self.flow();
        let d = self.depth(l);
        self.code.push(0x0D);
        leb_u(&mut self.code, d as u64);
    }
    pub fn br_table(&mut self, targets: &[Label], default: Label) {
        self.flow();
        let ds: Vec<u32> = targets.iter().map(|&l| self.depth(l)).collect();
        let dd = self.depth(default);
        self.code.push(0x0E);
        leb_u(&mut self.code, ds.len() as u64);
        for d in ds {
            leb_u(&mut self.code, d as u64);
        }
        leb_u(&mut self.code, dd as u64);
    }
    pub fn ret(&mut self) {
        self.code.push(0x0F);
    }
    pub fn unreachable(&mut self) {
        self.code.push(0x00);
    }
    pub fn call(&mut self, f: u32) {
        self.code.push(0x10);
        leb_u(&mut self.code, f as u64);
    }
    /// Tail call through `table` (the tail-call proposal): the callee's
    /// results become this function's.
    pub fn return_call_indirect(&mut self, ty: u32, table: u32) {
        self.code.push(0x13);
        leb_u(&mut self.code, ty as u64);
        leb_u(&mut self.code, table as u64);
    }
    pub fn drop_(&mut self) {
        self.code.push(0x1A);
    }
    pub fn select(&mut self) {
        self.code.push(0x1B);
    }

    pub fn get(&mut self, l: u32) {
        self.code.push(0x20);
        leb_u(&mut self.code, l as u64);
    }
    pub fn set(&mut self, l: u32) {
        self.code.push(0x21);
        leb_u(&mut self.code, l as u64);
    }
    pub fn tee(&mut self, l: u32) {
        self.code.push(0x22);
        leb_u(&mut self.code, l as u64);
    }

    fn mem(&mut self, op: u8, align: u32, offset: u32) {
        self.code.push(op);
        leb_u(&mut self.code, align as u64);
        leb_u(&mut self.code, offset as u64);
    }
    pub fn i32_load(&mut self, off: u32) {
        self.mem(0x28, 0, off)
    }
    pub fn i64_load(&mut self, off: u32) {
        self.mem(0x29, 0, off)
    }
    pub fn i32_load8_u(&mut self, off: u32) {
        self.mem(0x2D, 0, off)
    }
    pub fn i32_load8_s(&mut self, off: u32) {
        self.mem(0x2C, 0, off)
    }
    pub fn i32_load16_u(&mut self, off: u32) {
        self.mem(0x2F, 0, off)
    }
    pub fn i32_load16_s(&mut self, off: u32) {
        self.mem(0x2E, 0, off)
    }
    pub fn i32_store(&mut self, off: u32) {
        self.mem(0x36, 0, off)
    }
    pub fn i64_store(&mut self, off: u32) {
        self.mem(0x37, 0, off)
    }
    pub fn i32_store8(&mut self, off: u32) {
        self.mem(0x3A, 0, off)
    }
    pub fn i32_store16(&mut self, off: u32) {
        self.mem(0x3B, 0, off)
    }

    pub fn i32_const(&mut self, v: i32) {
        self.code.push(0x41);
        leb_s(&mut self.code, v as i64);
    }
    pub fn u32_const(&mut self, v: u32) {
        self.i32_const(v as i32)
    }
    pub fn i64_const(&mut self, v: i64) {
        self.code.push(0x42);
        leb_s(&mut self.code, v);
    }

    pub fn i32_eqz(&mut self) { self.op(0x45); }
    pub fn i32_eq(&mut self) { self.op(0x46); }
    pub fn i32_ne(&mut self) { self.op(0x47); }
    pub fn i32_lt_s(&mut self) { self.op(0x48); }
    pub fn i32_lt_u(&mut self) { self.op(0x49); }
    pub fn i32_gt_s(&mut self) { self.op(0x4A); }
    pub fn i32_gt_u(&mut self) { self.op(0x4B); }
    pub fn i32_le_u(&mut self) { self.op(0x4D); }
    pub fn i32_ge_s(&mut self) { self.op(0x4E); }
    pub fn i32_ge_u(&mut self) { self.op(0x4F); }
    pub fn i64_eqz(&mut self) { self.op(0x50); }
    pub fn i64_ne(&mut self) { self.op(0x52); }
    pub fn i64_lt_u(&mut self) { self.op(0x54); }
    pub fn i64_ge_u(&mut self) { self.op(0x5A); }
    pub fn i32_clz(&mut self) { self.op(0x67); }
    pub fn i32_ctz(&mut self) { self.op(0x68); }
    pub fn i32_popcnt(&mut self) { self.op(0x69); }
    pub fn i32_add(&mut self) { self.op(0x6A); }
    pub fn i32_sub(&mut self) { self.op(0x6B); }
    pub fn i32_mul(&mut self) { self.op(0x6C); }
    pub fn i32_and(&mut self) { self.op(0x71); }
    pub fn i32_or(&mut self) { self.op(0x72); }
    pub fn i32_xor(&mut self) { self.op(0x73); }
    pub fn i32_shl(&mut self) { self.op(0x74); }
    pub fn i32_shr_s(&mut self) { self.op(0x75); }
    pub fn i32_shr_u(&mut self) { self.op(0x76); }
    pub fn i32_rotr(&mut self) { self.op(0x78); }
    pub fn i64_add(&mut self) { self.op(0x7C); }
    pub fn i64_sub(&mut self) { self.op(0x7D); }
    pub fn i64_mul(&mut self) { self.op(0x7E); }
    pub fn i64_and(&mut self) { self.op(0x83); }
    pub fn i64_or(&mut self) { self.op(0x84); }
    pub fn i64_shl(&mut self) { self.op(0x86); }
    pub fn i64_shr_s(&mut self) { self.op(0x87); }
    pub fn i64_shr_u(&mut self) { self.op(0x88); }
    pub fn i32_wrap_i64(&mut self) { self.op(0xA7); }
    pub fn i64_extend_i32_s(&mut self) { self.op(0xAC); }
    pub fn i64_extend_i32_u(&mut self) { self.op(0xAD); }
    pub fn i32_extend8_s(&mut self) { self.op(0xC0); }
    pub fn i32_extend16_s(&mut self) { self.op(0xC1); }

    /// Encoded body: local declarations then code.
    fn body(&self) -> Vec<u8> {
        assert!(self.stack.is_empty(), "unclosed block");
        let mut groups: Vec<(u32, u8)> = Vec::new();
        for &t in &self.locals {
            match groups.last_mut() {
                Some((n, ty)) if *ty == t => *n += 1,
                _ => groups.push((1, t)),
            }
        }
        let mut b = Vec::with_capacity(self.code.len() + 16);
        leb_u(&mut b, groups.len() as u64);
        for (n, t) in groups {
            leb_u(&mut b, n as u64);
            b.push(t);
        }
        b.extend_from_slice(&self.code);
        b.push(0x0B);
        b
    }
}

/// A function type: params -> results.
#[derive(Clone, PartialEq, Eq)]
pub struct FuncType(pub Vec<u8>, pub Vec<u8>);

/// A module importing memory and helper functions from "env" and exporting
/// its own functions as "f0", "f1", ...
pub struct Module {
    types: Vec<FuncType>,
    imports: Vec<(String, u32)>,
    funcs: Vec<(u32, Vec<u8>)>,
    /// Debugging: a name for the (first) function, for profilers.
    pub name: Option<String>,
    /// Import "env"."table" (funcref) as table 0.
    pub table: bool,
}

impl Module {
    pub fn new() -> Module {
        Module { types: Vec::new(), imports: Vec::new(), funcs: Vec::new(), name: None, table: false }
    }

    pub fn ty(&mut self, t: FuncType) -> u32 {
        if let Some(i) = self.types.iter().position(|x| *x == t) {
            return i as u32;
        }
        self.types.push(t);
        self.types.len() as u32 - 1
    }

    /// Import "env"."name" as a function; returns its function index. All
    /// imports must come before any `add`.
    pub fn import(&mut self, name: &str, t: FuncType) -> u32 {
        assert!(self.funcs.is_empty());
        let ty = self.ty(t);
        self.imports.push((name.to_string(), ty));
        self.imports.len() as u32 - 1
    }

    pub fn add(&mut self, t: FuncType, f: &Func) -> u32 {
        let ty = self.ty(t);
        self.funcs.push((ty, f.body()));
        (self.imports.len() + self.funcs.len() - 1) as u32
    }

    pub fn nfuncs(&self) -> usize {
        self.funcs.len()
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.clear();
        out.extend_from_slice(b"\0asm");
        out.extend_from_slice(&[1, 0, 0, 0]);
        let mut s = Vec::new();
        leb_u(&mut s, self.types.len() as u64);
        for FuncType(p, r) in &self.types {
            s.push(0x60);
            leb_u(&mut s, p.len() as u64);
            s.extend_from_slice(p);
            leb_u(&mut s, r.len() as u64);
            s.extend_from_slice(r);
        }
        section(out, 1, &s);
        s.clear();
        leb_u(&mut s, self.imports.len() as u64 + 1 + self.table as u64);
        name(&mut s, "env");
        name(&mut s, "mem");
        s.push(0x02);
        s.push(0x00);
        leb_u(&mut s, 0);
        if self.table {
            name(&mut s, "env");
            name(&mut s, "table");
            s.push(0x01);
            s.push(0x70);
            s.push(0x00);
            leb_u(&mut s, 0);
        }
        for (n, ty) in &self.imports {
            name(&mut s, "env");
            name(&mut s, n);
            s.push(0x00);
            leb_u(&mut s, *ty as u64);
        }
        section(out, 2, &s);
        s.clear();
        leb_u(&mut s, self.funcs.len() as u64);
        for (ty, _) in &self.funcs {
            leb_u(&mut s, *ty as u64);
        }
        section(out, 3, &s);
        s.clear();
        leb_u(&mut s, self.funcs.len() as u64);
        for i in 0..self.funcs.len() {
            name(&mut s, &format!("f{i}"));
            s.push(0x00);
            leb_u(&mut s, (self.imports.len() + i) as u64);
        }
        section(out, 7, &s);
        s.clear();
        leb_u(&mut s, self.funcs.len() as u64);
        for (_, body) in &self.funcs {
            leb_u(&mut s, body.len() as u64);
            s.extend_from_slice(body);
        }
        section(out, 10, &s);
        if let Some(n) = &self.name {
            // Custom "name" section: function names (subsection 1).
            s.clear();
            name(&mut s, "name");
            let mut sub = Vec::new();
            leb_u(&mut sub, 1);
            leb_u(&mut sub, self.imports.len() as u64);
            name(&mut sub, n);
            s.push(1);
            leb_u(&mut s, sub.len() as u64);
            s.extend_from_slice(&sub);
            section(out, 0, &s);
        }
    }
}

impl Default for Module {
    fn default() -> Self {
        Self::new()
    }
}
