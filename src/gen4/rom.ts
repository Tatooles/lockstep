// Reads Gen 4 game data (species, moves, items, trainers, place names, wild
// Pokémon) straight out of the player's own ROM: NitroFS archives and the
// encrypted message files.

import type { BattleInfo, WildSection, WildSlot } from '../run/battle.ts';
import type { Dex, DexMove } from '../run/dex.ts';
import type { Snapshot } from '../run/events.ts';
import type { Milestone } from '../run/milestones.ts';
import type { Rules, Run } from '../run/types.ts';
import { gen4Battle } from './battle.ts';
import { NitroFs, type Narc } from './nitro.ts';
import { decodeMessages } from './text.ts';

export type Gen4Version = 'diamond' | 'pearl' | 'platinum' | 'heartgold' | 'soulsilver';
export type Gen4Family = 'dp' | 'pt' | 'hgss';

/** English (US) game codes. */
const GAMES: Record<string, { version: Gen4Version; family: Gen4Family }> = {
  ADAE: { version: 'diamond', family: 'dp' },
  APAE: { version: 'pearl', family: 'dp' },
  CPUE: { version: 'platinum', family: 'pt' },
  IPKE: { version: 'heartgold', family: 'hgss' },
  IPGE: { version: 'soulsilver', family: 'hgss' },
};

export interface Gen4Game {
  version: Gen4Version;
  family: Gen4Family;
}

/** The English Gen 4 Pokémon game this ROM is, or null. */
export function detectGen4(rom: Uint8Array): Gen4Game | null {
  if (rom.length < 0x200) return null;
  return GAMES[String.fromCharCode(rom[0x0c], rom[0x0d], rom[0x0e], rom[0x0f])] ?? null;
}

/** Where each family keeps its data. Message files are found by content when the index is off. */
const PATHS: Record<Gen4Family, {
  msg: string;
  personal: string;
  evo: string;
  moves: string;
  trdata: string;
  trpoke: string;
  enc: Partial<Record<Gen4Version, string>>;
  text: { items: number; species: number; locations: number; abilities: number; trainerNames: number; trainerClasses: number; moves: number };
}> = {
  dp: {
    msg: 'msgdata/msg.narc',
    personal: 'poketool/personal/personal.narc',
    evo: 'poketool/personal/evo.narc',
    moves: 'poketool/waza/waza_tbl.narc',
    trdata: 'poketool/trainer/trdata.narc',
    trpoke: 'poketool/trainer/trpoke.narc',
    enc: { diamond: 'fielddata/encountdata/d_enc_data.narc', pearl: 'fielddata/encountdata/p_enc_data.narc' },
    text: { items: 344, species: 362, locations: 382, abilities: 552, trainerNames: 559, trainerClasses: 560, moves: 588 },
  },
  pt: {
    msg: 'msgdata/pl_msg.narc',
    personal: 'poketool/personal/pl_personal.narc',
    evo: 'poketool/personal/evo.narc',
    moves: 'poketool/waza/pl_waza_tbl.narc',
    trdata: 'poketool/trainer/trdata.narc',
    trpoke: 'poketool/trainer/trpoke.narc',
    enc: { platinum: 'fielddata/encountdata/pl_enc_data.narc' },
    text: { items: 392, species: 412, locations: 433, abilities: 610, trainerNames: 618, trainerClasses: 619, moves: 647 },
  },
  hgss: {
    msg: 'a/0/2/7',
    personal: 'a/0/0/2',
    evo: 'a/0/3/4',
    moves: 'a/0/1/1',
    trdata: 'a/0/5/5',
    trpoke: 'a/0/5/6',
    enc: { heartgold: 'a/0/3/7', soulsilver: 'a/1/3/6' },
    text: { items: 222, species: 237, locations: 279, abilities: 720, trainerNames: 729, trainerClasses: 730, moves: 750 },
  },
};

export const TYPE_NAMES = [
  'Normal', 'Fighting', 'Flying', 'Poison', 'Ground', 'Rock', 'Bug', 'Ghost', 'Steel', '???',
  'Fire', 'Water', 'Grass', 'Electric', 'Psychic', 'Ice', 'Dragon', 'Dark',
];
const TYPE_COLORS = [
  '#a8a77a', '#c22e28', '#a98ff3', '#a33ea1', '#e2bf65', '#b6a136', '#a6b91a', '#735797', '#b7b7ce', '#68a090',
  '#ee8130', '#6390f0', '#7ac74c', '#f7d02c', '#f95587', '#96d9d6', '#6f35fc', '#705746',
];

