// ARM/Thumb -> WebAssembly translation.
//
// One generated function covers a region: the basic blocks reachable from the
// entry by direct branches (within a window around it). The function takes a
// block index, keeps r0-r14, NZCV and the cycle counter in locals, and runs
// blocks until something sends control back to the core. Blocks are laid out
// in address order inside nested Wasm blocks with a br_table dispatch loop, so
// fallthrough is free and other branches inside the region are one jump.
//
// Exactness with the interpreter, which checks the cycle budget and pending
// interrupts before every instruction:
// - Every instruction's cycles are charged in the same order the interpreter
//   charges them (fetch, then its accesses and internal cycles), and the
//   counter is written back before any call into the core, so peripherals see
//   the same time.
// - Each block checks on entry whether it could reach the budget limit. If
//   so ("careful mode"), instructions check the limit before they start and
//   the function returns before any that might start past it; the
//   interpreter runs from there, so events land on the same cycle.
// - Interrupts, halts, budget changes and code writes can only happen inside
//   calls into the core (IO and the like); after any such call the function
//   leaves at the next instruction boundary if the core asked it to, or if
//   the remaining worst case no longer fits.
// - MRS/MSR call the core's own helper (psr), so mode switches and banked
//   registers are the interpreter's code. Instructions this file doesn't
//   translate (SWI, SWP, MSR that flips T, odd PC writes...) end the block;
//   the interpreter runs them. With Target::exec_helper, cp15 transfers,
//   user-bank LDM/STM and exception returns run in the interpreter through
//   a helper call instead (K::Exec), without leaving the region.

use crate::wasm::{Func, FuncType, Label, Module, I32, I64, VOID};
use crate::*;

// ---- decoding (mirrors the interpreter's tables) ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum K {
    // ARM
    Dp,
    Psr,
    Bx,
    Mul,
    Mull,
    Swp,
    Hw,
    Sdt,
    Block,
    B,
    Swi,
    Und,
    Blx,
    Clz,
    Qarith,
    Smul,
    Cp,
    /// Run by the core's interpreter through the psr helper (Target::exec_helper).
    Exec,
    // Thumb
    TShift,
    TAddSub,
    TImm,
    TAlu,
    THi,
    TLdrPc,
    TLsReg,
    TLsSign,
    TLsImm,
    TLsH,
    TLsSp,
    TAddr,
    TSpAdd,
    TPushPop,
    TLdmStm,
    TBcc,
    TSwi,
    TB,
    TBl1,
    TBl2,
    TUnd,
    TBlx2,
}

/// Instructions whose memory accesses can go through a core helper, after
/// which compiled code may stop (Translator::after_call).
fn may_exit_after(k: K) -> bool {
    matches!(
        k,
        K::Swp
            | K::Hw
            | K::Sdt
            | K::Block
            | K::TLdrPc
            | K::TLsReg
            | K::TLsSign
            | K::TLsImm
            | K::TLsH
            | K::TLsSp
            | K::TPushPop
            | K::TLdmStm
            | K::Psr
            | K::Exec
    )
}

fn arm_kind(op: u32, v5: bool) -> K {
    let hi = (op >> 20) & 0xFF;
    let lo = (op >> 4) & 0xF;
    if v5 {
        let dsp = hi == 0x10 || hi == 0x12 || hi == 0x14 || hi == 0x16;
        if hi == 0x12 && lo == 3 {
            return K::Blx;
        } else if hi == 0x16 && lo == 1 {
            return K::Clz;
        } else if dsp && lo == 5 {
            return K::Qarith;
        } else if dsp && lo & 9 == 8 {
            return K::Smul;
        } else if hi == 0x12 && lo == 7 {
            return K::Und;
        } else if hi >> 4 == 0xE && lo & 1 == 1 {
            return K::Cp;
        }
    }
    match hi >> 6 {
        0 => {
            let psr = |hi: u32| {
                let opc = (hi >> 1) & 0xF;
                hi & 1 == 0 && (8..=11).contains(&opc)
            };
            if hi & 0x20 != 0 {
                if psr(hi) {
                    K::Psr
                } else {
                    K::Dp
                }
            } else if hi == 0x12 && lo == 1 {
                K::Bx
            } else if hi & 0x10 == 0 && lo == 9 {
                if hi & 0x08 != 0 {
                    K::Mull
                } else {
                    K::Mul
                }
            } else if hi & 0x10 != 0 && lo == 9 {
                K::Swp
            } else if lo == 0xB || lo == 0xD || lo == 0xF {
                K::Hw
            } else if psr(hi) {
                K::Psr
            } else {
                K::Dp
            }
        }
        1 => {
            if hi & 0x20 != 0 && lo & 1 != 0 {
                K::Und
            } else {
                K::Sdt
            }
        }
        2 => {
            if hi & 0x20 != 0 {
                K::B
            } else {
                K::Block
            }
        }
        _ => {
            if hi & 0x30 == 0x30 {
                K::Swi
            } else {
                K::Und
            }
        }
    }
}

/// ARM instructions the core's interpreter runs for compiled code when the
/// target has the exec helper, with the region's terminator and worst-case
/// cycles (the interpreter's, without the fetch): cp15 transfers (MCR leaves
/// after, since it may halt the CPU or move TCM), user-bank LDM/STM and
/// exception returns (data processing to r15 with S).
fn exec_kind(op: u32, k: K, acc: u32, idle: u32, reload: u32) -> Option<(Term, u32)> {
    let rd = (op >> 12) & 0xF;
    let rn = (op >> 16) & 0xF;
    match k {
        K::Cp if (op >> 8) & 0xF == 15 => Some((if op & (1 << 20) != 0 { Term::None } else { Term::Exit }, 0)),
        K::Block => {
            let list = op & 0xFFFF;
            let user = op & (1 << 22) != 0;
            let wb = op & (1 << 21) != 0;
            let load = op & (1 << 20) != 0;
            if !user || list == 0 || (wb && rn == 15) {
                return None;
            }
            let c = list.count_ones() * acc + idle;
            Some(if load && list & 0x8000 != 0 { (Term::Indirect, c + reload) } else { (Term::None, c) })
        }
        K::Dp => {
            let opc = (op >> 21) & 0xF;
            let s = op & (1 << 20) != 0;
            let reg_shift = op & (1 << 25) == 0 && op & 0x10 != 0;
            if rd != 15 || !s || (8..=11).contains(&opc) {
                return None;
            }
            Some((Term::Indirect, reload + if reg_shift { idle } else { 0 }))
        }
        _ => None,
    }
}

fn thumb_kind(op: u32, v5: bool) -> K {
    let op = op & 0xFFFF;
    if op & 0xF800 < 0x1800 {
        K::TShift
    } else if op & 0xF800 == 0x1800 {
        K::TAddSub
    } else if op & 0xE000 == 0x2000 {
        K::TImm
    } else if op & 0xFC00 == 0x4000 {
        K::TAlu
    } else if op & 0xFC00 == 0x4400 {
        K::THi
    } else if op & 0xF800 == 0x4800 {
        K::TLdrPc
    } else if op & 0xF200 == 0x5000 {
        K::TLsReg
    } else if op & 0xF200 == 0x5200 {
        K::TLsSign
    } else if op & 0xE000 == 0x6000 {
        K::TLsImm
    } else if op & 0xF000 == 0x8000 {
        K::TLsH
    } else if op & 0xF000 == 0x9000 {
        K::TLsSp
    } else if op & 0xF000 == 0xA000 {
        K::TAddr
    } else if op & 0xFF00 == 0xB000 {
        K::TSpAdd
    } else if op & 0xF600 == 0xB400 {
        K::TPushPop
    } else if op & 0xF000 == 0xC000 {
        K::TLdmStm
    } else if op & 0xFF00 < 0xDF00 && op & 0xF000 == 0xD000 {
        K::TBcc
    } else if op & 0xFF00 == 0xDF00 {
        K::TSwi
    } else if op & 0xF800 == 0xE000 {
        K::TB
    } else if op & 0xF800 == 0xE800 && v5 {
        K::TBlx2
    } else if op & 0xF800 == 0xF000 {
        K::TBl1
    } else if op & 0xF800 == 0xF800 {
        K::TBl2
    } else {
        K::TUnd
    }
}

// Flags as a bit set.
const FN: u8 = 8;
const FZ: u8 = 4;
const FC: u8 = 2;
const FV: u8 = 1;
const FALL: u8 = 15;

fn cond_reads(cond: u32) -> u8 {
    match cond {
        0 | 1 => FZ,
        2 | 3 => FC,
        4 | 5 => FN,
        6 | 7 => FV,
        8 | 9 => FC | FZ,
        10 | 11 => FN | FV,
        12 | 13 => FN | FZ | FV,
        _ => 0,
    }
}

/// How an instruction ends its block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Term {
    /// Continues with the next instruction.
    None,
    /// Static branch within the same instruction set (B, BL, BCC, Thumb B,
    /// BL pair). `call` branches leave the region.
    Jump { target: u32, call: bool },
    /// Static branch that switches instruction set (BLX imm, Thumb BLX).
    JumpX { target: u32 },
    /// Computed target: leaves the region.
    Indirect,
    /// Leaves the region after the instruction, at the next one (which is a
    /// block start, so compiled code resumes there).
    Exit,
}

#[derive(Clone, Copy, Debug)]
struct Insn {
    pc: u32,
    op: u32,
    k: K,
    /// ARM condition (14 = always). Thumb: 14, except BCC whose condition is
    /// part of the branch.
    cond: u32,
    term: Term,
    /// Flags read / written (when executed).
    rf: u8,
    wf: u8,
    /// Flags needed after this instruction.
    live: u8,
    /// Worst-case cycles.
    maxc: u32,
    /// Cycles if every data access takes a fast path (slow paths re-check
    /// the budget after the access; see after_call).
    fastc: u32,
    /// Thumb BL2 whose BL1 is the previous instruction: static target.
    bl_static: Option<u32>,
}

