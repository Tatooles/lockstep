// High-level emulation of both DS BIOSes, so no BIOS image is needed. SWIs are
// handled in Rust; the IRQ dispatchers are a few words of real ARM code at the
// BIOS addresses (built here), which jump to the handler the game installs at
// DTCM+0x3FFC (ARM9) or 0x0380FFFC (ARM7).

use crate::arm::{Cpu, Swi};
use crate::sys::{Sys, ARM7, ARM9};

fn put(b: &mut [u8], addr: usize, op: u32) {
    b[addr..addr + 4].copy_from_slice(&op.to_le_bytes());
}

fn vectors(b: &mut [u8]) {
    put(b, 0x00, 0xEAFF_FFFE); // reset: b .
    put(b, 0x04, 0xE1B0_F00E); // undefined: movs pc, lr
    put(b, 0x08, 0xE1B0_F00E); // swi (handled in Rust)
    put(b, 0x0C, 0xE25E_F004); // prefetch abort: subs pc, lr, #4
    put(b, 0x10, 0xE25E_F008); // data abort: subs pc, lr, #8
    put(b, 0x14, 0xE1B0_F00E);
    put(b, 0x18, 0xEA00_0000 | ((0x100 - 0x20) >> 2)); // irq: b 0x100
    put(b, 0x1C, 0xE25E_F004); // fiq
}

pub fn build_bios9(b: &mut [u8]) {
    vectors(b);
    let code = [
        0xE92D_500F, // stmfd sp!, {r0-r3, r12, lr}
        0xEE19_0F11, // mrc p15, 0, r0, c9, c1, 0   (DTCM region)
        0xE1A0_0620, // mov r0, r0, lsr #12
        0xE1A0_0600, // mov r0, r0, lsl #12
        0xE280_0901, // add r0, r0, #0x4000
        0xE28F_E000, // add lr, pc, #0
        0xE510_F004, // ldr pc, [r0, #-4]
        0xE8BD_500F, // ldmfd sp!, {r0-r3, r12, lr}
        0xE25E_F004, // subs pc, lr, #4
    ];
    for (i, op) in code.iter().enumerate() {
        put(b, 0x100 + i * 4, *op);
    }
}

pub fn build_bios7(b: &mut [u8]) {
    vectors(b);
    let code = [
        0xE92D_500F, // stmfd sp!, {r0-r3, r12, lr}
        0xE3A0_0301, // mov r0, #0x04000000
        0xE28F_E000, // add lr, pc, #0
        0xE510_F004, // ldr pc, [r0, #-4]   (0x03FFFFFC mirrors 0x0380FFFC)
        0xE8BD_500F, // ldmfd sp!, {r0-r3, r12, lr}
        0xE25E_F004, // subs pc, lr, #4
    ];
    for (i, op) in code.iter().enumerate() {
        put(b, 0x100 + i * 4, *op);
    }
}