const BADGES: Record<Gen4Family, string[]> = {
  dp: ['Coal', 'Forest', 'Cobble', 'Fen', 'Relic', 'Mine', 'Icicle', 'Beacon'],
  pt: ['Coal', 'Forest', 'Cobble', 'Fen', 'Relic', 'Mine', 'Icicle', 'Beacon'],
  hgss: ['Zephyr', 'Hive', 'Plain', 'Fog', 'Storm', 'Mineral', 'Glacier', 'Rising', 'Boulder', 'Cascade', 'Thunder', 'Rainbow', 'Soul', 'Marsh', 'Volcano', 'Earth'],
};

// Battle type flags (pokeplatinum include/constants/battle.h; HG/SS match).
export const BATTLE_TYPE = {
  TRAINER: 1 << 0,
  DOUBLES: 1 << 1,
  LINK: 1 << 2,
  SAFARI: 1 << 5,
  FRONTIER: 1 << 7,
  PAL_PARK: 1 << 9,
  CATCH_TUTORIAL: 1 << 10,
} as const;

/** Poké Balls: Master … Cherish, plus HG/SS's Apricorn balls (Park Ball aside). */
const SAFARI_BALL = 5;
const isBallItem = (id: number) => (id >= 1 && id <= 16) || (id >= 492 && id <= 499);

export interface Gen4Move extends DexMove {
  id: number;
  effect: number;
  /** 0 physical, 1 special, 2 status. */
  category: number;
  power: number;
  accuracy: number;
  priority: number;
}

export interface Species {
  index: number;
  name: string;
  types: [number, number];
  base: { hp: number; atk: number; def: number; spe: number; spa: number; spd: number };
  growth: number;
  catchRate: number;
  abilities: [number, number];
  family: number;
}

export interface TrainerInfo {
  cls: number;
  name: string;
  party: { level: number; species: number }[];
  double: boolean;
}

export interface WildGroup {
  kind: 'land' | 'morning' | 'day' | 'night' | 'water' | 'rock' | 'old' | 'good' | 'super';
  rate: number;
  slots: WildSlot[];
}

const LAND_CHANCES = [20, 20, 10, 10, 10, 10, 5, 5, 4, 4, 1, 1];
const WATER_CHANCES = [60, 30, 5, 4, 1];
const ROD_CHANCES: Record<Gen4Family, Record<'old' | 'good' | 'super', number[]>> = {
  dp: { old: [60, 30, 5, 4, 1], good: [40, 40, 15, 4, 1], super: [40, 40, 15, 4, 1] },
  pt: { old: [60, 30, 5, 4, 1], good: [40, 40, 15, 4, 1], super: [40, 40, 15, 4, 1] },
  hgss: { old: [40, 40, 15, 4, 1], good: [40, 40, 15, 4, 1], super: [40, 40, 15, 4, 1] },
};
const WILD_TITLES: Record<WildGroup['kind'], string> = {
  land: 'Grass and caves',
  morning: 'Grass, morning',
  day: 'Grass, daytime',
  night: 'Grass, night',
  water: 'Surfing',
  rock: 'Rock Smash',
  old: 'Old Rod',
  good: 'Good Rod',
  super: 'Super Rod',
};

interface MilestoneDef {
  cls: string;
  /** As the trainer data spells it. */
  name: string;
  badgeBit: number | null;
  label?: string;
}

