// Assembles the DS JIT regression ROMs in tools/jit-roms-nds/ (with clang's
// ARM target) and checks each with tools/jit-check-nds.ts.
//   node tools/jit-roms-nds.ts
// NAME.s is the ARM9's program, loaded at and entered from 0x02000000; the
// ARM7 runs NAME7.s if there is one (from 0x03800000), else spins. The core
// boots them directly, without a BIOS or firmware.

import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { text } from './elf-text.ts';

const DIR = join(import.meta.dirname, 'jit-roms-nds');
const OUT = join(import.meta.dirname, 'out', 'jit-roms-nds');
mkdirSync(OUT, { recursive: true });

const ROMS = process.argv.length > 2 ? process.argv.slice(2) : ['wramcnt', 'tcm', 'xcpu', 'qadd'];

const ARM9_OFF = 0x200;
const ARM7_OFF = 0x4000;
const SPIN = new Uint8Array([0xfe, 0xff, 0xff, 0xea]); // b .

function assemble(src: string, arch: string): Uint8Array {
  const obj = join(OUT, `${src.replace(/\.s$/, '')}.o`);
  execFileSync('clang', ['-target', `${arch}-none-eabi`, '-c', join(DIR, src), '-o', obj]);
  return text(new Uint8Array(readFileSync(obj)));
}

let failed = 0;
for (const name of ROMS) {
  const arm9 = assemble(`${name}.s`, 'armv5te');
  const arm7 = existsSync(join(DIR, `${name}7.s`)) ? assemble(`${name}7.s`, 'armv4t') : SPIN;
  if (ARM9_OFF + arm9.length > ARM7_OFF) throw new Error(`${name}: ARM9 program too big`);
  const rom = new Uint8Array(ARM7_OFF + Math.max(arm7.length, 0x4000));
  const dv = new DataView(rom.buffer);
  for (const [at, v] of [
    [0x20, ARM9_OFF], [0x24, 0x0200_0000], [0x28, 0x0200_0000], [0x2c, arm9.length],
    [0x30, ARM7_OFF], [0x34, 0x0380_0000], [0x38, 0x0380_0000], [0x3c, arm7.length],
  ]) {
    dv.setUint32(at, v, true);
  }
  rom.set(arm9, ARM9_OFF);
  rom.set(arm7, ARM7_OFF);
  const path = join(OUT, `${name}.nds`);
  writeFileSync(path, rom);
  try {
    const out = execFileSync(
      'node',
      [join(import.meta.dirname, 'jit-check-nds.ts'), path, '--frames', '30', '--hot', '1', '--state-every', '1'],
      { encoding: 'utf8' },
    );
    const lines = out.trim().split('\n');
    console.log(`${name}: ${lines.slice(-4).join('\n  ')}`);
  } catch (e) {
    failed++;
    console.log(`${name}: FAILED\n${(e as { stdout?: string }).stdout ?? e}`);
  }
}
process.exit(failed ? 1 : 0);
