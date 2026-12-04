// ARM-state instructions. Each mirrors the interpreter function of the same
// name in the cores' arm.rs / cpu.rs: operand reads, r15 values, the order of
// memory accesses and internal cycles, and the sequential flag afterwards.

use super::*;

impl Translator {
    pub(super) fn emit_arm<T: Target>(&mut self, t: &mut T, i: &Insn) -> Seq {
        let op = i.op;
        let pc = i.pc;
        let pc8 = pc.wrapping_add(8);
        match i.k {
            K::Dp => self.arm_dp(i),
            K::Bx => {
                let tl = self.l.tmp;
                self.reg(op & 0xF, pc8);
                self.f.set(tl);
                self.exit_indirect(tl, 2, false);
                Seq::Known(true)
            }
            K::Blx => {
                let tl = self.l.tmp;
                self.reg(op & 0xF, pc8);
                self.f.set(tl);
                self.f.u32_const(pc.wrapping_add(4));
                self.set_reg(14);
                self.exit_indirect(tl, 4, false);
                Seq::Known(true)
            }
            K::Mul => self.arm_mul(i),
            K::Mull => self.arm_mull(i),
            K::Hw => self.arm_hw(i),
            K::Sdt => self.arm_sdt(i),
            K::Block => self.arm_block(i),
            K::B => {
                if let Term::JumpX { target } = i.term {
                    // BLX imm: to Thumb.
                    self.f.u32_const(pc.wrapping_add(4));
                    self.set_reg(14);
                    self.static_reload(t, target, true);
                    self.exit_switch(target, true);
                } else if let Term::Jump { target, call } = i.term {
                    if call {
                        self.f.u32_const(pc.wrapping_add(4));
                        self.set_reg(14);
                    }
                    self.static_reload(t, target, false);
                    if call {
                        self.exit_jump(t, target);
                    } else {
                        self.goto(t, target);
                    }
                }
                Seq::Known(true)
            }
            K::Clz => {
                let rd = (op >> 12) & 0xF;
                self.reg(op & 0xF, pc8);
                self.f.i32_clz();
                self.set_reg(rd);
                Seq::Known(true)
            }
            K::Qarith => self.arm_qarith(i),
            K::Smul => self.arm_smul(i),
            K::Exec => self.arm_exec(t, i),
            K::Psr => {
                self.spill_all();
                self.f.u32_const(op);
                self.f.call(H_PSR);
                self.reload_all();
                self.after_call();
                Seq::Known(true)
            }
            _ => unreachable!("untranslatable ARM instruction reached emission"),
        }
    }

    /// An instruction the core's interpreter runs (Target::exec_helper).
    fn arm_exec<T: Target>(&mut self, t: &mut T, i: &Insn) -> Seq {
        self.spill_all();
        self.store_r15_const(i.pc.wrapping_add(8));
        self.f.u32_const(i.op | 0xF000_0000);
        self.f.call(H_PSR);
        self.reload_all();
        self.after_call();
        if i.term == Term::Indirect {
            // It wrote r15 (maybe the T bit too) and refilled the pipeline.
            if self.chain_cache != 0 {
                self.f.i32_const(-1);
                self.f.set(self.l.ckey);
            }
            self.leave_dynamic();
            return Seq::Known(true);
        }
        let sv = self.l.seqv;
        self.f.u32_const(self.lay.seq);
        self.f.i32_load8_u(0);
        self.f.set(sv);
        if i.term == Term::Exit {
            let nx = i.pc.wrapping_add(4);
            // The interpreter prefetched both before this instruction ran.
            let pipe = match (t.code(nx, false), t.code(nx.wrapping_add(4), false)) {
                (Some(a), Some(b)) => Some((a, b)),
                _ => None,
            };
            self.exit_at(nx, Seq::Dyn, RET_OK, pipe, false);
        }
        Seq::Dyn
    }

