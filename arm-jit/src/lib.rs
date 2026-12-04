// ARM-to-WebAssembly JIT shared by the GBA and DS cores.
//
// Hot ARM/Thumb code is translated into WebAssembly functions at runtime. The
// host compiles them (`WebAssembly.Module` on the bytes we build) and puts
// them in the core's function table, so the core calls them like any function
// pointer. Each function covers a region of basic blocks reachable from its
// entry by direct branches; it keeps ARM registers in Wasm locals and returns
// to the core's dispatcher on calls, returns, indirect branches, instructions
// it doesn't translate (they run in the interpreter), and whenever the
// interpreter would stop: the time budget, a pending interrupt, a halt.
// With `Jit::chain`, a function that leaves for a pc another compiled
// function covers tail-calls it instead, when the dispatcher would have
// called it next anyway.
//
// The contract is that the machine behaves exactly as the interpreter does:
// the same registers, memory and cycle count at every instruction boundary
// where control returns to the core. See translate.rs for how timing and
// exits are kept exact, and `Jit` for the code cache and invalidation.

pub mod translate;
pub mod wasm;

/// Absolute linear-memory addresses of the CPU and timing state the
/// generated code reads and writes. The core's machine never moves after
/// allocation, so these are baked into the code as constants.
#[derive(Clone, Copy, Default)]
pub struct Layout {
    /// cpu.r[0] (16 x u32).
    pub r: u32,
    /// cpu.n, z, c, v (bool bytes).
    pub n: u32,
    pub z: u32,
    pub c: u32,
    pub v: u32,
    /// cpu.cpsr (u32, bits 0..27).
    pub cpsr: u32,
    /// cpu.seq (bool byte).
    pub seq: u32,
    /// cpu.pipe (2 x u32).
    pub pipe: u32,
    /// Idle-loop detection state: idle_pc (u32), idle_pure, idle_seen (bool bytes).
    pub idle_pc: u32,
    pub idle_pure: u32,
    pub idle_seen: u32,
    /// This CPU's cycle counter (u64).
    pub time: u32,
    /// The `Ctx` this CPU runs under.
    pub ctx: u32,
}

/// Shared between the dispatcher, the generated code and the helpers.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Ctx {
    /// Run instructions only while the cycle counter is below this.
    pub limit: u64,
    /// Set by helpers when the dispatcher must take over at the next
    /// instruction boundary (interrupt pending, halted, code overwritten).
    pub exit: u32,
}

/// Where compiled code stopped. Generated code returns
/// `(owner << 17) | (id << 1) | seq`: id 0 means the code wrote r15 (and the
/// T bit) itself; otherwise the exit is `Jit::exit(owner, id)` (owner is the
/// function record that left, which with chaining needn't be the one the
/// dispatcher called) and the dispatcher writes r15 and the pipeline. `seq`
/// is the CPU's sequential flag either way.
#[derive(Clone, Copy, Debug)]
pub struct Exit {
    /// The next instruction (same instruction set as the region).
    pub pc: u32,
    /// The two prefetched opcodes there, when known (otherwise the
    /// dispatcher fetches them).
    pub pipe: Option<(u32, u32)>,
    /// RET_OK, or RET_INTERP: interpret one instruction first.
    pub ret: i32,
    /// Stopped inside a block (not a place to start a region).
    pub mid: bool,
}

/// How a fast-path region is recognised from the address.
#[derive(Clone, Copy)]
pub enum Match {
    /// addr >> 24 == v
    Top(u32),
    /// addr >> 23 == v
    Top9(u32),
    /// addr < v
    Below(u32),
    /// addr & m == v
    MaskEq(u32, u32),
    /// lo <= addr < lo + len
    Range(u32, u32),
}

/// A memory region the generated code accesses directly. Checked in order;
/// the first match wins, anything else goes through the core's helper.
#[derive(Clone, Copy)]
pub struct Fast {
    pub m: Match,
    /// Linear address of the region's backing array.
    pub base: u32,
    /// Offset mask within the array (before alignment).
    pub mask: u32,
    /// Cycles for this access size, [nonsequential, sequential].
    pub cost: [u32; 2],
    /// For writes: linear address of this region's code-line bytes (one per
    /// `1 << LINE_SHIFT` bytes of `addr & mask`). Nonzero means compiled code lives there and
    /// the write must go through the helper, which invalidates it.
    pub pages: Option<u32>,
}

