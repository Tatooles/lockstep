// Turns Gen 4 RAM into the tracker's snapshots: the party and PC (decrypting
// each Pokémon), the trainer, bag, map and the battle in progress.
//
// The save data sits in main RAM behind a pointer, laid out like the save file
// (general block, then PC storage). Battles are found through the current
// screen's data pointer, which points at the battle system while one runs.

import type { BattleExtras, BattleMonData, EnemyData, MonData, Snapshot } from '../run/events.ts';
import { BATTLE_TYPE, SPECIES_COUNT, type Gen4Data, type Gen4Family, type Gen4Version } from './rom.ts';
import { decodeName } from './text.ts';

interface Layout {
  /** The version these addresses were measured in. Its sibling finds the save pointer nearby and shifts the rest to match. */
  verified: Gen4Version;
  /** Pointer to the save data; the general block is at this pointer plus `general`. */
  base: number;
  general: number;
  /** Offsets in the general block. */
  trainer: number;
  party: number;
  /** All bag pockets back to back: 4-byte (item, count) slots. */
  bag: [number, number];
  /** Current map id, warp, x and z (32 bits each). */
  location: number;
  /** The PC: the first box, the bytes from one box to the next, and the current box number. */
  boxes: number;
  boxStride: number;
  currentBox: number;
  /** Battles: a word that's set only while one runs (0 if the game has none: then a valid setup is the signal), and the current screen's data pointer. */
  battleFlag: number;
  appData: number;
  /** BattleSystem fields: battle type, battle context, party copies. */
  sysType: number;
  sysCtx: number;
  sysParties: number;
  /** The battle setup (trainer ids and names): a pointer, then offsets to follow from it. */
  setupPath: number[];
  /** BattleContext offset of the battlers. */
  ctxMons: number;
}

const LAYOUTS: Partial<Record<Gen4Family, Layout>> = {
  // Verified in Platinum (US): new game through the first rival battle.
  pt: {
    verified: 'platinum',
    base: 0x02101d2c, general: 0xcff4, trainer: 0x68, party: 0xa0, bag: [0x630, 0xda0], location: 0x1280,
    boxes: 0xcf30, boxStride: 30 * 136, currentBox: 0xcf2c,
    battleFlag: 0x02101de8, appData: 0x021bf680, sysType: 0x2c, sysCtx: 0x30, sysParties: 0x68, ctxMons: 0x2d40,
    // Field system -> battle task -> its setup.
    setupPath: [0x02101dec, 0x34c, 0x38],
  },
  // Verified in HeartGold (US): new game through the first wild battle. SoulSilver
  // shares the code, so it uses these with its own save pointer.
  hgss: {
    verified: 'heartgold',
    base: 0x0211186c, general: 0xcff0, trainer: 0x64, party: 0x98, bag: [0x644, 0xddc], location: 0x1234,
    boxes: 0xf700, boxStride: 0x1000, currentBox: 0x21700,
    battleFlag: 0, appData: 0x021d1110, sysType: 0x2c, sysCtx: 0x30, sysParties: 0x68, ctxMons: 0x2d40,
    setupPath: [0x020f7290, 0x18, 0x38],
  },
};

export function hasLayout(family: Gen4Family): boolean {
  return !!LAYOUTS[family];
}

const MON = 136;
const PARTY_MON = 236;
const BOXES = 18;
const BOX_SIZE = 30;
/** BattleMon stride and fields (pokeplatinum battle/battle_mon). */
const BM = 0xc0;

// Block order (A growth, B moves, C nickname, D origin) for ((pid >> 13) & 31) % 24.
const ORDERS = [
  'ABCD', 'ABDC', 'ACBD', 'ACDB', 'ADBC', 'ADCB', 'BACD', 'BADC', 'BCAD', 'BCDA', 'BDAC', 'BDCA',
  'CABD', 'CADB', 'CBAD', 'CBDA', 'CDAB', 'CDBA', 'DABC', 'DACB', 'DBAC', 'DBCA', 'DCAB', 'DCBA',
].map((o) => ({ A: o.indexOf('A') * 32, B: o.indexOf('B') * 32, C: o.indexOf('C') * 32, D: o.indexOf('D') * 32 }));