struct Block {
    start: u32,
    /// Range into `insns`.
    first: usize,
    n: usize,
    /// Where control goes after the last instruction if it doesn't branch:
    /// the next address (not taken / fallthrough), unless the block ends in
    /// an untranslatable instruction, in which case it exits to it.
    next: u32,
    /// The block ends because the next instruction can't be translated.
    stop: bool,
    self_loop: bool,
}

pub struct EntryInfo {
    pub pc: u32,
    pub block: u32,
    pub op0: u32,
    pub op1: u32,
}

pub struct Info {
    pub insns: u32,
    pub entries: Vec<EntryInfo>,
    pub pages: Vec<u32>,
    pub exits: Vec<Exit>,
}

#[derive(Clone, Copy, PartialEq)]
enum Seq {
    Known(bool),
    /// In the `seqv` local.
    Dyn,
}

/// Locals.
struct L {
    n: u32,
    z: u32,
    c: u32,
    v: u32,
    t: u32,
    limit: u32,
    x: u32,
    blk: u32,
    seqv: u32,
    /// Careful mode (this block may reach the limit): check it before each
    /// instruction.
    cf: u32,
    ret: u32,
    a: u32,
    b: u32,
    res: u32,
    tmp: u32,
    tmp2: u32,
    addr: u32,
    val: u32,
    w: u32,
    w2: u32,
    lv: u32,
    /// The next region's cache key (pc | thumb) when leaving may chain to
    /// it, else -1.
    ckey: u32,
}

/// Types of the imported helpers (HELPERS order).
fn helper_types() -> [FuncType; 11] {
    [
        FuncType(vec![I32, I32], vec![I32]),
        FuncType(vec![I32, I32], vec![I32]),
        FuncType(vec![I32, I32], vec![I32]),
        FuncType(vec![I32, I32, I32], vec![]),
        FuncType(vec![I32, I32, I32], vec![]),
        FuncType(vec![I32, I32, I32], vec![]),
        FuncType(vec![I32, I32, I32], vec![I32]),
        FuncType(vec![I32, I32, I32, I32], vec![I32]),
        FuncType(vec![I32, I32], vec![]),
        FuncType(vec![I32, I64], vec![]),
        FuncType(vec![I32], vec![]),
    ]
}

const MAX_INSNS: usize = 768;
const MAX_BLOCKS: usize = 160;
const MAX_BLOCK_LEN: usize = 64;
const WINDOW: u32 = 0x1000;

pub struct Translator {
    /// Debugging: report (pc, time) to H_TRACE before every instruction.
    pub trace: bool,
    /// The function record this translation becomes (Jit::compile sets it):
    /// static exits return it, since a chain may end in another region.
    pub owner: u32,
    /// Linear address of the Jit's entry cache when chaining is on, else 0.
    pub chain_cache: u32,
    /// Type index of the region function, (i32) -> i32.
    self_ty: u32,
    /// Debugging: name each function after its entry (for profilers).
    pub names: bool,
    /// This function's exit table (index 0 unused).
    exits: Vec<Exit>,
    /// Code lines of idle-loop bodies judged not idle here: a write there
    /// must drop the function, since the verdict is baked in.
    idle_pages: Vec<u32>,
    /// Most cycles any fast-path access costs.
    fast_acc: u32,
    /// Translations dropped for a cost-accounting bug (see Func::bad).
    pub bad_flow: u32,
    insns: Vec<Insn>,
    blocks: Vec<Block>,
    f: Func,
    pending: u32,
    seq: Seq,
    lay: Layout,
    thumb: bool,
    v5: bool,
    l: L,
    exit: Option<Label>,
    disp: Option<Label>,
    self_label: Option<Label>,
    cur_block: usize,
    /// Registers written / read anywhere in the function.
    wregs: u16,
    rregs: u16,
    use_flags: bool,
    /// Load every register in the prologue (a helper reads them all).
    all_regs: bool,
    /// Remaining worst-case cycles of the current block from the current
    /// instruction on (for re-checking the budget after core calls).
    /// The current instruction may have called into the core.
    slow: bool,
    fast_r: [Vec<Fast>; 3],
    fast_w: [Vec<Fast>; 3],
    idle: u32,
    max_access: u32,
    reload_table: u32,
}

#[inline]
fn sz_idx(size: u32) -> usize {
    match size {
        1 => 0,
        2 => 1,
        _ => 2,
    }
}

impl Default for Translator {
    fn default() -> Self {
        Self::new()
    }
}

impl Translator {
    pub fn new() -> Translator {
        Translator {
            trace: false,
            owner: 0,
            chain_cache: 0,
            self_ty: 0,
            names: false,
            exits: Vec::new(),
            idle_pages: Vec::new(),
            fast_acc: 0,
            bad_flow: 0,
            insns: Vec::new(),
            blocks: Vec::new(),
            f: Func::new(1),
            pending: 0,
            seq: Seq::Known(true),
            lay: Layout::default(),
            thumb: false,
            v5: false,
            l: L { n: 0, z: 0, c: 0, v: 0, t: 0, limit: 0, x: 0, blk: 0, seqv: 0, cf: 0, ret: 0, a: 0, b: 0, res: 0, tmp: 0, tmp2: 0, addr: 0, val: 0, w: 0, w2: 0, lv: 0, ckey: 0 },
            exit: None,
            disp: None,
            self_label: None,
            cur_block: 0,
            wregs: 0,
            rregs: 0,
            use_flags: false,
            all_regs: false,
            slow: false,
            fast_r: [Vec::new(), Vec::new(), Vec::new()],
            fast_w: [Vec::new(), Vec::new(), Vec::new()],
            idle: 1,
            max_access: 1,
            reload_table: 0,
        }
    }

    // ---- analysis ----

    /// Decode the instruction at `pc`, with its worst-case cost (`maxc`) and
    /// its cost when every data access takes a fast path (`fastc`).
    fn decode<T: Target>(&self, t: &mut T, pc: u32) -> Option<Insn> {
        // The interpreter has fetched the next two opcodes before it runs
        // this one, and an exit after it must leave them as they were then
        // (the instruction may change what a refetch would read). Where they
        // can't be read here, the interpreter runs it.
        let isz = if self.thumb { 2 } else { 4 };
        t.code(pc.wrapping_add(isz), self.thumb)?;
        t.code(pc.wrapping_add(2 * isz), self.thumb)?;
        let mut i = self.decode_at(t, pc, t.max_access())?;
        i.fastc = self.decode_at(t, pc, self.fast_acc)?.maxc;
        Some(i)
    }

