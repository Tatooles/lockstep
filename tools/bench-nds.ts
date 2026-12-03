// DS core emulation speed, headless in Node (V8), uncapped.
//   node tools/bench-nds.ts <rom.nds> [frames] [--norender] [--in-memory]
// Builds nothing: run `node tools/build-wasm-nds.ts` first. The ROM is served
// to the core in 4 KB pages through the nds_rom_read import (as the browser
// will do), unless --in-memory copies it into the Wasm heap.
// Presses Start at frames 2000 and 2300 so Platinum gets past its title.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

const args = process.argv.slice(2);
const romPath = args[0];
if (!romPath) {
  console.error('usage: node tools/bench-nds.ts <rom.nds> [frames] [--norender] [--in-memory]');
  process.exit(1);
}
const frames = Number(args.find((a, i) => i > 0 && /^\d+$/.test(a)) ?? 3000);
const render = !args.includes('--norender');
const inMemory = args.includes('--in-memory');
const rom = new Uint8Array(readFileSync(romPath));

type Exports = {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  init(ptr: number, len: number): void;
  run_frame(): void;
  set_keys(mask: number): void;
  set_render(on: number): void;
  idle_permille(): number;
};

let mem: Uint8Array | null = null;
const wasm = readFileSync(join(import.meta.dirname, '..', 'src', 'nds', 'lockstep_nds.wasm'));
let reads = 0;
const { instance } = await WebAssembly.instantiate(wasm, {
  env: {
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
ex.set_render(render ? 1 : 0);
console.log(`${romPath}, ${frames} frames, render ${render ? 'on' : 'off'}, ROM ${inMemory ? 'in Wasm memory' : 'served by host'}, node ${process.version}`);
console.log(`Wasm memory after init: ${(ex.memory.buffer.byteLength / 1048576).toFixed(1)} MB`);

const START = 1 << 3;
const t0 = performance.now();
let last = t0;
for (let f = 0; f < frames; f++) {
  const press = (f >= 2000 && f < 2006) || (f >= 2300 && f < 2306);
  ex.set_keys(press ? START : 0);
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