    /// Leave for a static target in the other instruction set.
    pub(super) fn exit_switch(&mut self, target: u32, to_thumb: bool) {
        self.flush();
        self.set_thumb_bit(to_thumb);
        self.store_r15_const(target.wrapping_add(if to_thumb { 4 } else { 8 }));
        if self.chain_cache != 0 && target & if to_thumb { 1 } else { 3 } == 0 {
            self.f.u32_const(target | to_thumb as u32);
            self.f.set(self.l.ckey);
        }
        self.leave_dynamic();
    }

    fn arm_dp(&mut self, i: &Insn) -> Seq {
        let op = i.op;
        let pc = i.pc;
        let opc = (op >> 21) & 0xF;
        let s = op & (1 << 20) != 0;
        let rd = (op >> 12) & 0xF;
        let rn = (op >> 16) & 0xF;
        let imm = op & (1 << 25) != 0;
        let reg_shift = !imm && op & 0x10 != 0;
        let test = (8..=11).contains(&opc);
        let logical = matches!(opc, 0 | 1 | 8 | 9 | 12..=15);
        let want = if s || test { i.wf & i.live } else { 0 };
        let need_carry = logical && want & FC != 0;
        let (a, b, sc, amt, src) = (self.l.a, self.l.b, self.l.tmp, self.l.tmp2, self.l.val);
        if need_carry {
            self.f.get(self.l.c);
            self.f.set(sc);
        }
        let carry = if need_carry { Some(sc) } else { None };
        if imm {
            let rot = ((op >> 8) & 0xF) * 2;
            let v = (op & 0xFF).rotate_right(rot);
            self.f.u32_const(v);
            self.f.set(b);
            if need_carry && rot != 0 {
                self.f.i32_const((v >> 31) as i32);
                self.f.set(sc);
            }
            self.reg(rn, pc.wrapping_add(8));
            self.f.set(a);
        } else if reg_shift {
            self.reg((op >> 8) & 0xF, pc.wrapping_add(8));
            self.f.i32_const(0xFF);
            self.f.i32_and();
            self.f.set(amt);
            self.idle_cycles(1);
            self.reg(rn, pc.wrapping_add(12));
            self.f.set(a);
            self.reg(op & 0xF, pc.wrapping_add(12));
            self.f.set(src);
            self.shift_reg((op >> 5) & 3, src, amt, b, carry);
        } else {
            self.reg(rn, pc.wrapping_add(8));
            self.f.set(a);
            self.reg(op & 0xF, pc.wrapping_add(8));
            self.f.set(src);
            self.shift_imm((op >> 5) & 3, src, (op >> 7) & 0x1F, b, carry);
        }
        let res = self.l.res;
        match opc {
            0 | 1 | 8 | 9 | 12..=15 => {
                let f = &mut self.f;
                match opc {
                    0 | 8 => {
                        f.get(a);
                        f.get(b);
                        f.i32_and();
                    }
                    1 | 9 => {
                        f.get(a);
                        f.get(b);
                        f.i32_xor();
                    }
                    12 => {
                        f.get(a);
                        f.get(b);
                        f.i32_or();
                    }
                    13 => f.get(b),
                    14 => {
                        f.get(a);
                        f.get(b);
                        f.i32_const(-1);
                        f.i32_xor();
                        f.i32_and();
                    }
                    _ => {
                        f.get(b);
                        f.i32_const(-1);
                        f.i32_xor();
                    }
                }
                f.set(res);
                self.set_nz_from(res, want);
                if want & FC != 0 {
                    self.f.get(sc);
                    self.f.set(self.l.c);
                }
            }
            2 | 10 => self.emit_sub(a, b, false, want),
            3 => self.emit_sub(b, a, false, want),
            4 | 11 => self.emit_add(a, b, false, want),
            5 => self.emit_add(a, b, true, want),
            6 => self.emit_sub(a, b, true, want),
            _ => self.emit_sub(b, a, true, want),
        }
        if !test {
            if rd == 15 {
                self.exit_indirect(res, 0, false);
            } else {
                self.f.get(res);
                self.set_reg(rd);
            }
        }
        Seq::Known(!reg_shift)
    }

