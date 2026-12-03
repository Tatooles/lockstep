// Assembles the JIT regression ROMs in tools/jit-roms/ (with clang's ARM
// target) and checks each with tools/jit-check.ts.
//   node tools/jit-roms.ts
// Each source is a bare GBA ROM: code from 0x08000000, its first instruction a
// branch past the header area (the JIT doesn't compile the first 256 bytes).

import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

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

/** The .text section of a 32-bit little-endian ELF object. */
function text(elf: Uint8Array): Uint8Array {
  const dv = new DataView(elf.buffer, elf.byteOffset, elf.byteLength);
  const shoff = dv.getUint32(0x20, true);
  const shentsize = dv.getUint16(0x2e, true);
  const shnum = dv.getUint16(0x30, true);
  const shstrndx = dv.getUint16(0x32, true);
  const sec = (i: number) => {
    const o = shoff + i * shentsize;
    return { name: dv.getUint32(o, true), off: dv.getUint32(o + 16, true), size: dv.getUint32(o + 20, true) };
  };
  const strs = sec(shstrndx).off;
  for (let i = 0; i < shnum; i++) {
    const s = sec(i);
    let end = strs + s.name;
    while (elf[end]) end++;
    if (new TextDecoder().decode(elf.subarray(strs + s.name, end)) === '.text') return elf.slice(s.off, s.off + s.size);
  }
  throw new Error('no .text section');
}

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