const SINNOH_LEAGUE: MilestoneDef[] = [
  { cls: 'Elite Four', name: 'Aaron', badgeBit: null },
  { cls: 'Elite Four', name: 'Bertha', badgeBit: null },
  { cls: 'Elite Four', name: 'Flint', badgeBit: null },
  { cls: 'Elite Four', name: 'Lucian', badgeBit: null },
  { cls: 'Champion', name: 'Cynthia', badgeBit: null },
];
const MILESTONES: Record<Gen4Family, MilestoneDef[]> = {
  dp: [
    { cls: 'Leader', name: 'Roark', badgeBit: 0 },
    { cls: 'Leader', name: 'Gardenia', badgeBit: 1 },
    { cls: 'Leader', name: 'Maylene', badgeBit: 2 },
    { cls: 'Leader', name: 'Wake', badgeBit: 3, label: 'Crasher Wake' },
    { cls: 'Leader', name: 'Fantina', badgeBit: 4 },
    { cls: 'Leader', name: 'Byron', badgeBit: 5 },
    { cls: 'Leader', name: 'Candice', badgeBit: 6 },
    { cls: 'Leader', name: 'Volkner', badgeBit: 7 },
    ...SINNOH_LEAGUE,
  ],
  // Platinum moves Fantina to third; her badge keeps its bit.
  pt: [
    { cls: 'Leader', name: 'Roark', badgeBit: 0 },
    { cls: 'Leader', name: 'Gardenia', badgeBit: 1 },
    { cls: 'Leader', name: 'Fantina', badgeBit: 4 },
    { cls: 'Leader', name: 'Maylene', badgeBit: 2 },
    { cls: 'Leader', name: 'Wake', badgeBit: 3, label: 'Crasher Wake' },
    { cls: 'Leader', name: 'Byron', badgeBit: 5 },
    { cls: 'Leader', name: 'Candice', badgeBit: 6 },
    { cls: 'Leader', name: 'Volkner', badgeBit: 7 },
    ...SINNOH_LEAGUE,
  ],
  hgss: [
    { cls: 'Leader', name: 'Falkner', badgeBit: 0 },
    { cls: 'Leader', name: 'Bugsy', badgeBit: 1 },
    { cls: 'Leader', name: 'Whitney', badgeBit: 2 },
    { cls: 'Leader', name: 'Morty', badgeBit: 3 },
    { cls: 'Leader', name: 'Chuck', badgeBit: 4 },
    { cls: 'Leader', name: 'Jasmine', badgeBit: 5 },
    { cls: 'Leader', name: 'Pryce', badgeBit: 6 },
    { cls: 'Leader', name: 'Clair', badgeBit: 7 },
    { cls: 'Elite Four', name: 'Will', badgeBit: null },
    { cls: 'Elite Four', name: 'Koga', badgeBit: null },
    { cls: 'Elite Four', name: 'Bruno', badgeBit: null },
    { cls: 'Elite Four', name: 'Karen', badgeBit: null },
    { cls: 'Champion', name: 'Lance', badgeBit: null },
  ],
};

export const SPECIES_COUNT = 494;
const u16 = (b: Uint8Array, o: number) => (o + 1 < b.length ? b[o] | (b[o + 1] << 8) : 0);
const u32 = (b: Uint8Array, o: number) => (o + 3 < b.length ? (b[o] | (b[o + 1] << 8) | (b[o + 2] << 16) | (b[o + 3] << 24)) >>> 0 : 0);

const KEEP = new Set(['TV', 'HM', 'TM', 'PP', 'HP', 'SS', 'S.S.', 'II', 'UFO', 'PC']);

/** "BULBASAUR" → "Bulbasaur", "MR. MIME" → "Mr. Mime"; mixed-case text is left alone. */
export function titleCase(s: string): string {
  if (/[a-z]/.test(s)) return s;
  return s
    .split(' ')
    .map((w) => (KEEP.has(w) ? w : w.split('-').map((p) => (p ? p[0] + p.slice(1).toLowerCase() : p)).join('-')))
    .join(' ');
}

/** Experience needed to reach a level at a growth rate (the same formulas as Gen 3). */
export function expForLevel(growth: number, n: number): number {
  if (n <= 1) return 0;
  const n3 = n * n * n;
  switch (growth) {
    case 1: // erratic
      if (n <= 50) return Math.floor((n3 * (100 - n)) / 50);
      if (n <= 68) return Math.floor((n3 * (150 - n)) / 100);
      if (n <= 98) return Math.floor((n3 * Math.floor((1911 - 10 * n) / 3)) / 500);
      return Math.floor((n3 * (160 - n)) / 100);
    case 2: // fluctuating
      if (n <= 15) return Math.floor((n3 * (Math.floor((n + 1) / 3) + 24)) / 50);
      if (n <= 36) return Math.floor((n3 * (n + 14)) / 50);
      return Math.floor((n3 * (Math.floor(n / 2) + 32)) / 50);
    case 3: // medium slow
      return Math.floor((6 * n3) / 5) - 15 * n * n + 100 * n - 140;
    case 4: // fast
      return Math.floor((4 * n3) / 5);
    case 5: // slow
      return Math.floor((5 * n3) / 4);
    default: // medium fast
      return n3;
  }
}

