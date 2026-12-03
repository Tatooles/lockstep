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
  /** The repel step counter: one byte in the general block (measured by using a Repel). */
  repel: number;
  /** The PC: the first box, the bytes from one box to the next, and the current box number. */
  boxes: number;
  boxStride: number;
  currentBox: number;
  /** Battles: a word that's set only while one runs (0 if the game has none: then a valid setup is the signal), and the current screen's data pointer. */
  battleFlag: number;
  appData: number;
  /** BattleSystem fields: battle type, battle context, party copies, bag copy. */
  sysType: number;
  sysCtx: number;
  sysParties: number;
  sysBag: number;
  /** The battle setup (trainer ids and names): a pointer, then offsets to follow from it. */
  setupPath: number[];
  /** BattleContext offset of the battlers. */
  ctxMons: number;
}

const LAYOUTS: Partial<Record<Gen4Family, Layout>> = {
  // Verified in Platinum (US): new game through the first rival battle.
  pt: {
    verified: 'platinum',
    base: 0x02101d2c, general: 0xcff4, trainer: 0x68, party: 0xa0, bag: [0x630, 0xda0], location: 0x1280, repel: 0x8073,
    boxes: 0xcf30, boxStride: 30 * 136, currentBox: 0xcf2c,
    battleFlag: 0x02101de8, appData: 0x021bf680, sysType: 0x2c, sysCtx: 0x30, sysParties: 0x68, sysBag: 0x58, ctxMons: 0x2d40,
    // Field system -> battle task -> its setup.
    setupPath: [0x02101dec, 0x34c, 0x38],
  },
  // Verified in HeartGold (US): new game through the first wild battle. SoulSilver
  // shares the code, so it uses these with its own save pointer.
  hgss: {
    verified: 'heartgold',
    base: 0x0211186c, general: 0xcff0, trainer: 0x64, party: 0x98, bag: [0x644, 0xddc], location: 0x1234, repel: 0x6909,
    boxes: 0xf700, boxStride: 0x1000, currentBox: 0x21700,
    battleFlag: 0, appData: 0x021d1110, sysType: 0x2c, sysCtx: 0x30, sysParties: 0x68, sysBag: 0x58, ctxMons: 0x2d40,
    setupPath: [0x020f7290, 0x18, 0x38],
  },
};

export function hasLayout(family: Gen4Family): boolean {
  return !!LAYOUTS[family];
}

const MON = 136;
/**
 * Longest time (ms) to wait after a battle for its results to reach the save, counting
 * only real time while the game runs: fast-forward doesn't shorten it and pausing
 * doesn't use it up. Results land once you've named a catch, however long that takes,
 * so this only bounds a copy-back that somehow put back identical values.
 */
