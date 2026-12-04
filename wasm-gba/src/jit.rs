// The GBA side of the ARM-to-Wasm JIT (arm-jit/): what the translator needs
// to know about this machine (memory map, waitstates, CPU layout), the
// helpers compiled code calls for everything off its fast paths, and the
// dispatcher that runs compiled code in place of the interpreter.
//
// Compiled code lives in WebAssembly modules the host builds from bytes we
// hand it (`jit_install` import) and stores in our function table, so it only
// runs in a Wasm host; native builds keep the JIT off.

use crate::cpu::{jit_offsets, Bus, Cpu};
use crate::gba::{Gba, Hooks};
use crate::sys::Sys;
use arm_jit::{Ctx, Fast, Jit, Layout, Match, Target, LINE_SHIFT, RET_INTERP};

const EWRAM_LINES: usize = 0x40000 >> LINE_SHIFT;
const IWRAM_LINES: usize = 0x8000 >> LINE_SHIFT;
const LINES: usize = EWRAM_LINES + IWRAM_LINES;

/// One byte per code line: nonzero if compiled code was translated from it.
pub static mut CODE: [u8; LINES] = [0; LINES];
pub static mut CTX: Ctx = Ctx { limit: 0, exit: 0 };
/// While interpreting the rest of a block compiled code stopped in (to its
/// end, where an entry is): the next pc of that run. Arriving there isn't a
/// reason to start a region.
static mut FALLTHROUGH: u32 = u32::MAX;
/// Debugging (tests): consider every pc for compiling, sequential or not.
pub static mut HEAT_ALL: bool = false;
/// Fetch costs by [kind][region] for refills after a computed branch (see
/// Target::reload_table).
static mut RELOAD: [u8; 1024] = [0; 1024];
static mut JIT: *mut Jit = core::ptr::null_mut();
/// Compiled code is running (a helper it called is on the stack).
static mut IN_CALL: bool = false;
/// flush() was called from inside compiled code: drop everything once it has
/// returned and its exit has been resolved.
static mut PENDING_FLUSH: bool = false;

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
extern "C" {
    /// Compile `len` bytes at `ptr` as a module and put its `f0` in our
    /// function table at `slot` (0: a new slot). Returns the slot, 0 on failure.
    /// `len` 0 clears `slot` (its function was dropped).
    fn jit_install(ptr: *const u8, len: u32, slot: u32) -> u32;
}

fn install(bytes: &[u8], slot: u32) -> u32 {
    #[cfg(target_arch = "wasm32")]
    unsafe {
        jit_install(bytes.as_ptr(), bytes.len() as u32, slot)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (bytes, slot);
        0
    }
}

fn release(slot: u32) {
    install(&[], slot);
}

#[allow(static_mut_refs)]
pub fn jit() -> &'static mut Jit {
    unsafe {
        if JIT.is_null() {
            let mut j = Jit::new(CODE.as_mut_ptr(), LINES);
            j.release = Some(release);
            JIT = Box::into_raw(Box::new(j));
        }
        &mut *JIT
    }
}

pub fn enabled() -> bool {
    unsafe { !JIT.is_null() && (*JIT).enabled }
}

/// Drop all compiled code (memory map, waitstates or hooks changed, a state
/// was loaded, RAM was reset wholesale).
pub fn flush() {
    unsafe {
        if JIT.is_null() {
            return;
        }
        if IN_CALL {
            // A store from compiled code (WAITCNT): the running function's
            // exit table is still needed. Leave at the next instruction.
            PENDING_FLUSH = true;
            CTX.exit = 1;
        } else {
            (*JIT).flush();
        }
    }
}

/// The waitstates changed: drop compiled code (its fetch costs are baked
/// in) and update the refill table.
pub fn retime(s: &Sys) {
    if unsafe { !JIT.is_null() } {
        flush();
        update_reload(s);
    }
}

