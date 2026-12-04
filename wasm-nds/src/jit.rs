// The DS side of the ARM-to-Wasm JIT (arm-jit/), for both CPUs: what the
// translator needs to know about each one (memory map, timing, register
// layout), the helpers compiled code calls for everything off its fast paths,
// and the dispatcher that runs compiled code in place of the interpreter in
// Nds::run9 / run7.
//
// Each CPU has its own Jit (code cache, translator). Only one CPU runs at a
// time, so they share the context block and the helpers, which act on the CPU
// in CUR. Code can live in memory both CPUs write (main RAM, shared WRAM), so
// the two Jits share one code-line map with a bit each: a store from either
// CPU, or DMA, drops what either compiled there.
//
// Compiled code lives in WebAssembly modules the host builds from bytes we
// hand it (`jit_install` import), so it only runs in a Wasm host.

use crate::arm::{jit_offsets, Bus, Cpu};
use crate::nds::Nds;
use crate::sys::{Bus7, Bus9, Sys, ARM7, ARM9};
use arm_jit::{Ctx, Fast, Jit, Layout, Match, Target, LINE_SHIFT, RET_INTERP};

// Code lines (64 bytes) by region, numbered across both CPUs.
const MAIN_LINES: usize = 0x40_0000 >> LINE_SHIFT;
const SHARED_OFF: usize = MAIN_LINES;
const WRAM7_OFF: usize = SHARED_OFF + (0x8000 >> LINE_SHIFT);
const ITCM_OFF: usize = WRAM7_OFF + (0x1_0000 >> LINE_SHIFT);
const LINES: usize = ITCM_OFF + (0x8000 >> LINE_SHIFT);

/// One byte per code line: bit 0 if the ARM9 compiled code from it, bit 1
/// the ARM7.
pub static mut CODE: [u8; LINES] = [0; LINES];
/// The running CPU's budget and exit request (see arm_jit::Ctx).
pub static mut CTX: Ctx = Ctx { limit: 0, exit: 0 };
/// The CPU whose compiled code is running (helpers act on it).
static mut CUR: usize = ARM9;
static mut JIT: [*mut Jit; 2] = [core::ptr::null_mut(); 2];
/// Compiled code is running (a helper it called is on the stack).
static mut IN_CALL: bool = false;
/// flush() was called from inside compiled code: drop that CPU's code once
/// the call has returned and its exit has been resolved.
static mut PENDING_FLUSH: [bool; 2] = [false; 2];
/// See wasm-gba/src/jit.rs: the next pc while interpreting the rest of a
/// block compiled code stopped in.
static mut FALLTHROUGH: [u32; 2] = [u32::MAX; 2];
/// Refill costs by [kind][region] (Target::reload_table), per CPU.
static mut RELOAD: [[u8; 1024]; 2] = [[0; 1024]; 2];
/// The host runs modules that use Wasm tail calls and gives them the
/// function table: compiled code can chain (arm_jit::Jit::chain).
static mut TAIL_CALLS: bool = false;

pub fn set_tail_calls(on: bool) {
    unsafe { TAIL_CALLS = on };
}