export class Gen4Data implements Dex {
  readonly gen = 4 as const;
  readonly version: Gen4Version;
  readonly gameFamily: Gen4Family;
  readonly fs: NitroFs;
  readonly species: Species[] = [];
  readonly moves: Gen4Move[] = [];
  readonly items: string[];
  readonly abilities: string[];
  readonly trainerClasses: string[];
  private readonly trainerNames: string[];
  private readonly trdata: Narc | null;
  private readonly trpoke: Narc | null;
  private readonly locations: string[];
  /** Per map: location name index and wild data id (-1 for none). */
  private readonly maps: { loc: number; wild: number }[] = [];
  private readonly enc: Narc | null;
  private readonly wildCache = new Map<string, WildGroup[]>();
  private wildAreasCache: Set<string> | null = null;

  constructor(rom: Uint8Array, game: Gen4Game) {
    this.version = game.version;
    this.gameFamily = game.family;
    this.fs = new NitroFs(rom);
    const p = PATHS[game.family];
    const msg = this.fs.narc(p.msg);
    if (!msg) throw new Error('No message archive');
    const text = (idx: number, ok: (t: string[]) => boolean): string[] => {
      const t = decodeMessages(msg.file(idx));
      if (ok(t)) return t;
      // The index differs in this release: find the file by its contents.
      for (let i = 0; i < msg.count; i++) {
        const c = decodeMessages(msg.file(i));
        if (ok(c)) return c;
      }
      return t;
    };
    const is = (t: string[], i: number, want: string) => (t[i] ?? '').toLowerCase() === want.toLowerCase();
    const speciesNames = text(p.text.species, (t) => is(t, 1, 'Bulbasaur') && is(t, 493, 'Arceus'));
    const moveNames = text(p.text.moves, (t) => is(t, 1, 'Pound') && is(t, 33, 'Tackle'));
    this.items = text(p.text.items, (t) => is(t, 1, 'Master Ball') && is(t, 4, 'Poké Ball'));
    this.abilities = text(p.text.abilities, (t) => is(t, 1, 'Stench') && is(t, 65, 'Overgrow'));
    this.locations = text(p.text.locations, (t) => is(t, 0, 'Mystery Zone') && t.length > 100);
    this.trainerClasses = text(p.text.trainerClasses, (t) => t.some((c) => c === 'Leader') && t.some((c) => c === 'Elite Four'));
    this.trainerNames = text(p.text.trainerNames, (t) => t.includes(MILESTONES[game.family][0].name) && t.length > 400);
    this.trdata = this.fs.narc(p.trdata);
    this.trpoke = this.fs.narc(p.trpoke);
    const encPath = p.enc[game.version];
    this.enc = encPath ? this.fs.narc(encPath) : null;
    this.readSpecies(speciesNames, p.personal, p.evo);
    this.readMoves(moveNames, p.moves);
    this.readMaps();
  }

  private readSpecies(names: string[], personalPath: string, evoPath: string): void {
    const personal = this.fs.narc(personalPath);
    const evo = this.fs.narc(evoPath);
    const evolvesFrom = new Map<number, number>();
    for (let i = 1; evo && i < SPECIES_COUNT; i++) {
      const f = evo.file(i);
      for (let e = 0; e < 7; e++) {
        const method = u16(f, e * 6);
        const to = u16(f, e * 6 + 4);
        if (method && to && to < SPECIES_COUNT && !evolvesFrom.has(to)) evolvesFrom.set(to, i);
      }
    }
    for (let i = 0; i < SPECIES_COUNT; i++) {
      const b = personal?.file(i) ?? new Uint8Array(44);
      let root = i;
      for (let guard = 0; guard < 4 && evolvesFrom.has(root); guard++) root = evolvesFrom.get(root)!;
      this.species.push({
        index: i,
        name: titleCase(names[i] ?? ''),
        types: [b[6], b[7]],
        base: { hp: b[0], atk: b[1], def: b[2], spe: b[3], spa: b[4], spd: b[5] },
        catchRate: b[8],
        growth: b[19],
        abilities: [b[22], b[23]],
        family: root,
      });
    }
  }

  private readMoves(names: string[], path: string): void {
    const narc = this.fs.narc(path);
    const count = Math.min(names.length, narc?.count ?? 0);
    for (let i = 0; i < count; i++) {
      const f = narc!.file(i);
      this.moves.push({
        id: i,
        name: names[i] ?? '',
        effect: u16(f, 0),
        category: f[2],
        power: f[3],
        type: f[4],
        accuracy: f[5],
        pp: f[6],
        priority: (f[10] << 24) >> 24,
      });
    }
  }

