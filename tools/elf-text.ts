// The code of a clang-assembled ARM object, for the JIT regression ROMs.

/** The .text section of a 32-bit little-endian ELF object. */
export function text(elf: Uint8Array): Uint8Array {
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