#[cold]
#[inline(never)]
fn written(line: usize) {
    jit().invalidate_page(line as u32);
    unsafe { CTX.exit = 1 };
}

/// A write to EWRAM at `addr` (call before or after the store).
#[inline(always)]
pub fn note_ewram(addr: u32) {
    let i = ((addr & 0x3FFFF) >> LINE_SHIFT) as usize;
    if unsafe { CODE[i] } != 0 {
        written(i);
    }
}

#[inline(always)]
pub fn note_iwram(addr: u32) {
    let i = EWRAM_LINES + ((addr & 0x7FFF) >> LINE_SHIFT) as usize;
    if unsafe { CODE[i] } != 0 {
        written(i);
    }
}

struct GbaTarget<'a> {
    sys: &'a mut Sys,
    hooks: &'a Hooks,
    lay: Layout,
    reads: [[Fast; 3]; 3],
    writes: [[Fast; 2]; 3],
}

impl<'a> GbaTarget<'a> {
    #[allow(static_mut_refs)]
    fn new(g: &'a mut Gba) -> GbaTarget<'a> {
        let o = jit_offsets();
        let cpu = &g.cpu as *const Cpu as u32;
        let at = |i: usize| cpu + o[i] as u32;
        let lay = Layout {
            r: at(0),
            n: at(1),
            z: at(2),
            c: at(3),
            v: at(4),
            cpsr: at(5),
            seq: at(6),
            pipe: at(7),
            idle_pc: at(8),
            idle_pure: at(9),
            idle_seen: at(10),
            time: &g.sys.now as *const u64 as u32,
            ctx: unsafe { &CTX as *const Ctx as u32 },
        };
        let s = &g.sys;
        let code = unsafe { CODE.as_ptr() as u32 };
        let region = |size: u32, r: usize, base: u32, mask: u32, pages: Option<u32>| {
            let w = if size == 4 { &s.wait32 } else { &s.wait16 };
            Fast { m: Match::Top(r as u32), base, mask, cost: [w[0][r], w[1][r]], pages }
        };
        let ew = s.ewram.as_ptr() as u32;
        let iw = s.iwram.as_ptr() as u32;
        let mk = |size: u32, write: bool| {
            [
                region(size, 2, ew, 0x3FFFF, write.then_some(code)),
                region(size, 3, iw, 0x7FFF, write.then_some(code + EWRAM_LINES as u32)),
            ]
        };
        // Cartridge ROM (WS0, 0x08000000 up), past the GPIO window in its
        // first 256 bytes and short of its end (reads beyond it are open bus).
        let rom = |size: u32| {
            let w = if size == 4 { &s.wait32 } else { &s.wait16 };
            let len = (s.rom_len.min(0x0200_0000) & !3).saturating_sub(0x100);
            Fast { m: Match::Range(0x0800_0100, len), base: s.rom as u32, mask: 0x01FF_FFFF, cost: [w[0][8], w[1][8]], pages: None }
        };
        let read = |size: u32| {
            let [ew, iw] = mk(size, false);
            [ew, iw, rom(size)]
        };
        let reads = [read(1), read(2), read(4)];
        let writes = [mk(1, true), mk(2, true), mk(4, true)];
        GbaTarget { sys: &mut g.sys, hooks: &g.hooks, lay, reads, writes }
    }
}

/// Cycles for an instruction fetch (Sys::fetch16/fetch32 without the access).
fn fetch_cost(s: &Sys, addr: u32, thumb: bool, seq: bool) -> u32 {
    let r = ((addr >> 24) & 0xF) as usize;
    let si = seq as usize;
    match addr >> 24 {
        0x08..=0x0D => {
            if seq && s.prefetch {
                if thumb {
                    1
                } else {
                    2
                }
            } else if thumb {
                s.wait16[si][r]
            } else {
                s.wait32[si][r]
            }
        }
        0x03 => 1,
        0x02 => {
            if thumb {
                3
            } else {
                6
            }
        }
        0x00 if addr < 0x4000 => 1,
        _ => {
            if thumb {
                s.wait16[si][r]
            } else {
                s.wait32[si][r]
            }
        }
    }
}

impl Target for GbaTarget<'_> {
    const V5: bool = false;

