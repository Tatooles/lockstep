// The DS cartridge file system (NitroFS) and NARC archives, read straight out
// of the player's ROM.

const u16 = (b: Uint8Array, o: number) => b[o] | (b[o + 1] << 8);
const u32 = (b: Uint8Array, o: number) => (b[o] | (b[o + 1] << 8) | (b[o + 2] << 16) | (b[o + 3] << 24)) >>> 0;

export class NitroFs {
  readonly rom: Uint8Array;
  private readonly paths = new Map<string, number>();
  private readonly fat: number;

  constructor(rom: Uint8Array) {
    this.rom = rom;
    const fnt = u32(rom, 0x40);
    this.fat = u32(rom, 0x48);
    const walk = (dir: number, prefix: string, depth: number) => {
      if (depth > 16) return;
      const entry = fnt + (dir & 0xfff) * 8;
      let p = fnt + u32(rom, entry);
      let id = u16(rom, entry + 4);
      for (let guard = 0; guard < 65536; guard++) {
        const len = rom[p++];
        if (!len) break;
        const n = len & 0x7f;
        const name = String.fromCharCode(...rom.subarray(p, p + n));
        p += n;
        if (len & 0x80) {
          const sub = u16(rom, p);
          p += 2;
          walk(sub, `${prefix}${name}/`, depth + 1);
        } else {
          this.paths.set(prefix + name, id++);
        }
      }
    };
    walk(0xf000, '', 0);
  }

  has(path: string): boolean {
    return this.paths.has(path);
  }

  /** A file's bytes (a view into the ROM), or null if there's no such file. */
  file(path: string): Uint8Array | null {
    const id = this.paths.get(path);
    return id === undefined ? null : this.fileById(id);
  }

  fileById(id: number): Uint8Array {
    const start = u32(this.rom, this.fat + id * 8);
    const end = u32(this.rom, this.fat + id * 8 + 4);
    return this.rom.subarray(start, end);
  }

  private arm9Cache: Uint8Array | null = null;

  /** The ARM9 binary as it sits in RAM (HG/SS ship it BLZ-compressed). */
  arm9(): Uint8Array {
    if (this.arm9Cache) return this.arm9Cache;
    const off = u32(this.rom, 0x20);
    const bin = this.rom.subarray(off, off + u32(this.rom, 0x2c));
    const load = u32(this.rom, 0x28);
    // The SDK's module parameters sit just before the 0xDEC00621 2106C0DE marker; +0x14 is the compressed end.
    let out = bin;
    for (let o = 0; o + 8 <= Math.min(bin.length, 0x8000); o += 4) {
      if (u32(bin, o) === 0xdec00621 && u32(bin, o + 4) === 0x2106c0de) {
        const end = u32(bin, o - 0x1c + 0x14);
        if (end) out = blz(bin.subarray(0, end - load), bin.subarray(end - load));
        break;
      }
    }
    this.arm9Cache = out;
    return out;
  }

  narc(path: string): Narc | null {
    const f = this.file(path);
    return f ? new Narc(f) : null;
  }
}

/** Undo backwards LZ ("BLZ") compression of `packed`; `tail` is copied after it. */
export function blz(packed: Uint8Array, tail: Uint8Array = new Uint8Array(0)): Uint8Array {
  const n = packed.length;
  const extra = u32(packed, n - 4);
  if (!extra) return packed;
  const hdr = packed[n - 5];
  const enc = packed[n - 8] | (packed[n - 7] << 8) | (packed[n - 6] << 16);
  const out = new Uint8Array(n + extra + tail.length);
  out.set(packed.subarray(0, n));
  out.set(tail, n + extra);
  let src = n - hdr;
  let dst = n + extra;
  const stop = n - enc;
  while (src > stop) {
    let flags = packed[--src];
    for (let i = 0; i < 8 && src > stop; i++, flags <<= 1) {
      if (flags & 0x80) {
        const a = packed[--src];
        const b = packed[--src];
        const disp = (((a & 0x0f) << 8) | b) + 3;
        for (let len = (a >> 4) + 3; len > 0 && dst > 0; len--) {
          dst--;
          out[dst] = out[dst + disp];
        }
      } else {
        out[--dst] = packed[--src];
      }
    }
  }
  return out;
}

/** A NARC archive: numbered member files. */
export class Narc {
  private readonly data: Uint8Array;
  private readonly table: number;
  private readonly gmif: number;
  readonly count: number;

  constructor(data: Uint8Array) {
    if (String.fromCharCode(...data.subarray(0, 4)) !== 'NARC') throw new Error('not a NARC');
    this.data = data;
    const btaf = u16(data, 0x0c);
    this.count = u16(data, btaf + 8);
    this.table = btaf + 12;
    const btnf = btaf + u32(data, btaf + 4);
    this.gmif = btnf + u32(data, btnf + 4) + 8;
  }

  file(i: number): Uint8Array {
    if (i < 0 || i >= this.count) return new Uint8Array(0);
    const a = u32(this.data, this.table + i * 8);
    const b = u32(this.data, this.table + i * 8 + 4);
    return this.data.subarray(this.gmif + a, this.gmif + b);
  }
}