export function monKey(personality: number, otId: number): string {
  return `${personality.toString(16).padStart(8, '0')}-${otId.toString(16).padStart(8, '0')}`;
}

/** Undo the save's stream cipher (the game's LCG, seeded per Pokémon). */
function crypt(src: Uint8Array, dst: Uint8Array, seed: number): void {
  let s = seed >>> 0;
  for (let i = 0; i + 1 < src.length; i += 2) {
    s = (Math.imul(s, 0x41c64e6d) + 0x6073) >>> 0;
    const k = s >>> 16;
    dst[i] = src[i] ^ (k & 0xff);
    dst[i + 1] = src[i + 1] ^ (k >>> 8);
  }
}

export class Gen4Reader {
  private readonly data: Gen4Data;
  private L: Layout;
  /** False until a sibling version's save pointer has been found. */
  private located: boolean;
  private readonly blocks = new Uint8Array(128);
  private readonly stats = new Uint8Array(100);
  private boxCache: { raw: Uint8Array; mon: MonData | null }[] = [];
  private ram: Uint8Array = new Uint8Array(0);

  constructor(data: Gen4Data) {
    this.data = data;
    const L = LAYOUTS[data.gameFamily];
    if (!L) throw new Error(`No RAM layout for ${data.version}`);
    this.L = L;
    this.located = data.version === L.verified;
  }

  /** The save looks real behind this pointer: a trainer name and a party of capacity 6. */
  private saveAt(base: number): boolean {
    const L = this.L;
    const ptr = this.u32(base);
    const general = ptr + L.general;
    if (!this.ok(ptr) || !this.ok(general, Math.max(L.currentBox + 4, L.boxes + BOXES * L.boxStride))) return false;
    return this.u32(general + L.party - 8) === 6 && this.u32(general + L.party - 4) <= 6 && !!decodeName(this.bytes(general + L.trainer, 16), 0, 8);
  }

  /** In the sibling version, look for the save pointer near the measured one and move the other static addresses by as much. */
  private locate(): boolean {
    const L = this.L;
    for (let d = 0; d <= 0x400; d += 4) {
      for (const base of d ? [L.base + d, L.base - d] : [L.base]) {
        if (!this.saveAt(base)) continue;
        const shift = base - L.base;
        this.L = {
          ...L,
          base,
          battleFlag: L.battleFlag && L.battleFlag + shift,
          appData: L.appData + shift,
          setupPath: [L.setupPath[0] + shift, ...L.setupPath.slice(1)],
        };
        this.located = true;
        return true;
      }
    }
    return false;
  }

  private u8(a: number): number {
    return this.ram[a - 0x02000000] ?? 0;
  }

  private u16(a: number): number {
    const o = a - 0x02000000;
    return this.ram[o] | (this.ram[o + 1] << 8);
  }

  private u32(a: number): number {
    const o = a - 0x02000000;
    return (this.ram[o] | (this.ram[o + 1] << 8) | (this.ram[o + 2] << 16) | (this.ram[o + 3] << 24)) >>> 0;
  }

  private ok(a: number, len = 4): boolean {
    return a >= 0x02000000 && a + len <= 0x02000000 + this.ram.length;
  }

  private bytes(a: number, len: number): Uint8Array {
    const o = a - 0x02000000;
    return this.ram.subarray(o, o + len);
  }

