// DS core emulation speed, headless in Node (V8), uncapped.
//   node tools/bench-nds.ts <rom.nds> [frames] [--norender] [--in-memory] [--jit] [--no-chain] [--load state]
// Builds nothing: run `node tools/build-wasm-nds.ts` first. The ROM is served
// to the core in 4 KB pages through the nds_rom_read import (as the browser
// will do), unless --in-memory copies it into the Wasm heap.
// Presses Start at frames 2000 and 2300 so Platinum gets past its title,
// unless --load starts from a save state (e.g. one tools/jit-check-nds.ts
// --save wrote), in which case it walks left and right. --jit runs hot code
// compiled to WebAssembly.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { jitHost } from '../src/jit/install.ts';

const args = process.argv.slice(2);
const romPath = args[0];
if (!romPath) {
  console.error('usage: node tools/bench-nds.ts <rom.nds> [frames] [--norender] [--in-memory] [--jit] [--load state] [--no-chain]');
  process.exit(1);
}
const frames = Number(args.find((a, i) => i > 0 && /^\d+$/.test(a)) ?? 3000);
const render = !args.includes('--norender');
const inMemory = args.includes('--in-memory');
const jitOn = args.includes('--jit');
const loadIdx = args.indexOf('--load');
const statePath = loadIdx < 0 ? undefined : args[loadIdx + 1];
const rom = new Uint8Array(readFileSync(romPath));

type Exports = {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  init(ptr: number, len: number): void;
  run_frame(): void;
  set_keys(mask: number): void;
  set_render(on: number): void;
  idle_permille(): number;
  set_time(secs: number): void;
  state_size(): number;
  state_ptr(): number;
  load_state(): void;
  set_jit(on: number): void;
  jit_tail_calls?(on: number): void;
  jit_stat(cpu: number, i: number): number;
  jit_debug(cpu: number, op: number, v: number): number;
};

let mem: Uint8Array | null = null;
const wasm = readFileSync(process.env.NDS_WASM ?? join(import.meta.dirname, '..', 'src', 'nds', 'lockstep_nds.wasm'));
let reads = 0;
const jit = jitHost();
const { instance } = await WebAssembly.instantiate(wasm, {
  env: {
    jit_install: jit.install,
    nds_rom_read(off: number, dst: number, len: number) {
      reads++;
      mem ??= new Uint8Array(ex.memory.buffer);
      if (mem.buffer !== ex.memory.buffer) mem = new Uint8Array(ex.memory.buffer);
      mem.set(rom.subarray(off, off + len), dst);
    },
  },
});
const ex = instance.exports as unknown as Exports;
if (inMemory) {
  const p = ex.alloc(rom.length);
  new Uint8Array(ex.memory.buffer).set(rom, p);
  ex.init(p, rom.length);
} else {
  ex.init(0, rom.length);
}
jit.attach(instance.exports);
// --no-chain: every exit from compiled code returns to the dispatcher.
ex.jit_tail_calls?.(jit.tailCalls && !args.includes('--no-chain') ? 1 : 0);
ex.set_render(render ? 1 : 0);
ex.set_time(849571200);
if (statePath) {
  // Save states start with a 32-byte header (src/nds/nds.ts).
  const st = readFileSync(statePath).subarray(32);
  if (st.length !== ex.state_size()) throw new Error('state is from another core version');
  const ptr = ex.state_ptr(); // may grow memory
  new Uint8Array(ex.memory.buffer, ptr, st.length).set(st);
  ex.load_state();
}
ex.set_jit(jitOn ? 1 : 0);
// Experiments: JIT_CAP=<MB> sets the compiled-code cap.
if (jitOn && process.env.JIT_CAP) for (const cpu of [0, 1]) ex.jit_debug(cpu, 17, Number(process.env.JIT_CAP) * 1048576);
// Profiling: name each compiled region after its entry (r<pc><A|T>).
if (process.env.JIT_NAMES) for (const cpu of [0, 1]) ex.jit_debug(cpu, 16, 1);
console.log(
  `${romPath}${statePath ? ` from ${statePath}` : ''}, ${frames} frames, render ${render ? 'on' : 'off'}, JIT ${jitOn ? 'on' : 'off'}, ROM ${inMemory ? 'in Wasm memory' : 'served by host'}, node ${process.version}`,
);
console.log(`Wasm memory after init: ${(ex.memory.buffer.byteLength / 1048576).toFixed(1)} MB`);

const START = 1 << 3;
const RIGHT = 1 << 4;
const LEFT = 1 << 5;
const t0 = performance.now();
let last = t0;
for (let f = 0; f < frames; f++) {
  if (statePath) {
    ex.set_keys(f % 120 < 60 ? LEFT : RIGHT);
  } else {
    const press = (f >= 2000 && f < 2006) || (f >= 2300 && f < 2306);
    ex.set_keys(press ? START : 0);
  }
  ex.run_frame();
  if ((f + 1) % 500 === 0) {
    const now = performance.now();
    const fps = 500 / ((now - last) / 1000);
    const idle = ex.idle_permille();
    console.log(`  frames ${f - 498}-${f + 1}: ${fps.toFixed(0)} fps (${(fps / 59.83).toFixed(1)}x), idle so far arm9 ${(idle >> 16) / 10}% arm7 ${(idle & 0xffff) / 10}%`);
    last = now;
  }
}
const dt = (performance.now() - t0) / 1000;
console.log(`total: ${(frames / dt).toFixed(0)} fps = ${(frames / dt / 59.83).toFixed(1)}x real time; ${reads} ROM page reads`);
if (jitOn) {
  for (const cpu of [0, 1]) {
    const s = (i: number) => ex.jit_stat(cpu, i);
    const pct = (100 * s(12)) / Math.max(1, s(12) + s(13));
    console.log(`  ${cpu ? 'ARM7' : 'ARM9'}: ${((s(12) + s(13)) / frames).toFixed(0)} busy ticks per frame, ${s(0)} compiled, ${(s(3) / 1024).toFixed(0)} KB, ${s(5)} calls, ${s(6)} interpreted steps, ${pct.toFixed(1)}% of cycles compiled`);
    const pf = (i: number) => (s(i) / frames).toFixed(0);
    console.log(`    per frame: ${pf(5)} calls, ${pf(6)} interpreted (${pf(8)} asked, ${pf(9)} miss, ${pf(10)} negative, ${pf(11)} pipe); ${s(15)} size flushes, ${s(2)} invalidated, ${s(14)} evicted, ${s(1)} failed`);
  }
  console.log(`  compile ${jit.compileMs.toFixed(0)} ms`);
}