    fn decode_at<T: Target>(&self, t: &mut T, pc: u32, acc: u32) -> Option<Insn> {
        let op = t.code(pc, self.thumb)?;
        let v5 = T::V5;
        let mut i = Insn { pc, op, k: K::Und, cond: 14, term: Term::None, rf: 0, wf: 0, live: FALL, maxc: 0, fastc: 0, bl_static: None };
        // This instruction's own fetch (of pc + 2 instructions), either kind.
        let fa = pc.wrapping_add(if self.thumb { 4 } else { 8 });
        let fetch = t.fetch_cost(fa, self.thumb, false).max(t.fetch_cost(fa, self.thumb, true));
        let idle = t.idle_cost();
        // Refilling the pipeline at a branch target (anywhere).
        let reload = 2 * t.max_fetch();
        if self.thumb {
            i.k = thumb_kind(op, v5);
            let ok = match i.k {
                K::TShift => {
                    i.wf = FN | FZ | FC;
                    if (op >> 6) & 0x1F == 0 && (op >> 11) & 3 == 0 {
                        // LSL #0 keeps C.
                        i.wf = FN | FZ;
                    }
                    true
                }
                K::TAddSub | K::TImm => {
                    i.wf = if i.k == K::TImm && (op >> 11) & 3 == 0 { FN | FZ } else { FALL };
                    true
                }
                K::TAlu => {
                    let o = (op >> 6) & 0xF;
                    i.wf = match o {
                        0 | 1 | 8 | 12 | 14 | 15 => FN | FZ,
                        2 | 3 | 4 | 7 => FN | FZ | FC,
                        13 => {
                            if v5 {
                                FN | FZ
                            } else {
                                FN | FZ | FC
                            }
                        }
                        _ => FALL,
                    };
                    i.rf = match o {
                        5 | 6 => FC,
                        // Shifts by a register amount of 0 keep C.
                        2 | 3 | 4 | 7 => FC,
                        _ => 0,
                    };
                    i.maxc = match o {
                        2 | 3 | 4 | 7 => idle,
                        13 => 4 * idle,
                        _ => 0,
                    };
                    true
                }
                K::THi => {
                    let rd = (op & 7) | ((op >> 4) & 8);
                    match (op >> 8) & 3 {
                        1 => i.wf = FALL,
                        3 => {
                            if !v5 && op & 0x80 != 0 {
                                // BLX on the ARM7: the interpreter treats it as BX.
                            }
                            i.term = Term::Indirect;
                            i.maxc = reload;
                        }
                        _ => {
                            if rd == 15 {
                                i.term = Term::Indirect;
                                i.maxc = reload;
                            }
                        }
                    }
                    true
                }
                K::TLdrPc | K::TLsReg | K::TLsSign | K::TLsImm | K::TLsH | K::TLsSp => {
                    i.maxc = acc + idle;
                    true
                }
                K::TAddr | K::TSpAdd => true,
                K::TPushPop => {
                    let list = op & 0xFF;
                    let rbit = op & (1 << 8) != 0;
                    if list == 0 && !rbit {
                        false
                    } else {
                        let pop = op & (1 << 11) != 0;
                        i.maxc = (list.count_ones() + rbit as u32) * acc + idle;
                        if pop && rbit {
                            i.term = Term::Indirect;
                            i.maxc += reload;
                        }
                        true
                    }
                }
                K::TLdmStm => {
                    let list = op & 0xFF;
                    if list == 0 {
                        false
                    } else {
                        i.maxc = list.count_ones() * acc + idle;
                        true
                    }
                }
                K::TBcc => {
                    let c = (op >> 8) & 0xF;
                    i.rf = cond_reads(c);
                    let off = ((op << 24) as i32 >> 23) as u32;
                    i.term = Term::Jump { target: pc.wrapping_add(4).wrapping_add(off), call: false };
                    i.maxc = reload;
                    true
                }
                K::TB => {
                    let off = ((op << 21) as i32 >> 20) as u32;
                    i.term = Term::Jump { target: pc.wrapping_add(4).wrapping_add(off), call: false };
                    i.maxc = reload;
                    true
                }
                K::TBl1 => true,
                K::TBl2 => {
                    i.term = Term::Indirect;
                    i.maxc = reload;
                    true
                }
                K::TBlx2 => {
                    i.term = Term::Indirect;
                    i.maxc = reload;
                    true
                }
                _ => false,
            };
            if !ok {
                return None;
            }
            i.maxc += fetch;
            return Some(i);
        }
        // ARM
        let cond = op >> 28;
        if cond == 0xF {
            if v5 && op & 0x0E00_0000 == 0x0A00_0000 {
                let off = (((op << 8) as i32 >> 6) as u32) | ((op >> 23) & 2);
                i.k = K::B;
                i.term = Term::JumpX { target: pc.wrapping_add(8).wrapping_add(off) };
                i.maxc = fetch + reload;
                return Some(i);
            }
            return None;
        }
        i.cond = cond;
        i.k = arm_kind(op, v5);
        if t.exec_helper() {
            if let Some((term, maxc)) = exec_kind(op, i.k, acc, idle, reload) {
                // Through the core: it may read and write any register, flag
                // or mode.
                i.k = K::Exec;
                i.term = term;
                i.rf = FALL;
                i.wf = FALL;
                i.maxc = maxc + fetch;
                return Some(i);
            }
        }
        let rd = (op >> 12) & 0xF;
        let rn = (op >> 16) & 0xF;
        let ok = match i.k {
            K::Dp => {
                let opc = (op >> 21) & 0xF;
                let s = op & (1 << 20) != 0;
                let test = (8..=11).contains(&opc);
                let imm = op & (1 << 25) != 0;
                let reg_shift = !imm && op & 0x10 != 0;
                let logical = matches!(opc, 0 | 1 | 8 | 9 | 12..=15);
                if rd == 15 && (s || test) {
                    false
                } else {
                    if s || test {
                        i.wf = if logical { FN | FZ | FC } else { FALL };
                    }
                    if matches!(opc, 5 | 6 | 7) {
                        i.rf |= FC;
                    }
                    if !imm {
                        let kind = (op >> 5) & 3;
                        let amt = (op >> 7) & 0x1F;
                        if (!reg_shift && kind == 3 && amt == 0) || (logical && (s || test)) {
                            // RRX reads C; a logical op's carry may pass through.
                            i.rf |= FC;
                        }
                    } else if logical && (s || test) && (op >> 8) & 0xF == 0 {
                        i.rf |= FC;
                    }
                    if reg_shift {
                        i.maxc = idle;
                    }
                    if rd == 15 {
                        i.term = Term::Indirect;
                        i.maxc += reload;
                    }
                    true
                }
            }
            K::Bx | K::Blx => {
                i.term = Term::Indirect;
                i.maxc = reload;
                true
            }
            K::Mul => {
                if rd == 15 || rn == 15 {
                    // rd is bits 16..19 here; rn (accumulator) is 12..15.
                    false
                } else {
                    if op & (1 << 20) != 0 {
                        i.wf = if v5 { FN | FZ } else { FN | FZ | FC };
                    }
                    i.maxc = 5 * idle;
                    rn != 15 && (op >> 16) & 0xF != 15
                }
            }
            K::Mull => {
                if rd == 15 || rn == 15 {
                    false
                } else {
                    if op & (1 << 20) != 0 {
                        i.wf = if v5 { FN | FZ } else { FN | FZ | FC };
                    }
                    i.maxc = 6 * idle;
                    true
                }
            }
            K::Hw => {
                let pre = op & (1 << 24) != 0;
                let wb = op & (1 << 21) != 0 || !pre;
                let load = op & (1 << 20) != 0;
                let sh = (op >> 5) & 3;
                if wb && rn == 15 {
                    false
                } else if load && rd == 15 {
                    false
                } else if !load && sh != 1 {
                    // LDRD/STRD on the ARM9; nonsense on the ARM7.
                    if !v5 || (rd & !1) + 1 == 15 {
                        false
                    } else {
                        i.maxc = 2 * acc;
                        true
                    }
                } else {
                    i.maxc = acc + idle + acc;
                    true
                }
            }
            K::Sdt => {
                let pre = op & (1 << 24) != 0;
                let wb = op & (1 << 21) != 0 || !pre;
                let load = op & (1 << 20) != 0;
                if wb && rn == 15 {
                    false
                } else {
                    if op & (1 << 25) != 0 && (op >> 5) & 3 == 3 && (op >> 7) & 0x1F == 0 {
                        i.rf |= FC;
                    }
                    i.maxc = acc + idle;
                    if load && rd == 15 {
                        i.term = Term::Indirect;
                        i.maxc += reload;
                    }
                    true
                }
            }
            K::Block => {
                let list = op & 0xFFFF;
                let user = op & (1 << 22) != 0;
                let wb = op & (1 << 21) != 0;
                let load = op & (1 << 20) != 0;
                if list == 0 || user || (wb && rn == 15) {
                    false
                } else {
                    i.maxc = list.count_ones() * acc + idle;
                    if load && list & 0x8000 != 0 {
                        i.term = Term::Indirect;
                        i.maxc += reload;
                    }
                    true
                }
            }
            K::B => {
                let off = ((op << 8) as i32 >> 6) as u32;
                i.term = Term::Jump { target: pc.wrapping_add(8).wrapping_add(off), call: op & (1 << 24) != 0 };
                i.maxc = reload;
                true
            }
            K::Psr => {
                // Through the core (H_PSR): a mode switch swaps banked
                // registers, and unmasking may let an interrupt in.
                let msr = op & (1 << 21) != 0;
                i.rf = FALL;
                if msr {
                    let imm = op & (1 << 25) != 0;
                    let ctl = op & (1 << 16) != 0 && op & (1 << 22) == 0;
                    let t_bit = imm && (op & 0xFF).rotate_right(((op >> 8) & 0xF) * 2) & 0x20 != 0;
                    i.wf = FALL;
                    // Writing the T bit switches instruction set: leave it to
                    // the interpreter (register values are checked at run
                    // time, see emit_block).
                    !(!imm && op & 0xF == 15) && !(ctl && t_bit)
                } else {
                    rd != 15
                }
            }
            K::Clz | K::Qarith | K::Smul => {
                let r1 = if i.k == K::Smul { (op >> 16) & 0xF } else { rd };
                r1 != 15 && !(i.k == K::Smul && (op >> 21) & 3 == 2 && rd == 15)
            }
            _ => false,
        };
        if !ok {
            return None;
        }
        if cond != 14 {
            i.rf |= cond_reads(cond);
        }
        i.maxc += fetch;
        Some(i)
    }

