// Native driver for the DS core.
//   run <rom.nds> [frames] [--png out.png] [--every N] [--norender]
//       [--keys F:KEY,F:KEY...] (press KEY for 6 frames at frame F; KEY in
//        a b select start right left up down r l x y, or touch@X,Y)
//       [--shots F,F,... --prefix path] (screenshot at those frames)

use lockstep_nds::nds::Nds;
use lockstep_nds::sys::{ARM7, ARM9};
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let rom = std::fs::read(&args[1]).expect("read rom");
    let rom: &'static [u8] = Box::leak(rom.into_boxed_slice());
    let frames: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(60);
    let every: u64 = args.iter().position(|a| a == "--every").and_then(|i| args[i + 1].parse().ok()).unwrap_or(0);
    let png = args.iter().position(|a| a == "--png").map(|i| args[i + 1].clone());
    let mut nds = Nds::new_boxed(rom);
    if args.iter().any(|a| a == "--norender") {
        nds.sys.gpu.render = false;
    }
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let names = ["a", "b", "select", "start", "right", "left", "up", "down", "r", "l", "x", "y"];
    // (frame, key mask or touch)
    let mut presses: Vec<(u64, Option<u32>, (u16, u16))> = Vec::new();
    if let Some(k) = arg("--keys") {
        for item in k.split(',') {
            let (f, key) = item.split_once(':').expect("F:KEY");
            let f: u64 = f.parse().unwrap();
            if let Some(xy) = key.strip_prefix("touch@") {
                let (x, y) = xy.split_once('/').expect("touch@X/Y");
                presses.push((f, None, (x.parse().unwrap(), y.parse().unwrap())));
            } else {
                let i = names.iter().position(|n| *n == key).expect("key name");
                presses.push((f, Some(1 << i), (0, 0)));
            }
        }
    }
    let shots: Vec<u64> = arg("--shots").map(|s| s.split(',').map(|x| x.parse().unwrap()).collect()).unwrap_or_default();
    let prefix = arg("--prefix").unwrap_or_else(|| "shot".into());
    let t0 = Instant::now();
    for f in 0..frames {
        let mut mask = 0;
        let mut touch = None;
        for &(pf, key, xy) in &presses {
            if f >= pf && f < pf + 6 {
                match key {
                    Some(m) => mask |= m,
                    None => touch = Some(xy),
                }
            }
        }
        nds.sys.set_touch(touch.is_some(), touch.map_or(0, |t| t.0), touch.map_or(0, |t| t.1));
        nds.sys.set_keys(mask);
        if Some(f) == arg("--prof").and_then(|s| s.parse().ok()) {
            nds.prof = Some(Box::default());
        }
        nds.run_frame();
        if shots.contains(&(f + 1)) {
            let p = format!("{prefix}-{}.png", f + 1);
            std::fs::write(&p, lockstep_nds::png::screens(&nds.sys.gpu.top, &nds.sys.gpu.bottom)).unwrap();
        }
        if every != 0 && (f + 1) % every == 0 {
            report(&nds, f + 1);
        }
    }
    let dt = t0.elapsed().as_secs_f64();
    #[cfg(feature = "stats")]
    {
        let (i9, i7) = (nds.arm9.insns as f64, nds.arm7.insns as f64);
        let emu_s = nds.sys.now as f64 / 67_027_964.0;
        println!(
            "instructions: arm9 {:.1}M/emulated s, arm7 {:.1}M/emulated s; host {:.0} MIPS total",
            i9 / emu_s / 1e6,
            i7 / emu_s / 1e6,
            (i9 + i7) / dt / 1e6
        );
    }
    if let Some(p) = nds.prof.take() {
        let mut v: Vec<_> = p.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        let total: u32 = v.iter().map(|x| x.1).sum();
        for (pc, n) in v.iter().take(15) {
            println!("  {pc:08X}+ {:.1}%", *n as f64 * 100.0 / total as f64);
        }
    }
    report(&nds, frames);
    println!(
        "{frames} frames in {dt:.2}s = {:.1} fps ({:.1}x real time)",
        frames as f64 / dt,
        frames as f64 / dt / 59.83
    );
    {
        let r = |a: usize| u16::from_le_bytes([nds.sys.io9[a], nds.sys.io9[a + 1]]);
        println!(
            "cap={:04X}{:04X} dispcntA={:04X}{:04X} dispcntB={:04X}{:04X} brightA={:04X} brightB={:04X} powcnt1={:04X} exmem={:04X} auxspicnt={:04X}",
            r(0x66), r(0x64), r(2), r(0), r(0x1002), r(0x1000), r(0x6C), r(0x106C), nds.sys.powcnt1, nds.sys.exmemcnt, nds.sys.cart.auxspicnt
        );
    }
    if args.iter().any(|a| a == "--dump") {
        std::fs::write(dump_dir() + "/nds-main.bin", &nds.sys.main[..]).unwrap();
        std::fs::write(dump_dir() + "/nds-wram7.bin", &nds.sys.wram7[..]).unwrap();
        std::fs::write(dump_dir() + "/nds-wram.bin", &nds.sys.wram[..]).unwrap();
        std::fs::write(dump_dir() + "/nds-itcm.bin", &nds.sys.itcm[..]).unwrap();
        std::fs::write(dump_dir() + "/nds-dtcm.bin", &nds.sys.dtcm[..]).unwrap();
        println!("dtcm base {:08X} itcm size {:X}", nds.sys.cp15.dtcm_base, nds.sys.cp15.itcm_size);
    }
    if let Some(p) = png {
        std::fs::write(&p, lockstep_nds::png::screens(&nds.sys.gpu.top, &nds.sys.gpu.bottom)).unwrap();
        println!("wrote {p}");
    }
}

fn report(n: &Nds, f: u64) {
    let s = &n.sys;
    let idle9 = s.idle_ticks[ARM9] as f64 / s.now.max(1) as f64 * 100.0;
    let idle7 = s.idle_ticks[ARM7] as f64 / s.now.max(1) as f64 * 100.0;
    println!(
        "f{f}: arm9 {:08X}{} cpsr={:08X} h={} idle={idle9:.0}% | arm7 {:08X}{} cpsr={:08X} h={} idle={idle7:.0}% | ie9={:08X} if9={:08X} ie7={:08X} if7={:08X} gx={} swi?={:X} ime={:?} irqs={:?}",
        n.arm9.next_pc(),
        if n.arm9.thumb() { "T" } else { "A" },
        n.arm9.get_cpsr(),
        s.halted[ARM9] as u8,
        n.arm7.next_pc(),
        if n.arm7.thumb() { "T" } else { "A" },
        n.arm7.get_cpsr(),
        s.halted[ARM7] as u8,
        s.ie[ARM9],
        s.if_[ARM9],
        s.ie[ARM7],
        s.if_[ARM7],
        s.gpu.gx_cmds,
        s.unknown_swi,
        s.ime,
        s.irq_count,
    );
}

fn dump_dir() -> String {
    std::env::var("NDS_DUMP").unwrap_or_else(|_| ".".into())
}