    /// Dynamic multiply cycles (the interpreter's tick_multiply): 1 to 4
    /// internal cycles by how many top bytes of the multiplier are all zero
    /// (or all one, signed). Leaves the count in local `cnt`.
    pub(super) fn mul_idles(&mut self, rhs: u32, signed: bool, cnt: u32) {
        let f = &mut self.f;
        f.i32_const(1);
        for k in [8, 16, 24] {
            if signed {
                // ok = (rhs >> k) as i32 in {0, -1}  <=>  ((rhs >>s k) + 1) <u 2
                f.get(rhs);
                f.i32_const(k);
                f.i32_shr_s();
                f.i32_const(1);
                f.i32_add();
                f.i32_const(2);
                f.i32_ge_u();
            } else {
                f.get(rhs);
                f.i32_const(k);
                f.i32_shr_u();
                f.i32_const(0);
                f.i32_ne();
            }
            f.i32_add();
        }
        f.set(cnt);
        // t += cnt * idle (no core calls happen in between, so order is free).
        let tl = self.l.t;
        let idle = self.idle;
        f.get(tl);
        f.get(cnt);
        f.i32_const(idle as i32);
        f.i32_mul();
        f.i64_extend_i32_u();
        f.i64_add();
        f.set(tl);
    }

    fn arm_mul(&mut self, i: &Insn) -> Seq {
        let op = i.op;
        let p12 = i.pc.wrapping_add(12);
        let rm = op & 0xF;
        let rs = (op >> 8) & 0xF;
        let rn = (op >> 12) & 0xF;
        let rd = (op >> 16) & 0xF;
        let (a, b, res, cnt, acc) = (self.l.a, self.l.b, self.l.res, self.l.tmp2, self.l.val);
        self.reg(rm, p12);
        self.f.set(a);
        self.reg(rs, p12);
        self.f.set(b);
        self.f.get(a);
        self.f.get(b);
        self.f.i32_mul();
        self.f.set(res);
        self.mul_idles(b, true, cnt);
        let accumulate = op & (1 << 21) != 0;
        if accumulate {
            self.reg(rn, p12);
            self.f.tee(acc);
            self.f.get(res);
            self.f.i32_add();
            self.f.set(res);
            self.idle_cycles(1);
        } else {
            self.f.i32_const(0);
            self.f.set(acc);
        }
        if op & (1 << 20) != 0 {
            let want = i.wf & i.live;
            self.set_nz_from(res, want);
            if !self.v5 && want & FC != 0 {
                self.mul_carry(a, b, acc, cnt);
            }
        }
        self.f.get(res);
        self.set_reg(rd);
        Seq::Known(false)
    }

    /// ARMv4 MUL carry: full ? (rhs >> 30 == 2) : mul_carry_lo(lhs, rhs, acc).
    fn mul_carry(&mut self, lhs: u32, rhs: u32, acc: u32, cnt: u32) {
        let f = &mut self.f;
        f.get(cnt);
        f.i32_const(4);
        f.i32_eq();
        f.if_v(I32);
        f.get(rhs);
        f.i32_const(30);
        f.i32_shr_u();
        f.i32_const(2);
        f.i32_eq();
        f.else_();
        f.get(lhs);
        f.get(rhs);
        f.get(acc);
        f.call(H_MULC);
        f.end();
        f.set(self.l.c);
    }

