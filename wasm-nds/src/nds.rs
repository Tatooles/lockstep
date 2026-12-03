// The machine: both CPUs and the system, direct boot, and the frame loop.

use crate::arm::{Cpu, MODE_IRQ, MODE_SVC, MODE_SYS};
use crate::bios;
use crate::sys::{Bus7, Bus9, Sys, ARM7, ARM9, EV_LCD, FRAME_TICKS, HDRAW_TICKS, NEVER};

/// How far one CPU may run ahead of the other (ticks). Smaller keeps IPC
/// handshakes tighter; larger is faster.
pub const SLICE: u64 = 512;

pub struct Nds {
    pub arm9: Cpu,
    pub arm7: Cpu,
    pub sys: Sys,
    /// PC sampling for profiling (native debugging): every 64th ARM9 step.
    pub prof: Option<Box<std::collections::HashMap<u32, u32>>>,
}

fn rd32(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

impl Nds {
    pub fn new_boxed(rom: &'static [u8]) -> Box<Nds> {
        let mut n = Self::new_empty();
        n.power_on(rom.as_ptr(), rom.len() as u32);
        n
    }

    /// Nds is plain data and large; build it zeroed on the heap.
    pub fn new_empty() -> Box<Nds> {
        unsafe { Box::<Nds>::new_zeroed().assume_init() }
    }

    /// Power on with a ROM in memory (`rom` non-null) or served by the host.
    pub fn power_on(&mut self, rom: *const u8, rom_len: u32) {
        // Keep the cartridge save (and whether it still needs persisting) across power cycles.
        let had_save = self.sys.rom_len != 0;
        let save: Option<Box<[u8]>> = had_save.then(|| self.sys.cart.save.to_vec().into_boxed_slice());
        let save_dirty = self.sys.cart.save_dirty;
        unsafe {
            core::ptr::write_bytes(&mut self.sys as *mut Sys, 0, 1);
        }
        crate::jit::flush_all();
        let s = &mut self.sys;
        s.rom = rom;
        s.rom_len = rom_len;
        s.rom_page_off = u32::MAX;
        s.events = [NEVER; 11];
        s.next_event = NEVER;
        bios::build_bios9(&mut s.bios9);
        bios::build_bios7(&mut s.bios7);
        s.vram.reset();
        s.gx.reset();
        s.spi.init();
        s.rtc.reset();
        s.rtc.secs = 24 * 365 * 86400; // until the host sets the clock
        s.cart_init();
        if let Some(save) = save {
            s.cart.save.copy_from_slice(&save);
            s.cart.save_dirty = save_dirty;
        }
        s.keys = 0x3FF;
        s.extkeys = 0x7F;
        s.gpu.render = true;
        self.direct_boot();
        let s = &mut self.sys;
        s.schedule_at(EV_LCD, HDRAW_TICKS);
    }

    fn direct_boot(&mut self) {
        if self.sys.rom_len < 0x200 {
            return;
        }
        let mut hdr = [0u8; 0x200];
        self.sys.rom_read(0, &mut hdr);
        let h = &hdr[..];
        let (a9_off, a9_entry, a9_ram, a9_size) = (rd32(h, 0x20), rd32(h, 0x24), rd32(h, 0x28), rd32(h, 0x2C));
        let (a7_off, a7_entry, a7_ram, a7_size) = (rd32(h, 0x30), rd32(h, 0x34), rd32(h, 0x38), rd32(h, 0x3C));

        // ARM9 CP15 as the BIOS leaves it: DTCM at 0x03000000? No: the game's
        // crt0 sets its own regions; start with ITCM and DTCM enabled.
        let s = &mut self.sys;
        s.cp15.control = 0x0005_2078;
        s.cp15.itcm_reg = 0x0000_0020;
        s.cp15.dtcm_reg = 0x0300_000A;
        s.cp15_update();

        s.wramcnt = 3;
        s.postflg = [1, 1];
        s.powcnt1 = 0x820F;
        s.exmemcnt = 0x6000;
        s.io7[0x504..0x506].copy_from_slice(&0x200u16.to_le_bytes()); // SOUNDBIAS

        let mut buf = vec![0u8; a9_size.max(a7_size).min(0x40_0000) as usize];
        let n9 = (a9_size as usize).min(buf.len());
        s.rom_read(a9_off, &mut buf[..n9]);
        for (i, &b) in buf[..n9].iter().enumerate() {
            s.write9_8(a9_ram + i as u32, b);
        }
        let n7 = (a7_size as usize).min(buf.len());
        s.rom_read(a7_off, &mut buf[..n7]);
        for (i, &b) in buf[..n7].iter().enumerate() {
            s.write7_8(a7_ram + i as u32, b);
        }

        // What the BIOS and firmware leave in main RAM.
        let chip = s.cart.chip_id;
        s.main[0x3F_FE00..0x3F_FE00 + 0x170].copy_from_slice(&h[..0x170]);
        for a in [0x3F_F800usize, 0x3F_F804, 0x3F_FC00, 0x3F_FC04] {
            s.main[a..a + 4].copy_from_slice(&chip.to_le_bytes());
        }
        let hcrc = [h[0x15E], h[0x15F]];
        let scrc = [h[0x6C], h[0x6D]];
        s.main[0x3F_F808..0x3F_F80A].copy_from_slice(&hcrc);
        s.main[0x3F_F80A..0x3F_F80C].copy_from_slice(&scrc);
        s.main[0x3F_FC08..0x3F_FC0A].copy_from_slice(&hcrc);
        s.main[0x3F_FC0A..0x3F_FC0C].copy_from_slice(&scrc);
        s.main[0x3F_F850..0x3F_F852].copy_from_slice(&0x5835u16.to_le_bytes());
        s.main[0x3F_FC10..0x3F_FC12].copy_from_slice(&0x5835u16.to_le_bytes());
        s.main[0x3F_FC30..0x3F_FC32].copy_from_slice(&0xFFFFu16.to_le_bytes());
        s.main[0x3F_FC40..0x3F_FC42].copy_from_slice(&1u16.to_le_bytes()); // booted from card
        let user: Vec<u8> = s.spi.user_settings().to_vec();
        s.main[0x3F_FC80..0x3F_FC80 + 0x70].copy_from_slice(&user);

        // CPU state.
        let boot = |cpu: &mut Cpu, entry: u32, sys_sp: u32, irq_sp: u32, svc_sp: u32| {
            *cpu = Cpu::new();
            cpu.set_cpsr(MODE_IRQ | 0xC0);
            cpu.r[13] = irq_sp;
            cpu.set_cpsr(MODE_SVC | 0xC0);
            cpu.r[13] = svc_sp;
            cpu.set_cpsr(MODE_SYS | 0xC0);
            cpu.r[13] = sys_sp;
            cpu.r[12] = entry;
            cpu.r[14] = entry;
            cpu.r[15] = entry;
        };
        boot(&mut self.arm9, a9_entry, 0x0300_2F7C, 0x0300_3F80, 0x0300_3FC0);
        boot(&mut self.arm7, a7_entry, 0x0380_FD80, 0x0380_FF80, 0x0380_FFC0);
        self.arm9.reload(&mut Bus9(&mut self.sys));
        self.arm7.reload(&mut Bus7(&mut self.sys));
    }

    /// The CPUs and the system as raw bytes (see lib.rs save_state).
    pub fn state_bytes(&mut self) -> Vec<u8> {
        let mut v = Vec::new();
        unsafe {
            let parts: [(*const u8, usize); 3] = [
                (&self.arm9 as *const _ as *const u8, core::mem::size_of::<Cpu>()),
                (&self.arm7 as *const _ as *const u8, core::mem::size_of::<Cpu>()),
                (&self.sys as *const _ as *const u8, core::mem::size_of::<Sys>()),
            ];
            for (p, n) in parts {
                v.extend_from_slice(core::slice::from_raw_parts(p, n));
            }
        }
        v
    }

    pub fn load_state_bytes(&mut self, b: &[u8]) {
        let (rom, rom_len, render, audio) = (self.sys.rom, self.sys.rom_len, self.sys.gpu.render, self.sys.snd.enabled);
        let mut off = 0;
        unsafe {
            let parts: [(*mut u8, usize); 3] = [
                (&mut self.arm9 as *mut _ as *mut u8, core::mem::size_of::<Cpu>()),
                (&mut self.arm7 as *mut _ as *mut u8, core::mem::size_of::<Cpu>()),
                (&mut self.sys as *mut _ as *mut u8, core::mem::size_of::<Sys>()),
            ];
            for (p, n) in parts {
                core::ptr::copy_nonoverlapping(b[off..off + n].as_ptr(), p, n);
                off += n;
            }
        }
        self.sys.rom = rom;
        self.sys.rom_len = rom_len;
        self.sys.rom_page_off = u32::MAX;
        crate::jit::flush_all();
        self.sys.gx.render_dirty = true;
        self.sys.gpu.render = render;
        self.sys.snd.enabled = audio;
    }

    /// Run until the start of the next VBlank.
    pub fn run_frame(&mut self) {
        self.sys.frame_done = false;
        let deadline = self.sys.now + FRAME_TICKS * 2;
        loop {
            let target = self.sys.next_event.min(self.sys.now + SLICE);
            self.run9(target);
            self.run7(target);
            self.sys.now = target;
            self.sys.run_events();
            if self.sys.frame_done || self.sys.now >= deadline {
                let now = self.sys.now;
                self.sys.snd_mix(now);
                return;
            }
        }
    }

    #[inline(never)]
    fn run9(&mut self, target: u64) {
        let _p = crate::prof::time(0);
        if !self.sys.halted[ARM9] && self.prof.is_none() && crate::jit::enabled(ARM9) {
            self.run_jit::<ARM9>(target);
        }
        let sys = &mut self.sys;
        if !sys.halted[ARM9] && sys.t[ARM9] < target {
            let cpu = &mut self.arm9;
            let mut bus = Bus9(sys);
            if let Some(p) = self.prof.as_mut() {
                while bus.0.t[ARM9] < target {
                    if bus.0.irq_line[ARM9] && !cpu.irq_disabled() {
                        cpu.irq(&mut bus);
                    }
                    *p.entry(cpu.next_pc() & !0x3F).or_insert(0) += 1;
                    cpu.step(&mut bus);
                    if bus.0.halted[ARM9] {
                        break;
                    }
                }
            }
            while bus.0.t[ARM9] < target {
                if bus.0.irq_line[ARM9] && !cpu.irq_disabled() {
                    bus.0.irq_count[ARM9] += 1;
                    cpu.irq(&mut bus);
                }
                cpu.step(&mut bus);
                if bus.0.halted[ARM9] {
                    break;
                }
            }
        }
        let sys = &mut self.sys;
        if sys.halted[ARM9] && sys.t[ARM9] < target {
            sys.idle_ticks[ARM9] += target - sys.t[ARM9];
            sys.t[ARM9] = target;
        }
    }

    #[inline(never)]
    fn run7(&mut self, target: u64) {
        let _p = crate::prof::time(1);
        if !self.sys.halted[ARM7] && crate::jit::enabled(ARM7) {
            self.run_jit::<ARM7>(target);
        }
        let sys = &mut self.sys;
        if !sys.halted[ARM7] && sys.t[ARM7] < target {
            let cpu = &mut self.arm7;
            let mut bus = Bus7(sys);
            while bus.0.t[ARM7] < target {
                if bus.0.irq_line[ARM7] && !cpu.irq_disabled() {
                    bus.0.irq_count[ARM7] += 1;
                    cpu.irq(&mut bus);
                }
                cpu.step(&mut bus);
                if bus.0.halted[ARM7] {
                    break;
                }
            }
        }
        let sys = &mut self.sys;
        if sys.halted[ARM7] && sys.t[ARM7] < target {
            sys.idle_ticks[ARM7] += target - sys.t[ARM7];
            sys.t[ARM7] = target;
        }
    }
}