  /**
   * Decode one Pokémon (236 bytes in a party, 136 in the PC). Returns null for
   * empty slots and eggs, or 'bad' when the checksum fails (caught mid-write).
   */
  decodeBytes(b: Uint8Array, party: boolean): MonData | null | 'bad' {
    const pid = (b[0] | (b[1] << 8) | (b[2] << 16) | (b[3] << 24)) >>> 0;
    const checksum = b[6] | (b[7] << 8);
    if (!pid && !checksum) return null;
    const d = this.blocks;
    crypt(b.subarray(8, 136), d, checksum);
    let sum = 0;
    for (let i = 0; i < 128; i += 2) sum = (sum + (d[i] | (d[i + 1] << 8))) & 0xffff;
    if (sum !== checksum) return 'bad';
    const o = ORDERS[((pid >>> 13) & 31) % 24];
    const w = (x: number) => d[x] | (d[x + 1] << 8);
    const dw = (x: number) => (w(x) | (w(x + 2) << 16)) >>> 0;
    const species = w(o.A);
    if (!species) return null;
    if (species >= SPECIES_COUNT) return 'bad';
    const iv32 = dw(o.B + 0x10);
    if (iv32 & (1 << 30)) return null; // egg
    const otId = dw(o.A + 4);
    const exp = dw(o.A + 8);
    const sp = this.data.species[species];
    const nickname = decodeName(d, o.C, 11);
    const otName = decodeName(d, o.D, 8);
    let level: number;
    let hp = 0;
    let maxHp = 0;
    let status = 0;
    let stats: MonData['stats'] = null;
    if (party && b.length >= PARTY_MON) {
      const s = this.stats;
      crypt(b.subarray(136, 236), s, pid);
      const sw = (x: number) => s[x] | (s[x + 1] << 8);
      status = (sw(0) | (sw(2) << 16)) >>> 0;
      level = s[4];
      hp = sw(6);
      maxHp = sw(8);
      stats = { atk: sw(10), def: sw(12), spd: sw(14), spc: sw(16), spdef: sw(18) };
    } else {
      level = this.data.levelFor(species, exp);
    }
    return {
      species,
      nickname: nickname || this.data.speciesName(species),
      level,
      hp,
      maxHp,
      status,
      types: [...sp.types],
      moves: [0, 2, 4, 6].map((x) => w(o.B + x)),
      pp: [8, 9, 10, 11].map((x) => d[o.B + x]),
      otId,
      otName,
      exp,
      dvs: pid,
      stats,
      key: monKey(pid, otId),
      item: w(o.A + 2),
      friendship: d[o.A + 0x0c],
      ability: d[o.A + 0x0d],
      ivs: iv32 & 0x3fffffff,
    };
  }

  private readBox(first: number): MonData[] {
    const out: MonData[] = [];
    for (let i = 0; i < BOXES * BOX_SIZE; i++) {
      const a = first + Math.floor(i / BOX_SIZE) * this.L.boxStride + (i % BOX_SIZE) * MON;
      if (!this.ok(a, MON)) break;
      const cur = this.bytes(a, MON);
      let c = this.boxCache[i];
      // Only decode slots whose bytes changed.
      let same = !!c;
      if (c) {
        for (let j = 0; j < MON; j++) {
          if (c.raw[j] !== cur[j]) {
            same = false;
            break;
          }
        }
      }
      if (!same) {
        const raw = cur.slice();
        const m = this.decodeBytes(raw, false);
        c = { raw, mon: m === 'bad' ? null : m };
        this.boxCache[i] = c;
      }
      if (c!.mon) out.push(c!.mon);
    }
    return out;
  }

  /** A party struct: capacity 6, then the count, then six Pokémon. */
  private isParty(p: number): boolean {
    return this.ok(p, 8 + 6 * PARTY_MON) && this.u32(p) === 6 && this.u32(p + 4) <= 6;
  }

