// Assembles the JIT regression ROMs in tools/jit-roms/ (with clang's ARM
// target) and checks each with tools/jit-check.ts.
//   node tools/jit-roms.ts
// Each source is a bare GBA ROM: code from 0x08000000, its first instruction a
// branch past the header area (the JIT doesn't compile the first 256 bytes).

import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { text } from './elf-text.ts';

const DIR = join(import.meta.dirname, 'jit-roms');
const OUT = join(import.meta.dirname, 'out', 'jit-roms');
mkdirSync(OUT, { recursive: true });

// ROM, extra jit-check flags.
const ROMS: [string, string[]][] = [
  ['waitcnt', []],
  ['selfmod', []],
  ['boundary', []],
  ['loop', ['--hook', '8000208']],
  ['blocks', []],
  ['blhalf', []],
  ['idlepatch', []],
  ['iofetch', []],
  ['idleline', ['--hook', '300003E']],
];

let failed = 0;
for (const [name, flags] of ROMS) {
  const obj = join(OUT, `${name}.o`);
  const rom = join(OUT, `${name}.gba`);
  execFileSync('clang', ['-target', 'armv4t-none-eabi', '-c', join(DIR, `${name}.s`), '-o', obj]);
  const code = text(new Uint8Array(readFileSync(obj)));
  const padded = new Uint8Array(Math.max(0x1000, code.length));
  padded.set(code);
  writeFileSync(rom, padded);
  try {
    const out = execFileSync(
      'node',
      [join(import.meta.dirname, 'jit-check.ts'), rom, '--frames', '30', '--hot', '1', '--verify', '4', ...flags],
      { encoding: 'utf8' },
    );
    console.log(`${name}: ${out.trim().split('\n').pop()}`);
  } catch (e) {
    failed++;
    console.log(`${name}: FAILED\n${(e as { stdout?: string }).stdout ?? e}`);
  }
}
process.exit(failed ? 1 : 0);