pub fn tail_calls() -> bool {
    unsafe { TAIL_CALLS }
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
extern "C" {
    /// Compile `len` bytes at `ptr` as a module and put its `f0` in our
    /// function table at `slot` (0: a new slot). Returns the slot, 0 on
    /// failure. `len` 0 clears `slot` (its function was dropped).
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
pub fn jit(cpu: usize) -> &'static mut Jit {
    unsafe {
        if JIT[cpu].is_null() {
            let mut j = Jit::new(CODE.as_mut_ptr(), LINES);
            j.page_bit = 1 << cpu;
            j.release = Some(release);
            JIT[cpu] = Box::into_raw(Box::new(j));
        }
        &mut *JIT[cpu]
    }
}

/// This CPU's JIT exists (it has been turned on at some point).
pub fn exists(cpu: usize) -> bool {
    unsafe { !JIT[cpu].is_null() }
}

pub fn enabled(cpu: usize) -> bool {
    unsafe { !JIT[cpu].is_null() && (*JIT[cpu]).enabled }
}

/// Drop one CPU's compiled code (its memory map changed).
pub fn flush(cpu: usize) {
    unsafe {
        if JIT[cpu].is_null() {
            return;
        }
        if IN_CALL {
            PENDING_FLUSH[cpu] = true;
            CTX.exit = 1;
        } else {
            (*JIT[cpu]).flush();
            PIPE_LOADED[cpu] = false;
            // A state load or power-on: the old pc means nothing now.
            FALLTHROUGH[cpu] = u32::MAX;
        }
    }
}

/// Drop both CPUs' compiled code (a state was loaded, WRAMCNT changed).
pub fn flush_all() {
    flush(ARM9);
    flush(ARM7);
}

#[cold]
#[inline(never)]
fn written(line: usize) {
    let bits = unsafe { CODE[line] };
    for cpu in [ARM9, ARM7] {
        if bits & (1 << cpu) != 0 {
            jit(cpu).invalidate_page(line as u32);
        }
    }
    unsafe { CTX.exit = 1 };
}

#[inline(always)]
fn note(line: usize) {
    if unsafe { CODE[line] } != 0 {
        written(line);
    }
}

/// A write to main RAM at `addr` (call before or after the store).
#[inline(always)]
pub fn note_main(addr: u32) {
    note(((addr & 0x3F_FFFF) >> LINE_SHIFT) as usize);
}

/// A write to shared WRAM at physical offset `i`.
#[inline(always)]
pub fn note_shared(i: usize) {
    note(SHARED_OFF + (i >> LINE_SHIFT));
}

#[inline(always)]
pub fn note_wram7(addr: u32) {
    note(WRAM7_OFF + ((addr & 0xFFFF) >> LINE_SHIFT) as usize);
}

#[inline(always)]
pub fn note_itcm(addr: u32) {
    note(ITCM_OFF + ((addr & 0x7FFF) >> LINE_SHIFT) as usize);
}

// ---- what the translator sees ----

struct DsTarget<'a, const I: usize> {
    sys: &'a mut Sys,
    lay: Layout,
    reads: [[Fast; 4]; 3],
    writes: [[Fast; 4]; 3],
    nreads: usize,
    nwrites: usize,
}

const NO_FAST: Fast = Fast { m: Match::Below(0), base: 0, mask: 0, cost: [0, 0], pages: None };