    fn layout(&self) -> Layout {
        self.lay
    }

    fn code(&mut self, addr: u32, thumb: bool) -> Option<u32> {
        let ok = match addr >> 24 {
            0x02 | 0x03 => true,
            0x08..=0x0D => addr & 0x01FF_FF00 != 0,
            _ => false,
        };
        if !ok {
            return None;
        }
        Some(if thumb { self.sys.read16_raw(addr) } else { self.sys.read32_raw(addr) })
    }

    fn fetch_cost(&self, addr: u32, thumb: bool, seq: bool) -> u32 {
        fetch_cost(self.sys, addr, thumb, seq)
    }

    fn max_fetch(&self) -> u32 {
        let s = &self.sys;
        let mut m = 6;
        for seq in 0..2 {
            for r in 0..16 {
                m = m.max(s.wait32[seq][r]).max(s.wait16[seq][r]);
            }
        }
        m
    }

    #[allow(static_mut_refs)]
    fn reload_table(&self) -> u32 {
        unsafe { RELOAD.as_ptr() as u32 }
    }

    fn idle_cost(&self) -> u32 {
        1
    }

    fn fast_reads(&self, size: u32) -> &[Fast] {
        &self.reads[match size {
            1 => 0,
            2 => 1,
            _ => 2,
        }]
    }

    fn fast_writes(&self, size: u32) -> &[Fast] {
        &self.writes[match size {
            1 => 0,
            2 => 1,
            _ => 2,
        }]
    }

    fn max_access(&self) -> u32 {
        self.max_fetch()
    }

    fn page(&self, addr: u32) -> Option<u32> {
        match addr >> 24 {
            0x02 => Some((addr & 0x3FFFF) >> LINE_SHIFT),
            0x03 => Some(EWRAM_LINES as u32 + ((addr & 0x7FFF) >> LINE_SHIFT)),
            _ => None,
        }
    }

    fn stop_before(&self, addr: u32) -> bool {
        self.hooks.test(addr)
    }

    fn loop_is_pure(&mut self, start: u32, end: u32) -> bool {
        // The cartridge's RTC registers (0xC4..0xC9 in ROM's first 256 bytes)
        // read as opcodes that change: there "pure" (call the interpreter's
        // check at run time) is the safe answer.
        let gpio = (start..end).step_by(2).any(|a| (8..=0xD).contains(&(a >> 24)) && a & 0x01FF_FF00 == 0);
        gpio || Cpu::loop_is_pure(self.sys, start, end)
    }
}

/// Recompute the refill-cost table from the current waitstates.
#[allow(static_mut_refs)]
fn update_reload(s: &Sys) {
    for thumb in 0..2 {
        for seq in 0..2 {
            for r in 0..256u32 {
                let c = fetch_cost(s, r << 24, thumb == 1, seq == 1);
                unsafe { RELOAD[(thumb * 2 + seq) * 256 + r as usize] = c.min(255) as u8 };
            }
        }
    }
}

// ---- helpers called from compiled code ----

fn gba() -> &'static mut Gba {
    crate::gba_mut()
}

/// After a slow access: tell the compiled code to leave if the interpreter
/// would stop before the next instruction.
#[inline(always)]
fn post(g: &Gba) {
    unsafe {
        CTX.limit = g.sys.next_event;
        if g.sys.halted || (g.sys.irq_line && !g.cpu.irq_disabled()) {
            CTX.exit = 1;
        }
    }
}

#[no_mangle]
pub extern "C" fn jit_r8(addr: u32, seq: u32) -> u32 {
    let g = gba();
    let v = g.sys.read8(addr, seq != 0);
    post(g);
    v
}

