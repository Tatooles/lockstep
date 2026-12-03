// The ARM7's 16 sound channels mixed to a stereo ring at 32768 Hz.
//
// Mixing catches up to the ARM7's clock before any sound register changes,
// and at the end of each frame, so notes start and stop where the driver put
// them. Each channel plays PCM8, PCM16 or IMA-ADPCM samples from memory;
// channels 8-13 can also play square waves and 14-15 noise. Sound capture
// isn't done. Busy bits are timed separately (Sys::sound_start), so they're
// right with sound off too.

use crate::sys::{Sys, ARM7};

pub const AUDIO_LEN: usize = 16384;
/// Output rate.
pub const RATE: u64 = 32768;
/// ARM9 cycles per second.
const CLOCK: u64 = 67_027_964;

const ADPCM_INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];
const ADPCM_STEP: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230,
    253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660,
    4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

#[derive(Clone, Copy)]
pub struct Chan {
    active: bool,
    /// Position in samples, 32.32 fixed point.
    pos: u64,
    /// ADPCM: samples decoded so far, the current value and step index, and
    /// the state saved at the loop start.
    ad_n: u32,
    ad_val: i32,
    ad_idx: i32,
    ad_loop_val: i32,
    ad_loop_idx: i32,
    lfsr: u16,
}

pub struct Snd {
    pub ch: [Chan; 16],
    pub enabled: bool,
    /// Mixed up to this time (ARM9 cycles), in units of 1/RATE of a cycle.
    last: u64,
    pub ring: [f32; AUDIO_LEN],
    pub write: u32,
    pub read: u32,
}

impl Sys {
    fn snd_reg(&self, ch: usize, off: usize) -> u32 {
        let i = 0x400 + ch * 0x10 + off;
        u32::from_le_bytes([self.io7[i], self.io7[i + 1], self.io7[i + 2], self.io7[i + 3]])
    }

    /// A sound register is about to change: catch the mix up first.
    pub fn snd_sync(&mut self) {
        let t = self.t[ARM7].max(self.now);
        self.snd_mix(t);
    }

    /// Channel `ch`'s start bit was written.
    pub fn snd_start(&mut self, ch: usize) {
        let cnt = self.snd_reg(ch, 0);
        let c = &mut self.snd.ch[ch];
        let was = c.active;
        c.active = cnt & 0x8000_0000 != 0;
        if c.active && !was {
            c.pos = 0;
            c.ad_n = 0;
            c.lfsr = 0x7FFF;
            if (cnt >> 29) & 3 == 2 {
                let sad = self.snd_reg(ch, 4) & 0x07FF_FFFC;
                let h = self.read7_32(sad);
                let c = &mut self.snd.ch[ch];
                c.ad_val = h as i16 as i32;
                c.ad_idx = ((h >> 16) & 0x7F).min(88) as i32;
                c.ad_loop_val = c.ad_val;
                c.ad_loop_idx = c.ad_idx;
            }
        }
    }

    pub fn snd_mix(&mut self, until: u64) {
        let _p = crate::prof::time(7);
        let target = until.saturating_mul(RATE);
        if !self.snd.enabled {
            self.snd.last = target;
            return;
        }
        if self.snd.last >= target {
            return;
        }
        // Don't mix more than a quarter second at once (after a stall or reset).
        if target - self.snd.last > CLOCK * RATE / 4 {
            self.snd.last = target - CLOCK * RATE / 4;
        }
        let soundcnt = u16::from_le_bytes([self.io7[0x500], self.io7[0x501]]) as i32;
        let master = if soundcnt & 0x8000 != 0 { soundcnt & 127 } else { 0 };
        while self.snd.last + CLOCK <= target {
            self.snd.last += CLOCK;
            let (mut l, mut r) = (0i32, 0i32);
            if master != 0 {
                for ch in 0..16 {
                    if !self.snd.ch[ch].active {
                        continue;
                    }
                    let s = self.snd_sample(ch);
                    let cnt = self.snd_reg(ch, 0);
                    let vol = (cnt & 127) as i32;
                    let shift = [0, 1, 2, 4][((cnt >> 8) & 3) as usize];
                    let pan = ((cnt >> 16) & 127) as i32;
                    let v = ((s * vol) >> 7) >> shift;
                    l += (v * (127 - pan)) >> 7;
                    r += (v * pan) >> 7;
                }
            }
            let scale = master as f32 / (128.0 * 32768.0 * 2.0);
            let w = self.snd.write as usize;
            self.snd.ring[w] = (l as f32 * scale).clamp(-1.0, 1.0);
            self.snd.ring[w + 1] = (r as f32 * scale).clamp(-1.0, 1.0);
            let nw = ((w + 2) % AUDIO_LEN) as u32;
            if nw == self.snd.read {
                self.snd.read = (self.snd.read + 2) % AUDIO_LEN as u32;
            }
            self.snd.write = nw;
        }
    }