impl<'a, const I: usize> DsTarget<'a, I> {
    #[allow(static_mut_refs)]
    fn new(cpu: &Cpu, sys: &'a mut Sys) -> DsTarget<'a, I> {
        let o = jit_offsets();
        let base = cpu as *const Cpu as u32;
        let at = |i: usize| base + o[i] as u32;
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
            time: &sys.t[I] as *const u64 as u32,
            ctx: unsafe { &CTX as *const Ctx as u32 },
        };
        let code = unsafe { CODE.as_ptr() as u32 };
        let line = |off: usize, start: u32| code + (off as u32) + (start >> LINE_SHIFT);
        let wram = sys.wram.as_ptr() as u32;
        let mut regions: [(Match, u32, u32, u32, Option<u32>); 4] = [(Match::Below(0), 0, 0, 0, None); 4];
        let mut n = 0;
        let mut push = |m: Match, base: u32, mask: u32, cost: u32, pages: Option<u32>| {
            regions[n] = (m, base, mask, cost, pages);
            n += 1;
        };
        // In the order the core's bus checks them.
        if I == ARM9 {
            let c = &sys.cp15;
            if c.itcm_size != 0 {
                push(Match::Below(c.itcm_size), sys.itcm.as_ptr() as u32, 0x7FFF, 1, Some(line(ITCM_OFF, 0)));
            }
            if c.dtcm_mask != 0 {
                push(Match::MaskEq(c.dtcm_mask, c.dtcm_base), sys.dtcm.as_ptr() as u32, 0x3FFF, 1, None);
            }
            push(Match::Top(2), sys.main.as_ptr() as u32, 0x3F_FFFF, 1, Some(line(0, 0)));
            match sys.wramcnt & 3 {
                0 => push(Match::Top(3), wram, 0x7FFF, 1, Some(line(SHARED_OFF, 0))),
                1 => push(Match::Top(3), wram + 0x4000, 0x3FFF, 1, Some(line(SHARED_OFF, 0x4000))),
                2 => push(Match::Top(3), wram, 0x3FFF, 1, Some(line(SHARED_OFF, 0))),
                _ => {}
            }
        } else {
            push(Match::Top(2), sys.main.as_ptr() as u32, 0x3F_FFFF, 4, Some(line(0, 0)));
            let w7 = sys.wram7.as_ptr() as u32;
            push(Match::Top9(7), w7, 0xFFFF, 2, Some(line(WRAM7_OFF, 0)));
            match sys.wramcnt & 3 {
                0 => push(Match::Top9(6), w7, 0xFFFF, 2, Some(line(WRAM7_OFF, 0))),
                1 => push(Match::Top9(6), wram, 0x3FFF, 2, Some(line(SHARED_OFF, 0))),
                2 => push(Match::Top9(6), wram + 0x4000, 0x3FFF, 2, Some(line(SHARED_OFF, 0x4000))),
                _ => push(Match::Top9(6), wram, 0x7FFF, 2, Some(line(SHARED_OFF, 0))),
            }
        }
        let mut reads = [[NO_FAST; 4]; 3];
        let mut writes = [[NO_FAST; 4]; 3];
        for size in 0..3 {
            for (k, &(m, base, mask, cost, pages)) in regions[..n].iter().enumerate() {
                reads[size][k] = Fast { m, base, mask, cost: [cost, cost], pages: None };
                writes[size][k] = Fast { m, base, mask, cost: [cost, cost], pages };
            }
        }
        DsTarget { sys, lay, reads, writes, nreads: n, nwrites: n }
    }
}

/// Cycles for an instruction fetch (Bus9/Bus7::fetch16/fetch32).
fn fetch_cost(cpu: usize, addr: u32) -> u32 {
    if cpu == ARM9 {
        1
    } else if addr >> 24 == 2 {
        4
    } else {
        2
    }
}