    /// Find the region's instructions and split them into blocks.
    fn discover<T: Target>(&mut self, t: &mut T, entry: u32, max_insns: usize) -> bool {
        use std::collections::{BTreeMap, BTreeSet};
        self.blocks.clear();
        let isz = if self.thumb { 2 } else { 4 };
        let mut map: BTreeMap<u32, Insn> = BTreeMap::new();
        // Addresses that can't be translated (the block before them exits there).
        let mut stops: BTreeSet<u32> = BTreeSet::new();
        let mut starts: BTreeSet<u32> = BTreeSet::new();
        let mut work = vec![entry];
        starts.insert(entry);
        let lo = entry.saturating_sub(WINDOW);
        let hi = entry.saturating_add(WINDOW);
        while let Some(start) = work.pop() {
            let mut pc = start;
            let mut run = 0;
            loop {
                if map.contains_key(&pc) || stops.contains(&pc) {
                    break;
                }
                if map.len() >= max_insns {
                    stops.insert(pc);
                    break;
                }
                if t.stop_before(pc) {
                    stops.insert(pc);
                    break;
                }
                let Some(ins) = self.decode(t, pc) else {
                    stops.insert(pc);
                    break;
                };
                map.insert(pc, ins);
                run += 1;
                match ins.term {
                    Term::None => {}
                    Term::Jump { target, call } => {
                        if !call && target >= lo && target < hi && target & (isz - 1) == 0 {
                            starts.insert(target);
                            work.push(target);
                        }
                        let conditional = (self.thumb && ins.k == K::TBcc) || (!self.thumb && ins.cond != 14);
                        if !conditional && !call {
                            break;
                        }
                        if call {
                            // Execution resumes after the call when it returns.
                            let nx = pc.wrapping_add(isz);
                            starts.insert(nx);
                            work.push(nx);
                            break;
                        }
                    }
                    Term::Exit => {
                        let nx = pc.wrapping_add(isz);
                        starts.insert(nx);
                        work.push(nx);
                        break;
                    }
                    Term::JumpX { .. } | Term::Indirect => {
                        let call = matches!(ins.k, K::TBl2 | K::TBlx2 | K::Blx) || ins.term != Term::Indirect;
                        let conditional = !self.thumb && ins.cond != 14;
                        if call || conditional {
                            let nx = pc.wrapping_add(isz);
                            starts.insert(nx);
                            work.push(nx);
                        }
                        break;
                    }
                }
                pc = pc.wrapping_add(isz);
                if run >= MAX_BLOCK_LEN {
                    starts.insert(pc);
                    work.push(pc);
                    break;
                }
            }
        }
        if !map.contains_key(&entry) {
            return false;
        }
        // Static Thumb BL pairs.
        if self.thumb {
            let keys: Vec<u32> = map.keys().copied().collect();
            for &a in &keys {
                if map[&a].k == K::TBl2 && !starts.contains(&a) {
                    if let Some(p) = map.get(&a.wrapping_sub(2)).copied() {
                        if p.k == K::TBl1 {
                            let off1 = ((p.op << 21) as i32 >> 9) as u32;
                            let lr = p.pc.wrapping_add(4).wrapping_add(off1);
                            let target = lr.wrapping_add((map[&a].op & 0x7FF) << 1) & !1;
                            map.get_mut(&a).unwrap().bl_static = Some(target);
                        }
                    }
                }
            }
        }
        // Branch targets that landed outside what was decoded aren't block starts.
        starts.retain(|s| map.contains_key(s));
        // Blocks: runs from each start until a terminator, the next start, or a gap.
        self.insns.clear();
        self.blocks.clear();
        let addrs: Vec<u32> = map.keys().copied().collect();
        let mut idx = 0;
        while idx < addrs.len() {
            let start = addrs[idx];
            if !starts.contains(&start) {
                // Not reachable as a block start (decoded as part of a run that
                // got split): it follows a block-ending instruction. Skip.
                idx += 1;
                continue;
            }
            let first = self.insns.len();
            let mut pc = start;
            let mut stop = false;
            loop {
                let ins = map[&pc];
                self.insns.push(ins);
                let next = pc.wrapping_add(isz);
                let ends = ins.term != Term::None;
                idx += 1;
                if ends {
                    if map.contains_key(&next) {
                        starts.insert(next);
                    }
                    pc = next;
                    break;
                }
                if map.get(&next).is_some_and(|n| n.k == K::TBl2) && ins.k == K::TBl1 && !starts.contains(&next) {
                    // Keep BL pairs together (unless the second half is
                    // entered on its own, after an interrupt between them).
                    pc = next;
                    continue;
                }
                if !map.contains_key(&next) {
                    pc = next;
                    stop = true;
                    break;
                }
                if starts.contains(&next) || self.insns.len() - first >= MAX_BLOCK_LEN {
                    starts.insert(next);
                    pc = next;
                    break;
                }
                pc = next;
            }
            self.blocks.push(Block { start, first, n: self.insns.len() - first, next: pc, stop, self_loop: false });
            if self.blocks.len() > MAX_BLOCKS {
                return false;
            }
        }
        // Fallthrough into an address that isn't a block start (a decoded
        // instruction we skipped): treat as a stop so we exit there.
        let block_starts: BTreeSet<u32> = self.blocks.iter().map(|b| b.start).collect();
        for b in self.blocks.iter_mut() {
            let last = self.insns[b.first + b.n - 1];
            if last.term == Term::None && !block_starts.contains(&b.next) {
                b.stop = true;
            }
            if let Term::Jump { target, call: false } = last.term {
                if target == b.start {
                    b.self_loop = true;
                }
            }
        }
        // Flag liveness within each block. Everything is live at block ends and
        // after any instruction that calls into the core, since compiled code
        // can stop there and hand the flags to the interpreter.
        for b in &self.blocks {
            let mut live = FALL;
            for k in (b.first..b.first + b.n).rev() {
                let ins = &mut self.insns[k];
                if may_exit_after(ins.k) {
                    live = FALL;
                }
                ins.live = live;
                let definite = if self.thumb { ins.k != K::TBcc } else { ins.cond == 14 };
                if definite {
                    live &= !ins.wf;
                }
                live |= ins.rf;
            }
        }
        true
    }

    fn block_of(&self, addr: u32) -> Option<usize> {
        self.blocks.iter().position(|b| b.start == addr)
    }

    // ---- emission helpers ----

    fn cost(&mut self, n: u32) {
        if self.f.in_pure() {
            self.f.bad = true;
            debug_assert!(false, "cycles counted inside a value-only if");
        }
        self.pending += n;
        self.f.pending = self.pending != 0;
    }

    fn flush(&mut self) {
        if self.pending != 0 {
            let (t, p) = (self.l.t, self.pending);
            self.f.get(t);
            self.f.i64_const(p as i64);
            self.f.i64_add();
            self.f.set(t);
            self.pending = 0;
            self.f.pending = false;
        }
    }

    /// Charge an instruction fetch at `addr` with the current sequential state.
    fn fetch<T: Target>(&mut self, t: &T, addr: u32) {
        let cn = t.fetch_cost(addr, self.thumb, false);
        let cs = t.fetch_cost(addr, self.thumb, true);
        match self.seq {
            Seq::Known(s) => self.cost(if s { cs } else { cn }),
            Seq::Dyn => {
                if cn == cs {
                    self.cost(cn);
                } else {
                    self.flush();
                    let l = &self.l;
                    let (tl, sv) = (l.t, l.seqv);
                    self.f.get(tl);
                    self.f.i64_const(cs as i64);
                    self.f.i64_const(cn as i64);
                    self.f.get(sv);
                    self.f.select();
                    self.f.i64_add();
                    self.f.set(tl);
                }
            }
        }
    }

    /// Push a register's value. r15 reads as `pcv`.
    fn reg(&mut self, r: u32, pcv: u32) {
        if r == 15 {
            self.f.u32_const(pcv);
        } else {
            self.rregs |= 1 << r;
            self.f.get(r);
        }
    }

    fn set_reg(&mut self, r: u32) {
        debug_assert!(r != 15);
        self.wregs |= 1 << r;
        self.f.set(r);
    }

    /// Leave after code wrote r15 (and the T bit) itself: exit id 0, and
    /// branches leave the pipeline sequential.
    fn leave_dynamic(&mut self) {
        self.f.i32_const(1);
        self.f.set(self.l.ret);
        let e = self.exit.unwrap();
        self.f.br(e);
    }

    fn store_r15_const(&mut self, v: u32) {
        let a = self.lay.r + 60;
        self.f.u32_const(a);
        self.f.u32_const(v);
        self.f.i32_store(0);
    }

    /// Leave the function before the instruction at `pc` (static), in the
    /// current instruction set: an entry in the exit table (see Exit).
    fn exit_at(&mut self, pc: u32, seq: Seq, ret: i32, pipe: Option<(u32, u32)>, mid: bool) {
        self.flush();
        let id = self.exits.len() as u32;
        self.exits.push(Exit { pc, pipe, ret, mid });
        if self.chain_cache != 0 {
            // Not after RET_INTERP: the interpreter runs the next instruction.
            self.f.u32_const(if ret == RET_OK { pc | self.thumb as u32 } else { u32::MAX });
            self.f.set(self.l.ckey);
        }
        let tag = (self.owner << 17) | ((id & 0xFFFF) << 1);
        match seq {
            Seq::Known(b) => self.f.u32_const(tag | b as u32),
            Seq::Dyn => {
                self.f.u32_const(tag);
                self.f.get(self.l.seqv);
                self.f.i32_or();
            }
        }
        self.f.set(self.l.ret);
        let e = self.exit.unwrap();
        self.f.br(e);
    }

    /// The opcodes the interpreter would have prefetched at `pc`, if they
    /// can't change behind compiled code's back (ROM), for an exit there.
    fn known_pipe<T: Target>(&self, t: &mut T, pc: u32) -> Option<(u32, u32)> {
        let isz = if self.thumb { 2 } else { 4 };
        if t.page(pc).is_some() || t.page(pc.wrapping_add(isz)).is_some() {
            return None;
        }
        Some((t.code(pc, self.thumb)?, t.code(pc.wrapping_add(isz), self.thumb)?))
    }

    /// Set the T bit (in memory; the generated code never caches CPSR).
    fn set_thumb_bit(&mut self, on: bool) {
        let a = self.lay.cpsr;
        self.f.u32_const(a);
        self.f.u32_const(a);
        self.f.i32_load(0);
        if on {
            self.f.i32_const(0x20);
            self.f.i32_or();
        } else {
            self.f.i32_const(!0x20);
            self.f.i32_and();
        }
        self.f.i32_store(0);
    }

    /// Leave through a computed branch whose target is in local `tl`:
    /// r15 = tl + 8 (ARM) / + 4 (Thumb), charge the refill by the target's
    /// region. `mode`: 0 = ARM, 1 = Thumb, 2 = by bit 0 (BX: ARM keeps the
    /// raw address), 3 = by bit 0 (ARMv5 loads to PC: ARM aligns to 4),
    /// 4 = by bit 0 (BLX register: ARM aligns to 4).
    fn exit_indirect(&mut self, tl: u32, mode: u32, cur_thumb: bool) {
        self.flush();
        match mode {
            0 | 1 => {
                if (mode == 1) != cur_thumb {
                    self.set_thumb_bit(mode == 1);
                }
                self.set_ckey_dyn(tl, mode == 1);
                self.emit_reload(tl, mode == 1);
                self.f.get(tl);
                self.f.i32_const(if mode == 1 { 4 } else { 8 });
                self.f.i32_add();
                self.f.set(tl);
            }
            _ => {
                self.f.get(tl);
                self.f.i32_const(1);
                self.f.i32_and();
                self.f.if_();
                {
                    if !cur_thumb {
                        self.set_thumb_bit(true);
                    }
                    self.f.get(tl);
                    self.f.i32_const(!1);
                    self.f.i32_and();
                    self.f.set(tl);
                    self.set_ckey_dyn(tl, true);
                    self.emit_reload(tl, true);
                    self.f.get(tl);
                    self.f.i32_const(4);
                    self.f.i32_add();
                    self.f.set(tl);
                }
                self.f.else_();
                {
                    if cur_thumb {
                        self.set_thumb_bit(false);
                    }
                    if mode != 2 {
                        self.f.get(tl);
                        self.f.i32_const(!3);
                        self.f.i32_and();
                        self.f.set(tl);
                    }
                    self.set_ckey_dyn(tl, false);
                    self.emit_reload(tl, false);
                    self.f.get(tl);
                    self.f.i32_const(8);
                    self.f.i32_add();
                    self.f.set(tl);
                }
                self.f.end();
            }
        }
        let a = self.lay.r + 60;
        self.f.u32_const(a);
        self.f.get(tl);
        self.f.i32_store(0);
        self.leave_dynamic();
    }

