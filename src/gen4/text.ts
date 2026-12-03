// Gen 4 text: the 16-bit character set (Western games) and the encrypted
// message files in the ROM's message archive.

const TABLE = new Map<number, string>();
(() => {
  const put = (start: number, chars: string[]) => chars.forEach((c, i) => TABLE.set(start + i, c));
  put(0x0121, [...'0123456789']);
  put(0x012b, [...'ABCDEFGHIJKLMNOPQRSTUVWXYZ']);
  put(0x0145, [...'abcdefghijklmnopqrstuvwxyz']);
  put(0x015f, Array.from({ length: 64 }, (_, i) => String.fromCharCode(0xc0 + i)));
  put(0x019f, ['Œ', 'œ', 'Ş', 'ş', 'ª', 'º', 'er', 're', 'r', '₽', '¡', '¿', '!', '?', ',', '.', '…', '·', '/', '‘', '’', '“', '”', '„', '«', '»', '(', ')', '♂', '♀', '+', '-', '*', '#', '=', '&', '~', ':', ';']);
  put(0x01c6, [...'♠♣♥♦★◎○□△◇@♪%☀☁☂☃']);
  TABLE.set(0x01de, ' ');
  // The PK and MN glyphs ("PKMN Trainer").
  TABLE.set(0x01e0, 'PK');
  TABLE.set(0x01e1, 'MN');
  TABLE.set(0x01e8, '°');
  TABLE.set(0x01e9, '_');
  TABLE.set(0x0001, ' ');
  // Full-width digits and letters (Japanese names, some menus).
  put(0x00a2, [...'0123456789']);
  put(0x00ac, [...'ABCDEFGHIJKLMNOPQRSTUVWXYZ']);
  put(0x00c6, [...'abcdefghijklmnopqrstuvwxyz']);
})();

/** Decode 16-bit characters until 0xFFFF; control codes are dropped, line breaks become spaces. */
export function decodeChars(get: (i: number) => number, max: number): string {
  let s = '';
  for (let i = 0; i < max; i++) {
    const c = get(i);
    if (c === 0xffff) break;
    if (c === 0xfffe) {
      // Control code: type, argument count, arguments.
      const n = get(i + 2);
      i += 2 + n;
      continue;
    }
    if (c === 0xe000 || c === 0x25bc || c === 0x25bd) {
      s += ' ';
      continue;
    }
    if (c === 0xf100) {
      // 9-bit characters packed into the low 15 bits of each word (trainer names).
      let bits = 0;
      let acc = 0;
      for (let j = i + 1; j < max; j++) {
        acc |= (get(j) & 0x7fff) << bits;
        bits += 15;
        while (bits >= 9) {
          const ch = acc & 0x1ff;
          acc >>>= 9;
          bits -= 9;
          if (ch === 0x1ff) return s;
          s += TABLE.get(ch) ?? '';
        }
      }
      return s;
    }
    s += TABLE.get(c) ?? '';
  }
  return s;
}

/** A name in RAM or a Pokémon structure: little-endian 16-bit characters. */
export function decodeName(b: Uint8Array, off: number, maxChars: number): string {
  return decodeChars((i) => (off + i * 2 + 1 < b.length ? b[off + i * 2] | (b[off + i * 2 + 1] << 8) : 0xffff), maxChars).trim();
}

/** All strings in one message file. */
export function decodeMessages(f: Uint8Array): string[] {
  if (f.length < 4) return [];
  const count = f[0] | (f[1] << 8);
  const seed = f[2] | (f[3] << 8);
  const out: string[] = [];
  for (let i = 0; i < count; i++) {
    let key = (seed * 0x2fd * (i + 1)) & 0xffff;
    const k32 = (key | (key << 16)) >>> 0;
    const p = 4 + i * 8;
    const off = ((f[p] | (f[p + 1] << 8) | (f[p + 2] << 16) | (f[p + 3] << 24)) ^ k32) >>> 0;
    const len = ((f[p + 4] | (f[p + 5] << 8) | (f[p + 6] << 16) | (f[p + 7] << 24)) ^ k32) >>> 0;
    if (off + len * 2 > f.length) {
      out.push('');
      continue;
    }
    key = (0x91bd3 * (i + 1)) & 0xffff;
    const chars = new Uint16Array(len);
    for (let j = 0; j < len; j++) {
      chars[j] = (f[off + j * 2] | (f[off + j * 2 + 1] << 8)) ^ key;
      key = (key + 0x493d) & 0xffff;
    }
    out.push(decodeChars((j) => (j < len ? chars[j] : 0xffff), len).trim());
  }
  return out;
}