const SETTLE_MS = 5 * 60 * 1000;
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
  /**
   * Set while a battle has changed your party or bag: the save as it stood, so
   * that after the battle we wait for the results (and any catch) to land.
   */
  private pending: { save: string; mapId: number; playSeconds: number; waited: number; last: number } | null = null;

  /** Forget battle state (after a reset or a state load). */
  reset(): void {
    this.pending = null;
  }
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
    if (ptr % 4 || !this.ok(ptr) || !this.ok(general, Math.max(L.currentBox + 4, L.boxes + BOXES * L.boxStride))) return false;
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
  /** A party struct's Pokémon, or null if any slot fails its checksum. */
  private partyAt(p: number): MonData[] | null {
    const out: MonData[] = [];
    const n = Math.min(6, this.u32(p + 4));
    for (let i = 0; i < n; i++) {
      const m = this.decodeBytes(this.bytes(p + 8 + i * PARTY_MON, PARTY_MON), true);
      if (m === 'bad') return null;
      if (m) out.push(m);
    }
    return out;
  }

  /**
   * The battle in progress: its type, the foe and your Pokémon on the field.
   * The battle works on copies of your party and bag, which reach the save only
   * after it ends, so those copies stand in for them while it runs.
   */
  private battle(
    saveParty: MonData[],
  ): (Pick<Snapshot, 'inBattle' | 'battleType' | 'enemy' | 'battleMon' | 'activeSlot' | 'activeHp' | 'field' | 'party'> & { bag: number | null }) | 'bad' | null {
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
    const setupOk =
      this.ok(setup, 0x110) && this.u32(setup) === battleType && this.isParty(this.u32(setup + 4)) && this.isParty(this.u32(setup + 8));
    if (!L.battleFlag) {
      // Without a flag, also tie the setup to this battle system: the foe's lead must match.
      if (!setupOk || this.u32(this.u32(setup + 8) + 8) !== this.u32(parties[1] + 8)) return null;
    }
    const trainerNo = trainer && setupOk ? this.u32(setup + 0x1c) : 0;

    const double = !!(battleType & BATTLE_TYPE.DOUBLES);
    const mons = ctx + L.ctxMons;
    // Battlers 0 and 2 are yours, 1 and 3 the foes. In a double battle, once the first of a side is down, follow the other.
    const myLeft = this.battleMonAt(mons);
    const myRight = double ? this.battleMonAt(mons + 2 * BM) : null;
    const mine = myRight && myLeft.hp === 0 && myRight.species > 0 && myRight.species < SPECIES_COUNT && myRight.hp > 0 ? myRight : myLeft;
    const left = this.battleMonAt(mons + BM);
    const right = double ? this.battleMonAt(mons + 3 * BM) : null;
    const foe = right && left.hp === 0 && right.species > 0 && right.species < SPECIES_COUNT && right.hp > 0 ? right : left;
    // The foe on the field, or the lead of the foe's party before it's sent out.
    const foeMons = [...(this.partyAt(parties[1]) ?? []), ...(double && parties[3] !== parties[1] ? (this.partyAt(parties[3]) ?? []) : [])];
    const enemyMon = foeMons.find((m) => m.dvs === foe.pid) ?? foeMons[0] ?? null;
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
    // Your party as the battle has it (HP, status, levels and catches update live). Not in
    // scripted battles, where the Pokémon on your side may not be yours.
    const scripted = this.data.scriptedBattle(battleType);
    const copy = scripted ? saveParty : this.partyAt(parties[0]);
    if (!copy) return 'bad';
    const party = copy;
    // The battle's own bag (items used and balls thrown come off it as it runs). Scripted
    // battles (the catching tutorial's bag of Poké Balls) lend you one that isn't yours.
    const bagPtr = scripted ? 0 : this.u32(sys + L.sysBag);
    const slot = party.findIndex((m) => m.dvs === mine.pid);
    const onField = slot >= 0 && mine.species === party[slot].species;
    return {
      inBattle: trainer ? 2 : 1,
      battleType,
      party,
      bag: this.ok(bagPtr, L.bag[1] - L.bag[0]) ? bagPtr : null,
      enemy,
      battleMon: onField ? { species: mine.species, level: mine.level, hp: mine.hp, maxHp: mine.maxHp, types: mine.types, moves: mine.moves, stats: mine.stats, extra: mine.extra } : null,
      activeSlot: Math.max(0, slot),
      activeHp: onField ? mine.hp : null,
      field: { weather: 0, sides: [0, 0], double: !!(battleType & BATTLE_TYPE.DOUBLES) },
    };
  }

  /** The bag's pockets, starting at `start` (in the save, or the battle's copy). */
  private bag(start: number): Record<number, number> {
    const bag: Record<number, number> = {};
    const [from, to] = this.L.bag;
    for (let a = start; a < start + to - from; a += 4) {
      const id = this.u16(a);
      const n = this.u16(a + 2);
      if (id && n) bag[id] = (bag[id] ?? 0) + n;
    }
    return bag;
  }

  /** Address of the repel step counter, or null until the save is in RAM. */
  repelAddr(main: Uint8Array): number | null {
    this.ram = main;
    if ((!this.located && !this.locate()) || !this.saveAt(this.L.base)) return null;
    return this.u32(this.L.base) + this.L.general + this.L.repel;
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
    const tr = general + L.trainer;
    const saveOk = this.ok(ptr) && this.ok(general, Math.max(L.currentBox + 4, L.boxes + BOXES * L.boxStride));
    const playerName = saveOk ? decodeName(this.bytes(tr, 16), 0, 8) : '';
    const count = saveOk ? this.u32(general + L.party - 4) : 0;
    if (!playerName || count > 6 || this.u32(general + L.party - 8) !== 6) {
      // No save in RAM (title screen, a reset): whatever battle we were waiting on is gone.
      this.pending = null;
      return empty;
    }

    const party: MonData[] = [];
    for (let i = 0; i < count; i++) {
      const m = this.decodeBytes(this.bytes(general + L.party + i * PARTY_MON, PARTY_MON), true);
      if (m === 'bad') return empty;
      if (m) party.push(m);
    }

    const saveBag = this.bag(general + L.bag[0]);
    const b = this.battle(party);
    if (b === 'bad') return empty;
    // EXP and PP too, so a battle that was won or used moves shows even after a heal.
    const sig = (ms: MonData[], bag: Record<number, number>) => JSON.stringify([ms.map((m) => [m.key, m.hp, m.status, m.level, m.exp, m.pp]), bag]);
    const mapId = this.u32(general + L.location);
    const playSeconds = this.u16(tr + 0x22) * 3600 + this.u8(tr + 0x24) * 60 + this.u8(tr + 0x25);
    const save = sig(party, saveBag);
    let shownParty = party;
    let shownBag = saveBag;
    if (b) {
      shownParty = b.party;
      if (b.bag !== null) shownBag = this.bag(b.bag);
      // Nothing to wait for if the battle hasn't changed anything yet.
      this.pending = sig(shownParty, shownBag) === save ? null : { save, mapId, playSeconds, waited: 0, last: Date.now() };
    } else if (this.pending) {
      // The battle is over but its results (and a catch, which joins once named)
      // haven't reached the save. Like Gen 1/3 while a catch is named, the game is
      // unreadable until then, so the end of the battle and the catch arrive together.
      // Play time going backwards means an earlier state was loaded.
      // Only time the game is running counts (reads stop while it's paused or hidden).
      const p = this.pending;
      const now = Date.now();
      p.waited += Math.min(Math.max(0, now - p.last), 1000);
      p.last = now;
      if (p.save === save && p.mapId === mapId && playSeconds >= p.playSeconds && p.waited <= SETTLE_MS) return empty;
      this.pending = null;
    }
    let badges = this.u8(tr + 0x1a);
    if (this.data.gameFamily === 'hgss') badges |= this.u8(tr + 0x1f) << 8;
    return {
      valid: true,
      mapId,
      inBattle: b?.inBattle ?? 0,
      battleType: b?.battleType ?? 0,
      badges,
      playerName,
      playerId: this.u32(tr + 0x10),
      money: this.u32(tr + 0x14),
      party: shownParty,
      box: this.readBox(general + L.boxes),
      boxNum: (this.u32(general + L.currentBox) % BOXES) + 1,
      enemy: b?.enemy ?? null,
      activeSlot: b?.activeSlot ?? 0,
      activeHp: b?.activeHp ?? null,
      battleMon: b?.battleMon ?? null,
      playSeconds,
      bag: shownBag,
      x: this.u32(general + L.location + 8) | 0,
      y: this.u32(general + L.location + 12) | 0,
      field: b?.field,
    };
  }
}