    /// After a computed branch to the address in local `tl`: chain to it if
    /// it's aligned for the instruction set (else the interpreter's next
    /// step realigns it, as the dispatcher would).
    fn set_ckey_dyn(&mut self, tl: u32, thumb: bool) {
        if self.chain_cache == 0 {
            return;
        }
        self.f.get(tl);
        self.f.i32_const(thumb as i32);
        self.f.i32_or();
        self.f.i32_const(-1);
        self.f.get(tl);
        self.f.i32_const(if thumb { 1 } else { 3 });
        self.f.i32_and();
        self.f.i32_eqz();
        self.f.select();
        self.f.set(self.l.ckey);
    }

    /// Epilogue, with everything written back: if the exit allows it, go on
    /// to the compiled region at the next pc with a tail call, doing what the
    /// dispatcher would do before calling it (Nds::run_jit): nothing asked
    /// it to take over (CTX.exit: interrupts, halts, code writes and flushes
    /// all come from core calls, which set it), the budget isn't used up,
    /// and the cache has a compiled entry for the pc. The dispatcher also
    /// checks the prefetched opcodes against the entry's, but here they were
    /// just fetched from RAM or the BIOS (entries only exist there; a write
    /// to RAM drops the entry, and the BIOS is never written), so they match.
    fn emit_chain(&mut self) {
        let lay = self.lay;
        let (ck, addr, func) = (self.l.ckey, self.l.addr, self.l.tmp);
        let done = self.f.block();
        self.f.get(ck);
        self.f.i32_const(-1);
        self.f.i32_eq();
        self.f.br_if(done);
        self.f.u32_const(lay.ctx);
        self.f.i32_load(core::mem::offset_of!(Ctx, exit) as u32);
        self.f.br_if(done);
        self.f.get(self.l.t);
        self.f.get(self.l.limit);
        self.f.i64_ge_u();
        self.f.br_if(done);
        let set_bytes = (CACHE_WAYS * core::mem::size_of::<Entry>()) as i32;
        self.f.get(ck);
        self.f.u32_const(HASH_MUL);
        self.f.i32_mul();
        self.f.i32_const(32 - SET_BITS as i32);
        self.f.i32_shr_u();
        self.f.i32_const(set_bytes);
        self.f.i32_mul();
        self.f.u32_const(self.chain_cache);
        self.f.i32_add();
        self.f.set(addr);
        let esz = core::mem::size_of::<Entry>() as u32;
        let (key_at, func_at, block_at) = (
            core::mem::offset_of!(Entry, key) as u32,
            core::mem::offset_of!(Entry, func) as u32,
            core::mem::offset_of!(Entry, block) as u32,
        );
        for w in 0..CACHE_WAYS as u32 {
            self.f.get(addr);
            self.f.i32_load(w * esz + key_at);
            self.f.get(ck);
            self.f.i32_eq();
            self.f.if_();
            self.f.get(addr);
            self.f.i32_load(w * esz + func_at);
            self.f.tee(func);
            self.f.i32_eqz();
            self.f.br_if(done);
            // What the dispatcher writes before a call: r15 (pc + 2
            // instructions) and the sequential flag.
            self.f.u32_const(lay.r + 60);
            self.f.get(ck);
            self.f.i32_const(!1);
            self.f.i32_and();
            self.f.i32_const(4);
            self.f.i32_const(8);
            self.f.get(ck);
            self.f.i32_const(1);
            self.f.i32_and();
            self.f.select();
            self.f.i32_add();
            self.f.i32_store(0);
            self.f.u32_const(lay.seq);
            self.f.get(self.l.ret);
            self.f.i32_const(1);
            self.f.i32_and();
            self.f.i32_store8(0);
            self.f.get(addr);
            self.f.i32_load(w * esz + block_at);
            self.f.get(func);
            self.f.return_call_indirect(self.self_ty, 0);
            self.f.end();
        }
        self.f.end();
    }

    /// t += reload cost at the address in local `tl`: a nonsequential fetch
    /// there and a sequential one at the next instruction (which may be in
    /// another region).
    fn emit_reload(&mut self, tl: u32, thumb: bool) {
        let tt = self.l.t;
        let (isz, base) = if thumb { (2, 512) } else { (4, 0) };
        self.f.get(tt);
        for (off, kind) in [(0, 0u32), (isz, 256)] {
            self.f.get(tl);
            if off != 0 {
                self.f.i32_const(off);
                self.f.i32_add();
            }
            self.f.i32_const(24);
            self.f.i32_shr_u();
            self.f.i32_load8_u(self.reload_table + base + kind);
            self.f.i64_extend_i32_u();
            self.f.i64_add();
        }
        self.f.set(tt);
    }

    /// Reload cost for a static target.
    fn static_reload<T: Target>(&mut self, t: &T, target: u32, thumb: bool) {
        let isz = if thumb { 2 } else { 4 };
        let c = t.fetch_cost(target, thumb, false) + t.fetch_cost(target.wrapping_add(isz), thumb, true);
        self.cost(c);
    }

    /// Go to `target` (static, same instruction set) after a branch.
    fn goto<T: Target>(&mut self, t: &mut T, target: u32) {
        self.flush();
        if let Some(j) = self.block_of(target) {
            self.f.i32_const(1);
            self.f.set(self.l.seqv);
            if j == self.cur_block && self.self_label.is_some() {
                let s = self.self_label.unwrap();
                self.f.br(s);
            } else {
                self.f.i32_const(j as i32);
                self.f.set(self.l.blk);
                let d = self.disp.unwrap();
                self.f.br(d);
            }
        } else {
            self.exit_jump(t, target);
        }
    }

    /// Leave for a static target in this instruction set.
    fn exit_jump<T: Target>(&mut self, t: &mut T, target: u32) {
        let pipe = self.known_pipe(t, target);
        self.exit_at(target, Seq::Known(true), RET_OK, pipe, false);
    }

    // ---- flags ----

    fn set_nz_from(&mut self, val: u32, live: u8) {
        if live & FN != 0 {
            self.f.get(val);
            self.f.i32_const(31);
            self.f.i32_shr_u();
            self.f.set(self.l.n);
        }
        if live & FZ != 0 {
            self.f.get(val);
            self.f.i32_eqz();
            self.f.set(self.l.z);
        }
    }

    /// res = a + b (+ carry if `adc`); flags as live.
    fn emit_add(&mut self, a: u32, b: u32, adc: bool, flags: u8) {
        let (res, w) = (self.l.res, self.l.w);
        if adc {
            self.f.get(a);
            self.f.i64_extend_i32_u();
            self.f.get(b);
            self.f.i64_extend_i32_u();
            self.f.i64_add();
            self.f.get(self.l.c);
            self.f.i64_extend_i32_u();
            self.f.i64_add();
            self.f.tee(w);
            self.f.i32_wrap_i64();
            self.f.set(res);
            if flags & FC != 0 {
                self.f.get(w);
                self.f.i64_const(32);
                self.f.i64_shr_u();
                self.f.i32_wrap_i64();
                self.f.set(self.l.c);
            }
        } else {
            self.f.get(a);
            self.f.get(b);
            self.f.i32_add();
            self.f.set(res);
            if flags & FC != 0 {
                self.f.get(res);
                self.f.get(a);
                self.f.i32_lt_u();
                self.f.set(self.l.c);
            }
        }
        self.set_nz_from(res, flags);
        if flags & FV != 0 {
            // (!(a ^ b) & (b ^ r)) >> 31
            self.f.get(a);
            self.f.get(b);
            self.f.i32_xor();
            self.f.i32_const(-1);
            self.f.i32_xor();
            self.f.get(b);
            self.f.get(res);
            self.f.i32_xor();
            self.f.i32_and();
            self.f.i32_const(31);
            self.f.i32_shr_u();
            self.f.set(self.l.v);
        }
    }

    /// res = a - b (- borrow if `sbc`); flags as live.
    fn emit_sub(&mut self, a: u32, b: u32, sbc: bool, flags: u8) {
        let (res, w) = (self.l.res, self.l.w);
        if sbc {
            // borrow = !c; r = a - b - borrow; c = a >= b + borrow (as u64)
            self.f.get(a);
            self.f.i64_extend_i32_u();
            self.f.get(b);
            self.f.i64_extend_i32_u();
            self.f.i64_sub();
            self.f.get(self.l.c);
            self.f.i64_extend_i32_u();
            self.f.i64_const(1);
            self.f.i64_sub();
            self.f.i64_add();
            self.f.tee(w);
            self.f.i32_wrap_i64();
            self.f.set(res);
            if flags & FC != 0 {
                self.f.get(w);
                self.f.i64_const(63);
                self.f.i64_shr_u();
                self.f.i64_eqz();
                self.f.set(self.l.c);
            }
        } else {
            self.f.get(a);
            self.f.get(b);
            self.f.i32_sub();
            self.f.set(res);
            if flags & FC != 0 {
                self.f.get(a);
                self.f.get(b);
                self.f.i32_ge_u();
                self.f.set(self.l.c);
            }
        }
        self.set_nz_from(res, flags);
        if flags & FV != 0 {
            // ((a ^ b) & (a ^ r)) >> 31
            self.f.get(a);
            self.f.get(b);
            self.f.i32_xor();
            self.f.get(a);
            self.f.get(res);
            self.f.i32_xor();
            self.f.i32_and();
            self.f.i32_const(31);
            self.f.i32_shr_u();
            self.f.set(self.l.v);
        }
    }