#[no_mangle]
pub extern "C" fn jit_r16(addr: u32, seq: u32) -> u32 {
    let g = gba();
    let v = g.sys.read16(addr, seq != 0);
    post(g);
    v
}

#[no_mangle]
pub extern "C" fn jit_r32(addr: u32, seq: u32) -> u32 {
    let g = gba();
    let v = g.sys.read32(addr, seq != 0);
    post(g);
    v
}

#[no_mangle]
pub extern "C" fn jit_w8(addr: u32, v: u32, seq: u32) {
    let g = gba();
    g.sys.write8(addr, v as u8, seq != 0);
    post(g);
}

#[no_mangle]
pub extern "C" fn jit_w16(addr: u32, v: u32, seq: u32) {
    let g = gba();
    g.sys.write16(addr, v as u16, seq != 0);
    post(g);
}

#[no_mangle]
pub extern "C" fn jit_w32(addr: u32, v: u32, seq: u32) {
    let g = gba();
    g.sys.write32(addr, v, seq != 0);
    post(g);
}

#[no_mangle]
pub extern "C" fn jit_mulc(lhs: u32, rhs: u32, acc: u32) -> u32 {
    crate::cpu::mul_carry_lo(lhs, rhs, acc) as u32
}

#[no_mangle]
pub extern "C" fn jit_mulch(lhs: u32, rhs: u32, acc_hi: u32, signed: u32) -> u32 {
    crate::cpu::mul_carry_hi(lhs, rhs, acc_hi, signed != 0) as u32
}

#[no_mangle]
pub extern "C" fn jit_trace(pc: u32, t: u64) {
    verify::trace(pc, t);
}

#[no_mangle]
pub extern "C" fn jit_psr(op: u32) {
    let g = gba();
    g.cpu.psr_op(op);
    post(g);
}

#[no_mangle]
pub extern "C" fn jit_idle(branch: u32, target: u32) {
    let g = gba();
    g.cpu.idle_check(&mut g.sys, branch, target);
}

// ---- the dispatcher ----

impl Gba {
    /// Turn compiled code on or off (it only runs in a Wasm host that
    /// provides `jit_install`).
    pub fn set_jit(&mut self, on: bool) {
        let j = jit();
        j.flush();
        // Natively nothing installs (see `install`), so every region is
        // translated and then interpreted: that still exercises the
        // translator (run --jit).
        if cfg!(not(target_arch = "wasm32")) {
            j.max_install_fails = u32::MAX;
        }
        j.install_fails = 0;
        j.install_flushed = false;
        j.enabled = on;
        update_reload(&self.sys);
    }

    /// Refill the prefetched opcodes for the current pc the way the
    /// interpreter's fetches would have (same side effects, and compiled
    /// code has already charged their time).
    fn refill(&mut self) {
        let t = self.sys.now;
        let thumb = self.cpu.thumb();
        let isz = if thumb { 2 } else { 4 };
        let pc = self.cpu.r[15].wrapping_sub(2 * isz);
        // I/O reads (timers, VCOUNT) depend on the cycle. Only a branch exit
        // refills from I/O (code next to it isn't compiled), and it charged
        // both fetches: take them back and fetch at the interpreter's cycles.
        let io = pc >> 24 == 4 || pc.wrapping_add(isz) >> 24 == 4;
        if io {
            self.sys.now -= (fetch_cost(&self.sys, pc, thumb, false) + fetch_cost(&self.sys, pc.wrapping_add(isz), thumb, true)) as u64;
        }
        if thumb {
            self.cpu.pipe[0] = self.sys.fetch16(pc, false);
            self.cpu.pipe[1] = self.sys.fetch16(pc.wrapping_add(2), true);
        } else {
            self.cpu.pipe[0] = self.sys.fetch32(pc, false);
            self.cpu.pipe[1] = self.sys.fetch32(pc.wrapping_add(4), true);
        }
        debug_assert!(!io || self.sys.now == t);
        self.sys.now = t;
    }

