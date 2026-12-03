// Nintendo DS cartridge header (first 0x200 bytes).

export interface NdsHeader {
  /** Up to 12 ASCII characters, e.g. "POKEMON PL". */
  title: string;
  /** Four-character game code, e.g. "CPUE". */
  code: string;
  version: number;
}

/** DS cartridges are at most 512 MB. */
export const NDS_MAX_ROM = 512 * 1024 * 1024;

function ascii(rom: Uint8Array, from: number, to: number): string {
  let s = '';
  for (let i = from; i < to; i++) {
    const c = rom[i];
    if (c < 0x20 || c > 0x7e) break;
    s += String.fromCharCode(c);
  }
  return s.trim();
}

/** CRC-16 (MODBUS polynomial) as used by the header checksum at 0x15E. */
export function crc16(data: Uint8Array, crc = 0xffff): number {
  for (const b of data) {
    crc ^= b;
    for (let i = 0; i < 8; i++) crc = crc & 1 ? (crc >>> 1) ^ 0xa001 : crc >>> 1;
  }
  return crc;
}

/** True if `head` (at least 0x160 bytes) is a DS header with a valid checksum. */
export function isNdsRom(head: Uint8Array): boolean {
  if (head.length < 0x160) return false;
  const want = head[0x15e] | (head[0x15f] << 8);
  return crc16(head.subarray(0, 0x15e)) === want;
}

export function parseNdsHeader(head: Uint8Array): NdsHeader {
  return { title: ascii(head, 0, 12), code: ascii(head, 12, 16), version: head[0x1e] };
}

/** Bytes hashed from each sampled region (the code binaries and file tables are hashed whole up to this). */
const KEY_REGION = 0x10000;
const KEY_SAMPLES = 64;
const KEY_SAMPLE = 0x1000;

/**
 * A stable library key. Hashing a whole 512 MB ROM is slow on phones, so this
 * hashes the header, the size, the start of both CPU binaries and the file
 * tables (which change when a patch resizes any file), and 64 slices spread
 * over the ROM, so ROM hacks that keep the header still get their own key.
 */
export async function ndsKeyFor(file: Blob, head: Uint8Array): Promise<string> {
  const dv = new DataView(head.buffer, head.byteOffset, head.byteLength);
  const ranges: [number, number][] = [];
  // ARM9, ARM7, file name table, file allocation table: (offset, size) pairs.
  for (const at of [0x20, 0x30, 0x40, 0x48]) {
    const off = dv.getUint32(at, true);
    const len = dv.getUint32(at + (at < 0x40 ? 0x0c : 4), true);
    if (off < file.size) ranges.push([off, Math.min(len, KEY_REGION)]);
  }
  for (let i = 0; i < KEY_SAMPLES; i++) ranges.push([Math.floor((file.size * i) / KEY_SAMPLES), KEY_SAMPLE]);
  const parts = await Promise.all(ranges.map(([o, n]) => file.slice(o, o + n).arrayBuffer()));
  const total = 0x164 + parts.reduce((n, p) => n + p.byteLength, 0);
  const buf = new Uint8Array(total);
  buf.set(head.subarray(0, 0x160));
  new DataView(buf.buffer).setUint32(0x160, file.size, true);
  let o = 0x164;
  for (const p of parts) {
    buf.set(new Uint8Array(p), o);
    o += p.byteLength;
  }
  const d = await crypto.subtle.digest('SHA-1', buf);
  return 'nds-' + Array.from(new Uint8Array(d).slice(0, 10), (b) => b.toString(16).padStart(2, '0')).join('');
}
