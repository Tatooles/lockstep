// Thumb-state instructions, mirroring the interpreter's exec_thumb.

use super::*;

impl Translator {
    pub(super) fn emit_thumb<T: Target>(&mut self, t: &mut T, i: &Insn) -> Seq {
        let op = i.op;
        let pc = i.pc;
        let p4 = pc.wrapping_add(4);
        let want = i.wf & i.live;
        let (a, b, res, addr, val) = (self.l.a, self.l.b, self.l.res, self.l.addr, self.l.val);
        match i.k {
            K::TShift => {
                let rd = op & 7;
                let carry = if want & FC != 0 {
                    self.f.get(self.l.c);
                    self.f.set(self.l.tmp);
                    Some(self.l.tmp)
                } else {
                    None
                };
                self.reg((op >> 3) & 7, p4);
                self.f.set(a);
                self.shift_imm((op >> 11) & 3, a, (op >> 6) & 0x1F, res, carry);
                if let Some(cl) = carry {
                    self.f.get(cl);
                    self.f.set(self.l.c);
                }
                self.set_nz_from(res, want);
                self.f.get(res);
                self.set_reg(rd);
                Seq::Known(true)
            }
            K::TAddSub => {
                let rd = op & 7;
                self.reg((op >> 3) & 7, p4);
                self.f.set(a);
                let fld = (op >> 6) & 7;
                if op & (1 << 10) != 0 {
                    self.f.u32_const(fld);
                } else {
                    self.reg(fld, p4);
                }
                self.f.set(b);
                if op & (1 << 9) != 0 {
                    self.emit_sub(a, b, false, want);
                } else {
                    self.emit_add(a, b, false, want);
                }
                self.f.get(res);
                self.set_reg(rd);
                Seq::Known(true)
            }
            K::TImm => {
                let rd = (op >> 8) & 7;
                let imm = op & 0xFF;
                match (op >> 11) & 3 {
                    0 => {
                        self.f.u32_const(imm);
                        self.set_reg(rd);
                        if want & FN != 0 {
                            self.f.i32_const(0);
                            self.f.set(self.l.n);
                        }
                        if want & FZ != 0 {
                            self.f.i32_const((imm == 0) as i32);
                            self.f.set(self.l.z);
                        }
                    }
                    k => {
                        self.reg(rd, p4);
                        self.f.set(a);
                        self.f.u32_const(imm);
                        self.f.set(b);
                        if k == 2 {
                            self.emit_add(a, b, false, want);
                        } else {
                            self.emit_sub(a, b, false, want);
                        }
                        if k != 1 {
                            self.f.get(res);
                            self.set_reg(rd);
                        }
                    }
                }
                Seq::Known(true)
            }
            K::TAlu => self.thumb_alu(i),
            K::THi => self.thumb_hi(i),
            K::TLdrPc => {
                let rd = (op >> 8) & 7;
                let ad = (p4 & !2).wrapping_add((op & 0xFF) << 2);
                self.f.u32_const(ad);
                self.f.set(addr);
                self.load(4, addr, false);
                self.set_reg(rd);
                self.idle_cycles(1);
                Seq::Known(false)
            }
            K::TLsReg | K::TLsSign => {
                let rd = op & 7;
                self.reg((op >> 3) & 7, p4);
                self.reg((op >> 6) & 7, p4);
                self.f.i32_add();
                self.f.set(addr);
                let sub = (op >> 10) & 3;
                if i.k == K::TLsReg {
                    match sub {
                        0 | 1 => {
                            self.reg(rd, p4);
                            self.f.set(val);
                            self.store(if sub == 0 { 4 } else { 1 }, addr, val, false);
                        }
                        2 => {
                            self.load_word_rot(addr, val);
                            self.f.get(val);
                            self.set_reg(rd);
                            self.idle_cycles(1);
                        }
                        _ => {
                            self.load(1, addr, false);
                            self.set_reg(rd);
                            self.idle_cycles(1);
                        }
                    }
                } else {
                    match sub {
                        0 => {
                            self.reg(rd, p4);
                            self.f.set(val);
                            self.store(2, addr, val, false);
                        }
                        1 => {
                            self.load(1, addr, false);
                            self.f.i32_extend8_s();
                            self.set_reg(rd);
                            self.idle_cycles(1);
                        }
                        2 => {
                            self.load_half_rot(addr, val);
                            self.f.get(val);
                            self.set_reg(rd);
                            self.idle_cycles(1);
                        }
                        _ => {
                            self.load_half_signed(addr, val);
                            self.f.get(val);
                            self.set_reg(rd);
                            self.idle_cycles(1);
                        }
                    }
                }
                Seq::Known(false)
            }
            K::TLsImm => {
                let rd = op & 7;
                let imm = (op >> 6) & 0x1F;
                let sub = (op >> 11) & 3;
                self.reg((op >> 3) & 7, p4);
                self.f.u32_const(if sub < 2 { imm * 4 } else { imm });
                self.f.i32_add();
                self.f.set(addr);
                match sub {
                    0 | 2 => {
                        self.reg(rd, p4);
                        self.f.set(val);
                        self.store(if sub == 0 { 4 } else { 1 }, addr, val, false);
                    }
                    1 => {
                        self.load_word_rot(addr, val);
                        self.f.get(val);
                        self.set_reg(rd);
                        self.idle_cycles(1);
                    }
                    _ => {
                        self.load(1, addr, false);
                        self.set_reg(rd);
                        self.idle_cycles(1);
                    }
                }
                Seq::Known(false)
            }
            K::TLsH => {
                let rd = op & 7;
                self.reg((op >> 3) & 7, p4);
                self.f.u32_const(((op >> 6) & 0x1F) * 2);
                self.f.i32_add();
                self.f.set(addr);
                if op & (1 << 11) != 0 {
                    self.load_half_rot(addr, val);
                    self.f.get(val);
                    self.set_reg(rd);
                    self.idle_cycles(1);
                } else {
                    self.reg(rd, p4);
                    self.f.set(val);
                    self.store(2, addr, val, false);
                }
                Seq::Known(false)
            }
            K::TLsSp => {
                let rd = (op >> 8) & 7;
                self.reg(13, p4);
                self.f.u32_const((op & 0xFF) * 4);
                self.f.i32_add();
                self.f.set(addr);
                if op & (1 << 11) != 0 {
                    self.load_word_rot(addr, val);
                    self.f.get(val);
                    self.set_reg(rd);
                    self.idle_cycles(1);
                } else {
                    self.reg(rd, p4);
                    self.f.set(val);
                    self.store(4, addr, val, false);
                }
                Seq::Known(false)
            }
            K::TAddr => {
                let rd = (op >> 8) & 7;
                let off = (op & 0xFF) << 2;
                if op & (1 << 11) != 0 {
                    self.reg(13, p4);
                    self.f.u32_const(off);
                    self.f.i32_add();
                } else {
                    self.f.u32_const((p4 & !2).wrapping_add(off));
                }
                self.set_reg(rd);
                Seq::Known(true)
            }
            K::TSpAdd => {
                let off = (op & 0x7F) * 4;
                self.reg(13, p4);
                self.f.u32_const(off);
                if op & 0x80 != 0 {
                    self.f.i32_sub();
                } else {
                    self.f.i32_add();
                }
                self.set_reg(13);
                Seq::Known(true)
            }
            K::TPushPop => self.thumb_pushpop(i),
            K::TLdmStm => self.thumb_ldmstm(i),
            K::TBcc | K::TB => {
                let Term::Jump { target, .. } = i.term else { unreachable!() };
                let conditional = i.k == K::TBcc;
                if conditional {
                    self.flush();
                    self.emit_cond((op >> 8) & 0xF);
                    self.f.if_();
                }
                let off = target.wrapping_sub(p4) as i32;
                if off < 0 && off >= -64 {
                    self.idle_check(t, pc, target);
                }
                self.static_reload(t, target, true);
                self.goto(t, target);
                if conditional {
                    self.f.end();
                }
                Seq::Known(true)
            }
            K::TBl1 => {
                let off = ((op << 21) as i32 >> 9) as u32;
                self.f.u32_const(p4.wrapping_add(off));
                self.set_reg(14);
                Seq::Known(true)
            }
            K::TBl2 | K::TBlx2 => {
                let next = pc.wrapping_add(2);
                let to_arm = i.k == K::TBlx2;
                let mask = if to_arm { !3 } else { !1 };
                match i.bl_static {
                    Some(target) => {
                        let target = target & mask;
                        self.f.u32_const(next | 1);
                        self.set_reg(14);
                        self.static_reload(t, target, !to_arm);
                        if to_arm {
                            self.exit_switch(target, false);
                        } else {
                            self.exit_jump(t, target);
                        }
                    }
                    None => {
                        let tl = self.l.tmp;
                        self.reg(14, p4);
                        self.f.u32_const((op & 0x7FF) << 1);
                        self.f.i32_add();
                        self.f.i32_const(mask as i32);
                        self.f.i32_and();
                        self.f.set(tl);
                        self.f.u32_const(next | 1);
                        self.set_reg(14);
                        self.exit_indirect(tl, if to_arm { 0 } else { 1 }, true);
                    }
                }
                Seq::Known(true)
            }
            _ => unreachable!("untranslatable Thumb instruction reached emission"),
        }
    }