/// Code is tracked for invalidation in lines of this many bytes (log2):
/// small enough that stack and data writes rarely share a line with code.
pub const LINE_SHIFT: u32 = 6;

/// What the translator needs from a core.
pub trait Target {
    /// ARMv5TE (the DS's ARM9).
    const V5: bool;
    fn layout(&self) -> Layout;
    /// The opcode at `addr` for translation (no side effects), or None if
    /// code there must always be interpreted.
    fn code(&mut self, addr: u32, thumb: bool) -> Option<u32>;
    /// Cycles for an instruction fetch at a known address.
    fn fetch_cost(&self, addr: u32, thumb: bool, seq: bool) -> u32;
    /// Upper bound on one fetch's cost anywhere.
    fn max_fetch(&self) -> u32;
    /// Linear address of a [kind][region] (4 x 256) u8 table of instruction
    /// fetch costs, for refilling the pipeline at a computed branch target:
    /// kind 0 ARM nonsequential, 1 ARM sequential, 2 Thumb nonsequential,
    /// 3 Thumb sequential. Region is address bits 24..31.
    fn reload_table(&self) -> u32;
    /// One internal cycle.
    fn idle_cost(&self) -> u32;
    /// Fast-path regions by access size (1, 2, 4).
    fn fast_reads(&self, size: u32) -> &[Fast];
    fn fast_writes(&self, size: u32) -> &[Fast];
    /// Upper bound on a data access's cost (fast or slow).
    fn max_access(&self) -> u32;
    /// The code line id holding `addr` (see LINE_SHIFT), if code there can be
    /// overwritten (RAM). Lines are numbered by the core; ROM has none.
    fn page(&self, addr: u32) -> Option<u32>;
    /// Stop translation before this address (e.g. a tracker hook).
    fn stop_before(&self, _addr: u32) -> bool {
        false
    }
    /// The core's psr helper also runs other ARM instructions through its
    /// interpreter: called with the opcode's condition field set to 0xF (never
    /// a PSR transfer's), it executes that one instruction (no fetch) with
    /// r15 = its address + 8, and when the instruction wrote r15 it leaves the
    /// pipeline refilled for the dispatcher. Lets regions keep going through
    /// rare system instructions (cp15, user-bank LDM/STM, exception returns).
    fn exec_helper(&self) -> bool {
        false
    }
    /// The interpreter's idle-loop purity test for a short backward Thumb
    /// branch's body [start, end).
    fn loop_is_pure(&mut self, start: u32, end: u32) -> bool;
}

/// Imported helper functions, in import order (indices 0..). Names are
/// "env"."<name>"; the host passes the core's `jit_<name>` exports.
pub const HELPERS: [&str; 11] = ["r8", "r16", "r32", "w8", "w16", "w32", "mulc", "mulch", "idle", "trace", "psr"];
pub const H_R8: u32 = 0;
pub const H_R16: u32 = 1;
pub const H_R32: u32 = 2;
pub const H_W8: u32 = 3;
pub const H_W16: u32 = 4;
pub const H_W32: u32 = 5;
pub const H_MULC: u32 = 6;
pub const H_MULCH: u32 = 7;
pub const H_IDLE: u32 = 8;
/// Debugging only (`Translator::trace`): called with (pc, time) before each
/// instruction.
pub const H_TRACE: u32 = 9;
/// MRS / MSR (ARM opcode), with every register and flag in memory; it may
/// switch mode (and register bank) and request an exit.
pub const H_PSR: u32 = 10;

/// Return values of a compiled function.
pub const RET_OK: i32 = 0;
/// Stopped before an instruction the interpreter must run (time budget).
pub const RET_INTERP: i32 = 1;

// ---- the code cache ----