impl<const I: usize> Target for DsTarget<'_, I> {
    const V5: bool = I == ARM9;

    fn layout(&self) -> Layout {
        self.lay
    }

    fn code(&mut self, addr: u32, thumb: bool) -> Option<u32> {
        // Mirrors Bus9/Bus7's fetches for the memory we track writes to.
        let s = &mut *self.sys;
        let (mem, off): (&[u8], usize) = if addr >> 24 == 2 {
            (&s.main, (addr & 0x3F_FFFF) as usize)
        } else if I == ARM9 {
            if addr < s.cp15.itcm_size {
                (&s.itcm, (addr & 0x7FFF) as usize)
            } else if addr >> 24 == 3 {
                (&s.wram, s.shared9(addr)?)
            } else if (0xFFFF_0000..0xFFFF_1000).contains(&addr) {
                // The BIOS's IRQ dispatcher (never written: no code line).
                (&s.bios9, (addr & 0xFFF) as usize)
            } else {
                return None;
            }
        } else if addr < 0x4000 {
            (&s.bios7, addr as usize)
        } else if addr >> 24 == 3 {
            match s.shared7(addr) {
                Some(i) if addr & 0x80_0000 == 0 => (&s.wram, i),
                _ => (&s.wram7, (addr & 0xFFFF) as usize),
            }
        } else {
            return None;
        };
        Some(if thumb {
            let o = off & !1;
            u16::from_le_bytes([mem[o], mem[o + 1]]) as u32
        } else {
            let o = off & !3;
            u32::from_le_bytes([mem[o], mem[o + 1], mem[o + 2], mem[o + 3]])
        })
    }

    fn fetch_cost(&self, addr: u32, _thumb: bool, _seq: bool) -> u32 {
        fetch_cost(I, addr)
    }

    fn max_fetch(&self) -> u32 {
        if I == ARM9 {
            1
        } else {
            4
        }
    }

    #[allow(static_mut_refs)]
    fn reload_table(&self) -> u32 {
        unsafe { RELOAD[I].as_ptr() as u32 }
    }

    fn idle_cost(&self) -> u32 {
        if I == ARM9 {
            1
        } else {
            2
        }
    }

    fn exec_helper(&self) -> bool {
        true
    }

    fn fast_reads(&self, size: u32) -> &[Fast] {
        &self.reads[(size >> 1) as usize][..self.nreads]
    }

    fn fast_writes(&self, size: u32) -> &[Fast] {
        &self.writes[(size >> 1) as usize][..self.nwrites]
    }

    fn max_access(&self) -> u32 {
        self.max_fetch()
    }

    fn page(&self, addr: u32) -> Option<u32> {
        let s = &*self.sys;
        let line = if addr >> 24 == 2 {
            ((addr & 0x3F_FFFF) >> LINE_SHIFT) as usize
        } else if I == ARM9 {
            if addr < s.cp15.itcm_size {
                ITCM_OFF + ((addr & 0x7FFF) >> LINE_SHIFT) as usize
            } else if addr >> 24 == 3 {
                SHARED_OFF + (s.shared9(addr)? >> LINE_SHIFT)
            } else {
                return None;
            }
        } else if addr >> 24 == 3 {
            match s.shared7(addr) {
                Some(i) if addr & 0x80_0000 == 0 => SHARED_OFF + (i >> LINE_SHIFT),
                _ => WRAM7_OFF + ((addr & 0xFFFF) >> LINE_SHIFT) as usize,
            }
        } else {
            return None;
        };
        Some(line as u32)
    }

    fn loop_is_pure(&mut self, start: u32, end: u32) -> bool {
        if I == ARM9 {
            // The interpreter's check reads through the data bus, which sees
            // DTCM where it overlays code; DTCM stores don't drop compiled
            // code, so there "pure" (check at run time) is the safe answer.
            // The same goes for ITCM sized past 32 MB: fetches (and the
            // code-line map) see main RAM there, data reads see ITCM.
            let c = &self.sys.cp15;
            if (start..end)
                .step_by(2)
                .any(|a| a & c.dtcm_mask == c.dtcm_base || (a < c.itcm_size && a >> 24 == 2))
            {
                return true;
            }
            Cpu::loop_is_pure(&mut Bus9(self.sys), start, end)
        } else {
            Cpu::loop_is_pure(&mut Bus7(self.sys), start, end)
        }
    }
}

/// Fill a CPU's refill-cost table (constant: DS timing doesn't change).
#[allow(static_mut_refs)]
fn update_reload(cpu: usize) {
    for kind in 0..4 {
        for r in 0..256u32 {
            unsafe { RELOAD[cpu][kind * 256 + r as usize] = fetch_cost(cpu, r << 24) as u8 };
        }
    }
}

// ---- helpers called from compiled code ----

#[inline(always)]
fn nds() -> &'static mut Nds {
    crate::nds_mut()
}

#[inline(always)]
fn cur() -> usize {
    unsafe { CUR }
}

/// After a slow access: tell compiled code to leave if the interpreter would
/// stop before the next instruction (Nds::run9/run7's loop).
#[inline(always)]
fn post(n: &Nds) {
    let i = cur();
    let cpu = if i == ARM9 { &n.arm9 } else { &n.arm7 };
    if n.sys.halted[i] || (n.sys.irq_line[i] && !cpu.irq_disabled()) {
        unsafe { CTX.exit = 1 };
    }
}

macro_rules! bus_op {
    ($n:ident, $b:ident => $e:expr) => {
        if cur() == ARM9 {
            let $b = &mut Bus9(&mut $n.sys);
            $e
        } else {
            let $b = &mut Bus7(&mut $n.sys);
            $e
        }
    };
}

#[no_mangle]
pub extern "C" fn jit_r8(addr: u32, seq: u32) -> u32 {
    let n = nds();
    let v = bus_op!(n, b => b.read8(addr, seq != 0));
    post(n);
    v
}

