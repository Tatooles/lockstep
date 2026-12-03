import { describe, expect, it } from 'vitest';
import { calcDamage4, type Battler4, type Move4 } from './damage.ts';
import { EventDiffer, type Snapshot } from '../run/events.ts';
import { endlessRepel, Gen4Reader } from './reader.ts';
import { expForLevel, type Gen4Data } from './rom.ts';
import { decodeName } from './text.ts';

const NORMAL = 0;
const FLYING = 2;
const GROUND = 4;
const FIGHTING = 1;
const POISON = 3;
const GHOST = 7;
const WATER = 11;

// Characters: 'A' is 0x012B, 'a' 0x0145, 0xFFFF ends a name.
const encodeName = (s: string, max: number): number[] => {
  const out = [...s].map((c) => (c >= 'a' ? 0x0145 + c.charCodeAt(0) - 97 : 0x012b + c.charCodeAt(0) - 65));
  return [...out, ...Array(max - out.length).fill(0xffff)];
};

describe('Gen 4 text', () => {
  it('decodes a name and stops at the terminator', () => {
    const b = new Uint8Array(new Uint16Array([...encodeName('Totodile', 9), 0x012b]).buffer);
    expect(decodeName(b, 0, 11)).toBe('Totodile');
  });
});

describe('Gen 4 experience', () => {
  it('matches the growth formulas', () => {
    expect(expForLevel(0, 5)).toBe(125); // medium fast
    expect(expForLevel(3, 5)).toBe(135); // medium slow
    expect(expForLevel(4, 10)).toBe(800); // fast
    expect(expForLevel(5, 100)).toBe(1_250_000); // slow
    expect(expForLevel(1, 100)).toBe(600_000); // erratic
    expect(expForLevel(2, 100)).toBe(1_640_000); // fluctuating
  });
});

const mon = (patch: Partial<Battler4>): Battler4 => ({
  species: 1, level: 5, hp: 20, maxHp: 20, types: [NORMAL, NORMAL], atk: 10, def: 10, spe: 10, spa: 10, spd: 10,
  stages: [0, 0, 0, 0, 0, 0, 0, 0], ability: '', item: '', status: 0, ivs: 0, friendship: 70, ...patch,
});
const move = (name: string, type: number, power: number, category: number): Move4 => ({ id: 1, name, type, power, category });

describe('Gen 4 damage', () => {
  // Measured in HeartGold: a level 5 Totodile against a wild level 3 Hoothoot on
  // Route 29. Scratch took 6 HP twice; Tackle took 3.
  const totodile = mon({ species: 158, level: 5, hp: 21, maxHp: 21, types: [WATER, WATER], atk: 11, def: 12, spe: 10, spa: 9, spd: 10, ability: 'Torrent' });
  const hoothoot = mon({ species: 163, level: 3, hp: 17, maxHp: 17, types: [NORMAL, FLYING], atk: 6, def: 7, spe: 8, spa: 7, spd: 9, ability: 'Insomnia' });

  it('matches the game for a physical move', () => {
    const r = calcDamage4(move('Scratch', NORMAL, 40, 0), totodile, hoothoot);
    expect([r.min, r.max]).toEqual([5, 7]);
  });

  it('adds STAB', () => {
    const r = calcDamage4(move('Tackle', NORMAL, 35, 0), hoothoot, totodile);
    expect([r.min, r.max]).toEqual([3, 4]);
  });

  it('uses the special stats for special moves', () => {
    const strong = calcDamage4(move('Water Gun', WATER, 40, 1), { ...totodile, atk: 1, spa: 30 }, hoothoot);
    const weak = calcDamage4(move('Water Gun', WATER, 40, 1), { ...totodile, atk: 30, spa: 1 }, hoothoot);
    expect(strong.max).toBeGreaterThan(weak.max);
  });

  it('knows immunities, from types and abilities', () => {
    expect(calcDamage4(move('Tackle', NORMAL, 35, 0), totodile, mon({ types: [GHOST, GHOST] })).kind).toBe('immune');
    expect(calcDamage4(move('Mud-Slap', GROUND, 20, 1), totodile, mon({ ability: 'Levitate' })).kind).toBe('immune');
    expect(calcDamage4(move('Tackle', NORMAL, 35, 0), mon({ ability: 'Scrappy' }), mon({ types: [GHOST, GHOST] })).kind).toBe('damage');
  });

  it('Scrappy treats Ghost as neutral, not as Normal', () => {
    const scrappy = mon({ ability: 'Scrappy' });
    const kick = move('Brick Break', FIGHTING, 75, 0);
    const vsGhost = calcDamage4(kick, scrappy, mon({ types: [GHOST, GHOST] }));
    const vsNormal = calcDamage4(kick, scrappy, mon({ types: [NORMAL, NORMAL] }));
    const vsGengar = calcDamage4(kick, scrappy, mon({ types: [GHOST, POISON] }));
    expect(vsGhost.effectiveness).toBe(1);
    expect(vsNormal.effectiveness).toBe(2);
    expect(vsGengar.effectiveness).toBe(0.5);
  });

  it('halves Defense for Selfdestruct and Explosion', () => {
    const geodude = mon({ atk: 20 });
    const plain = calcDamage4(move('Strength', NORMAL, 200, 0), geodude, totodile);
    const boom = calcDamage4(move('Selfdestruct', NORMAL, 200, 0), geodude, totodile);
    expect(boom.max).toBeGreaterThan(plain.max * 1.8);
  });

  it('lets Mold Breaker ignore Heatproof', () => {
    const FIRE = 10;
    const flamethrower = move('Flamethrower', FIRE, 95, 1);
    const bronzor = mon({ ability: 'Heatproof' });
    const halved = calcDamage4(flamethrower, mon({ ability: 'Rock Head' }), bronzor);
    const full = calcDamage4(flamethrower, mon({ ability: 'Mold Breaker' }), bronzor);
    const noAbility = calcDamage4(flamethrower, mon({ ability: 'Mold Breaker' }), mon({}));
    expect(halved.max).toBeLessThan(full.max);
    expect(full).toEqual(noAbility);
  });

  it('gives fixed damage for Seismic Toss', () => {
    const r = calcDamage4(move('Seismic Toss', 1, 0, 0), totodile, hoothoot);
    expect([r.kind, r.min, r.max]).toEqual(['fixed', 5, 5]);
  });
});