    /// Push the ARM condition's truth value.
    fn emit_cond(&mut self, cond: u32) {
        let (n, z, c, v) = (self.l.n, self.l.z, self.l.c, self.l.v);
        self.use_flags = true;
        let f = &mut self.f;
        match cond {
            0 => f.get(z),
            1 => {
                f.get(z);
                f.i32_eqz();
            }
            2 => f.get(c),
            3 => {
                f.get(c);
                f.i32_eqz();
            }
            4 => f.get(n),
            5 => {
                f.get(n);
                f.i32_eqz();
            }
            6 => f.get(v),
            7 => {
                f.get(v);
                f.i32_eqz();
            }
            8 => {
                f.get(c);
                f.get(z);
                f.i32_eqz();
                f.i32_and();
            }
            9 => {
                f.get(c);
                f.i32_eqz();
                f.get(z);
                f.i32_or();
            }
            10 => {
                f.get(n);
                f.get(v);
                f.i32_eq();
            }
            11 => {
                f.get(n);
                f.get(v);
                f.i32_ne();
            }
            12 => {
                f.get(z);
                f.i32_eqz();
                f.get(n);
                f.get(v);
                f.i32_eq();
                f.i32_and();
            }
            13 => {
                f.get(z);
                f.get(n);
                f.get(v);
                f.i32_ne();
                f.i32_or();
            }
            14 => f.i32_const(1),
            _ => f.i32_const(0),
        }
    }

    // ---- shifter ----

    /// Shift the value in local `src` by an immediate amount into local
    /// `dst`; if `carry`, put the shifter carry-out in local `cl` (which must
    /// hold the old C on entry).
    fn shift_imm(&mut self, kind: u32, src: u32, amt: u32, dst: u32, carry: Option<u32>) {
        let f = &mut self.f;
        match kind {
            0 => {
                if amt != 0 {
                    if let Some(cl) = carry {
                        f.get(src);
                        f.i32_const((32 - amt) as i32);
                        f.i32_shr_u();
                        f.i32_const(1);
                        f.i32_and();
                        f.set(cl);
                    }
                    f.get(src);
                    f.i32_const(amt as i32);
                    f.i32_shl();
                } else {
                    f.get(src);
                }
                f.set(dst);
            }
            1 => {
                if amt == 0 {
                    if let Some(cl) = carry {
                        f.get(src);
                        f.i32_const(31);
                        f.i32_shr_u();
                        f.set(cl);
                    }
                    f.i32_const(0);
                } else {
                    if let Some(cl) = carry {
                        f.get(src);
                        f.i32_const((amt - 1) as i32);
                        f.i32_shr_u();
                        f.i32_const(1);
                        f.i32_and();
                        f.set(cl);
                    }
                    f.get(src);
                    f.i32_const(amt as i32);
                    f.i32_shr_u();
                }
                f.set(dst);
            }
            2 => {
                let a = if amt == 0 { 32 } else { amt };
                if let Some(cl) = carry {
                    f.get(src);
                    f.i32_const((a - 1) as i32);
                    f.i32_shr_s();
                    f.i32_const(1);
                    f.i32_and();
                    f.set(cl);
                }
                f.get(src);
                f.i32_const(a.min(31) as i32);
                f.i32_shr_s();
                f.set(dst);
            }
            _ => {
                if amt == 0 {
                    // RRX: (v >> 1) | (c << 31); c = v & 1. Reads C before writing it.
                    f.get(src);
                    f.i32_const(1);
                    f.i32_shr_u();
                    f.get(self.l.c);
                    f.i32_const(31);
                    f.i32_shl();
                    f.i32_or();
                    if let Some(cl) = carry {
                        f.get(src);
                        f.i32_const(1);
                        f.i32_and();
                        f.set(cl);
                    }
                    f.set(dst);
                    self.use_flags = true;
                } else {
                    f.get(src);
                    f.i32_const(amt as i32);
                    f.i32_rotr();
                    f.tee(dst);
                    if let Some(cl) = carry {
                        f.i32_const(31);
                        f.i32_shr_u();
                        f.set(cl);
                    } else {
                        f.drop_();
                    }
                }
            }
        }
    }

    /// Shift local `src` by the register amount in local `amt` (0..255).
    fn shift_reg(&mut self, kind: u32, src: u32, amt: u32, dst: u32, carry: Option<u32>) {
        let f = &mut self.f;
        // amt == 0: value and carry unchanged.
        f.get(amt);
        f.i32_eqz();
        f.if_v(VOID);
        f.get(src);
        f.set(dst);
        f.else_();
        match kind {
            0 | 1 => {
                let shl = kind == 0;
                f.get(amt);
                f.i32_const(32);
                f.i32_lt_u();
                f.if_v(VOID);
                {
                    if let Some(cl) = carry {
                        f.get(src);
                        if shl {
                            f.i32_const(32);
                            f.get(amt);
                            f.i32_sub();
                            f.i32_shr_u();
                        } else {
                            f.get(amt);
                            f.i32_const(1);
                            f.i32_sub();
                            f.i32_shr_u();
                        }
                        f.i32_const(1);
                        f.i32_and();
                        f.set(cl);
                    }
                    f.get(src);
                    f.get(amt);
                    if shl {
                        f.i32_shl();
                    } else {
                        f.i32_shr_u();
                    }
                    f.set(dst);
                }
                f.else_();
                {
                    if let Some(cl) = carry {
                        // amt == 32: LSL -> bit 0, LSR -> bit 31; above: 0.
                        f.get(amt);
                        f.i32_const(32);
                        f.i32_eq();
                        f.get(src);
                        if shl {
                            f.i32_const(1);
                            f.i32_and();
                        } else {
                            f.i32_const(31);
                            f.i32_shr_u();
                        }
                        f.i32_and();
                        f.set(cl);
                    }
                    f.i32_const(0);
                    f.set(dst);
                }
                f.end();
            }
            2 => {
                f.get(amt);
                f.i32_const(32);
                f.i32_lt_u();
                f.if_v(VOID);
                {
                    if let Some(cl) = carry {
                        f.get(src);
                        f.get(amt);
                        f.i32_const(1);
                        f.i32_sub();
                        f.i32_shr_s();
                        f.i32_const(1);
                        f.i32_and();
                        f.set(cl);
                    }
                    f.get(src);
                    f.get(amt);
                    f.i32_shr_s();
                    f.set(dst);
                }
                f.else_();
                {
                    if let Some(cl) = carry {
                        f.get(src);
                        f.i32_const(31);
                        f.i32_shr_u();
                        f.set(cl);
                    }
                    f.get(src);
                    f.i32_const(31);
                    f.i32_shr_s();
                    f.set(dst);
                }
                f.end();
            }
            _ => {
                f.get(src);
                f.get(amt);
                f.i32_rotr();
                f.tee(dst);
                if let Some(cl) = carry {
                    f.i32_const(31);
                    f.i32_shr_u();
                    f.set(cl);
                } else {
                    f.drop_();
                }
            }
        }
        f.end();
    }

    // ---- memory ----

    fn emit_match(&mut self, m: Match, addr: u32) {
        let f = &mut self.f;
        f.get(addr);
        match m {
            Match::Top(v) => {
                f.i32_const(24);
                f.i32_shr_u();
                f.u32_const(v);
                f.i32_eq();
            }
            Match::Top9(v) => {
                f.i32_const(23);
                f.i32_shr_u();
                f.u32_const(v);
                f.i32_eq();
            }
            Match::Below(v) => {
                f.u32_const(v);
                f.i32_lt_u();
            }
            Match::MaskEq(m, v) => {
                f.u32_const(m);
                f.i32_and();
                f.u32_const(v);
                f.i32_eq();
            }
            Match::Range(lo, len) => {
                f.u32_const(lo);
                f.i32_sub();
                f.u32_const(len);
                f.i32_lt_u();
            }
        }
    }

    /// After a call into the core: reload the counter and the budget, and
    /// note whether to leave at the next instruction boundary.
    fn after_call(&mut self) {
        let (tl, lim, x, cf) = (self.l.t, self.l.limit, self.l.x, self.l.cf);
        let (time, ctx) = (self.lay.time, self.lay.ctx);
        let f = &mut self.f;
        f.u32_const(time);
        f.i64_load(0);
        f.set(tl);
        f.u32_const(ctx);
        f.i64_load(0);
        f.set(lim);
        f.get(x);
        f.u32_const(ctx);
        f.i32_load(8);
        f.i32_or();
        f.set(x);
        // The access may have cost more than the block's budget assumed:
        // check the limit before each remaining instruction.
        f.i32_const(1);
        f.set(cf);
        self.slow = true;
    }

    /// Put every register and flag in memory for a helper that reads them.
    fn spill_all(&mut self) {
        let lay = self.lay;
        self.flush();
        self.all_regs = true;
        self.use_flags = true;
        for r in 0..15u32 {
            self.f.u32_const(lay.r);
            self.f.get(r);
            self.f.i32_store(r * 4);
        }
        for (a, l) in [(lay.n, self.l.n), (lay.z, self.l.z), (lay.c, self.l.c), (lay.v, self.l.v)] {
            self.f.u32_const(a);
            self.f.get(l);
            self.f.i32_store8(0);
        }
        self.spill_time();
    }

    /// Reload every register and flag after a helper that may change them.
    fn reload_all(&mut self) {
        let lay = self.lay;
        self.wregs |= 0x7FFF;
        for r in 0..15u32 {
            self.f.u32_const(lay.r);
            self.f.i32_load(r * 4);
            self.f.set(r);
        }
        for (a, l) in [(lay.n, self.l.n), (lay.z, self.l.z), (lay.c, self.l.c), (lay.v, self.l.v)] {
            self.f.u32_const(a);
            self.f.i32_load8_u(0);
            self.f.set(l);
        }
    }

    fn spill_time(&mut self) {
        let (time, tl) = (self.lay.time, self.l.t);
        self.f.u32_const(time);
        self.f.get(tl);
        self.f.i64_store(0);
    }