    fn arm_mull(&mut self, i: &Insn) -> Seq {
        let op = i.op;
        let p12 = i.pc.wrapping_add(12);
        let rm = op & 0xF;
        let rs = (op >> 8) & 0xF;
        let rlo = (op >> 12) & 0xF;
        let rhi = (op >> 16) & 0xF;
        let signed = op & (1 << 22) != 0;
        let (a, b, cnt, alo, ahi, w) = (self.l.a, self.l.b, self.l.tmp2, self.l.val, self.l.addr, self.l.w);
        self.reg(rm, p12);
        self.f.set(a);
        self.reg(rs, p12);
        self.f.set(b);
        {
            let f = &mut self.f;
            f.get(a);
            if signed {
                f.i64_extend_i32_s();
            } else {
                f.i64_extend_i32_u();
            }
            f.get(b);
            if signed {
                f.i64_extend_i32_s();
            } else {
                f.i64_extend_i32_u();
            }
            f.i64_mul();
            f.set(w);
        }
        self.mul_idles(b, signed, cnt);
        self.idle_cycles(1);
        if op & (1 << 21) != 0 {
            self.reg(rlo, p12);
            self.f.set(alo);
            self.reg(rhi, p12);
            self.f.set(ahi);
            let f = &mut self.f;
            f.get(w);
            f.get(ahi);
            f.i64_extend_i32_u();
            f.i64_const(32);
            f.i64_shl();
            f.get(alo);
            f.i64_extend_i32_u();
            f.i64_or();
            f.i64_add();
            f.set(w);
            self.idle_cycles(1);
        } else {
            self.f.i32_const(0);
            self.f.set(alo);
            self.f.i32_const(0);
            self.f.set(ahi);
        }
        if op & (1 << 20) != 0 {
            let want = i.wf & i.live;
            let f = &mut self.f;
            if want & FN != 0 {
                f.get(w);
                f.i64_const(63);
                f.i64_shr_u();
                f.i32_wrap_i64();
                f.set(self.l.n);
            }
            if want & FZ != 0 {
                f.get(w);
                f.i64_eqz();
                f.set(self.l.z);
            }
            if !self.v5 && want & FC != 0 {
                f.get(cnt);
                f.i32_const(4);
                f.i32_eq();
                f.if_v(I32);
                f.get(a);
                f.get(b);
                f.get(ahi);
                f.i32_const(signed as i32);
                f.call(H_MULCH);
                f.else_();
                f.get(a);
                f.get(b);
                f.get(alo);
                f.call(H_MULC);
                f.end();
                f.set(self.l.c);
            }
        }
        self.f.get(w);
        self.f.i32_wrap_i64();
        self.set_reg(rlo);
        self.f.get(w);
        self.f.i64_const(32);
        self.f.i64_shr_u();
        self.f.i32_wrap_i64();
        self.set_reg(rhi);
        Seq::Known(false)
    }

    /// local addr = base (+ offset if pre); local `off` holds the signed offset.
    fn addr_mode(&mut self, base: u32, off: u32, pre: bool) {
        let addr = self.l.addr;
        self.f.get(base);
        if pre {
            self.f.get(off);
            self.f.i32_add();
        }
        self.f.set(addr);
    }

    fn writeback(&mut self, rn: u32, base: u32, off: u32) {
        self.f.get(base);
        self.f.get(off);
        self.f.i32_add();
        self.set_reg(rn);
    }

    fn arm_sdt(&mut self, i: &Insn) -> Seq {
        let op = i.op;
        let pc = i.pc;
        let rd = (op >> 12) & 0xF;
        let rn = (op >> 16) & 0xF;
        let pre = op & (1 << 24) != 0;
        let up = op & (1 << 23) != 0;
        let byte = op & (1 << 22) != 0;
        let wb = op & (1 << 21) != 0 || !pre;
        let load = op & (1 << 20) != 0;
        let (base, off, src, addr, val) = (self.l.a, self.l.b, self.l.tmp, self.l.addr, self.l.val);
        self.reg(rn, pc.wrapping_add(8));
        self.f.set(base);
        if op & (1 << 25) == 0 {
            self.f.u32_const(op & 0xFFF);
            self.f.set(off);
        } else {
            self.reg(op & 0xF, pc.wrapping_add(8));
            self.f.set(src);
            self.shift_imm((op >> 5) & 3, src, (op >> 7) & 0x1F, off, None);
        }
        if !up {
            self.f.i32_const(0);
            self.f.get(off);
            self.f.i32_sub();
            self.f.set(off);
        }
        self.addr_mode(base, off, pre);
        if load {
            if byte {
                self.load(1, addr, false);
                self.f.set(val);
            } else {
                self.load_word_rot(addr, val);
            }
            if wb {
                self.writeback(rn, base, off);
            }
            self.idle_cycles(1);
            if rd == 15 {
                self.exit_indirect(val, if self.v5 { 3 } else { 0 }, false);
            } else {
                self.f.get(val);
                self.set_reg(rd);
            }
        } else {
            self.reg(rd, pc.wrapping_add(12));
            self.f.set(val);
            self.store(if byte { 1 } else { 4 }, addr, val, false);
            if wb {
                self.writeback(rn, base, off);
            }
        }
        Seq::Known(false)
    }