// Entries by pc: sets of CACHE_WAYS, newest first. A region adds an entry
// for every block start, and a pc whose entry is evicted gets compiled again
// as a new region (adding more entries), so collisions snowball: a direct-
// mapped cache of 32K entries kept the DS's ARM9 recompiling ~1 region a frame
// in Platinum's overworld forever.
pub(crate) const CACHE_WAYS: usize = 4;
pub(crate) const SET_BITS: u32 = 14;
pub(crate) const HASH_MUL: u32 = 0x9E37_79B1;
const CACHE_SIZE: usize = CACHE_WAYS << SET_BITS;
// Visit counters for pcs not compiled yet, set-associative for the same
// reason: direct-mapped, two pcs sharing a slot reset each other's count, so
// code reached about as often as a neighbour (the DS's ARM7 IRQ dispatcher)
// never got compiled.
const HOT_WAYS: usize = 4;
const HOT_SET_BITS: u32 = 10;
const HOT_SIZE: usize = HOT_WAYS << HOT_SET_BITS;
/// Times a pc must be reached in the interpreter before it is compiled.
pub const HOT_THRESHOLD: u16 = 24;

/// Generated code reads `key`, `func` and `block` when it chains (see
/// Translator::emit_chain), so the layout is fixed.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Entry {
    /// pc | thumb (bit 0); 0xFFFF_FFFF = empty.
    pub key: u32,
    /// Function table index (0 = don't compile: interpret).
    pub func: u32,
    pub block: u32,
    /// The opcodes at pc and the next instruction when compiled, which the
    /// interpreter's prefetch must match for the entry to be used.
    pub op0: u32,
    pub op1: u32,
    /// Owning function record.
    pub owner: u32,
}

struct FnRec {
    alive: bool,
    slot: u32,
    /// Module size (counts against Jit::max_live_bytes while alive).
    bytes: u32,
    keys: Vec<u32>,
    pages: Vec<u32>,
    /// Exit table (index = id; 0 unused), kept after the record dies until
    /// the next compile, so a call that dropped its own code can still exit.
    exits: Vec<Exit>,
}

/// Statistics for benchmarking.
#[derive(Clone, Copy, Default, Debug)]
pub struct Stats {
    pub compiled: u32,
    pub failed: u32,
    pub invalidated: u32,
    pub bytes: u64,
    pub insns: u64,
    pub calls: u64,
    pub interp_steps: u64,
    /// Why the dispatcher interpreted: compiled code returned RET_INTERP, no
    /// entry at the pc, an interpret-only entry, the prefetched opcodes
    /// didn't match.
    pub after_interp: u64,
    pub miss: u64,
    pub negative: u64,
    pub pipe_mismatch: u64,
    /// Emulated cycles spent in compiled code and in the dispatcher's
    /// interpreter steps.
    pub cycles_jit: u64,
    pub cycles_interp: u64,
    pub evicted: u64,
    /// Times everything was dropped for exceeding max_live_bytes (or
    /// MAX_RECORDS).
    pub flushes: u32,
}

pub struct Jit {
    pub cache: Vec<Entry>,
    hot: Vec<(u32, u16)>,
    fns: Vec<FnRec>,
    /// Function ids by code page.
    page_fns: Vec<Vec<u32>>,
    /// One byte per code page: nonzero if compiled code lives there. The
    /// generated stores and the core's write paths check it.
    pub page_map: *mut u8,
    pub npages: usize,
    /// The bit this Jit sets in `page_map` (1 by default). Two CPUs that
    /// share memory (the DS's ARM9 and ARM7) share one map with a bit each,
    /// so a store from either one sees code compiled by both.
    pub page_bit: u8,
    free_slots: Vec<u32>,
    pub buf: Vec<u8>,
    pub tr: translate::Translator,
    pub stats: Stats,
    pub enabled: bool,
    /// Compiled code goes straight on to the next compiled region (a Wasm
    /// tail call) instead of returning to the dispatcher. The host must
    /// support tail calls and pass the function table as "env"."table".
    pub chain: bool,
    /// Debugging: stop compiling after this many regions (bisects a
    /// divergence down to the region that causes it).
    pub max_compiles: u32,
    /// Installs that may fail in a row before compiling stops (a browser
    /// that rejects every module shouldn't keep paying for translations).
    /// The first time, everything is dropped instead, in case the browser
    /// was out of memory for code; if no install has worked since that
    /// flush, it's for good.
    pub max_install_fails: u32,
    pub install_fails: u32,
    pub install_flushed: bool,
    /// Functions dropped since the last compile: their exit tables are
    /// freed then (the running one's may still be needed until it returns).
    dead: Vec<u32>,
    /// Visits before a pc is compiled (HOT_THRESHOLD; tests use 1).
    pub hot_threshold: u16,
    /// Debugging: entry of the last region compiled.
    pub last_pc: u32,
    /// Debugging: the first entries that failed to compile.
    pub failed_pcs: Vec<u32>,
    /// Module bytes of live functions, and the most before compiling drops
    /// everything (each module costs the browser several times its size in
    /// machine code; phones have little memory).
    live_bytes: u64,
    pub max_live_bytes: u64,
    /// Called with the table slot of each function dropped, so the host can
    /// clear it and the browser can free the module before the slot is reused.
    pub release: Option<fn(slot: u32)>,
}

