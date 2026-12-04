// Lockstep check for the ARM-to-Wasm JIT on the DS: runs the same game on two
// DS cores from power-on, one interpreting and one with the JIT on (both
// CPUs), and compares both screens after every frame and the whole machine
// (save state: both CPUs, RAM, I/O, timing) every few frames.
//   node tools/jit-check-nds.ts <rom.nds> [--route NAME] [--frames N] [--keys]
//     [--state-every N] [--hot N] [--max-bytes N] [--save PATH] [--load PATH] [--no-chain]
// --route replays a scripted input sequence (see ROUTES) from power-on:
// "platinum" reaches the player's room in Pokémon Platinum (about 21,400
// frames), "heartgold" gets HeartGold through its intro. --frames N then
// runs N more frames, with --keys pressing a fixed pseudo-random sequence.
// --save writes the interpreter's state at the end (for tools/bench-nds.ts
// --load); --load starts both cores from one instead of power-on.
// Compiled regions chain to each other (as in the app) unless --no-chain.
// NDS_WASM=<path> checks another build of the core.
// Exits 1 at the first difference.

import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { Nds } from '../src/nds/nds.ts';

const args = process.argv.slice(2);
const flag = (name: string) => {
  const i = args.indexOf(name);
  return i < 0 ? undefined : args.splice(i, 2)[1];
};
const routeName = flag('--route');
const frames = Number(flag('--frames') ?? 0);
const stateEvery = Number(flag('--state-every') ?? 10);
const hot = Number(flag('--hot') ?? 0);
const maxBytes = Number(flag('--max-bytes') ?? 0);
const savePath = flag('--save');
const loadPath = flag('--load');
const keysOn = args.includes('--keys');
const romPath = args.find((a) => !a.startsWith('--'));
if (!romPath) throw new Error('usage: jit-check-nds <rom.nds> [--route NAME] [--frames N] [--keys]');

/** Seconds since 2000 for the cartridge clock (the native runner's --time). */
const TIME = 849571200;

type Press = [frame: number, key: string];
interface Step {
  frames: number;
  presses: Press[];
}
const range = (a: number, b: number, s: number) => Array.from({ length: Math.ceil((b - a) / s) }, (_, i) => a + i * s);
const at = (fs: number[], key: string): Press[] => fs.map((f) => [f, key]);

// Each step starts with the clock reset to TIME (the runs these were found
// with saved and reloaded between steps). A key is held for 6 frames.
const ROUTES: Record<string, Step[]> = {
  platinum: [
    { frames: 8000, presses: at(range(1500, 8000, 16), 'a') },
    { frames: 300, presses: [[10, 'touch@120/121']] },
    { frames: 400, presses: [[60, 'touch@120/121'], ...at([200, 260, 320], 'a')] },
    { frames: 1500, presses: at(range(10, 1500, 20), 'a') },
    { frames: 1500, presses: [[80, 'touch@120/80'], ...at(range(200, 1500, 20), 'b')] },
    { frames: 2000, presses: [[10, 'down'], [30, 'down'], [50, 'a'], ...at(range(100, 2000, 20), 'a')] },
    { frames: 2000, presses: [...at(range(60, 400, 60), 'touch@128/96'), ...at(range(420, 2000, 20), 'b')] },
    { frames: 700, presses: at(range(20, 700, 40), 'a') },
    {
      frames: 3000,
      presses: [[20, 'start'], [60, 'a'], ...range(150, 3000, 30).map((f): Press => [f, f % 600 === 0 ? 'start' : 'a'])],
    },
    { frames: 2000, presses: at(range(30, 2000, 30), 'a') },
  ],
  heartgold: [{ frames: 8000, presses: at(range(1500, 8000, 16), 'a') }],
};

const KEY_NAMES = ['a', 'b', 'select', 'start', 'right', 'left', 'up', 'down', 'r', 'l', 'x', 'y'];

const rom = new Uint8Array(readFileSync(romPath));
const module = new WebAssembly.Module(readFileSync(process.env.NDS_WASM ?? join(import.meta.dirname, '..', 'src', 'nds', 'lockstep_nds.wasm')));
const a = Nds.createSync(module, rom);
const b = Nds.createSync(module, rom);
for (const n of [a, b]) {
  n.x.set_time(TIME);
  n.audio = false;
}
if (loadPath) {
  const st = new Uint8Array(readFileSync(loadPath));
  a.loadState(st);
  b.loadState(st);
}
b.jitEnabled = true;
for (const cpu of [0, 1]) {
  if (hot) b.x.jit_debug(cpu, 12, hot);
  if (maxBytes) b.x.jit_debug(cpu, 17, maxBytes);
  if (args.includes('--no-chain')) b.x.jit_debug(cpu, 18, 0);
}