    /// The channel's current sample (16-bit range), then advance it by one output sample.
    fn snd_sample(&mut self, ch: usize) -> i32 {
        let cnt = self.snd_reg(ch, 0);
        let sad = self.snd_reg(ch, 4) & 0x07FF_FFFC;
        let tmr = self.snd_reg(ch, 8) & 0xFFFF;
        let pnt = self.snd_reg(ch, 8) >> 16;
        let len = self.snd_reg(ch, 0xC) & 0x3F_FFFF;
        let fmt = (cnt >> 29) & 3;
        let period = (0x1_0000 - tmr as u64).max(1) * 4;
        let inc = (CLOCK << 32) / RATE / period;
        let c = self.snd.ch[ch];
        let idx = (c.pos >> 32) as u32;
        let s = match fmt {
            0 => (self.read7_8(sad + idx) as i8 as i32) << 8,
            1 => self.read7_16(sad + idx * 2) as i16 as i32,
            2 => {
                let loop_start = pnt * 8;
                while self.snd.ch[ch].ad_n < idx {
                    let n = self.snd.ch[ch].ad_n;
                    if n == loop_start.saturating_sub(8) {
                        let c = &mut self.snd.ch[ch];
                        c.ad_loop_val = c.ad_val;
                        c.ad_loop_idx = c.ad_idx;
                    }
                    let b = self.read7_8(sad + 4 + n / 2);
                    let nib = (b >> ((n & 1) * 4)) & 15;
                    let c = &mut self.snd.ch[ch];
                    let step = ADPCM_STEP[c.ad_idx as usize];
                    let mut diff = step >> 3;
                    if nib & 1 != 0 {
                        diff += step >> 2;
                    }
                    if nib & 2 != 0 {
                        diff += step >> 1;
                    }
                    if nib & 4 != 0 {
                        diff += step;
                    }
                    c.ad_val = if nib & 8 != 0 { (c.ad_val - diff).max(-0x7FFF) } else { (c.ad_val + diff).min(0x7FFF) };
                    c.ad_idx = (c.ad_idx + ADPCM_INDEX[(nib & 7) as usize]).clamp(0, 88);
                    c.ad_n = n + 1;
                }
                self.snd.ch[ch].ad_val
            }
            _ => {
                if ch >= 14 {
                    // Noise: step the LFSR once per timer period passed.
                    let steps = ((c.pos + inc) >> 32) - (c.pos >> 32);
                    let cc = &mut self.snd.ch[ch];
                    for _ in 0..steps.min(64) {
                        let carry = cc.lfsr & 1;
                        cc.lfsr >>= 1;
                        if carry != 0 {
                            cc.lfsr ^= 0x6000;
                        }
                    }
                    if cc.lfsr & 1 != 0 {
                        -0x7FFF
                    } else {
                        0x7FFF
                    }
                } else if ch >= 8 {
                    let duty = (cnt >> 24) & 7;
                    if idx & 7 <= duty {
                        0x7FFF
                    } else {
                        -0x7FFF
                    }
                } else {
                    0
                }
            }
        };
        // Advance, looping or stopping at the end.
        let c = &mut self.snd.ch[ch];
        c.pos += inc;
        if fmt != 3 {
            let per_word = [4u32, 2, 8, 0][fmt as usize];
            let total = (pnt + len) * per_word;
            let loop_start = pnt * per_word;
            let total = if fmt == 2 { total.saturating_sub(8) } else { total };
            let loop_start = if fmt == 2 { loop_start.saturating_sub(8) } else { loop_start };
            let i = (c.pos >> 32) as u32;
            if i >= total {
                if (cnt >> 27) & 3 == 2 || total <= loop_start {
                    c.active = false;
                } else {
                    let span = total - loop_start;
                    let ni = loop_start + (i - total) % span;
                    c.pos = ((ni as u64) << 32) | (c.pos & 0xFFFF_FFFF);
                    if fmt == 2 {
                        c.ad_val = c.ad_loop_val;
                        c.ad_idx = c.ad_loop_idx;
                        c.ad_n = loop_start;
                    }
                }
            }
        }
        s
    }
}