/**
 * Endless Repel: the game skips wild Pokémon weaker than your lead while the
 * repel counter is above zero, so this keeps it up. Turning it off clears the
 * counter only if this set it.
 */
export function endlessRepel(reader: Gen4Reader): {
  apply: (main: Uint8Array, poke16: (a: number, v: number) => void, on: boolean) => void;
  /** After a reset or state load the counter isn't ours any more. */
  forget: () => void;
} {
  let applied = false;
  const forget = () => {
    applied = false;
  };
  const apply = (main: Uint8Array, poke16: (a: number, v: number) => void, on: boolean) => {
    const a = reader.repelAddr(main);
    // No save in RAM (title screen, an in-game soft reset): whatever is loaded next isn't ours.
    if (a === null) {
      applied = false;
      return;
    }
    if (!on && !applied) return;
    const even = a & ~1;
    const word = main[even - 0x02000000] | (main[even - 0x02000000 + 1] << 8);
    const high = (a & 1) === 1;
    const put = (v: number) => poke16(even, high ? (word & 0xff) | (v << 8) : (word & 0xff00) | v);
    if (on) {
      // Only what this writes counts as ours: a Max Repel the player used is left alone.
      if ((high ? word >> 8 : word & 0xff) < 200) {
        put(250);
        applied = true;
      }
    } else {
      put(0);
      applied = false;
    }
  };
  return { apply, forget };
}