// A Pokémon as the game stores it: four shuffled, encrypted 32-byte blocks,
// then (in the party) 100 bytes of battle stats encrypted with the personality.
function crypt(b: Uint8Array, seed: number) {
  let s = seed >>> 0;
  for (let i = 0; i + 1 < b.length; i += 2) {
    s = (Math.imul(s, 0x41c64e6d) + 0x6073) >>> 0;
    b[i] ^= (s >>> 16) & 0xff;
    b[i + 1] ^= s >>> 24;
  }
}

const ORDER_13 = 'CADB';

function encodeMon(pid: number, otId: number): Uint8Array {
  const blocks: Record<string, DataView> = {};
  const raw: Record<string, Uint8Array> = {};
  for (const k of 'ABCD') {
    raw[k] = new Uint8Array(32);
    blocks[k] = new DataView(raw[k].buffer);
  }
  blocks.A.setUint16(0, 158, true); // Totodile
  blocks.A.setUint16(2, 155, true); // item
  blocks.A.setUint32(4, otId, true);
  blocks.A.setUint32(8, 135, true);
  blocks.A.setUint8(0x0c, 71);
  blocks.A.setUint8(0x0d, 67); // Torrent
  blocks.B.setUint16(0, 10, true); // Scratch
  blocks.B.setUint16(2, 43, true); // Leer
  blocks.B.setUint8(8, 35);
  blocks.B.setUint8(9, 30);
  blocks.B.setUint32(0x10, 0x0a77e41c, true);
  encodeName('Gator', 11).forEach((c, i) => blocks.C.setUint16(i * 2, c, true));
  encodeName('Lyra', 8).forEach((c, i) => blocks.D.setUint16(i * 2, c, true));

  const b = new Uint8Array(236);
  const v = new DataView(b.buffer);
  v.setUint32(0, pid, true);
  const body = new Uint8Array(128);
  [...ORDER_13].forEach((k, i) => body.set(raw[k], i * 32));
  let sum = 0;
  for (let i = 0; i < 128; i += 2) sum = (sum + (body[i] | (body[i + 1] << 8))) & 0xffff;
  v.setUint16(6, sum, true);
  crypt(body, sum);
  b.set(body, 8);

  const st = new Uint8Array(100);
  const sv = new DataView(st.buffer);
  sv.setUint8(4, 5);
  sv.setUint16(6, 18, true);
  sv.setUint16(8, 21, true);
  [11, 12, 10, 9, 10].forEach((x, i) => sv.setUint16(10 + i * 2, x, true));
  crypt(st, pid);
  b.set(st, 136);
  return b;
}

const fakeData = (version: string) =>
  ({
    gameFamily: 'hgss',
    version,
    species: Object.assign([], { 158: { types: [WATER, WATER] } }),
    speciesName: () => 'Totodile',
    levelFor: () => 5,
    trainer: () => null,
  }) as unknown as Gen4Data;