    fn arm_hw(&mut self, i: &Insn) -> Seq {
        let op = i.op;
        let pc = i.pc;
        let rd = (op >> 12) & 0xF;
        let rn = (op >> 16) & 0xF;
        let pre = op & (1 << 24) != 0;
        let up = op & (1 << 23) != 0;
        let wb = op & (1 << 21) != 0 || !pre;
        let load = op & (1 << 20) != 0;
        let (base, off, addr, val, val2) = (self.l.a, self.l.b, self.l.addr, self.l.val, self.l.res);
        self.reg(rn, pc.wrapping_add(8));
        self.f.set(base);
        if op & (1 << 22) != 0 {
            self.f.u32_const((op & 0xF) | ((op >> 4) & 0xF0));
        } else {
            self.reg(op & 0xF, pc.wrapping_add(8));
        }
        self.f.set(off);
        if !up {
            self.f.i32_const(0);
            self.f.get(off);
            self.f.i32_sub();
            self.f.set(off);
        }
        self.addr_mode(base, off, pre);
        match (op >> 5) & 3 {
            1 => {
                if load {
                    self.load_half_rot(addr, val);
                    if wb {
                        self.writeback(rn, base, off);
                    }
                    self.idle_cycles(1);
                    self.f.get(val);
                    self.set_reg(rd);
                } else {
                    self.reg(rd, pc.wrapping_add(12));
                    self.f.set(val);
                    self.store(2, addr, val, false);
                    if wb {
                        self.writeback(rn, base, off);
                    }
                }
            }
            2 => {
                if load {
                    self.load(1, addr, false);
                    self.f.i32_extend8_s();
                    self.f.set(val);
                    if wb {
                        self.writeback(rn, base, off);
                    }
                    self.idle_cycles(1);
                    self.f.get(val);
                    self.set_reg(rd);
                } else {
                    // LDRD
                    let rd = rd & !1;
                    self.load(4, addr, false);
                    self.f.set(val);
                    self.f.get(addr);
                    self.f.i32_const(4);
                    self.f.i32_add();
                    self.f.set(addr);
                    self.load(4, addr, true);
                    self.f.set(val2);
                    if wb {
                        self.writeback(rn, base, off);
                    }
                    self.f.get(val);
                    self.set_reg(rd);
                    self.f.get(val2);
                    self.set_reg(rd + 1);
                }
            }
            _ => {
                if load {
                    self.load_half_signed(addr, val);
                    if wb {
                        self.writeback(rn, base, off);
                    }
                    self.idle_cycles(1);
                    self.f.get(val);
                    self.set_reg(rd);
                } else {
                    // STRD
                    let rd = rd & !1;
                    self.reg(rd, pc.wrapping_add(12));
                    self.f.set(val);
                    self.store(4, addr, val, false);
                    self.f.get(addr);
                    self.f.i32_const(4);
                    self.f.i32_add();
                    self.f.set(addr);
                    self.reg(rd + 1, pc.wrapping_add(12));
                    self.f.set(val);
                    self.store(4, addr, val, true);
                    if wb {
                        self.writeback(rn, base, off);
                    }
                }
            }
        }
        Seq::Known(false)
    }