#[no_mangle]
pub extern "C" fn jit_r16(addr: u32, seq: u32) -> u32 {
    let n = nds();
    let v = bus_op!(n, b => b.read16(addr, seq != 0));
    post(n);
    v
}

#[no_mangle]
pub extern "C" fn jit_r32(addr: u32, seq: u32) -> u32 {
    let n = nds();
    let v = bus_op!(n, b => b.read32(addr, seq != 0));
    post(n);
    v
}

#[no_mangle]
pub extern "C" fn jit_w8(addr: u32, v: u32, seq: u32) {
    let n = nds();
    bus_op!(n, b => b.write8(addr, v as u8, seq != 0));
    post(n);
}

#[no_mangle]
pub extern "C" fn jit_w16(addr: u32, v: u32, seq: u32) {
    let n = nds();
    bus_op!(n, b => b.write16(addr, v as u16, seq != 0));
    post(n);
}

#[no_mangle]
pub extern "C" fn jit_w32(addr: u32, v: u32, seq: u32) {
    let n = nds();
    bus_op!(n, b => b.write32(addr, v, seq != 0));
    post(n);
}

#[no_mangle]
pub extern "C" fn jit_mulc(lhs: u32, rhs: u32, acc: u32) -> u32 {
    crate::arm::mul_carry_lo(lhs, rhs, acc) as u32
}

#[no_mangle]
pub extern "C" fn jit_mulch(lhs: u32, rhs: u32, acc_hi: u32, signed: u32) -> u32 {
    crate::arm::mul_carry_hi(lhs, rhs, acc_hi, signed != 0) as u32
}

/// Debugging only (Translator::trace, never on here).
#[no_mangle]
pub extern "C" fn jit_trace(_pc: u32, _t: u64) {}

/// MRS/MSR for compiled code, or (condition field 0xF, see
/// arm_jit::Target::exec_helper) any other ARM instruction, run by the
/// interpreter.
#[no_mangle]
pub extern "C" fn jit_psr(op: u32) {
    let n = nds();
    let i = cur();
    if op >> 28 == 0xF {
        // It passed its condition (compiled code checked it).
        let op = (op & 0x0FFF_FFFF) | 0xE000_0000;
        if i == ARM9 {
            n.arm9.exec_one(&mut Bus9(&mut n.sys), op);
        } else {
            n.arm7.exec_one(&mut Bus7(&mut n.sys), op);
        }
        // Writing r15 (data processing to r15, LDM with r15: the exec
        // instructions with Term::Indirect) refilled the pipeline; compiled
        // code leaves next.
        let block = op & 0x0E00_0000 == 0x0800_0000;
        let pc_write = if block { op & (1 << 20) != 0 && op & 0x8000 != 0 } else { op & 0x0C00_0000 == 0 && (op >> 12) & 0xF == 15 };
        unsafe { PIPE_LOADED[i] = pc_write };
    } else if i == ARM9 {
        n.arm9.psr_op(op);
    } else {
        n.arm7.psr_op(op);
    }
    post(n);
}

/// The exec helper ran a branch, so the pipeline is already the
/// interpreter's for the new pc (see jit_psr).
static mut PIPE_LOADED: [bool; 2] = [false; 2];

#[no_mangle]
pub extern "C" fn jit_idle(branch: u32, target: u32) {
    let n = nds();
    if cur() == ARM9 {
        n.arm9.idle_check(&mut Bus9(&mut n.sys), branch, target);
    } else {
        n.arm7.idle_check(&mut Bus7(&mut n.sys), branch, target);
    }
}

// ---- the dispatcher ----

impl Nds {
    /// Turn compiled code on or off for both CPUs.
    pub fn set_jit(&mut self, on: bool) {
        for cpu in [ARM9, ARM7] {
            // Off and never on: nothing to drop, and allocating the cache
            // would grow memory under the host's views for nothing.
            if !on && !enabled(cpu) && unsafe { JIT[cpu].is_null() } {
                continue;
            }
            let j = jit(cpu);
            j.flush();
            j.install_fails = 0;
            j.install_flushed = false;
            j.enabled = on;
            j.chain = unsafe { TAIL_CALLS };
            update_reload(cpu);
        }
    }

