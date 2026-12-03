// Lockstep check for the ARM-to-Wasm JIT: runs the same game on two GBA cores,
// one interpreting and one with the JIT on, and compares the whole machine
// (save state: CPU, RAM, I/O, timing) and the frame after every frame.
//   node tools/jit-check.ts <rom> [state] [--frames N] [--keys] [--verify N] [--hot N] [--max-bytes N] [--hook ADDR] [--bisect]
// --keys presses a fixed pseudo-random input sequence so menus and the
// overworld get exercised. --verify N also checks the first N calls of each
// compiled entry point against the interpreter, instruction by instruction
// (cycle trace) and byte for byte (whole machine). --hot N compiles code after
// N visits (default 24). --max-bytes N drops all compiled code past N module
// bytes (default 16 MiB), to exercise that path. --hook ADDR (hex) stops both
// cores there, as the trackers do, and compares the hits per frame. --bisect finds the region that first diverges.
// Exits 1 at the first difference.

import { readFileSync } from 'node:fs';
import { gba } from './gba.ts';
import { RUN_HOOK, type Gba } from '../src/gba/gba.ts';

const args = process.argv.slice(2);
const flag = (name: string) => {
  const i = args.indexOf(name);
  return i < 0 ? undefined : args.splice(i, 2)[1];
};
const frames = Number(flag('--frames') ?? 3000);
const keysOn = args.includes('--keys');
const bisect = args.includes('--bisect');
const verifyN = Number(flag('--verify') ?? 0);
const hot = Number(flag('--hot') ?? 0);
const maxBytes = Number(flag('--max-bytes') ?? 0);
const hookArg = flag('--hook');
const hook = hookArg === undefined ? undefined : parseInt(hookArg, 16);
const quiet = { on: false };
const pos = args.filter((a) => !a.startsWith('--'));
const [romPath, statePath] = pos;
if (!romPath) throw new Error('usage: jit-check <rom> [state] [--frames N] [--keys]');

const rom = new Uint8Array(readFileSync(romPath));
let a!: Gba;
let b!: Gba;
function setup(maxCompiles: number) {
  a = gba(rom);
  b = gba(rom);
  for (const g of [a, b]) {
    g.setTime(new Date(Date.UTC(2026, 0, 1)));
    g.audio = false;
    if (statePath) g.loadState(new Uint8Array(readFileSync(statePath)));
    if (hook !== undefined) g.addHook(hook);
  }
  b.x.set_jit(1);
  b.x.jit_debug(0, maxCompiles);
  if (verifyN) b.x.jit_debug(2, verifyN);
  if (hot) b.x.jit_debug(12, hot);
  if (maxBytes) b.x.jit_debug(17, maxBytes);
  seed = 12345;
  held = 0;
  until = 0;
}

// Deterministic input: hold one key (or none) for 8–40 frames.
let seed = 12345;
const rand = () => ((seed = (seed * 1103515245 + 12345) >>> 0) >>> 8) / (1 << 24);
const KEYS = [0, 1, 2, 0x10, 0x20, 0x40, 0x80, 0, 1, 8];
let held = 0;
let until = 0;

function regs(g: Gba): string {
  return Array.from({ length: 17 }, (_, i) => g.reg(i).toString(16).padStart(8, '0')).join(' ');
}

function diff(f: number): boolean {
  const sa = a.saveState();
  const sb = b.saveState();
  let first = -1;
  let count = 0;
  for (let i = 0; i < sa.length; i++) {
    if (sa[i] !== sb[i]) {
      if (first < 0) first = i;
      count++;
    }
  }
  const fa = a.frame;
  const fb = b.frame;
  let px = 0;
  for (let i = 0; i < fa.length; i++) if (fa[i] !== fb[i]) px++;
  if (first < 0 && px === 0) return false;
  if (quiet.on) return true;
  console.log(`frame ${f}: ${count} state bytes differ (first at ${first}), ${px} frame bytes differ`);
  console.log(`interp cycles ${a.cycles} jit ${b.cycles}`);
  console.log(`interp ${regs(a)}`);
  console.log(`jit    ${regs(b)}`);
  for (const [name, ra, rb, base] of [
    ['ewram', a.ewram, b.ewram, 0x2000000],
    ['iwram', a.iwram, b.iwram, 0x3000000],
  ] as const) {
    const d: string[] = [];
    for (let i = 0; i < ra.length && d.length < 8; i++) {
      if (ra[i] !== rb[i]) d.push(`${(base + i).toString(16)}: ${ra[i].toString(16)} vs ${rb[i].toString(16)}`);
    }
    if (d.length) console.log(name, d.join(', '));
  }
  return true;
}

// Names for byte ranges of the core's Gba struct (offsets from debug_offset).
function fields(): [string, number, number][] {
  const o = (i: number) => b.x.debug_offset(i);
  const sys = o(1);
  const cpu = o(0);
  const out: [string, number, number][] = [
    ['ewram', sys + o(5), 0x40000],
    ['iwram', sys + o(6), 0x8000],
    ['vram', sys + o(7), 0x18000],
    ['io', sys + o(8), 0x400],
    ['palette', sys + o(16), 0x400],
    ['oam', sys + o(17), 0x400],
    ['timers', sys + o(14), 64],
    ['dmas', sys + o(15), 112],
    ['idle_cycles', sys + o(43), 8],
    ['cpu', cpu, o(2) - cpu],
  ];
  return out;
}