    /// The interpreter's idle_check on a short backward branch (taken).
    fn idle_check<T: Target>(&mut self, t: &mut T, branch: u32, target: u32) {
        let lay = self.lay;
        if !t.loop_is_pure(target, branch) {
            // The verdict is baked in: rewriting the body must drop this.
            let mut a = target;
            while a < branch {
                if let Some(p) = t.page(a) {
                    if self.idle_pages.last() != Some(&p) {
                        self.idle_pages.push(p);
                    }
                }
                a += 2;
            }
            // Usually just the bookkeeping: remember this branch as not idle.
            // But if the interpreter already judged this branch pure (before
            // the loop was rewritten), its stale verdict stands: run the
            // helper, as it would.
            self.flush();
            let f = &mut self.f;
            f.u32_const(lay.idle_pc);
            f.i32_load(0);
            f.u32_const(branch);
            f.i32_ne();
            f.if_();
            f.u32_const(lay.idle_pc);
            f.u32_const(branch);
            f.i32_store(0);
            f.u32_const(lay.idle_pure);
            f.i32_const(0);
            f.i32_store8(0);
            f.u32_const(lay.idle_seen);
            f.i32_const(0);
            f.i32_store8(0);
            f.else_();
            f.u32_const(lay.idle_pure);
            f.i32_load8_u(0);
            f.if_();
            self.call_idle(branch, target);
            self.f.end();
            self.f.end();
            return;
        }
        self.call_idle(branch, target);
    }