    /// Load `size` bytes at the address in local `addr` (aligned by the bus,
    /// not rotated) onto the stack.
    fn load(&mut self, size: u32, addr: u32, seq: bool) {
        self.flush();
        let regions = self.fast_r[sz_idx(size)].clone();
        let mut opened = 0;
        for r in &regions {
            self.emit_match(r.m, addr);
            self.f.if_t(I32);
            opened += 1;
            let f = &mut self.f;
            f.get(addr);
            f.u32_const(r.mask & !(size - 1));
            f.i32_and();
            match size {
                1 => f.i32_load8_u(r.base),
                2 => f.i32_load16_u(r.base),
                _ => f.i32_load(r.base),
            }
            let c = r.cost[seq as usize];
            let tl = self.l.t;
            f.get(tl);
            f.i64_const(c as i64);
            f.i64_add();
            f.set(tl);
            self.f.else_();
        }
        self.spill_time();
        self.f.get(addr);
        self.f.i32_const(seq as i32);
        self.f.call(match size {
            1 => H_R8,
            2 => H_R16,
            _ => H_R32,
        });
        let tmp = self.l.lv;
        self.f.set(tmp);
        self.after_call();
        self.f.get(tmp);
        for _ in 0..opened {
            self.f.end();
        }
    }

    /// Store the value in local `val` at the address in local `addr`.
    fn store(&mut self, size: u32, addr: u32, val: u32, seq: bool) {
        self.flush();
        let regions = self.fast_w[sz_idx(size)].clone();
        let mut opened = 0;
        let slow = |s: &mut Self| {
            s.spill_time();
            s.f.get(addr);
            s.f.get(val);
            s.f.i32_const(seq as i32);
            s.f.call(match size {
                1 => H_W8,
                2 => H_W16,
                _ => H_W32,
            });
            s.after_call();
        };
        for r in &regions {
            self.emit_match(r.m, addr);
            self.f.if_();
            opened += 1;
            let fast = |s: &mut Self| {
                let f = &mut s.f;
                f.get(addr);
                f.u32_const(r.mask & !(size - 1));
                f.i32_and();
                f.get(val);
                match size {
                    1 => f.i32_store8(r.base),
                    2 => f.i32_store16(r.base),
                    _ => f.i32_store(r.base),
                }
                let tl = s.l.t;
                f.get(tl);
                f.i64_const(r.cost[seq as usize] as i64);
                f.i64_add();
                f.set(tl);
            };
            if let Some(pages) = r.pages {
                let f = &mut self.f;
                f.get(addr);
                f.u32_const(r.mask);
                f.i32_and();
                f.i32_const(LINE_SHIFT as i32);
                f.i32_shr_u();
                f.i32_load8_u(pages);
                f.if_();
                slow(self);
                self.f.else_();
                fast(self);
                self.f.end();
            } else {
                fast(self);
            }
            self.f.else_();
        }
        slow(self);
        for _ in 0..opened {
            self.f.end();
        }
    }

    /// local dst = load(addr) rotated like LDR (ARMv4/v5: rotate by addr & 3).
    fn load_word_rot(&mut self, addr: u32, dst: u32) {
        self.load(4, addr, false);
        self.f.get(addr);
        self.f.i32_const(3);
        self.f.i32_and();
        self.f.i32_const(3);
        self.f.i32_shl();
        self.f.i32_rotr();
        self.f.set(dst);
    }

    /// LDRH: ARMv5 reads the aligned halfword; ARMv4 rotates odd addresses.
    fn load_half_rot(&mut self, addr: u32, dst: u32) {
        self.load(2, addr, false);
        if !self.v5 {
            // select(rotated, plain, addr odd)
            self.f.set(dst);
            self.f.get(dst);
            self.f.i32_const(8);
            self.f.i32_rotr();
            self.f.get(dst);
            self.f.get(addr);
            self.f.i32_const(1);
            self.f.i32_and();
            self.f.select();
        }
        self.f.set(dst);
    }

    /// LDRSH: ARMv5 sign-extends the aligned halfword; ARMv4 reads a signed
    /// byte at odd addresses.
    fn load_half_signed(&mut self, addr: u32, dst: u32) {
        if self.v5 {
            self.load(2, addr, false);
            self.f.i32_extend16_s();
            self.f.set(dst);
        } else {
            self.flush();
            self.f.get(addr);
            self.f.i32_const(1);
            self.f.i32_and();
            self.f.if_();
            self.load(1, addr, false);
            self.f.i32_extend8_s();
            self.f.set(dst);
            self.f.else_();
            self.load(2, addr, false);
            self.f.i32_extend16_s();
            self.f.set(dst);
            self.f.end();
        }
    }

    fn idle_cycles(&mut self, n: u32) {
        let c = n * self.idle;
        self.cost(c);
    }

    // ---- the function ----

    /// Translate the region at `entry`. Writes the module into `out`.
    pub fn translate<T: Target>(&mut self, t: &mut T, entry: u32, thumb: bool, out: &mut Vec<u8>) -> Option<Info> {
        self.thumb = thumb;
        self.v5 = T::V5;
        self.lay = t.layout();
        self.fast_acc = 0;
        for s in [1u32, 2, 4] {
            self.fast_r[sz_idx(s)] = t.fast_reads(s).to_vec();
            self.fast_w[sz_idx(s)] = t.fast_writes(s).to_vec();
            for r in self.fast_r[sz_idx(s)].iter().chain(self.fast_w[sz_idx(s)].iter()) {
                self.fast_acc = self.fast_acc.max(r.cost[0]).max(r.cost[1]);
            }
        }
        // Branchy code can split into more blocks than a region holds: try
        // again with fewer instructions (each block has at least one, so
        // MAX_BLOCKS instructions always fit).
        let mut max_insns = MAX_INSNS;
        while !self.discover(t, entry, max_insns) {
            if self.blocks.len() <= MAX_BLOCKS || max_insns <= MAX_BLOCKS {
                return None;
            }
            max_insns /= 2;
        }
        self.idle = t.idle_cost();
        self.max_access = t.max_access();
        self.reload_table = t.reload_table();
        let mut m = Module::new();
        for (name, ty) in HELPERS.iter().zip(helper_types()) {
            m.import(name, ty);
        }
        self.self_ty = m.ty(FuncType(vec![I32], vec![I32]));
        m.table = self.chain_cache != 0;

        self.f.clear(1);
        // Locals: params = [entry]; r0..r14 are locals 1..15? Keep register k
        // at local index k for simplicity: param 0 is the entry block, which
        // aliases r0, so copy it out first.
        // Layout: local 0 = param (entry) reused as r0 after reading it.
        for _ in 1..15 {
            self.f.local(I32);
        }
        // locals 1..14 are r1..r14; local 0 is r0 once the entry is copied.
        let blk = self.f.local(I32);
        self.l = L {
            n: self.f.local(I32),
            z: self.f.local(I32),
            c: self.f.local(I32),
            v: self.f.local(I32),
            t: self.f.local(I64),
            limit: self.f.local(I64),
            x: self.f.local(I32),
            blk,
            seqv: self.f.local(I32),
            cf: self.f.local(I32),
            ret: self.f.local(I32),
            a: self.f.local(I32),
            b: self.f.local(I32),
            res: self.f.local(I32),
            tmp: self.f.local(I32),
            tmp2: self.f.local(I32),
            addr: self.f.local(I32),
            val: self.f.local(I32),
            w: self.f.local(I64),
            w2: self.f.local(I64),
            lv: self.f.local(I32),
            ckey: self.f.local(I32),
        };
        self.wregs = 0;
        self.rregs = 0;
        self.use_flags = false;
        self.all_regs = false;
        self.pending = 0;
        self.f.pending = false;
        self.f.bad = false;
        self.exits.clear();
        self.idle_pages.clear();
        self.exits.push(Exit { pc: 0, pipe: None, ret: RET_OK, mid: false });

        // Body first (into a scratch buffer) so the prologue knows which
        // registers and flags to load.
        let prologue_at = self.f.code.len();
        self.f.get(0);
        self.f.set(blk);
        let body_start = self.f.code.len();
        let exit = self.f.block();
        self.exit = Some(exit);
        let disp = self.f.loop_();
        self.disp = Some(disp);
        let nb = self.blocks.len();
        let mut labels = Vec::with_capacity(nb);
        for _ in 0..nb {
            labels.push(self.f.block());
        }
        labels.reverse(); // labels[i] is block i's (inner = 0)
        self.f.get(blk);
        // br_table targets: block i -> end of label i.
        let targets: Vec<Label> = labels.clone();
        self.f.br_table(&targets, labels[0]);
        for bi in 0..nb {
            self.f.end(); // closes labels[bi]: block bi's code follows
            self.cur_block = bi;
            self.emit_block(t, bi);
        }
        self.f.end(); // loop
        self.f.end(); // exit block
        // Epilogue: write back.
        let lay = self.lay;
        for r in 0..15u32 {
            if self.wregs & (1 << r) != 0 {
                self.f.u32_const(lay.r);
                self.f.get(r);
                self.f.i32_store(r * 4);
            }
        }
        if self.use_flags {
            for (a, l) in [(lay.n, self.l.n), (lay.z, self.l.z), (lay.c, self.l.c), (lay.v, self.l.v)] {
                self.f.u32_const(a);
                self.f.get(l);
                self.f.i32_store8(0);
            }
        }
        self.spill_time();
        if self.chain_cache != 0 {
            self.emit_chain();
        }
        self.f.get(self.l.ret);
        if self.exits.len() >= 1 << 16 {
            // Exit ids don't fit the return value (see exit_at).
            self.f.bad = true;
        }
        if self.all_regs {
            self.rregs |= 0x7FFF;
        }
        if self.f.bad {
            self.bad_flow += 1;
            return None;
        }
        let body = self.f.code.split_off(body_start);
        self.f.code.truncate(prologue_at);
        // Prologue: the entry block, then registers, flags, time and budget.
        self.f.get(0);
        self.f.set(blk);
        for r in 0..15u32 {
            if (self.wregs | self.rregs) & (1 << r) != 0 {
                self.f.u32_const(lay.r);
                self.f.i32_load(r * 4);
                self.f.set(r);
            }
        }
        if self.use_flags {
            for (a, l) in [(lay.n, self.l.n), (lay.z, self.l.z), (lay.c, self.l.c), (lay.v, self.l.v)] {
                self.f.u32_const(a);
                self.f.i32_load8_u(0);
                self.f.set(l);
            }
        }
        self.f.u32_const(lay.time);
        self.f.i64_load(0);
        self.f.set(self.l.t);
        self.f.u32_const(lay.ctx);
        self.f.i64_load(0);
        self.f.set(self.l.limit);
        self.f.u32_const(lay.seq);
        self.f.i32_load8_u(0);
        self.f.set(self.l.seqv);
        if self.chain_cache != 0 {
            self.f.i32_const(-1);
            self.f.set(self.l.ckey);
        }
        self.f.code.extend_from_slice(&body);

        m.add(FuncType(vec![I32], vec![I32]), &self.f);
        if self.names {
            m.name = Some(format!("r{entry:08x}{}", if thumb { 'T' } else { 'A' }));
        }
        m.encode(out);

        let isz = if thumb { 2 } else { 4 };
        let mut entries = Vec::new();
        let mut pages = Vec::new();
        let mut ninsns = 0;
        for (bi, b) in self.blocks.iter().enumerate() {
            let op0 = self.insns[b.first].op;
            // No entry where the next opcode isn't known: the dispatcher
            // couldn't check the prefetch against it.
            if let Some(op1) = t.code(b.start.wrapping_add(isz), thumb) {
                entries.push(EntryInfo { pc: b.start, block: bi as u32, op0, op1 });
            }
            for k in b.first..b.first + b.n {
                ninsns += 1;
                for d in [0, 2 * isz] {
                    if let Some(p) = t.page(self.insns[k].pc.wrapping_add(d)) {
                        if pages.last() != Some(&p) {
                            pages.push(p);
                        }
                    }
                }
            }
        }
        pages.extend_from_slice(&self.idle_pages);
        Some(Info { insns: ninsns, entries, pages, exits: core::mem::take(&mut self.exits) })
    }