impl Sys {
    pub fn hle_swi(&mut self, cpu_id: usize, cpu: &mut Cpu, n: u32) -> Swi {
        let c = cpu_id;
        let r = &mut cpu.r;
        match n {
            0x00 => {}
            0x03 => self.t[c] += (r[0] as u64) * if c == ARM9 { 4 } else { 8 },
            0x04 => return self.intr_wait(c, r[0] != 0, r[1]),
            0x05 => return self.intr_wait(c, true, 1),
            0x06 => self.halted[c] = true,
            0x07 if c == ARM7 => self.halted[c] = true,
            0x08 if c == ARM7 => {
                let v = if r[0] != 0 { 0x200u16 } else { 0 };
                self.io7[0x504..0x506].copy_from_slice(&v.to_le_bytes());
            }
            0x09 => {
                let (q, m) = div(r[0] as i32, r[1] as i32);
                r[0] = q as u32;
                r[1] = m as u32;
                r[3] = q.unsigned_abs();
                self.t[c] += 40;
            }
            0x0B => {
                let (s, d, l) = (r[0], r[1], r[2]);
                self.cpu_set(c, s, d, l);
            }
            0x0C => {
                let (s, d, l) = (r[0], r[1], r[2]);
                self.cpu_fast_set(c, s, d, l);
            }
            0x0D => {
                r[0] = isqrt(r[0]);
                self.t[c] += 40;
            }
            0x0E => {
                let (init, addr, len) = (r[0] as u16, r[1], r[2]);
                let mut buf = Vec::with_capacity(len as usize);
                for i in 0..len {
                    buf.push(self.read8(c, addr + i) as u8);
                }
                cpu.r[0] = crate::spi::crc16(init, &buf) as u32;
            }
            0x0F => r[0] = 0,
            0x10 => {
                let (s, d, i) = (r[0], r[1], r[2]);
                self.bit_unpack(c, s, d, i);
            }
            0x11 => {
                let (s, d) = (r[0], r[1]);
                self.lz77(c, s, d);
            }
            0x14 => {
                let (s, d) = (r[0], r[1]);
                self.rl(c, s, d);
            }
            0x16 => {
                let (s, d) = (r[0], r[1]);
                self.diff8(c, s, d);
            }
            0x18 => {
                let (s, d) = (r[0], r[1]);
                self.diff16(c, s, d);
            }
            0x1A if c == ARM7 => {
                let i = (r[0] & 0x3F) as f64;
                r[0] = ((i * core::f64::consts::PI / 128.0).sin() * 32768.0) as u32 & 0xFFFF;
            }
            0x1B if c == ARM7 => {
                let i = (r[0] % 768) as f64;
                r[0] = ((2f64.powf(i / 768.0) - 1.0) * 65536.0) as u32 & 0xFFFF;
            }
            0x1C if c == ARM7 => {
                let i = (r[0] % 724) as f64;
                // 4 segments of 0..127, each 6 dB apart; within a segment, linear in dB.
                let db = (i - 723.0) / 10.0;
                let lin = 10f64.powf(db / 20.0);
                let seg = ((723.0 - i) / 181.0).floor().min(3.0);
                r[0] = ((lin * 127.0 * [1.0, 4.0, 16.0, 256.0][seg as usize]).min(127.0)) as u32;
            }
            0x1D if c == ARM7 => r[0] = 0,
            0x1F if c == ARM7 => self.postflg[ARM7] = r[0] as u8 & 1,
            _ => {
                self.unknown_swi = n | ((c as u32) << 8) | 0x1_0000;
            }
        }
        Swi::Done
    }

    fn intr_flags_addr(&self, cpu: usize) -> u32 {
        if cpu == ARM9 {
            self.dtcm_base() + 0x3FF8
        } else {
            0x0380_FFF8
        }
    }

    fn intr_wait(&mut self, cpu: usize, discard: bool, mask: u32) -> Swi {
        self.ime[cpu] = true;
        let fa = self.intr_flags_addr(cpu);
        if !self.intr_wait[cpu] {
            self.intr_wait[cpu] = true;
            if discard {
                let f = self.read32(cpu, fa);
                self.write32(cpu, fa, f & !mask);
            }
        }
        let f = self.read32(cpu, fa);
        if f & mask != 0 {
            self.write32(cpu, fa, f & !mask);
            self.intr_wait[cpu] = false;
            self.update_irq(cpu);
            return Swi::Done;
        }
        // Sleep; the IRQ handler returns to this SWI, which checks again.
        self.halted[cpu] = true;
        self.update_irq(cpu);
        Swi::Repeat
    }

    fn cpu_set(&mut self, c: usize, src: u32, dst: u32, ctrl: u32) {
        let count = ctrl & 0x1F_FFFF;
        let fill = ctrl & (1 << 24) != 0;
        let (mut s, mut d) = (src, dst);
        if ctrl & (1 << 26) != 0 {
            s &= !3;
            d &= !3;
            let v = self.read32(c, s);
            for _ in 0..count {
                let w = if fill { v } else { self.read32(c, s) };
                self.write32(c, d, w);
                if !fill {
                    s += 4;
                }
                d += 4;
            }
        } else {
            s &= !1;
            d &= !1;
            let v = self.read16(c, s);
            for _ in 0..count {
                let w = if fill { v } else { self.read16(c, s) };
                self.write16(c, d, w as u16);
                if !fill {
                    s += 2;
                }
                d += 2;
            }
        }
        self.t[c] += count as u64 * 2;
    }

    fn cpu_fast_set(&mut self, c: usize, src: u32, dst: u32, ctrl: u32) {
        let count = (ctrl & 0x1F_FFFF).div_ceil(8) * 8;
        let fill = ctrl & (1 << 24) != 0;
        let (mut s, mut d) = (src & !3, dst & !3);
        let v = self.read32(c, s);
        for _ in 0..count {
            let w = if fill { v } else { self.read32(c, s) };
            self.write32(c, d, w);
            if !fill {
                s += 4;
            }
            d += 4;
        }
        self.t[c] += count as u64;
    }

