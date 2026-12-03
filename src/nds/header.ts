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

/**
 * The library key: a hash of the whole ROM, so ROM hacks and randomized ROMs
 * (which keep the header and size) get their own entry, save and states.
 * Playing reads the whole ROM into memory anyway, so hashing it costs no more.
 */
export async function ndsKeyFor(file: Blob): Promise<string> {
  const d = await crypto.subtle.digest('SHA-1', await file.arrayBuffer());
  return 'nds-' + Array.from(new Uint8Array(d).slice(0, 10), (b) => b.toString(16).padStart(2, '0')).join('');
}