  /** The map header table in ARM9: 24-byte entries, found by their music ids (1000–1299). */
  private readMaps(): void {
    const a = this.fs.arm9();
    const hgss = this.gameFamily === 'hgss';
    const music = (o: number) => {
      const m1 = u16(a, o + 10);
      const m2 = u16(a, o + 12);
      return m1 >= 1000 && m1 < 1300 && m2 >= 1000 && m2 < 1300;
    };
    let best = -1;
    let bestLen = 0;
    for (let start = 0; start + 24 <= a.length; start += 2) {
      if (!music(start)) continue;
      if (best >= 0 && start < best + bestLen * 24 && (start - best) % 24 === 0) continue;
      let n = 0;
      while (start + (n + 1) * 24 <= a.length && music(start + n * 24)) n++;
      if (n > bestLen) {
        best = start;
        bestLen = n;
      }
    }
    if (best < 0 || bestLen < 100) return;
    // HG/SS entries put the music two bytes later (the wild id is a byte at the start).
    const table = hgss ? best - 2 : best;
    for (let m = 0; m < bestLen; m++) {
      const o = table + m * 24;
      const wild = hgss ? (a[o] === 0xff ? -1 : a[o]) : u16(a, o + 14) === 0xffff ? -1 : u16(a, o + 14);
      this.maps.push({ loc: a[o + 18], wild });
    }
  }

  get mapCount(): number {
    return this.maps.length;
  }

  /** Level for an amount of experience (box Pokémon don't store their level). */
  levelFor(species: number, exp: number): number {
    const growth = this.species[species]?.growth ?? 0;
    let lv = 1;
    while (lv < 100 && expForLevel(growth, lv + 1) <= exp) lv++;
    return lv;
  }

  /** A trainer's class, name and party (species and levels). */
  trainer(id: number): TrainerInfo | null {
    if (!this.trdata || !this.trpoke || id <= 0 || id >= this.trdata.count) return null;
    const d = this.trdata.file(id);
    if (d.length < 20) return null;
    const flags = d[0];
    const size = Math.min(6, d[3]);
    const p = this.trpoke.file(id);
    const stride = 6 + (flags & 2 ? 2 : 0) + (flags & 1 ? 8 : 0) + (this.gameFamily === 'dp' ? 0 : 2);
    const party: { level: number; species: number }[] = [];
    for (let i = 0; i < size && (i + 1) * stride <= p.length; i++) {
      party.push({ level: u16(p, i * stride + 2), species: u16(p, i * stride + 4) & 0x3ff });
    }
    return { cls: d[1], name: this.trainerNames[id] ?? '', party, double: (u32(d, 16) & 2) !== 0 };
  }

  readMilestones(): Milestone[] {
    const defs = MILESTONES[this.gameFamily];
    const found = new Map<MilestoneDef, { level: number; species: number }[]>();
    const count = this.trdata?.count ?? 0;
    for (let id = 1; id < count; id++) {
      const name = this.trainerNames[id];
      const d = defs.find((m) => m.name === name && !found.has(m));
      if (!d) continue;
      const t = this.trainer(id);
      // The first match is the original fight (rematches come later).
      if (t && this.trainerClasses[t.cls] === d.cls) found.set(d, t.party);
    }
    const ace = (team: { level: number }[]) => team.reduce((m, t) => Math.max(m, t.level), 0);
    return defs.map((d) => {
      const team = found.get(d) ?? [];
      const name = d.label ?? d.name;
      return { id: name.toLowerCase().replace(/\W+/g, '-'), name, badgeBit: d.badgeBit, team, ace: ace(team) };
    });
  }

  abilityName(id: number): string {
    return this.abilities[id] ?? '';
  }

  /** The wild Pokémon on one map, by encounter kind. */
  mapWild(mapId: number): WildGroup[] {
    const wild = this.maps[mapId]?.wild ?? -1;
    if (wild < 0 || !this.enc) return [];
    const f = this.enc.file(wild);
    return this.gameFamily === 'hgss' ? this.hgssWild(f) : this.dpptWild(f);
  }