  private battleMonAt(a: number): BattleMonData & { pid: number; extra: BattleExtras } {
    const stages = Array.from({ length: 8 }, (_, i) => this.u8(a + 0x18 + i) - 6);
    return {
      species: this.u16(a),
      level: this.u8(a + 0x34),
      hp: this.u32(a + 0x4c),
      maxHp: this.u32(a + 0x50),
      types: [this.u8(a + 0x24), this.u8(a + 0x25)],
      moves: [0, 2, 4, 6].map((x) => this.u16(a + 0x0c + x)),
      stats: { atk: this.u16(a + 2), def: this.u16(a + 4), spd: this.u16(a + 6), spc: this.u16(a + 8), spdef: this.u16(a + 10) },
      pid: this.u32(a + 0x68),
      extra: {
        ability: this.u8(a + 0x27),
        item: this.u16(a + 0x78),
        stages,
        status: this.u32(a + 0x6c),
        status2: this.u32(a + 0x70),
        ivs: this.u32(a + 0x14) & 0x3fffffff,
        friendship: this.u8(a + 0x35),
      },
    };
  }

  /** The battle in progress: its type, the foe and your Pokémon on the field. */
  private battle(party: MonData[]): Pick<Snapshot, 'inBattle' | 'battleType' | 'enemy' | 'battleMon' | 'activeSlot' | 'activeHp' | 'field'> | null {
    const L = this.L;
    // Platinum has a static in-battle flag; HGSS doesn't, so there a valid setup is the signal.
    if (L.battleFlag && (!this.ok(L.battleFlag) || !this.u32(L.battleFlag))) return null;
    const sys = this.u32(L.appData);
    if (!this.ok(sys, L.sysParties + 16)) return null;
    const parties = [0, 1, 2, 3].map((i) => this.u32(sys + L.sysParties + i * 4));
    if (!parties.every((p) => this.isParty(p))) return null;
    const ctx = this.u32(sys + L.sysCtx);
    if (!this.ok(ctx, L.ctxMons + 4 * BM)) return null;
    const battleType = this.u32(sys + L.sysType);
    const trainer = battleType & BATTLE_TYPE.TRAINER;
    // The setup has the trainer's id and the name the battle shows (your rival's chosen name).
    let setup = this.u32(L.setupPath[0]);
    for (const off of L.setupPath.slice(1)) setup = this.ok(setup + off) ? this.u32(setup + off) : 0;
    const setupOk = this.ok(setup, 0x80) && this.u32(setup) === battleType && this.isParty(this.u32(setup + 4));
    if (!L.battleFlag && !setupOk) return null;
    const trainerNo = trainer && setupOk ? this.u32(setup + 0x1c) : 0;

    const mons = ctx + L.ctxMons;
    const mine = this.battleMonAt(mons);
    const foe = this.battleMonAt(mons + BM);
    const foeParty = parties[1];
    const foeCount = this.u32(foeParty + 4);
    // The foe on the field, or the lead of the foe's party before it's sent out.
    let enemyMon: MonData | null = null;
    for (let i = 0; i < foeCount; i++) {
      const m = this.decodeBytes(this.bytes(foeParty + 8 + i * PARTY_MON, PARTY_MON), true);
      if (m && m !== 'bad' && (m.dvs === foe.pid || !enemyMon)) enemyMon = m;
      if (m && m !== 'bad' && m.dvs === foe.pid) break;
    }
    const live = foe.species > 0 && foe.species < SPECIES_COUNT && enemyMon?.dvs === foe.pid;
    let enemy: EnemyData | null = null;
    if (enemyMon || live) {
      const t = trainerNo ? this.data.trainer(trainerNo) : null;
      const name = trainer && setupOk ? decodeName(this.bytes(setup + 0x70, 16), 0, 8) : '';
      enemy = {
        species: live ? foe.species : enemyMon!.species,
        level: live ? foe.level : enemyMon!.level,
        hp: live ? foe.hp : enemyMon!.hp,
        maxHp: live ? foe.maxHp : enemyMon!.maxHp,
        dvs: live ? foe.pid : enemyMon!.dvs,
        trainerClass: t?.cls ?? 0,
        trainerNo,
        trainerName: name || t?.name,
        ghost: false,
        types: live ? foe.types : enemyMon!.types,
        moves: live ? foe.moves : enemyMon!.moves,
        stats: live ? foe.stats : enemyMon!.stats!,
        extra: live
          ? foe.extra
          : { ability: enemyMon!.ability ?? 0, item: enemyMon!.item ?? 0, stages: [0, 0, 0, 0, 0, 0, 0, 0], status: enemyMon!.status, status2: 0, ivs: enemyMon!.ivs ?? 0, friendship: enemyMon!.friendship ?? 0 },
      };
    }
    const slot = party.findIndex((m) => m.dvs === mine.pid);
    const onField = slot >= 0 && mine.species === party[slot].species;
    return {
      inBattle: trainer ? 2 : 1,
      battleType,
      enemy,
      battleMon: onField ? { species: mine.species, level: mine.level, hp: mine.hp, maxHp: mine.maxHp, types: mine.types, moves: mine.moves, stats: mine.stats, extra: mine.extra } : null,
      activeSlot: Math.max(0, slot),
      activeHp: onField ? mine.hp : null,
      field: { weather: 0, sides: [0, 0], double: !!(battleType & BATTLE_TYPE.DOUBLES) },
    };
  }

