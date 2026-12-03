// GBA core emulation speed, headless in Node (V8), uncapped.
//   node tools/bench-gba.ts <rom> [state] [frames] [--jit]
// With a state (see tools/gba-play.ts), it walks around the overworld; without
// one it measures from power-on.
import { existsSync, readFileSync } from 'node:fs';
import { bench, formatResult } from '../src/gba/bench.ts';
import { gba } from './gba.ts';

const jit = process.argv.includes('--jit');
const argv = process.argv.filter((a) => a !== '--jit' && a !== '--histo');
const romPath = argv[2];
if (!romPath) {
  console.error('usage: node tools/bench-gba.ts <rom> [state] [frames]');
  process.exit(1);
}
const statePath = argv[3] ?? romPath.replace(/\.gba$/, '.state');
const frames = Number(argv[4] ?? 3600);
const g = gba(new Uint8Array(readFileSync(romPath)));
const state = existsSync(statePath) ? new Uint8Array(readFileSync(statePath)) : null;
if (jit) g.x.set_jit(1);
const histo = process.argv.includes('--histo');
if (histo) g.x.jit_debug(13, 0);
console.log(`${romPath}${state ? ` from ${statePath}` : ' from power-on'}, node ${process.version}${jit ? ', JIT' : ''}`);
console.log(formatResult(await bench(g, state, frames)));
if (jit) {
  const st = (i: number) => g.x.jit_stat(i);
  console.log(
    `JIT: ${st(0)} regions (${(st(3) / 1048576).toFixed(1)} MB), ${st(4)} insns, ${st(5)} calls, ` +
      `${st(6)} interpreted steps (after RET_INTERP ${st(8)}, miss ${st(9)}, interpret-only ${st(10)}, pipe ${st(11)}), compile ${g.jit.compileMs.toFixed(0)} ms\n` +
      `cycles: ${((100 * st(12)) / (st(12) + st(13))).toFixed(1)}% compiled, ${(st(12) / st(5)).toFixed(1)} per call; ${st(14)} cache evictions, ${st(15)} size flushes`,
  );
}
if (histo) {
  for (const [cls, name] of [[0, 'interpreted steps'], [4, 'compiled calls']] as const) {
    console.log(`top ${name}:`);
    const p = g.x.jit_debug(14, cls) >>> 0;
    const v = new Uint32Array(g.x.memory.buffer, p, 48);
    for (let i = 0; i < 48; i += 2) if (v[i + 1]) console.log(`  ${(v[i] & ~1).toString(16)} ${v[i] & 1 ? 'T' : 'A'} ${v[i + 1]}`);
  }
}