    /// The interpreter loop with compiled code: runs until the next event,
    /// a halt or a hook. Returns true at a hook.
    pub fn run_jit(&mut self) -> bool {
        // Compiled code that trapped (a bug) left IN_CALL set: flushes since
        // then were only deferred, so do them now.
        unsafe {
            if IN_CALL {
                IN_CALL = false;
                if PENDING_FLUSH {
                    PENDING_FLUSH = false;
                    jit().flush();
                }
            }
        }
        let mut interp_next = false;
        let mut fallthrough = unsafe { FALLTHROUGH };
        // The hook pc we're resuming past: it doesn't stop us again until
        // something has run (compiling, below, loops back here first).
        let mut resumed = u32::MAX;
        while self.sys.now < self.sys.next_event {
            // Taking an IRQ can pass the deadline; the interpreter still runs
            // the vector's first instruction now, so this iteration does too
            // (it's BIOS code, never compiled).
            let took_irq = self.sys.irq_line && !self.cpu.irq_disabled();
            if took_irq {
                self.cpu.irq(&mut self.sys);
            }
            if self.hooks.n != 0 {
                let pc = self.cpu.next_pc();
                if self.hooks.resume {
                    self.hooks.resume = false;
                    resumed = pc;
                } else if pc != resumed && self.hooks.test(pc) {
                    self.hooks.hit = pc;
                    self.hooks.resume = true;
                    unsafe { FALLTHROUGH = fallthrough };
                    return true;
                }
            }
            // A misaligned pc (an ARM-state jump to an odd address) is the
            // interpreter's: its next step realigns it.
            if !interp_next && !took_irq && self.cpu.next_pc() & if self.cpu.thumb() { 1 } else { 3 } == 0 {
                let thumb = self.cpu.thumb();
                let pc = self.cpu.next_pc();
                // Copied out: no borrow of the cache may live across the
                // call, since stores from compiled code invalidate through it.
                let found = jit().lookup(pc, thumb).copied();
                match found {
                    Some(e) => {
                        if e.func == 0 {
                            jit().stats.negative += 1;
                        } else if e.op0 != self.cpu.pipe[0] || e.op1 != self.cpu.pipe[1] {
                            jit().stats.pipe_mismatch += 1;
                        } else {
                            let (func, block) = (e.func, e.block);
                            unsafe {
                                CTX.limit = self.sys.next_event;
                                CTX.exit = 0;
                            }
                            jit().stats.calls += 1;
                            let check = verify::wanted(pc | thumb as u32);
                            if check {
                                verify::before(self);
                            }
                            let t0 = self.sys.now;
                            resumed = u32::MAX;
                            unsafe { IN_CALL = true };
                            // Helpers mutate the machine through gba_mut().
                            crate::lend(self);
                            let r = arm_jit::call(func, block) as u32;
                            unsafe { IN_CALL = false };
                            jit().stats.cycles_jit += self.sys.now - t0;
                            verify::histo_call(pc | thumb as u32, (self.sys.now - t0) as u32);
                            self.cpu.seq = r & 1 != 0;
                            // (owner << 17) | (exit << 1) | seq (arm_jit::Exit).
                            let (owner, id) = (r >> 17, (r >> 1) & 0xFFFF);
                            if id == 0 {
                                // The code wrote r15 (a computed branch).
                                self.refill();
                                fallthrough = u32::MAX;
                            } else {
                                let x = jit().exit(owner, id);
                                let isz = if thumb { 2 } else { 4 };
                                self.cpu.r[15] = x.pc.wrapping_add(2 * isz);
                                match x.pipe {
                                    Some((p0, p1)) => self.cpu.pipe = [p0, p1],
                                    None => self.refill(),
                                }
                                interp_next = x.ret == RET_INTERP;
                                // Stopped inside a block: interpret to its end
                                // without starting regions on the way.
                                fallthrough = if x.mid || interp_next { x.pc } else { u32::MAX };
                            }
                            if unsafe { PENDING_FLUSH } {
                                unsafe { PENDING_FLUSH = false };
                                jit().flush();
                            }
                            if check {
                                verify::after(self, pc | thumb as u32, block);
                            }
                            if self.sys.halted {
                                break;
                            }
                            continue;
                        }
                    }
                    None => {
                        jit().stats.miss += 1;
                        if (pc != fallthrough || unsafe { HEAT_ALL }) && jit().heat(pc, thumb) {
                            let mut t = GbaTarget::new(self);
                            jit().compile(&mut t, pc, thumb, install);
                            continue;
                        }
                    }
                }
            }
            if interp_next {
                jit().stats.after_interp += 1;
            }
            verify::histo(self.cpu.next_pc() | self.cpu.thumb() as u32);
            interp_next = false;
            jit().stats.interp_steps += 1;
            let thumb = self.cpu.thumb();
            let pc = self.cpu.next_pc();
            fallthrough = if pc == fallthrough { pc.wrapping_add(if thumb { 2 } else { 4 }) } else { u32::MAX };
            let t0 = self.sys.now;
            resumed = u32::MAX;
            self.cpu.step(&mut self.sys);
            jit().stats.cycles_interp += self.sys.now - t0;
            if self.sys.halted {
                break;
            }
        }
        unsafe { FALLTHROUGH = fallthrough };
        false
    }
}