  private bag(general: number): Record<number, number> {
    const bag: Record<number, number> = {};
    const [from, to] = this.L.bag;
    for (let a = general + from; a < general + to; a += 4) {
      const id = this.u16(a);
      const n = this.u16(a + 2);
      if (id && n) bag[id] = (bag[id] ?? 0) + n;
    }
    return bag;
  }

  read(main: Uint8Array): Snapshot {
    this.ram = main;
    const empty: Snapshot = {
      valid: false, mapId: 0, inBattle: 0, battleType: 0, badges: 0, playerName: '', playerId: 0, money: 0,
      party: [], box: [], boxNum: 1, enemy: null, activeSlot: 0, activeHp: null, battleMon: null, playSeconds: 0, bag: {}, x: 0, y: 0,
    };
    if (!this.located && !this.locate()) return empty;
    const L = this.L;
    const ptr = this.u32(L.base);
    const general = ptr + L.general;
    if (!this.ok(ptr) || !this.ok(general, Math.max(L.currentBox + 4, L.boxes + BOXES * L.boxStride))) return empty;
    const tr = general + L.trainer;
    const playerName = decodeName(this.bytes(tr, 16), 0, 8);
    const count = this.u32(general + L.party - 4);
    if (!playerName || count > 6) return empty;

    const party: MonData[] = [];
    for (let i = 0; i < count; i++) {
      const m = this.decodeBytes(this.bytes(general + L.party + i * PARTY_MON, PARTY_MON), true);
      if (m === 'bad') return empty;
      if (m) party.push(m);
    }

    const b = this.battle(party);
    let badges = this.u8(tr + 0x1a);
    if (this.data.gameFamily === 'hgss') badges |= this.u8(tr + 0x1f) << 8;
    return {
      valid: true,
      mapId: this.u32(general + L.location),
      inBattle: b?.inBattle ?? 0,
      battleType: b?.battleType ?? 0,
      badges,
      playerName,
      playerId: this.u32(tr + 0x10),
      money: this.u32(tr + 0x14),
      party,
      box: this.readBox(general + L.boxes),
      boxNum: (this.u32(general + L.currentBox) % BOXES) + 1,
      enemy: b?.enemy ?? null,
      activeSlot: b?.activeSlot ?? 0,
      activeHp: b?.activeHp ?? null,
      battleMon: b?.battleMon ?? null,
      playSeconds: this.u16(tr + 0x22) * 3600 + this.u8(tr + 0x24) * 60 + this.u8(tr + 0x25),
      bag: this.bag(general),
      x: this.u32(general + L.location + 8) | 0,
      y: this.u32(general + L.location + 12) | 0,
      field: b?.field,
    };
  }
}