function same(x: Uint8Array | Uint8ClampedArray, y: Uint8Array | Uint8ClampedArray): number {
  const n = x.length & ~3;
  const x32 = new Uint32Array(x.buffer, x.byteOffset, n >> 2);
  const y32 = new Uint32Array(y.buffer, y.byteOffset, n >> 2);
  for (let i = 0; i < x32.length; i++) if (x32[i] !== y32[i]) return i * 4;
  for (let i = n; i < x.length; i++) if (x[i] !== y[i]) return i;
  return -1;
}

let frame = 0;
function check(full: boolean): void {
  const ft = same(a.top, b.top);
  const fb = same(a.bottom, b.bottom);
  let fs = -1;
  let sa: Uint8Array | null = null;
  let sb: Uint8Array | null = null;
  if (full || ft >= 0 || fb >= 0) {
    sa = a.saveState();
    sb = b.saveState();
    fs = same(sa, sb);
  }
  if (ft < 0 && fb < 0 && fs < 0) return;
  console.log(`frame ${frame}: DIFFERENT (top screen byte ${ft}, bottom ${fb}, state byte ${fs})`);
  if (sa && sb && fs >= 0) {
    let count = 0;
    const offs: number[] = [];
    for (let i = 0; i < sa.length; i++) {
      if (sa[i] !== sb[i]) {
        if (offs.length < 24) offs.push(i - 32);
        count++;
      }
    }
    console.log(`  ${count} state bytes differ; first machine offsets: ${offs.join(' ')}`);
  }
  stats();
  process.exit(1);
}

function stats(): void {
  for (const cpu of [0, 1]) {
    const s = (i: number) => b.x.jit_stat(cpu, i);
    console.log(
      `  ${cpu ? 'ARM7' : 'ARM9'}: ${s(0)} compiled, ${s(1)} failed, ${s(2)} invalidated, ${(s(3) / 1024).toFixed(0)} KB, ` +
        `${s(5)} calls, ${s(6)} interpreted steps, ${s(7)} bad cost flow, ${s(15)} size flushes, ` +
        `${((100 * s(12)) / Math.max(1, s(12) + s(13))).toFixed(1)}% of cycles compiled`,
    );
  }
  console.log(`  compile ${b.jit.compileMs.toFixed(0)} ms`);
}

function setInput(keys: number, touch: [number, number] | null): void {
  for (const n of [a, b]) {
    n.setKeys(keys);
    if (touch) n.setTouch(true, touch[0], touch[1]);
    else n.setTouch(false);
  }
}

function runFrame(): void {
  a.runFrame();
  b.runFrame();
  frame++;
  check(frame % stateEvery === 0);
}

const t0 = performance.now();
if (routeName) {
  const route = ROUTES[routeName];
  if (!route) throw new Error(`no route ${routeName}; have ${Object.keys(ROUTES).join(', ')}`);
  for (const step of route) {
    for (const n of [a, b]) n.x.set_time(TIME);
    for (let f = 0; f < step.frames; f++) {
      let mask = 0;
      let touch: [number, number] | null = null;
      for (const [pf, key] of step.presses) {
        if (f < pf || f >= pf + 6) continue;
        const m = /^touch@(\d+)\/(\d+)$/.exec(key);
        if (m) touch = [Number(m[1]), Number(m[2])];
        else mask |= 1 << KEY_NAMES.indexOf(key);
      }
      setInput(mask, touch);
      runFrame();
    }
    console.log(`  route step done at frame ${frame} (${((performance.now() - t0) / 1000).toFixed(0)} s)`);
  }
}

// Deterministic input: hold one key (or none) for 8–40 frames.
let seed = 12345;
const rand = () => ((seed = (seed * 1103515245 + 12345) >>> 0) >>> 8) / (1 << 24);
const KEYS = [0, 1, 2, 0x10, 0x20, 0x40, 0x80, 0, 1, 0x40, 0x80];
let held = 0;
let until = 0;
for (let f = 0; f < frames; f++) {
  if (keysOn && f >= until) {
    held = KEYS[Math.floor(rand() * KEYS.length)];
    until = f + 8 + Math.floor(rand() * 32);
  }
  setInput(keysOn ? held : 0, null);
  runFrame();
}
check(true);
const dt = (performance.now() - t0) / 1000;
console.log(`${frame} frames identical in ${dt.toFixed(1)} s.`);
stats();
if (savePath) {
  writeFileSync(savePath, a.saveState());
  console.log(`saved ${savePath}`);
}