describe('Gen 4 RAM reader', () => {
  // Block order 13 (C, A, D, B), so the shuffle matters.
  const pid = (13 << 13) | 0x1234;
  const otId = 0x0001_d431;

  it('decrypts a party Pokémon', () => {
    const m = new Gen4Reader(fakeData('heartgold')).decodeBytes(encodeMon(pid, otId), true);
    expect(m).not.toBe('bad');
    expect(m).toMatchObject({
      species: 158, nickname: 'Gator', otName: 'Lyra', otId, level: 5, hp: 18, maxHp: 21, item: 155, ability: 67, friendship: 71,
      moves: [10, 43, 0, 0], pp: [35, 30, 0, 0], exp: 135, stats: { atk: 11, def: 12, spd: 10, spc: 9, spdef: 10 },
    });
  });

  it('rejects a Pokémon whose checksum fails', () => {
    const b = encodeMon(pid, otId);
    b[20] ^= 1;
    expect(new Gen4Reader(fakeData('heartgold')).decodeBytes(b, true)).toBe('bad');
  });

  const at = (a: number) => a - 0x02000000;
  const save = 0x02200000;
  const general = save + 0xcff0;
  /** HeartGold-shaped RAM with the save pointer `shift` bytes from HeartGold's. */
  const hgRam = (shift: number) => {
    const ram = new Uint8Array(0x400000);
    const v = new DataView(ram.buffer);
    v.setUint32(at(0x0211186c + shift), save, true);
    encodeName('Lyra', 8).forEach((c, i) => v.setUint16(at(general + 0x64 + i * 2), c, true));
    v.setUint32(at(general + 0x64 + 0x14), 3000, true);
    v.setUint32(at(general + 0x90), 6, true);
    v.setUint32(at(general + 0x94), 1, true);
    ram.set(encodeMon(pid, otId), at(general + 0x98));
    v.setUint32(at(general + 0x1234), 33, true);
    return ram;
  };

  it('finds SoulSilver’s save pointer near HeartGold’s', () => {
    const ram = hgRam(0x24);
    const reader = new Gen4Reader(fakeData('soulsilver'));
    expect(reader.read(new Uint8Array(0x400000)).valid).toBe(false);
    const s = reader.read(ram);
    expect(s).toMatchObject({ valid: true, playerName: 'Lyra', money: 3000, mapId: 33, inBattle: 0 });
    expect(s.party.map((m) => m.nickname)).toEqual(['Gator']);
    // HeartGold itself trusts its measured address.
    expect(new Gen4Reader(fakeData('heartgold')).read(ram).valid).toBe(false);
  });
});

describe('Gen 4 Endless Repel', () => {
  it('keeps the counter up, leaves the next byte alone and clears only what it set', () => {
    const ram = new Uint8Array(0x400000);
    const v = new DataView(ram.buffer);
    const save = 0x02200000;
    const general = save + 0xcff0;
    v.setUint32(0x0211186c - 0x02000000, save, true);
    [0x012b, 0xffff].forEach((c, i) => v.setUint16(general + 0x64 + i * 2 - 0x02000000, c, true));
    v.setUint32(general + 0x90 - 0x02000000, 6, true);
    const counter = general + 0x6909; // odd: the high byte of a 16-bit word
    ram[counter - 1 - 0x02000000] = 0x5a;
    const poke16 = (a: number, x: number) => v.setUint16(a - 0x02000000, x, true);

    const { apply: repel, forget } = endlessRepel(new Gen4Reader(fakeData('heartgold')));
    repel(ram, poke16, false);
    expect(ram[counter - 0x02000000]).toBe(0);
    ram[counter - 0x02000000] = 30; // a Repel the player used
    repel(ram, poke16, false);
    expect(ram[counter - 0x02000000]).toBe(30);
    repel(ram, poke16, true);
    expect(ram[counter - 0x02000000]).toBe(250);
    expect(ram[counter - 1 - 0x02000000]).toBe(0x5a);
    repel(ram, poke16, false);
    expect(ram[counter - 0x02000000]).toBe(0);
    expect(ram[counter - 1 - 0x02000000]).toBe(0x5a);

    // A Max Repel the player used (over 200 steps) is never touched, even when toggled off.
    ram[counter - 0x02000000] = 240;
    repel(ram, poke16, true);
    repel(ram, poke16, false);
    expect(ram[counter - 0x02000000]).toBe(240);

    // After a state load the counter isn't ours: a restored Max Repel survives turning it off.
    ram[counter - 0x02000000] = 30;
    repel(ram, poke16, true);
    expect(ram[counter - 0x02000000]).toBe(250);
    ram[counter - 0x02000000] = 240; // the loaded state's Max Repel
    forget();
    repel(ram, poke16, false);
    expect(ram[counter - 0x02000000]).toBe(240);
  });
});

describe('Gen 4 badges', () => {
  it('reports Kanto badges (bits 8–15) in HeartGold/SoulSilver', () => {
    const base: Snapshot = {
      valid: true, mapId: 1, inBattle: 0, battleType: 0, badges: 0xff, playerName: 'Lyra', playerId: 1, money: 0,
      party: [], box: [], boxNum: 1, enemy: null, activeSlot: 0, activeHp: null, battleMon: null, playSeconds: 0, bag: {}, x: 0, y: 0,
    };
    const differ = new EventDiffer({ wildStartDelay: 1 });
    differ.update(base);
    const ev = differ.update({ ...base, badges: 0x1ff });
    expect(ev.filter((e) => e.type === 'badge')).toEqual([{ type: 'badge', index: 8 }]);
  });
});