/// Debugging: checks compiled calls against the interpreter. Before a call
/// the whole machine is copied; after it, the copy is restored and the
/// interpreter runs to the cycle where compiled code stopped, and the two
/// machines must match byte for byte. The first mismatch is kept for the
/// host to inspect (see lib.rs `jit_debug`).
pub mod verify {
    use super::*;

    pub struct State {
        /// Calls to check per entry point (0 = off).
        pub per_entry: u8,
        counts: Vec<u8>,
        pre: Vec<u8>,
        pub jit: Vec<u8>,
        pub interp: Vec<u8>,
        pub checked: u32,
        pub mismatches: u32,
        pub key: u32,
        pub block: u32,
        /// (pc, time) before each instruction: compiled code (with
        /// Translator::trace) and the interpreter, for the last check.
        pub tj: Vec<(u32, u64)>,
        pub ti: Vec<(u32, u64)>,
        tracing: bool,
    }

    pub static mut V: State = State {
        per_entry: 0,
        counts: Vec::new(),
        pre: Vec::new(),
        jit: Vec::new(),
        interp: Vec::new(),
        checked: 0,
        mismatches: 0,
        key: 0,
        block: 0,
        tj: Vec::new(),
        ti: Vec::new(),
        tracing: false,
    };

    pub fn trace(pc: u32, t: u64) {
        let v = v();
        if v.tracing && v.tj.len() < 4096 {
            v.tj.push((pc, t));
        }
    }

