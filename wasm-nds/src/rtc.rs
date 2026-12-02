// The DS real-time clock (Seiko S-35180) on the ARM7's serial port 0x04000138.
// Bits: 0 data, 1 clock, 2 select; 4-6 the directions of those lines.
// Bytes go LSB first; the command byte is accepted in either bit order.

pub struct Rtc {
    io: u8,
    selected: bool,
    bit: u8,
    byte: u8,
    pos: u32,
    cmd: u8,
    read: bool,
    out: [u8; 8],
    pub stat1: u8,
    pub stat2: u8,
    /// Seconds since 2000-01-01 00:00 (local time), set by the host.
    pub secs: u64,
}

fn bcd(v: u32) -> u8 {
    (((v / 10) << 4) | (v % 10)) as u8
}

/// (year since 2000, month 1-12, day 1-31, weekday 0-6, hour, minute, second)
pub fn civil(secs: u64) -> (u32, u32, u32, u32, u32, u32, u32) {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // 2000-01-01 was a Saturday (6).
    let wd = ((days + 6) % 7) as u32;
    // Civil-from-days (Howard Hinnant), shifted to the 2000 epoch.
    let z = days + 10957 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (
        (y - 2000).clamp(0, 99) as u32,
        m,
        d,
        wd,
        (rem / 3600) as u32,
        ((rem / 60) % 60) as u32,
        (rem % 60) as u32,
    )
}

impl Rtc {
    pub fn reset(&mut self) {
        self.io = 0;
        self.selected = false;
        self.stat1 = 0x02; // 24-hour mode
        self.stat2 = 0;
    }

    pub fn read(&self) -> u8 {
        self.io
    }

    pub fn write(&mut self, v: u8) {
        let old = self.io;
        // Lines set as inputs keep their value from the chip.
        let dir = v & 0x70;
        let mut nv = (v & 0x77) & (dir >> 4 | 0x70);
        if dir & 0x10 == 0 {
            nv = (nv & !1) | (old & 1);
        }
        self.io = nv;
        let cs = v & 4 != 0;
        if !cs {
            self.selected = false;
            return;
        }
        if !self.selected {
            self.selected = true;
            self.bit = 0;
            self.byte = 0;
            self.pos = 0;
        }
        // Shift on the clock's rising edge.
        if old & 2 == 0 && v & 2 != 0 {
            if self.pos > 0 && self.read {
                let i = (self.pos - 1) as usize;
                let b = if i < 8 { self.out[i] } else { 0 };
                self.io = (self.io & !1) | ((b >> self.bit) & 1);
                self.bit += 1;
                if self.bit == 8 {
                    self.bit = 0;
                    self.pos += 1;
                }
            } else {
                self.byte |= (v & 1) << self.bit;
                self.bit += 1;
                if self.bit == 8 {
                    let b = self.byte;
                    self.bit = 0;
                    self.byte = 0;
                    self.byte_in(b);
                }
            }
        }
    }

    fn byte_in(&mut self, b: u8) {
        if self.pos == 0 {
            let c = if b & 0x0F == 0x06 { b } else if b & 0xF0 == 0x60 { b.reverse_bits() } else { b };
            self.cmd = (c >> 4) & 7;
            self.read = c & 0x80 != 0;
            self.pos = 1;
            if self.read {
                self.prepare();
            }
            return;
        }
        let i = self.pos - 1;
        self.pos += 1;
        match (self.cmd, i) {
            (0, 0) => self.stat1 = (self.stat1 & 0xF0) | (b & 0x0E),
            (1, 0) => self.stat2 = b,
            _ => {}
        }
    }

    fn prepare(&mut self) {
        let (y, mo, d, wd, h, mi, s) = civil(self.secs);
        let hour = if self.stat1 & 2 != 0 {
            bcd(h) | if h >= 12 { 0x40 } else { 0 }
        } else {
            bcd(h % 12) | if h >= 12 { 0x40 } else { 0 }
        };
        self.out = [0; 8];
        match self.cmd {
            0 => {
                self.out[0] = self.stat1;
                // Reading clears the power-on and interrupt flags.
                self.stat1 &= 0x0E;
            }
            1 => self.out[0] = self.stat2,
            2 => self.out[..7].copy_from_slice(&[bcd(y), bcd(mo), bcd(d), wd as u8, hour, bcd(mi), bcd(s)]),
            3 => self.out[..3].copy_from_slice(&[hour, bcd(mi), bcd(s)]),
            _ => {}
        }
    }
}