/// Default for Jit::max_live_bytes.
pub const MAX_LIVE_BYTES: u64 = 16 << 20;
/// Function records (live or invalidated) kept before compiling drops
/// everything: code that keeps rewriting itself would otherwise pile up dead
/// records and their exit tables.
const MAX_RECORDS: usize = 16384;
// Static exits return their record in 14 bits (Translator::exit_at).
const _: () = assert!(MAX_RECORDS <= 1 << 14);

/// Compiles module bytes and installs function `f0` at a table slot
/// (`slot` to reuse one, or 0 to append). Returns the slot, or 0 on failure.
pub type CompileFn = fn(bytes: &[u8], slot: u32) -> u32;

/// First entry of `key`'s set.
#[inline(always)]
fn set_of(key: u32) -> usize {
    // Multiplicative: ARM pcs are 4-aligned, Thumb pcs 2-aligned.
    (key.wrapping_mul(HASH_MUL) >> (32 - SET_BITS)) as usize * CACHE_WAYS
}

impl Jit {
    /// `page_map` must point at `npages` bytes that live as long as the Jit.
    pub fn new(page_map: *mut u8, npages: usize) -> Jit {
        Jit {
            cache: vec![Entry { key: u32::MAX, ..Default::default() }; CACHE_SIZE],
            hot: vec![(u32::MAX, 0); HOT_SIZE],
            fns: Vec::new(),
            page_fns: vec![Vec::new(); npages],
            page_map,
            npages,
            page_bit: 1,
            free_slots: Vec::new(),
            buf: Vec::new(),
            tr: translate::Translator::new(),
            stats: Stats::default(),
            enabled: false,
            chain: false,
            max_compiles: u32::MAX,
            max_install_fails: 16,
            install_fails: 0,
            install_flushed: false,
            dead: Vec::new(),
            hot_threshold: HOT_THRESHOLD,
            last_pc: 0,
            failed_pcs: Vec::new(),
            live_bytes: 0,
            release: None,
            max_live_bytes: MAX_LIVE_BYTES,
        }
    }

    #[inline(always)]
    pub fn lookup(&self, pc: u32, thumb: bool) -> Option<&Entry> {
        let key = pc | thumb as u32;
        // u32::MAX (Thumb at 0xFFFF_FFFE) marks empty ways: never an entry.
        if key == u32::MAX {
            return None;
        }
        let set = &self.cache[set_of(key)..set_of(key) + CACHE_WAYS];
        set.iter().find(|e| e.key == key)
    }

    /// Count a visit to an uncompiled pc; true when it just became hot.
    #[inline(always)]
    pub fn heat(&mut self, pc: u32, thumb: bool) -> bool {
        let key = pc | thumb as u32;
        // The empty-way key can't be looked up, so it's never compiled.
        if key == u32::MAX {
            return false;
        }
        let base = (key.wrapping_mul(HASH_MUL) >> (32 - HOT_SET_BITS)) as usize * HOT_WAYS;
        let set = &mut self.hot[base..base + HOT_WAYS];
        // A new pc takes the way with the fewest visits.
        let w = match set.iter().position(|h| h.0 == key) {
            Some(w) => w,
            None => {
                let w = (0..HOT_WAYS).min_by_key(|&w| set[w].1).unwrap();
                set[w] = (key, 0);
                w
            }
        };
        let h = &mut set[w];
        h.1 += 1;
        if h.1 >= self.hot_threshold {
            h.1 = 0;
            return true;
        }
        false
    }