    /// Call the idle helper, which snapshots every register and the flags
    /// (so put them in memory) and may skip time.
    fn call_idle(&mut self, branch: u32, target: u32) {
        let lay = self.lay;
        self.spill_all();
        self.f.u32_const(branch);
        self.f.u32_const(target);
        self.f.call(H_IDLE);
        let (time, tl) = (lay.time, self.l.t);
        self.f.u32_const(time);
        self.f.i64_load(0);
        self.f.set(tl);
    }

    fn thumb_alu(&mut self, i: &Insn) -> Seq {
        let op = i.op;
        let p4 = i.pc.wrapping_add(4);
        let want = i.wf & i.live;
        let rd = op & 7;
        let (a, b, res, amt, cnt) = (self.l.a, self.l.b, self.l.res, self.l.tmp2, self.l.val);
        self.reg(rd, p4);
        self.f.set(a);
        self.reg((op >> 3) & 7, p4);
        self.f.set(b);
        let mut seq = true;
        let logic = |s: &mut Self, k: u32| {
            let f = &mut s.f;
            match k {
                0 | 8 => {
                    f.get(a);
                    f.get(b);
                    f.i32_and();
                }
                1 => {
                    f.get(a);
                    f.get(b);
                    f.i32_xor();
                }
                12 => {
                    f.get(a);
                    f.get(b);
                    f.i32_or();
                }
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
        };
        match (op >> 6) & 0xF {
            k @ (0 | 1 | 12 | 14 | 15) => {
                logic(self, k);
                self.f.get(res);
                self.set_reg(rd);
                self.set_nz_from(res, want);
            }
            8 => {
                logic(self, 8);
                self.set_nz_from(res, want);
            }
            k @ (2 | 3 | 4 | 7) => {
                self.idle_cycles(1);
                seq = false;
                let kind = match k {
                    2 => 0,
                    3 => 1,
                    4 => 2,
                    _ => 3,
                };
                self.f.get(b);
                self.f.i32_const(0xFF);
                self.f.i32_and();
                self.f.set(amt);
                let carry = if want & FC != 0 {
                    self.f.get(self.l.c);
                    self.f.set(self.l.tmp);
                    Some(self.l.tmp)
                } else {
                    None
                };
                self.shift_reg(kind, a, amt, res, carry);
                self.f.get(res);
                self.set_reg(rd);
                self.set_nz_from(res, want);
                if let Some(cl) = carry {
                    self.f.get(cl);
                    self.f.set(self.l.c);
                }
            }
            5 => {
                self.emit_add(a, b, true, want);
                self.f.get(res);
                self.set_reg(rd);
            }
            6 => {
                self.emit_sub(a, b, true, want);
                self.f.get(res);
                self.set_reg(rd);
            }
            9 => {
                let z = self.l.tmp;
                self.f.i32_const(0);
                self.f.set(z);
                self.emit_sub(z, b, false, want);
                self.f.get(res);
                self.set_reg(rd);
            }
            10 => self.emit_sub(a, b, false, want),
            11 => self.emit_add(a, b, false, want),
            13 => {
                self.mul_idles(a, true, cnt);
                seq = false;
                self.f.get(b);
                self.f.get(a);
                self.f.i32_mul();
                self.f.set(res);
                self.f.get(res);
                self.set_reg(rd);
                self.set_nz_from(res, want);
                if !self.v5 && want & FC != 0 {
                    // full ? (a >> 30 == 2) : mul_carry_lo(b, a, 0)
                    let f = &mut self.f;
                    f.get(cnt);
                    f.i32_const(4);
                    f.i32_eq();
                    f.if_v(I32);
                    f.get(a);
                    f.i32_const(30);
                    f.i32_shr_u();
                    f.i32_const(2);
                    f.i32_eq();
                    f.else_();
                    f.get(b);
                    f.get(a);
                    f.i32_const(0);
                    f.call(H_MULC);
                    f.end();
                    f.set(self.l.c);
                }
            }
            _ => unreachable!(),
        }
        Seq::Known(seq)
    }

    fn thumb_hi(&mut self, i: &Insn) -> Seq {
        let op = i.op;
        let pc = i.pc;
        let p4 = pc.wrapping_add(4);
        let want = i.wf & i.live;
        let rd = (op & 7) | ((op >> 4) & 8);
        let rs = (op >> 3) & 0xF;
        let (a, v, res) = (self.l.a, self.l.b, self.l.res);
        // r15 as an operand reads with bit 0 clear (it is already even).
        self.reg(rs, p4 & !1);
        self.f.set(v);
        match (op >> 8) & 3 {
            3 => {
                if self.v5 && op & 0x80 != 0 {
                    self.f.u32_const(pc.wrapping_add(2) | 1);
                    self.set_reg(14);
                }
                self.exit_indirect(v, 2, true);
                Seq::Known(true)
            }
            1 => {
                self.reg(rd, p4);
                self.f.set(a);
                self.emit_sub(a, v, false, want);
                Seq::Known(true)
            }
            k => {
                if k == 0 {
                    self.reg(rd, p4);
                    self.f.get(v);
                    self.f.i32_add();
                } else {
                    self.f.get(v);
                }
                if rd == 15 {
                    self.f.i32_const(!1);
                    self.f.i32_and();
                    self.f.set(res);
                    self.exit_indirect(res, 1, true);
                } else {
                    self.set_reg(rd);
                }
                Seq::Known(true)
            }
        }
    }

    fn thumb_pushpop(&mut self, i: &Insn) -> Seq {
        let op = i.op;
        let list = op & 0xFF;
        let pop = op & (1 << 11) != 0;
        let rbit = op & (1 << 8) != 0;
        let (addr, val, pcv) = (self.l.addr, self.l.val, self.l.res);
        let p4 = i.pc.wrapping_add(4);
        self.reg(13, p4);
        self.f.set(addr);
        let mut seq = false;
        if pop {
            for r in 0..8 {
                if list & (1 << r) != 0 {
                    self.load(4, addr, seq);
                    self.set_reg(r);
                    seq = true;
                    self.f.get(addr);
                    self.f.i32_const(4);
                    self.f.i32_add();
                    self.f.set(addr);
                }
            }
            if rbit {
                self.load(4, addr, seq);
                self.f.set(pcv);
                self.f.get(addr);
                self.f.i32_const(4);
                self.f.i32_add();
                self.set_reg(13);
                self.idle_cycles(1);
                if self.v5 {
                    self.exit_indirect(pcv, 3, true);
                } else {
                    self.f.get(pcv);
                    self.f.i32_const(!1);
                    self.f.i32_and();
                    self.f.set(pcv);
                    self.exit_indirect(pcv, 1, true);
                }
                return Seq::Known(true);
            }
            self.idle_cycles(1);
            self.f.get(addr);
            self.set_reg(13);
        } else {
            let n = list.count_ones() + rbit as u32;
            self.f.get(addr);
            self.f.u32_const(n * 4);
            self.f.i32_sub();
            self.f.tee(addr);
            self.set_reg(13);
            for r in 0..8 {
                if list & (1 << r) != 0 {
                    self.reg(r, p4);
                    self.f.set(val);
                    self.store(4, addr, val, seq);
                    seq = true;
                    self.f.get(addr);
                    self.f.i32_const(4);
                    self.f.i32_add();
                    self.f.set(addr);
                }
            }
            if rbit {
                self.reg(14, p4);
                self.f.set(val);
                self.store(4, addr, val, seq);
            }
        }
        Seq::Known(false)
    }

    fn thumb_ldmstm(&mut self, i: &Insn) -> Seq {
        let op = i.op;
        let list = op & 0xFF;
        let rb = (op >> 8) & 7;
        let load = op & (1 << 11) != 0;
        let (addr, val) = (self.l.addr, self.l.val);
        let p4 = i.pc.wrapping_add(4);
        self.reg(rb, p4);
        self.f.set(addr);
        if load {
            let mut seq = false;
            for r in 0..8 {
                if list & (1 << r) != 0 {
                    self.load(4, addr, seq);
                    self.set_reg(r);
                    seq = true;
                    self.f.get(addr);
                    self.f.i32_const(4);
                    self.f.i32_add();
                    self.f.set(addr);
                }
            }
            self.idle_cycles(1);
            if list & (1 << rb) == 0 {
                self.f.get(addr);
                self.set_reg(rb);
            }
        } else {
            let first = list.trailing_zeros();
            self.reg(first, p4);
            self.f.set(val);
            self.store(4, addr, val, false);
            self.f.get(addr);
            self.f.u32_const(list.count_ones() * 4);
            self.f.i32_add();
            self.set_reg(rb);
            self.f.get(addr);
            self.f.i32_const(4);
            self.f.i32_add();
            self.f.set(addr);
            for r in first + 1..8 {
                if list & (1 << r) != 0 {
                    self.reg(r, p4);
                    self.f.set(val);
                    self.store(4, addr, val, true);
                    self.f.get(addr);
                    self.f.i32_const(4);
                    self.f.i32_add();
                    self.f.set(addr);
                }
            }
        }
        Seq::Known(false)
    }
}