    fn bit_unpack(&mut self, c: usize, mut src: u32, mut dst: u32, info: u32) {
        let len = self.read16(c, info);
        let sw = self.read8(c, info + 2);
        let dw = self.read8(c, info + 3);
        let ofs = self.read32(c, info + 4);
        let zero_too = ofs & 0x8000_0000 != 0;
        let ofs = ofs & 0x7FFF_FFFF;
        if !matches!(sw, 1 | 2 | 4 | 8) || !matches!(dw, 1 | 2 | 4 | 8 | 16 | 32) {
            return;
        }
        let mut out = 0u32;
        let mut out_bits = 0;
        for _ in 0..len {
            let b = self.read8(c, src);
            src += 1;
            let mut bit = 0;
            while bit < 8 {
                let mut v = (b >> bit) & ((1 << sw) - 1);
                if v != 0 || zero_too {
                    v += ofs;
                }
                out |= (v & if dw == 32 { u32::MAX } else { (1 << dw) - 1 }) << out_bits;
                out_bits += dw;
                if out_bits >= 32 {
                    self.write32(c, dst, out);
                    dst += 4;
                    out = 0;
                    out_bits = 0;
                }
                bit += sw;
            }
        }
    }

    fn lz77(&mut self, c: usize, mut src: u32, dst: u32) {
        let hdr = self.read32(c, src);
        src += 4;
        let size = hdr >> 8;
        let mut i = 0u32;
        while i < size {
            let flags = self.read8(c, src);
            src += 1;
            for k in (0..8).rev() {
                if i >= size {
                    break;
                }
                if flags & (1 << k) != 0 {
                    let b1 = self.read8(c, src);
                    let b2 = self.read8(c, src + 1);
                    src += 2;
                    let len = (b1 >> 4) + 3;
                    let disp = (((b1 & 0xF) << 8) | b2) + 1;
                    for _ in 0..len {
                        if i >= size {
                            break;
                        }
                        let v = self.read8(c, dst + i - disp);
                        self.write8(c, dst + i, v as u8);
                        i += 1;
                    }
                } else {
                    let v = self.read8(c, src);
                    src += 1;
                    self.write8(c, dst + i, v as u8);
                    i += 1;
                }
            }
        }
        self.t[c] += size as u64 * 4;
    }

    fn rl(&mut self, c: usize, mut src: u32, dst: u32) {
        let hdr = self.read32(c, src);
        src += 4;
        let size = hdr >> 8;
        let mut i = 0u32;
        while i < size {
            let f = self.read8(c, src);
            src += 1;
            if f & 0x80 != 0 {
                let len = (f & 0x7F) + 3;
                let v = self.read8(c, src);
                src += 1;
                for _ in 0..len {
                    if i < size {
                        self.write8(c, dst + i, v as u8);
                        i += 1;
                    }
                }
            } else {
                for _ in 0..(f & 0x7F) + 1 {
                    if i < size {
                        let v = self.read8(c, src);
                        src += 1;
                        self.write8(c, dst + i, v as u8);
                        i += 1;
                    }
                }
            }
        }
    }

    fn diff8(&mut self, c: usize, mut src: u32, dst: u32) {
        let size = self.read32(c, src) >> 8;
        src += 4;
        let mut acc = 0u8;
        for i in 0..size {
            acc = acc.wrapping_add(self.read8(c, src + i) as u8);
            self.write8(c, dst + i, acc);
        }
        let _ = &mut src;
    }

    fn diff16(&mut self, c: usize, mut src: u32, dst: u32) {
        let size = self.read32(c, src) >> 8;
        src += 4;
        let mut acc = 0u16;
        let mut i = 0;
        while i < size {
            acc = acc.wrapping_add(self.read16(c, src + i) as u16);
            self.write16(c, dst + i, acc);
            i += 2;
        }
    }
}

fn div(n: i32, d: i32) -> (i32, i32) {
    if d == 0 {
        (if n < 0 { 1 } else { -1 }, n)
    } else if n == i32::MIN && d == -1 {
        (i32::MIN, 0)
    } else {
        (n / d, n % d)
    }
}

fn isqrt(v: u32) -> u32 {
    let mut r = (v as f64).sqrt() as u32;
    while (r as u64) * (r as u64) > v as u64 {
        r -= 1;
    }
    while ((r + 1) as u64) * ((r + 1) as u64) <= v as u64 {
        r += 1;
    }
    r
}