  private group(kind: WildGroup['kind'], rate: number, mons: { species: number; min: number; max: number }[], chances: number[]): WildGroup | null {
    const slots = new Map<number, WildSlot>();
    mons.forEach((m, i) => {
      if (!m.species || m.species >= SPECIES_COUNT) return;
      const e = slots.get(m.species) ?? { species: m.species, min: m.min, max: m.max, chance: 0 };
      e.min = Math.min(e.min, m.min);
      e.max = Math.max(e.max, m.max);
      e.chance += chances[i] / 100;
      slots.set(m.species, e);
    });
    return slots.size ? { kind, rate, slots: [...slots.values()] } : null;
  }

  private dpptWild(f: Uint8Array): WildGroup[] {
    if (f.length < 0x1a8) return [];
    const out: (WildGroup | null)[] = [];
    const grassRate = u32(f, 0);
    if (grassRate) {
      const land = Array.from({ length: 12 }, (_, i) => ({ species: u32(f, 8 + i * 8), min: u32(f, 4 + i * 8), max: u32(f, 4 + i * 8) }));
      out.push(this.group('land', grassRate, land, LAND_CHANCES));
      // Daytime and night replace the third and fourth slots.
      const swap = (at: number) => land.map((m, i) => (i === 2 || i === 3 ? { ...m, species: u32(f, at + (i - 2) * 4) } : m));
      const day = swap(0x6c);
      const night = swap(0x74);
      const differs = (t: typeof land) => t.some((m, i) => m.species !== land[i].species);
      if (differs(day)) out.push(this.group('day', grassRate, day.slice(2, 4), [10, 10]));
      if (differs(night)) out.push(this.group('night', grassRate, night.slice(2, 4), [10, 10]));
    }
    const water = (at: number, kind: WildGroup['kind'], chances: number[]) => {
      const rate = u32(f, at);
      if (!rate) return;
      const mons = Array.from({ length: 5 }, (_, i) => {
        const o = at + 4 + i * 8;
        return { species: u32(f, o + 4), min: Math.min(f[o], f[o + 1]), max: Math.max(f[o], f[o + 1]) };
      });
      out.push(this.group(kind, rate, mons, chances));
    };
    const rods = ROD_CHANCES[this.gameFamily];
    water(0xcc, 'water', WATER_CHANCES);
    water(0x124, 'old', rods.old);
    water(0x150, 'good', rods.good);
    water(0x17c, 'super', rods.super);
    return out.filter((g): g is WildGroup => !!g);
  }

  private hgssWild(f: Uint8Array): WildGroup[] {
    if (f.length < 196) return [];
    const out: (WildGroup | null)[] = [];
    const [walk, surf, smash, old, good, sup] = f;
    if (walk) {
      const levels = Array.from({ length: 12 }, (_, i) => f[8 + i]);
      const at = (base: number) => levels.map((lv, i) => ({ species: u16(f, base + i * 2), min: lv, max: lv }));
      // Morning, day and night tables; the day one is listed as the main table.
      const day = at(44);
      out.push(this.group('land', walk, day, LAND_CHANCES));
      const morning = at(20);
      if (morning.some((m, i) => m.species !== day[i].species)) out.push(this.group('morning', walk, morning, LAND_CHANCES));
      const night = at(68);
      if (night.some((m, i) => m.species !== day[i].species)) out.push(this.group('night', walk, night, LAND_CHANCES));
    }
    const list = (base: number, n: number) =>
      Array.from({ length: n }, (_, i) => ({ species: u16(f, base + i * 4 + 2), min: Math.min(f[base + i * 4], f[base + i * 4 + 1]), max: Math.max(f[base + i * 4], f[base + i * 4 + 1]) }));
    const rods = ROD_CHANCES.hgss;
    if (surf) out.push(this.group('water', surf, list(100, 5), WATER_CHANCES));
    if (smash) out.push(this.group('rock', smash, list(120, 2), [90, 10]));
    if (old) out.push(this.group('old', old, list(128, 5), rods.old));
    if (good) out.push(this.group('good', good, list(148, 5), rods.good));
    if (sup) out.push(this.group('super', sup, list(168, 5), rods.super));
    return out.filter((g): g is WildGroup => !!g);
  }