    #[allow(static_mut_refs)]
    pub fn v() -> &'static mut State {
        unsafe { &mut V }
    }

    const SIZE: usize = core::mem::size_of::<Gba>();

    pub fn set(per_entry: u32) {
        let v = v();
        jit().tr.trace = per_entry != 0;
        jit().flush();
        v.per_entry = per_entry.min(255) as u8;
        v.counts = vec![0; 1 << 16];
        v.pre = vec![0; SIZE];
        v.jit = vec![0; SIZE];
        v.interp = vec![0; SIZE];
        v.checked = 0;
        v.mismatches = 0;
    }

    #[inline(always)]
    pub fn wanted(key: u32) -> bool {
        let v = v();
        if v.per_entry == 0 || v.mismatches != 0 {
            return false;
        }
        let c = &mut v.counts[((key >> 1) ^ (key >> 17)) as usize & 0xFFFF];
        if *c >= v.per_entry {
            return false;
        }
        *c += 1;
        true
    }

    fn copy_out(g: &Gba, to: &mut [u8]) {
        unsafe { core::ptr::copy_nonoverlapping(g as *const Gba as *const u8, to.as_mut_ptr(), SIZE) }
    }

    pub fn before(g: &Gba) {
        let v = v();
        copy_out(g, &mut v.pre);
        v.tj.clear();
        v.ti.clear();
        v.tracing = true;
    }

    pub fn after(g: &mut Gba, key: u32, block: u32) {
        let v = v();
        v.tracing = false;
        v.checked += 1;
        copy_out(g, &mut v.jit);
        let end = g.sys.now;
        unsafe { core::ptr::copy_nonoverlapping(v.pre.as_ptr(), g as *mut Gba as *mut u8, SIZE) }
        let mut first = true;
        while g.sys.now < end {
            if g.sys.irq_line && !g.cpu.irq_disabled() && !first {
                g.cpu.irq(&mut g.sys);
            }
            first = false;
            if v.ti.len() < 4096 {
                v.ti.push((g.cpu.next_pc(), g.sys.now));
            }
            g.cpu.step(&mut g.sys);
            if g.sys.halted {
                break;
            }
        }
        copy_out(g, &mut v.interp);
        if v.interp != v.jit {
            v.mismatches += 1;
            v.key = key;
            v.block = block;
            // Carry on from the interpreter's result.
        }
    }

    pub static mut HISTO: Option<std::collections::HashMap<u32, u32>> = None;

    /// Debugging: count pcs (see lib.rs jit_debug 13/14).
    #[allow(static_mut_refs)]
    pub fn histo(pc: u32) {
        unsafe {
            if let Some(h) = HISTO.as_mut() {
                *h.entry(pc).or_insert(0) += 1;
                // Per-region totals under 0xF00000r0 | thumb.
                *h.entry(0xF000_0000 | ((pc >> 24) << 4) | (pc & 1)).or_insert(0) += 1;
            }
        }
    }

    /// Compiled calls: count under pc | 0x4000_0000, cycles under pc | 0x2000_0000.
    #[allow(static_mut_refs)]
    pub fn histo_call(pc: u32, cycles: u32) {
        unsafe {
            if let Some(h) = HISTO.as_mut() {
                *h.entry(pc | 0x4000_0000).or_insert(0) += 1;
                let c = h.entry(pc | 0x2000_0000).or_insert(0);
                *c = c.wrapping_add(cycles);
            }
        }
    }

    /// Top entries of the histogram as (pc, count) pairs, into `out`: class 0
    /// interpreted steps, 4 compiled calls, 2 compiled cycles.
    #[allow(static_mut_refs)]
    pub fn histo_top(out: &mut Vec<u32>, class: u32) {
        out.clear();
        unsafe {
            if let Some(h) = HISTO.as_ref() {
                let keep = |k: u32| if class == 0 { k >> 28 == 0 || k >> 28 == 0xF } else { k >> 28 == class };
                let mut v: Vec<_> = h.iter().filter(|(&k, _)| keep(k)).map(|(&k, &c)| (c, k & !0x6000_0000)).collect();
                v.sort_unstable_by(|a, b| b.cmp(a));
                for (c, k) in v.into_iter().take(64) {
                    out.push(k);
                    out.push(c);
                }
            }
        }
    }

    pub fn ptr(i: u32) -> u32 {
        let v = v();
        (match i {
            0 => v.pre.as_ptr(),
            1 => v.jit.as_ptr(),
            2 => v.interp.as_ptr(),
            3 => v.tj.as_ptr() as *const u8,
            _ => v.ti.as_ptr() as *const u8,
        }) as u32
    }

    pub fn trace_len(i: u32) -> u32 {
        let v = v();
        (if i == 0 { v.tj.len() } else { v.ti.len() }) as u32
    }
}