function report(f: number) {
  const x = b.x;
  const size = x.jit_debug(8, 0);
  const buf = (i: number) => new Uint8Array(x.memory.buffer, x.jit_debug(7, i) >>> 0, size);
  const [pre, jit, int] = [buf(0), buf(1), buf(2)];
  const key = x.jit_debug(5, 0) >>> 0;
  console.log(
    `frame ${f}: call ${x.jit_debug(4, 0)} into ${(key & ~1).toString(16)} (${key & 1 ? 'thumb' : 'arm'}) block ${x.jit_debug(6, 0)} differs from the interpreter`,
  );
  const cpu = x.debug_offset(0);
  const roff = cpu + x.jit_debug(9, 0);
  const regs = (m: Uint8Array) => {
    const dv = new DataView(m.buffer, m.byteOffset);
    const r = Array.from({ length: 16 }, (_, i) => dv.getUint32(roff + i * 4, true).toString(16).padStart(8, '0'));
    const fl = [1, 2, 3, 4].map((k) => m[cpu + x.jit_debug(9, k)]).join('');
    const cpsr = dv.getUint32(cpu + x.jit_debug(9, 5), true).toString(16);
    const o = (i: number) => x.debug_offset(i);
    const now = dv.getBigUint64(o(1) + o(45), true);
    return `${r.join(' ')} nzcv=${fl} cpsr=${cpsr} now=${now}`;
  };
  console.log(`before ${regs(pre)}`);
  console.log(`jit    ${regs(jit)}`);
  console.log(`interp ${regs(int)}`);
  // Per-instruction (pc, time) from both sides.
  const tr = (i: number) => {
    const n = x.jit_debug(10, i);
    const sz = x.jit_debug(11, 0);
    const dv = new DataView(x.memory.buffer, x.jit_debug(7, 3 + i) >>> 0, n * sz);
    return Array.from({ length: n }, (_, k) => [dv.getUint32(k * sz, true), dv.getBigUint64(k * sz + 8, true)] as const);
  };
  const [tj, ti] = [tr(0), tr(1)];
  const t0 = ti[0]?.[1] ?? 0n;
  for (let k = 0; k < Math.max(tj.length, ti.length) && k < 64; k++) {
    const fmt = (e?: readonly [number, bigint]) => (e ? `${e[0].toString(16).padStart(8, '0')} +${e[1] - t0}` : '-'.padEnd(14));
    const bad = !tj[k] || !ti[k] || tj[k][0] !== ti[k][0] || tj[k][1] !== ti[k][1];
    console.log(`  ${bad ? '!' : ' '} jit ${fmt(tj[k])}   interp ${fmt(ti[k])}`);
  }
  const fs = fields();
  let shown = 0;
  for (let i = 0; i < size && shown < 24; i++) {
    if (jit[i] === int[i]) continue;
    const fld = fs.find(([, s, n]) => i >= s && i < s + n);
    const where = fld ? `${fld[0]}+${(i - fld[1]).toString(16)}` : `@${i}`;
    console.log(`  ${where}: jit ${jit[i].toString(16)} interp ${int[i].toString(16)} (was ${pre[i].toString(16)})`);
    shown++;
  }
}

/** Run one frame; the number of times it stopped at the hook. */
function frameHits(g: Gba): number {
  let hits = 0;
  while (g.runFrame() === RUN_HOOK) hits++;
  return hits;
}

/** First frame that differs, or -1. */
function run(maxCompiles: number, n: number): number {
  setup(maxCompiles);
  for (let f = 0; f < n; f++) {
    if (keysOn && f >= until) {
      held = KEYS[Math.floor(rand() * KEYS.length)];
      until = f + 8 + Math.floor(rand() * 32);
    }
    a.setKeys(held);
    b.setKeys(held);
    const ha = frameHits(a);
    const hb = frameHits(b);
    if (ha !== hb) {
      console.log(`frame ${f}: hook hit ${ha} times interpreted, ${hb} with the JIT`);
      return f;
    }
    if (verifyN && b.x.jit_debug(3, 0)) {
      report(f);
      process.exit(1);
    }
    if (diff(f)) return f;
  }
  return -1;
}

const t0 = performance.now();
const bad = run(0xffffffff, frames);
if (bad >= 0) {
  if (bisect) {
    // Smallest number of compiled regions that still diverges by frame `bad`.
    quiet.on = true;
    let lo = 0;
    let hi = b.x.jit_stat(0);
    while (lo + 1 < hi) {
      const mid = (lo + hi) >>> 1;
      if (run(mid, bad + 1) >= 0) hi = mid;
      else lo = mid;
    }
    quiet.on = false;
    const f = run(hi, bad + 1);
    console.log(`diverges with ${hi} regions (frame ${f}); culprit region entry ${(b.x.jit_debug(1, 0) >>> 0).toString(16)}`);
  }
  process.exit(1);
}
const st = (i: number) => b.x.jit_stat(i);
console.log(
  `${frames} frames identical in ${((performance.now() - t0) / 1000).toFixed(1)} s. ` +
    `JIT: ${st(0)} compiled, ${st(1)} failed, ${st(2)} invalidated, ${(st(3) / 1024).toFixed(0)} KB, ` +
    `${st(4)} insns, ${st(5)} calls, ${st(6)} interpreted steps, ${st(7)} bad cost flow, ${st(15)} size flushes, compile ${b.jit.compileMs.toFixed(0)} ms`,
);
