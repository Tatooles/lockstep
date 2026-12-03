import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { Nds } from './nds.ts';

/** A bare DS ROM whose two CPUs spin (`b .`), booted directly. */
function spinRom(): Uint8Array {
  const rom = new Uint8Array(0x1000);
  const dv = new DataView(rom.buffer);
  const spin = 0xeafffffe;
  for (const [at, off, ram] of [
    [0x20, 0x200, 0x0200_0000],
    [0x30, 0x400, 0x0380_0000],
  ]) {
    dv.setUint32(at, off, true);
    dv.setUint32(at + 4, ram, true);
    dv.setUint32(at + 8, ram, true);
    dv.setUint32(at + 12, 4, true);
    dv.setUint32(off, spin, true);
  }
  return rom;
}

describe('Nds', () => {
  it('keeps its memory views current when Wasm memory grows', () => {
    const module = new WebAssembly.Module(readFileSync(join(import.meta.dirname, 'lockstep_nds.wasm')));
    const nds = Nds.createSync(module, spinRom());
    nds.audio = false;
    nds.save.fill(0x5a);
    // Turning the JIT on allocates its code cache, which can grow Wasm
    // memory and detach views made before.
    nds.jitEnabled = true;
    const buf = nds.x.memory.buffer;
    expect(nds.save.buffer).toBe(buf);
    expect(nds.main.buffer).toBe(buf);
    expect(nds.save.length).toBeGreaterThan(0);
    expect(nds.save.every((b) => b === 0x5a)).toBe(true);
    nds.runFrame();
    expect(nds.save.buffer).toBe(nds.x.memory.buffer);
    // However memory grows (loading a state flushes compiled code, which
    // can allocate), the views follow it.
    (nds.x.memory as WebAssembly.Memory).grow(1);
    expect(nds.top.buffer).toBe(nds.x.memory.buffer);
    expect(nds.save.every((b) => b === 0x5a)).toBe(true);
  });
});