    fn arm_block(&mut self, i: &Insn) -> Seq {
        let op = i.op;
        let pc = i.pc;
        let rn = (op >> 16) & 0xF;
        let list = op & 0xFFFF;
        let mut pre = op & (1 << 24) != 0;
        let up = op & (1 << 23) != 0;
        let wb = op & (1 << 21) != 0;
        let load = op & (1 << 20) != 0;
        let bytes = list.count_ones() * 4;
        let first = list.trailing_zeros();
        let (addr, base_new, val, pcv) = (self.l.addr, self.l.b, self.l.val, self.l.res);
        self.reg(rn, pc.wrapping_add(8));
        self.f.set(addr);
        if !up {
            pre = !pre;
            self.f.get(addr);
            self.f.u32_const(bytes);
            self.f.i32_sub();
            self.f.tee(addr);
            self.f.set(base_new);
        } else {
            self.f.get(addr);
            self.f.u32_const(bytes);
            self.f.i32_add();
            self.f.set(base_new);
        }
        let mut seq = false;
        for r in 0..16u32 {
            if list & (1 << r) == 0 {
                continue;
            }
            if pre {
                self.f.get(addr);
                self.f.i32_const(4);
                self.f.i32_add();
                self.f.set(addr);
            }
            if load {
                self.load(4, addr, seq);
                self.f.set(val);
                if wb && r == first {
                    self.f.get(base_new);
                    self.set_reg(rn);
                }
                if r == 15 {
                    self.f.get(val);
                    self.f.set(pcv);
                } else {
                    self.f.get(val);
                    self.set_reg(r);
                }
                if self.v5 && wb && r == rn && list >> (rn + 1) != 0 {
                    self.f.get(base_new);
                    self.set_reg(rn);
                }
            } else {
                self.reg(r, pc.wrapping_add(12));
                self.f.set(val);
                self.store(4, addr, val, seq);
                if wb && r == first {
                    self.f.get(base_new);
                    self.set_reg(rn);
                }
            }
            if !pre {
                self.f.get(addr);
                self.f.i32_const(4);
                self.f.i32_add();
                self.f.set(addr);
            }
            seq = true;
        }
        if load {
            self.idle_cycles(1);
            if list & 0x8000 != 0 {
                self.exit_indirect(pcv, if self.v5 { 3 } else { 0 }, false);
            }
        }
        Seq::Known(false)
    }

    /// Saturating add/sub into local `res`, setting Q (CPSR bit 27) on
    /// overflow. Saturates toward the sign of `a`.
    fn sat(&mut self, a: u32, b: u32, sub: bool) {
        let (w, res) = (self.l.w2, self.l.res);
        let cpsr = self.lay.cpsr;
        let f = &mut self.f;
        f.get(a);
        f.i64_extend_i32_s();
        f.get(b);
        f.i64_extend_i32_s();
        if sub {
            f.i64_sub();
        } else {
            f.i64_add();
        }
        f.tee(w);
        f.i32_wrap_i64();
        f.set(res);
        // Overflow if the 64-bit result differs from its 32-bit wrap.
        f.get(w);
        f.get(res);
        f.i64_extend_i32_s();
        f.i64_ne();
        // Only sets a flag and a value: no cycles, no exits.
        f.if_v(VOID);
        f.u32_const(cpsr);
        f.u32_const(cpsr);
        f.i32_load(0);
        f.i32_const(1 << 27);
        f.i32_or();
        f.i32_store(0);
        f.u32_const(0x8000_0000);
        f.i32_const(0x7FFF_FFFF);
        f.get(a);
        f.i32_const(0);
        f.i32_lt_s();
        f.select();
        f.set(res);
        f.end();
    }

    /// Wrapping add that sets Q on signed overflow (SMLAxy, SMLAWy).
    fn add_q(&mut self, a: u32, b: u32) {
        let (w, res) = (self.l.w2, self.l.res);
        let cpsr = self.lay.cpsr;
        let f = &mut self.f;
        f.get(a);
        f.i64_extend_i32_s();
        f.get(b);
        f.i64_extend_i32_s();
        f.i64_add();
        f.tee(w);
        f.i32_wrap_i64();
        f.set(res);
        f.get(w);
        f.get(res);
        f.i64_extend_i32_s();
        f.i64_ne();
        // Only sets a flag and a value: no cycles, no exits.
        f.if_v(VOID);
        f.u32_const(cpsr);
        f.u32_const(cpsr);
        f.i32_load(0);
        f.i32_const(1 << 27);
        f.i32_or();
        f.i32_store(0);
        f.end();
    }