    /// One interpreter step (the body of run9/run7's loop).
    #[inline(always)]
    fn interp<const I: usize>(&mut self) {
        let sys = &mut self.sys;
        if I == ARM9 {
            let mut bus = Bus9(sys);
            if bus.0.irq_line[ARM9] && !self.arm9.irq_disabled() {
                bus.0.irq_count[ARM9] += 1;
                self.arm9.irq(&mut bus);
            }
            self.arm9.step(&mut bus);
        } else {
            let mut bus = Bus7(sys);
            if bus.0.irq_line[ARM7] && !self.arm7.irq_disabled() {
                bus.0.irq_count[ARM7] += 1;
                self.arm7.irq(&mut bus);
            }
            self.arm7.step(&mut bus);
        }
    }

    /// Refill the prefetched opcodes for the current pc the way the
    /// interpreter's fetches would have (same side effects, no time).
    fn refill<const I: usize>(&mut self) {
        let t = self.sys.t[I];
        let (cpu, sys) = if I == ARM9 { (&mut self.arm9, &mut self.sys) } else { (&mut self.arm7, &mut self.sys) };
        let thumb = cpu.thumb();
        let pc = cpu.next_pc();
        let isz = if thumb { 2 } else { 4 };
        // I/O reads (timers, VCOUNT) depend on the cycle. Only a branch exit
        // refills from I/O (code next to it isn't compiled), and it charged
        // both fetches: take them back and fetch at the interpreter's cycles.
        let io = pc >> 24 == 4 || pc.wrapping_add(isz) >> 24 == 4;
        if io {
            sys.t[I] -= (fetch_cost(I, pc) + fetch_cost(I, pc.wrapping_add(isz))) as u64;
        }
        let p = if I == ARM9 {
            let b = &mut Bus9(sys);
            if thumb {
                [b.fetch16(pc, false), b.fetch16(pc.wrapping_add(2), true)]
            } else {
                [b.fetch32(pc, false), b.fetch32(pc.wrapping_add(4), true)]
            }
        } else {
            let b = &mut Bus7(sys);
            if thumb {
                [b.fetch16(pc, false), b.fetch16(pc.wrapping_add(2), true)]
            } else {
                [b.fetch32(pc, false), b.fetch32(pc.wrapping_add(4), true)]
            }
        };
        cpu.pipe = p;
        if !io {
            self.sys.t[I] = t;
        }
    }

    #[inline(always)]
    fn cpu<const I: usize>(&mut self) -> &mut Cpu {
        if I == ARM9 {
            &mut self.arm9
        } else {
            &mut self.arm7
        }
    }