  /** Wild Pokémon across every map of an area, merged per kind (a species' chance is its average over those maps). */
  wildArea(area: string): WildGroup[] {
    const hit = this.wildCache.get(area);
    if (hit) return hit;
    const byKind = new Map<WildGroup['kind'], WildGroup[]>();
    const seen = new Set<number>();
    this.maps.forEach((m, id) => {
      if (m.wild < 0 || seen.has(m.wild) || this.areaOf(id) !== area) return;
      // Several maps can share one table; count it once.
      seen.add(m.wild);
      for (const g of this.mapWild(id)) byKind.set(g.kind, [...(byKind.get(g.kind) ?? []), g]);
    });
    const out: WildGroup[] = [];
    for (const kind of ['land', 'morning', 'day', 'night', 'water', 'rock', 'old', 'good', 'super'] as const) {
      const groups = byKind.get(kind);
      if (!groups) continue;
      const slots = new Map<number, WildSlot>();
      for (const g of groups) {
        for (const s of g.slots) {
          const e = slots.get(s.species) ?? { species: s.species, min: s.min, max: s.max, chance: 0 };
          e.min = Math.min(e.min, s.min);
          e.max = Math.max(e.max, s.max);
          e.chance += s.chance / groups.length;
          slots.set(s.species, e);
        }
      }
      out.push({ kind, rate: Math.max(...groups.map((g) => g.rate)), slots: [...slots.values()] });
    }
    this.wildCache.set(area, out);
    return out;
  }

  // ---- Dex ----
  speciesName(species: number): string {
    return this.species[species]?.name || `#${species}`;
  }

  family(species: number): number | undefined {
    return species > 0 && species < SPECIES_COUNT ? this.species[species].family : undefined;
  }

  xpProgress(species: number, level: number, exp: number) {
    const sp = this.species[species];
    if (!sp || species === 0) return undefined;
    if (level >= 100) return null;
    const lo = expForLevel(sp.growth, level);
    const hi = expForLevel(sp.growth, level + 1);
    const span = Math.max(1, hi - lo);
    return { into: Math.min(span, Math.max(0, exp - lo)), span, toNext: Math.max(0, hi - exp) };
  }

  typeName(type: number): string {
    return TYPE_NAMES[type] ?? `Type ${type}`;
  }

  typeColor(type: number): string | undefined {
    return TYPE_COLORS[type];
  }

  move(id: number): DexMove | undefined {
    return id > 0 ? this.moves[id] : undefined;
  }

  trainerClassName(cls: number): string | undefined {
    return this.trainerClasses[cls] || undefined;
  }

  itemName(id: number): string | undefined {
    return (id > 0 && this.items[id]) || undefined;
  }

  areaOf(mapId: number): string {
    return this.mapName(mapId);
  }

  mapName(mapId: number): string {
    const m = this.maps[mapId];
    return (m && this.locations[m.loc]) || `Map ${mapId}`;
  }

  areaHasWild(area: string): boolean {
    if (!this.wildAreasCache) {
      this.wildAreasCache = new Set();
      this.maps.forEach((m, id) => {
        if (m.wild >= 0 && this.mapWild(id).length) this.wildAreasCache!.add(this.areaOf(id));
      });
    }
    return this.wildAreasCache.has(area);
  }

  isStarter(_mapId: number, run: Run): boolean {
    // The first Pokémon a fresh run sees is the starter.
    return Object.keys(run.mons).length === 0;
  }

  badgeName(index: number): string {
    return BADGES[this.gameFamily][index] ?? `Badge ${index + 1}`;
  }

  hasPokeBalls(bag: Record<number, number>): boolean {
    for (const k of Object.keys(bag)) {
      const id = Number(k);
      if (isBallItem(id) && id !== SAFARI_BALL && bag[id] > 0) return true;
    }
    return false;
  }

  isBall(item: number): boolean {
    return isBallItem(item);
  }

  scriptedBattle(battleType: number): boolean {
    return !!(battleType & (BATTLE_TYPE.LINK | BATTLE_TYPE.CATCH_TUTORIAL | BATTLE_TYPE.PAL_PARK | BATTLE_TYPE.FRONTIER));
  }

  spriteUrl(): string | null {
    return null;
  }

  wildSections(mapId: number, rules: Rules | null): WildSection[] {
    void rules;
    const groups = this.wildArea(this.areaOf(mapId));
    if (!groups.length) return [];
    return [{ title: null, groups: groups.map((g) => ({ title: `${WILD_TITLES[g.kind]} (rate ${g.rate})`, slots: g.slots })) }];
  }

  battle(snap: Snapshot): BattleInfo | null {
    return gen4Battle(this, snap);
  }
}