    fn arm_qarith(&mut self, i: &Insn) -> Seq {
        let op = i.op;
        let p8 = i.pc.wrapping_add(8);
        let rd = (op >> 12) & 0xF;
        let (rm, rn, res) = (self.l.a, self.l.b, self.l.res);
        self.reg(op & 0xF, p8);
        self.f.set(rm);
        self.reg((op >> 16) & 0xF, p8);
        self.f.set(rn);
        let kind = (op >> 21) & 3;
        if kind & 2 != 0 {
            self.sat(rn, rn, false);
            self.f.get(res);
            self.f.set(rn);
        }
        self.sat(rm, rn, kind & 1 != 0);
        self.f.get(res);
        self.set_reg(rd);
        Seq::Known(true)
    }

    /// Push the signed halfword of local `v` (top or bottom).
    fn half(&mut self, v: u32, top: bool) {
        self.f.get(v);
        if top {
            self.f.i32_const(16);
            self.f.i32_shr_s();
        } else {
            self.f.i32_extend16_s();
        }
    }

    fn arm_smul(&mut self, i: &Insn) -> Seq {
        let op = i.op;
        let p8 = i.pc.wrapping_add(8);
        let rn_i = (op >> 12) & 0xF;
        let rd_i = (op >> 16) & 0xF;
        let x = op & (1 << 5) != 0;
        let y = op & (1 << 6) != 0;
        let (rm, rs, p, acc, w) = (self.l.a, self.l.b, self.l.tmp, self.l.val, self.l.w);
        self.reg(op & 0xF, p8);
        self.f.set(rm);
        self.reg((op >> 8) & 0xF, p8);
        self.f.set(rs);
        match (op >> 21) & 3 {
            0 => {
                self.half(rm, x);
                self.half(rs, y);
                self.f.i32_mul();
                self.f.set(p);
                self.reg(rn_i, p8);
                self.f.set(acc);
                self.add_q(p, acc);
                self.f.get(self.l.res);
                self.set_reg(rd_i);
            }
            1 => {
                self.f.get(rm);
                self.f.i64_extend_i32_s();
                self.half(rs, y);
                self.f.i64_extend_i32_s();
                self.f.i64_mul();
                self.f.i64_const(16);
                self.f.i64_shr_s();
                self.f.i32_wrap_i64();
                self.f.set(p);
                if x {
                    self.f.get(p);
                    self.set_reg(rd_i);
                } else {
                    self.reg(rn_i, p8);
                    self.f.set(acc);
                    self.add_q(p, acc);
                    self.f.get(self.l.res);
                    self.set_reg(rd_i);
                }
            }
            2 => {
                // acc = rd:rn (hi:lo) + half * half
                self.reg(rd_i, p8);
                self.f.i64_extend_i32_u();
                self.f.i64_const(32);
                self.f.i64_shl();
                self.reg(rn_i, p8);
                self.f.i64_extend_i32_u();
                self.f.i64_or();
                self.half(rm, x);
                self.f.i64_extend_i32_s();
                self.half(rs, y);
                self.f.i64_extend_i32_s();
                self.f.i64_mul();
                self.f.i64_add();
                self.f.set(w);
                self.f.get(w);
                self.f.i32_wrap_i64();
                self.set_reg(rn_i);
                self.f.get(w);
                self.f.i64_const(32);
                self.f.i64_shr_u();
                self.f.i32_wrap_i64();
                self.set_reg(rd_i);
            }
            _ => {
                self.half(rm, x);
                self.half(rs, y);
                self.f.i32_mul();
                self.set_reg(rd_i);
            }
        }
        Seq::Known(true)
    }
}