    /// Nds::run9/run7's loop with compiled code: runs CPU I until `target`
    /// or a halt.
    pub fn run_jit<const I: usize>(&mut self, target: u64) {
        // Compiled code that trapped (a bug) left IN_CALL set: flushes since
        // then were only deferred, so do them now.
        unsafe {
            if IN_CALL {
                IN_CALL = false;
                PIPE_LOADED = [false; 2];
                for c in [ARM9, ARM7] {
                    if PENDING_FLUSH[c] {
                        PENDING_FLUSH[c] = false;
                        jit(c).flush();
                    }
                }
            }
        }
        let mut interp_next = false;
        let mut fallthrough = unsafe { FALLTHROUGH[I] };
        while self.sys.t[I] < target {
            // A misaligned pc (an ARM-state jump to an odd address) is the
            // interpreter's: its next step realigns it.
            let misaligned = self.cpu::<I>().next_pc() & if self.cpu::<I>().thumb() { 1 } else { 3 } != 0;
            if !interp_next && !misaligned && !(self.sys.irq_line[I] && !self.cpu::<I>().irq_disabled()) {
                let cpu = self.cpu::<I>();
                let thumb = cpu.thumb();
                let pc = cpu.next_pc();
                let pipe = cpu.pipe;
                // Copied out: no borrow of the cache may live across the
                // call, since stores from compiled code invalidate through it.
                let found = jit(I).lookup(pc, thumb).copied();
                match found {
                    Some(e) => {
                        if e.func == 0 {
                            jit(I).stats.negative += 1;
                        } else if e.op0 != pipe[0] || e.op1 != pipe[1] {
                            jit(I).stats.pipe_mismatch += 1;
                        } else {
                            let (func, block) = (e.func, e.block);
                            unsafe {
                                CTX.limit = target;
                                CTX.exit = 0;
                                CUR = I;
                                IN_CALL = true;
                            }
                            jit(I).stats.calls += 1;
                            let t0 = self.sys.t[I];
                            // Helpers mutate the machine through nds_mut().
                            crate::lend(self);
                            let r = arm_jit::call(func, block) as u32;
                            unsafe { IN_CALL = false };
                            jit(I).stats.cycles_jit += self.sys.t[I] - t0;
                            self.cpu::<I>().seq = r & 1 != 0;
                            // (owner << 17) | (exit << 1) | seq: with chaining
                            // on, the region that left may not be the one
                            // called (or in its instruction set).
                            let (owner, id) = (r >> 17, (r >> 1) & 0xFFFF);
                            if id == 0 {
                                // The code wrote r15 (a computed branch).
                                if unsafe { PIPE_LOADED[I] } {
                                    unsafe { PIPE_LOADED[I] = false };
                                    // An exception return, usually into the
                                    // middle of compiled code where an IRQ
                                    // came in: interpret to the next entry
                                    // rather than compile a region at every
                                    // interrupted pc.
                                    fallthrough = self.cpu::<I>().next_pc();
                                } else {
                                    self.refill::<I>();
                                    fallthrough = u32::MAX;
                                }
                            } else {
                                let x = jit(I).exit(owner, id);
                                let isz = if self.cpu::<I>().thumb() { 2 } else { 4 };
                                self.cpu::<I>().r[15] = x.pc.wrapping_add(2 * isz);
                                match x.pipe {
                                    Some((p0, p1)) => self.cpu::<I>().pipe = [p0, p1],
                                    None => self.refill::<I>(),
                                }
                                interp_next = x.ret == RET_INTERP;
                                fallthrough = if x.mid || interp_next { x.pc } else { u32::MAX };
                            }
                            if unsafe { PENDING_FLUSH[I] } {
                                unsafe { PENDING_FLUSH[I] = false };
                                jit(I).flush();
                            }
                            let other = I ^ 1;
                            if unsafe { PENDING_FLUSH[other] } {
                                unsafe { PENDING_FLUSH[other] = false };
                                jit(other).flush();
                            }
                            if self.sys.halted[I] {
                                break;
                            }
                            continue;
                        }
                    }
                    None => {
                        jit(I).stats.miss += 1;
                        if pc != fallthrough && jit(I).heat(pc, thumb) {
                            let (cpu, sys) = if I == ARM9 { (&self.arm9, &mut self.sys) } else { (&self.arm7, &mut self.sys) };
                            let mut t = DsTarget::<I>::new(cpu, sys);
                            jit(I).compile(&mut t, pc, thumb, install);
                            continue;
                        }
                    }
                }
            }
            let j = jit(I);
            if interp_next {
                j.stats.after_interp += 1;
            }
            interp_next = false;
            j.stats.interp_steps += 1;
            let cpu = self.cpu::<I>();
            let (thumb, pc) = (cpu.thumb(), cpu.next_pc());
            fallthrough = if pc == fallthrough { pc.wrapping_add(if thumb { 2 } else { 4 }) } else { u32::MAX };
            let t0 = self.sys.t[I];
            self.interp::<I>();
            jit(I).stats.cycles_interp += self.sys.t[I] - t0;
            if self.sys.halted[I] {
                break;
            }
        }
        unsafe { FALLTHROUGH[I] = fallthrough };
    }
}