    /// Translate the region at `pc` and install it. On failure (nothing
    /// translatable there), records the pc as interpret-only.
    pub fn compile<T: Target>(&mut self, t: &mut T, pc: u32, thumb: bool, install: CompileFn) {
        // Dropped functions' exit tables: no exit can still need them here
        // (compiling only happens between compiled calls).
        for id in self.dead.drain(..) {
            self.fns[id as usize].exits = Vec::new();
        }
        // Checked before translating, so the cap can be passed by one module.
        if self.live_bytes > self.max_live_bytes || self.fns.len() >= MAX_RECORDS {
            self.flush();
            self.stats.flushes += 1;
        }
        let res = if self.stats.compiled < self.max_compiles && self.install_fails < self.max_install_fails {
            self.last_pc = pc | thumb as u32;
            self.tr.owner = self.fns.len() as u32;
            self.tr.chain_cache = if self.chain { self.cache.as_ptr() as u32 } else { 0 };
            self.tr.translate(t, pc, thumb, &mut self.buf)
        } else {
            None
        };
        let id = self.fns.len() as u32;
        let mut rec = FnRec { alive: true, slot: 0, bytes: 0, keys: Vec::new(), pages: Vec::new(), exits: Vec::new() };
        match res {
            Some(info) => {
                let reuse = self.free_slots.pop().unwrap_or(0);
                let slot = install(&self.buf, reuse);
                if slot == 0 {
                    if reuse != 0 {
                        self.free_slots.push(reuse);
                    }
                    self.install_fails += 1;
                    self.stats.failed += 1;
                    if self.failed_pcs.len() < 64 {
                        self.failed_pcs.push(pc | thumb as u32 | 0x8000_0000);
                    }
                    self.add_entry(&mut rec, id, pc | thumb as u32, 0, 0, 0, 0);
                    // Only the interpret-only entry's line, as below.
                    if let Some(p) = t.page(pc) {
                        rec.pages.push(p);
                    }
                } else {
                    self.install_fails = 0;
                    // Installs work again: a later run of failures may flush.
                    self.install_flushed = false;
                    rec.slot = slot;
                    rec.bytes = self.buf.len() as u32;
                    self.live_bytes += rec.bytes as u64;
                    self.stats.compiled += 1;
                    self.stats.bytes += self.buf.len() as u64;
                    self.stats.insns += info.insns as u64;
                    let mut own = None;
                    for b in &info.entries {
                        if b.pc == pc {
                            own = Some(b);
                        } else {
                            self.add_entry(&mut rec, id, b.pc | thumb as u32, slot, b.block, b.op0, b.op1);
                        }
                    }
                    // The compiled pc's own entry goes in last, so no other
                    // entry evicts it (the dispatcher would compile it again).
                    // Without one, it's interpret-only.
                    match own {
                        Some(b) => self.add_entry(&mut rec, id, b.pc | thumb as u32, slot, b.block, b.op0, b.op1),
                        None => self.add_entry(&mut rec, id, pc | thumb as u32, 0, 0, 0, 0),
                    }
                    rec.exits = info.exits;
                    rec.pages = info.pages;
                }
            }
            None => {
                self.stats.failed += 1;
                if self.failed_pcs.len() < 64 {
                    self.failed_pcs.push(pc | thumb as u32);
                }
                self.add_entry(&mut rec, id, pc | thumb as u32, 0, 0, 0, 0);
                if let Some(p) = t.page(pc) {
                    rec.pages.push(p);
                }
            }
        }
        rec.pages.sort_unstable();
        rec.pages.dedup();
        for &p in &rec.pages {
            if (p as usize) < self.npages {
                self.page_fns[p as usize].push(id);
                unsafe { *self.page_map.add(p as usize) |= self.page_bit };
            }
        }
        self.fns.push(rec);
        if self.install_fails >= self.max_install_fails && !self.install_flushed {
            // Right away: the failed pcs are interpret-only until a flush,
            // and execution may never ask to compile anything else.
            self.install_flushed = true;
            self.install_fails = 0;
            self.flush();
            self.stats.flushes += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn add_entry(&mut self, rec: &mut FnRec, id: u32, key: u32, func: u32, block: u32, op0: u32, op1: u32) {
        let base = set_of(key);
        let set = &mut self.cache[base..base + CACHE_WAYS];
        // Replace this pc's entry if it has one, else a free way, else the oldest.
        let w = set
            .iter()
            .position(|e| e.key == key)
            .or_else(|| set.iter().position(|e| e.key == u32::MAX))
            .unwrap_or(CACHE_WAYS - 1);
        if set[w].key != u32::MAX && set[w].key != key {
            // Evicting another function's entry: it stays alive (other
            // entries may still use it); this pc will just miss.
            self.stats.evicted += 1;
        }
        set.copy_within(0..w, 1);
        set[0] = Entry { key, func, block, op0, op1, owner: id };
        rec.keys.push(key);
    }

    /// Code page `p` was written: drop every function on it.
    #[cold]
    pub fn invalidate_page(&mut self, p: u32) {
        if p as usize >= self.npages {
            return;
        }
        let ids = core::mem::take(&mut self.page_fns[p as usize]);
        unsafe { *self.page_map.add(p as usize) &= !self.page_bit };
        for id in ids {
            self.kill(id, p);
        }
    }

    fn kill(&mut self, id: u32, except_page: u32) {
        let rec = &mut self.fns[id as usize];
        if !rec.alive {
            return;
        }
        rec.alive = false;
        self.dead.push(id);
        self.live_bytes -= rec.bytes as u64;
        self.stats.invalidated += 1;
        let keys = core::mem::take(&mut rec.keys);
        let pages = core::mem::take(&mut rec.pages);
        let slot = rec.slot;
        for k in keys {
            let base = set_of(k);
            for e in &mut self.cache[base..base + CACHE_WAYS] {
                if e.key == k && e.owner == id {
                    e.key = u32::MAX;
                }
            }
        }
        if slot != 0 {
            self.free_slots.push(slot);
            if let Some(f) = self.release {
                f(slot);
            }
        }
        for q in pages {
            if q == except_page || q as usize >= self.npages {
                continue;
            }
            let list = &mut self.page_fns[q as usize];
            list.retain(|&x| x != id);
            if list.is_empty() {
                unsafe { *self.page_map.add(q as usize) &= !self.page_bit };
            }
        }
    }

    /// Forget everything (memory map or timing configuration changed, a
    /// state was loaded).
    pub fn flush(&mut self) {
        for e in self.cache.iter_mut() {
            e.key = u32::MAX;
        }
        for h in self.hot.iter_mut() {
            *h = (u32::MAX, 0);
        }
        for rec in self.fns.drain(..) {
            if rec.alive && rec.slot != 0 {
                self.free_slots.push(rec.slot);
                if let Some(f) = self.release {
                    f(rec.slot);
                }
            }
        }
        for l in self.page_fns.iter_mut() {
            l.clear();
        }
        self.dead.clear();
        self.live_bytes = 0;
        for p in 0..self.npages {
            unsafe { *self.page_map.add(p) &= !self.page_bit };
        }
    }

    /// Exit `id` (> 0) of function record `owner` (Entry::owner).
    #[inline(always)]
    pub fn exit(&self, owner: u32, id: u32) -> Exit {
        self.fns[owner as usize].exits[id as usize]
    }

    pub fn live_functions(&self) -> usize {
        self.fns.iter().filter(|f| f.alive && f.slot != 0).count()
    }
}

/// Call a compiled function by table index.
#[cfg(target_arch = "wasm32")]
#[inline(always)]
pub fn call(func: u32, block: u32) -> i32 {
    let f: extern "C" fn(u32) -> i32 = unsafe { core::mem::transmute::<usize, extern "C" fn(u32) -> i32>(func as usize) };
    f(block)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn call(_func: u32, _block: u32) -> i32 {
    unreachable!("compiled code only runs on wasm32")
}