    fn emit_block<T: Target>(&mut self, t: &mut T, bi: usize) {
        let (first, n, next, stop, self_loop) = {
            let b = &self.blocks[bi];
            (b.first, b.n, b.next, b.stop, b.self_loop)
        };
        self.self_label = None;
        if self_loop {
            self.self_label = Some(self.f.loop_());
        }
        // Careful mode if the block may reach the limit: every instruction but
        // the last must start before it, assuming fast paths (a slow access
        // switches careful mode on). In careful mode each instruction checks
        // the limit first, so compiled code stops exactly where the
        // interpreter would.
        let bound: u32 = (first..first + n - 1).map(|k| self.insns[k].fastc).sum();
        {
            let (tl, lim, cf) = (self.l.t, self.l.limit, self.l.cf);
            self.f.get(tl);
            self.f.i64_const(bound as i64);
            self.f.i64_add();
            self.f.get(lim);
            self.f.i64_ge_u();
            self.f.set(cf);
        }
        // Where compiled code can stop: boundaries where no flag has been left
        // uncomputed (dead-flag elimination), which includes every boundary
        // after a core call (see may_exit_after). Careful mode checks at
        // those, far enough ahead that no instruction up to the next one
        // starts past the limit.
        let mut ok = vec![false; n + 1];
        let mut stale = 0u8;
        for i in 0..n {
            ok[i] = stale == 0;
            let ins = &self.insns[first + i];
            stale |= ins.wf & !ins.live;
            let definite = if self.thumb { ins.k != K::TBcc } else { ins.cond == 14 };
            if definite {
                stale &= !(ins.wf & ins.live);
            }
        }
        ok[n] = true;
        self.seq = Seq::Dyn;
        self.slow = false;
        let isz = if self.thumb { 2 } else { 4 };
        for k in first..first + n {
            let ins = self.insns[k];
            let i = k - first;
            if !ok[i] {
                debug_assert!(!self.slow, "core call before a boundary with stale flags");
                if self.slow {
                    self.f.bad = true;
                }
            }
            // Before the instruction: stop if a core call asked us to (after a
            // slow access) or, in careful mode, if this or any instruction
            // before the next stopping point would start at the limit.
            if ok[i] {
                let m = (i + 1..=n).find(|&m| ok[m]).unwrap();
                let span: u32 = (i..m.saturating_sub(1)).map(|q| self.insns[first + q].fastc).sum();
                let p1 = if k + 1 < first + n { Some(self.insns[k + 1].op) } else { t.code(ins.pc.wrapping_add(isz), self.thumb) };
                // Unknown next opcode: the dispatcher refetches it.
                let pipe = p1.map(|p1| (ins.op, p1));
                let mid = k != first;
                let s = self.seq;
                self.flush();
                if self.slow {
                    self.f.get(self.l.x);
                    self.f.if_();
                    self.exit_at(ins.pc, s, RET_OK, pipe, mid);
                    self.f.end();
                }
                let (tl, lim, cf) = (self.l.t, self.l.limit, self.l.cf);
                self.f.get(cf);
                self.f.if_();
                self.f.get(tl);
                if span != 0 {
                    self.f.i64_const(span as i64);
                    self.f.i64_add();
                }
                self.f.get(lim);
                self.f.i64_ge_u();
                self.f.if_();
                // The interpreter runs this instruction (which may or may not
                // start before the limit): stopping here always makes progress.
                self.exit_at(ins.pc, s, RET_INTERP, pipe, mid);
                self.f.end();
                self.f.end();
            }
            self.slow = false;
            if !self.thumb && ins.k == K::Psr && ins.op & (1 << 21) != 0 && ins.op & (1 << 25) == 0 && ins.op & (1 << 22) == 0 && ins.op & (1 << 16) != 0 {
                // MSR CPSR_c, rm: the interpreter runs it if it would flip
                // the T bit.
                if !ok[i] {
                    self.f.bad = true;
                }
                let p1 = if k + 1 < first + n { Some(self.insns[k + 1].op) } else { t.code(ins.pc.wrapping_add(isz), self.thumb) };
                let s = self.seq;
                self.flush();
                self.reg(ins.op & 0xF, 0);
                self.f.u32_const(self.lay.cpsr);
                self.f.i32_load(0);
                self.f.i32_xor();
                self.f.i32_const(0x20);
                self.f.i32_and();
                self.f.if_();
                self.exit_at(ins.pc, s, RET_INTERP, p1.map(|p1| (ins.op, p1)), k != first);
                self.f.end();
            }
            if self.trace {
                self.f.u32_const(ins.pc);
                self.f.get(self.l.t);
                self.f.call(H_TRACE);
            }
            let after = self.emit_insn(t, &ins, k + 1 == first + n);
            if self.slow && !may_exit_after(ins.k) {
                // Flag liveness assumed this instruction never stops early.
                self.f.bad = true;
                debug_assert!(false, "core call from {:?}", ins.k);
            }
            self.seq = after;
        }
        // Block end: the last instruction handled taken branches; what's left
        // is the fallthrough (or not-taken) path.
        let last = self.insns[first + n - 1];
        let falls = match last.term {
            Term::None => true,
            Term::Jump { .. } | Term::Indirect | Term::Exit => (self.thumb && last.k == K::TBcc) || (!self.thumb && last.cond != 14),
            Term::JumpX { .. } => false,
        };
        if falls {
            // Leaving sequentially: the interpreter prefetched these two
            // opcodes before the last instruction ran, so a store that just
            // overwrote them doesn't change what runs next.
            let fall_pipe = match (t.code(next, self.thumb), t.code(next.wrapping_add(isz), self.thumb)) {
                (Some(a), Some(b)) => Some((a, b)),
                _ => None,
            };
            if self.slow {
                // The last instruction called into the core; honour its request
                // before going on.
                let nx = next;
                let s = self.seq;
                self.flush();
                self.f.get(self.l.x);
                self.f.if_();
                self.exit_at(nx, s, RET_OK, fall_pipe, false);
                self.f.end();
            }
            if stop || self.block_of(next).is_none() {
                let s = self.seq;
                self.exit_at(next, s, RET_OK, fall_pipe, false);
            } else {
                self.flush();
                let j = self.block_of(next).unwrap();
                if let Seq::Known(b) = self.seq {
                    self.f.i32_const(b as i32);
                    self.f.set(self.l.seqv);
                }
                if j != bi + 1 {
                    self.f.i32_const(j as i32);
                    self.f.set(self.l.blk);
                    let d = self.disp.unwrap();
                    self.f.br(d);
                } else if self_loop {
                    // Falling out of the self loop into the next block's code.
                }
            }
        }
        if self_loop {
            self.f.end();
        }
    }

    /// Emit one instruction. Returns the sequential state after it.
    fn emit_insn<T: Target>(&mut self, t: &mut T, ins: &Insn, last: bool) -> Seq {
        let _ = last;
        if ins.rf | ins.wf != 0 {
            self.use_flags = true;
        }
        if self.thumb {
            self.fetch(t, ins.pc.wrapping_add(4));
            self.emit_thumb(t, ins)
        } else {
            self.fetch(t, ins.pc.wrapping_add(8));
            if ins.cond == 14 {
                self.emit_arm(t, ins)
            } else {
                self.flush();
                self.emit_cond(ins.cond);
                self.f.if_();
                let s = self.emit_arm(t, ins);
                self.flush();
                let sv = self.l.seqv;
                if s == Seq::Known(true) {
                    self.f.end();
                    Seq::Known(true)
                } else {
                    match s {
                        Seq::Known(b) => self.f.i32_const(b as i32),
                        Seq::Dyn => self.f.get(sv),
                    }
                    self.f.set(sv);
                    self.f.else_();
                    self.f.i32_const(1);
                    self.f.set(sv);
                    self.f.end();
                    Seq::Dyn
                }
            }
        }
    }
}

mod arm;
mod thumb;
