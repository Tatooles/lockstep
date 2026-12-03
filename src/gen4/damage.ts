// Gen 4 damage ranges: the physical/special split, STAB, the type chart, stat
// stages, critical hits, burns and the common abilities and held items.
// Moves, abilities and items are recognised by name, so the same code serves
// Diamond, Pearl, Platinum, HeartGold and SoulSilver.

import { NO_DAMAGE, type DamageResult } from '../run/damage.ts';
import { hiddenPower } from '../gen3/damage.ts';

export const STATUS = { SLEEP: 7, POISON: 1 << 3, BURN: 1 << 4, FREEZE: 1 << 5, PARALYSIS: 1 << 6, TOXIC: 1 << 7 } as const;
/** Stat stage indexes (−6…+6): HP (unused), Atk, Def, Spe, SpA, SpD, accuracy, evasion. */
export const STAGE = { ATK: 1, DEF: 2, SPE: 3, SPA: 4, SPD: 5, ACC: 6, EVA: 7 } as const;
/** The ??? type: nothing is super effective or resisted against it. */
const MYSTERY = 9;
const T = {
  NORMAL: 0, FIGHTING: 1, FLYING: 2, POISON: 3, GROUND: 4, ROCK: 5, BUG: 6, GHOST: 7, STEEL: 8,
  FIRE: 10, WATER: 11, GRASS: 12, ELECTRIC: 13, PSYCHIC: 14, ICE: 15, DRAGON: 16, DARK: 17,
} as const;

// Attacking type -> defending types it hits for 2×, ½× and 0×.
const CHART: Record<number, [number[], number[], number[]]> = {
  [T.NORMAL]: [[], [T.ROCK, T.STEEL], [T.GHOST]],
  [T.FIGHTING]: [[T.NORMAL, T.ROCK, T.STEEL, T.ICE, T.DARK], [T.FLYING, T.POISON, T.BUG, T.PSYCHIC], [T.GHOST]],
  [T.FLYING]: [[T.FIGHTING, T.BUG, T.GRASS], [T.ROCK, T.STEEL, T.ELECTRIC], []],
  [T.POISON]: [[T.GRASS], [T.POISON, T.GROUND, T.ROCK, T.GHOST], [T.STEEL]],
  [T.GROUND]: [[T.POISON, T.ROCK, T.STEEL, T.FIRE, T.ELECTRIC], [T.BUG, T.GRASS], [T.FLYING]],
  [T.ROCK]: [[T.FLYING, T.BUG, T.FIRE, T.ICE], [T.FIGHTING, T.GROUND, T.STEEL], []],
  [T.BUG]: [[T.GRASS, T.PSYCHIC, T.DARK], [T.FIGHTING, T.FLYING, T.POISON, T.GHOST, T.STEEL, T.FIRE], []],
  [T.GHOST]: [[T.GHOST, T.PSYCHIC], [T.DARK, T.STEEL], [T.NORMAL]],
  [T.STEEL]: [[T.ROCK, T.ICE], [T.STEEL, T.FIRE, T.WATER, T.ELECTRIC], []],
  [T.FIRE]: [[T.BUG, T.STEEL, T.GRASS, T.ICE], [T.ROCK, T.FIRE, T.WATER, T.DRAGON], []],
  [T.WATER]: [[T.GROUND, T.ROCK, T.FIRE], [T.WATER, T.GRASS, T.DRAGON], []],
  [T.GRASS]: [[T.GROUND, T.ROCK, T.WATER], [T.FLYING, T.POISON, T.BUG, T.STEEL, T.FIRE, T.GRASS, T.DRAGON], []],
  [T.ELECTRIC]: [[T.FLYING, T.WATER], [T.GRASS, T.ELECTRIC, T.DRAGON], [T.GROUND]],
  [T.PSYCHIC]: [[T.FIGHTING, T.POISON], [T.STEEL, T.PSYCHIC], [T.DARK]],
  [T.ICE]: [[T.FLYING, T.GROUND, T.GRASS, T.DRAGON], [T.STEEL, T.FIRE, T.WATER, T.ICE], []],
  [T.DRAGON]: [[T.DRAGON], [T.STEEL], []],
  [T.DARK]: [[T.GHOST, T.PSYCHIC], [T.FIGHTING, T.DARK, T.STEEL], []],
};

/** Multiplier of one attacking type against one defending type. */
export function typeEff(atk: number, def: number): number {
  const row = CHART[atk];
  if (!row) return 1;
  if (row[2].includes(def)) return 0;
  if (row[0].includes(def)) return 2;
  if (row[1].includes(def)) return 0.5;
  return 1;
}

export function typeMultiplier(type: number, types: [number, number]): number {
  return typeEff(type, types[0]) * (types[1] !== types[0] ? typeEff(type, types[1]) : 1);
}

/** A Pokémon in battle. Ability and item are names (as the ROM spells them). */
export interface Battler4 {
  species: number;
  level: number;
  hp: number;
  maxHp: number;
  types: [number, number];
  atk: number;
  def: number;
  spe: number;
  spa: number;
  spd: number;
  stages: number[];
  ability: string;
  item: string;
  status: number;
  ivs: number;
  friendship: number;
}

export interface Move4 {
  id: number;
  name: string;
  type: number;
  power: number;
  /** 0 physical, 1 special, 2 status. */
  category: number;
}

const STAGE_RATIOS = [[2, 8], [2, 7], [2, 6], [2, 5], [2, 4], [2, 3], [2, 2], [3, 2], [4, 2], [5, 2], [6, 2], [7, 2], [8, 2]];
const stage = (v: number, s: number) => {
  const [n, d] = STAGE_RATIOS[Math.max(-6, Math.min(6, s)) + 6];
  return Math.floor((v * n) / d);
};
const has = (b: Battler4, t: number) => b.types[0] === t || b.types[1] === t;
const norm = (s: string) => s.toLowerCase().replace(/[^a-z]/g, '');

const TYPE_ITEMS: Record<string, number> = {
  silkscarf: T.NORMAL, blackbelt: T.FIGHTING, sharpbeak: T.FLYING, poisonbarb: T.POISON, softsand: T.GROUND,
  hardstone: T.ROCK, silverpowder: T.BUG, spelltag: T.GHOST, metalcoat: T.STEEL, charcoal: T.FIRE,
  mysticwater: T.WATER, miracleseed: T.GRASS, magnet: T.ELECTRIC, twistedspoon: T.PSYCHIC, nevermeltice: T.ICE,
  dragonfang: T.DRAGON, blackglasses: T.DARK,
  // Plates and incenses boost by the same 20%.
  fistplate: T.FIGHTING, skyplate: T.FLYING, toxicplate: T.POISON, earthplate: T.GROUND, stoneplate: T.ROCK,
  insectplate: T.BUG, spookyplate: T.GHOST, ironplate: T.STEEL, flameplate: T.FIRE, splashplate: T.WATER,
  meadowplate: T.GRASS, zapplate: T.ELECTRIC, mindplate: T.PSYCHIC, icicleplate: T.ICE, dracoplate: T.DRAGON,
  dreadplate: T.DARK, seaincense: T.WATER, waveincense: T.WATER, roseincense: T.GRASS, oddincense: T.PSYCHIC, rockincense: T.ROCK,
};

const FIXED = new Set(['seismictoss', 'nightshade', 'dragonrage', 'sonicboom', 'superfang', 'psywave', 'endeavor']);
const OHKO = new Set(['fissure', 'guillotine', 'horndrill', 'sheercold']);
const VARIES = new Set([
  'counter', 'mirrorcoat', 'metalburst', 'bide', 'present', 'magnitude', 'lowkick', 'grassknot', 'gyroball', 'punishment',
  'trumpcard', 'wringout', 'crushgrip', 'fling', 'naturalgift', 'spitup', 'beatup', 'painsplit', 'triplekick', 'payback',
  'avalanche', 'revenge', 'assurance', 'brine', 'weatherball', 'pursuit', 'rollout', 'iceball', 'furycutter', 'judgment', 'lastresort',
]);
const MULTI = new Set(['doubleslap', 'cometpunch', 'furyattack', 'pinmissile', 'spikecannon', 'barrage', 'furyswipes', 'bonerush', 'armthrust', 'bulletseed', 'iciclespear', 'rockblast']);
const DOUBLE = new Set(['doublekick', 'bonemerang', 'twineedle', 'doublehit']);
/** Flail and Reversal: power by HP in 64ths (Gen 4). */
const FLAIL_POWER: [number, number][] = [[1, 200], [5, 150], [12, 100], [21, 80], [42, 40], [64, 20]];

/** A move's type and power as the battle works them out. */
export function resolve(move: Move4, att: Battler4): { type: number; power: number } {
  const n = norm(move.name);
  let { type, power } = move;
  if (n === 'hiddenpower') ({ type, power } = hiddenPower(att.ivs));
  else if (n === 'return') power = Math.max(1, Math.floor((att.friendship * 10) / 25));
  else if (n === 'frustration') power = Math.max(1, Math.floor(((255 - att.friendship) * 10) / 25));
  else if (n === 'flail' || n === 'reversal') {
    const frac = Math.floor((att.hp * 64) / Math.max(1, att.maxHp));
    power = (FLAIL_POWER.find(([f]) => frac <= f) ?? FLAIL_POWER[FLAIL_POWER.length - 1])[1];
  } else if (n === 'eruption' || n === 'waterspout') power = Math.max(1, Math.floor((150 * att.hp) / Math.max(1, att.maxHp)));
  else if (n === 'facade' && att.status & (STATUS.POISON | STATUS.BURN | STATUS.PARALYSIS | STATUS.TOXIC)) power *= 2;
  return { type, power };
}

/** Why the move can't touch the defender (beyond the type chart), or null. */
function blockedBy(type: number, eff: number, att: Battler4, def: Battler4): string | null {
  const ab = norm(def.ability);
  if (norm(att.ability) === 'moldbreaker') return null;
  if (ab === 'levitate' && type === T.GROUND) return 'Levitate dodges it';
  if (ab === 'flashfire' && type === T.FIRE) return 'Flash Fire absorbs it';
  if ((ab === 'voltabsorb' || ab === 'motordrive') && type === T.ELECTRIC) return `${def.ability} absorbs it`;
  if ((ab === 'waterabsorb' || ab === 'dryskin') && type === T.WATER) return `${def.ability} absorbs it`;
  if (ab === 'wonderguard' && eff > 0 && eff <= 1) return 'Wonder Guard blocks it';
  return null;
}

const fixed = (lo: number, hi: number, eff: number): DamageResult => ({ ...NO_DAMAGE, kind: 'fixed', min: lo, max: hi, critMin: lo, critMax: hi, effectiveness: eff });
const immune = (eff: number, reason?: string): DamageResult => ({ ...NO_DAMAGE, kind: 'immune', effectiveness: eff, reason });

/** Damage range of one move per hit. Reflect, Light Screen and weather aren't counted. */
export function calcDamage4(move: Move4, att: Battler4, def: Battler4): DamageResult {
  if (!move || move.id === 0) return NO_DAMAGE;
  const n = norm(move.name);
  if (move.category === 2 && !FIXED.has(n) && !OHKO.has(n)) return NO_DAMAGE;
  if (VARIES.has(n)) return { ...NO_DAMAGE, kind: 'varies' };
  const { type, power } = resolve(move, att);
  const struggle = n === 'struggle';
  let eff = struggle ? 1 : typeMultiplier(type, def.types);
  // Scrappy lets Normal and Fighting moves hit Ghosts.
  if (eff === 0 && norm(att.ability) === 'scrappy' && (type === T.NORMAL || type === T.FIGHTING) && has(def, T.GHOST)) {
    // Ghost counts as neutral (the ??? type) for it, not as Normal.
    eff = typeMultiplier(type, def.types.map((t) => (t === T.GHOST ? MYSTERY : t)) as [number, number]);
  }
  const blocked = struggle ? null : blockedBy(type, eff, att, def);
  if (blocked) return immune(eff, blocked);

  if (FIXED.has(n)) {
    if (eff === 0) return immune(0);
    switch (n) {
      case 'seismictoss':
      case 'nightshade':
        return fixed(att.level, att.level, eff);
      case 'dragonrage':
        return fixed(40, 40, eff);
      case 'sonicboom':
        return fixed(20, 20, eff);
      case 'superfang': {
        const d = Math.max(1, Math.floor(def.hp / 2));
        return fixed(d, d, eff);
      }
      case 'psywave':
        return fixed(Math.max(1, Math.floor(att.level / 2)), Math.floor((att.level * 3) / 2), eff);
      default:
        return def.hp > att.hp ? fixed(def.hp - att.hp, def.hp - att.hp, eff) : immune(eff, 'Fails: its HP is not lower');
    }
  }
  if (OHKO.has(n)) {
    if (eff === 0) return immune(0);
    if (norm(def.ability) === 'sturdy' && norm(att.ability) !== 'moldbreaker') return immune(eff, 'Sturdy blocks one-hit KOs');
    if (att.level < def.level) return immune(eff, 'Fails against a higher level');
    return { ...NO_DAMAGE, kind: 'ohko', min: def.hp, max: def.hp, effectiveness: eff };
  }
  if (!power) return NO_DAMAGE;
  if (eff === 0) return immune(0);

  const aAb = norm(att.ability);
  // Mold Breaker ignores the target's ability (Thick Fat, Heatproof, Marvel Scale, Filter, ...).
  const dAb = aAb === 'moldbreaker' ? '' : norm(def.ability);
  const aItem = norm(att.item);
  const physical = move.category === 0;

  let pow = power;
  if (aAb === 'technician' && pow <= 60) pow = Math.floor(pow * 1.5);
  if (TYPE_ITEMS[aItem] === type) pow = Math.floor(pow * 1.2);
  if ((aItem === 'muscleband' && physical) || (aItem === 'wiseglasses' && !physical)) pow = Math.floor(pow * 1.1);
  const pinch = att.hp <= Math.floor(att.maxHp / 3);
  if (pinch && ((type === T.GRASS && aAb === 'overgrow') || (type === T.FIRE && aAb === 'blaze') || (type === T.WATER && aAb === 'torrent') || (type === T.BUG && aAb === 'swarm'))) pow = Math.floor(pow * 1.5);
  if (dAb === 'thickfat' && (type === T.FIRE || type === T.ICE)) pow = Math.floor(pow / 2);
  if (dAb === 'heatproof' && type === T.FIRE) pow = Math.floor(pow / 2);
  if (aAb === 'ironfist' && /punch/.test(n) && n !== 'suckerpunch') pow = Math.floor(pow * 1.2);

  const hit = (crit: boolean): [number, number] => {
    let a = physical ? att.atk : att.spa;
    let d = physical ? def.def : def.spd;
    const as = att.stages[physical ? STAGE.ATK : STAGE.SPA] ?? 0;
    const ds = def.stages[physical ? STAGE.DEF : STAGE.SPD] ?? 0;
    a = stage(a, crit && as < 0 ? 0 : as);
    d = stage(d, crit && ds > 0 ? 0 : ds);
    if (physical) {
      if (aAb === 'hugepower' || aAb === 'purepower') a *= 2;
      if (aAb === 'hustle') a = Math.floor(a * 1.5);
      if (aAb === 'guts' && att.status) a = Math.floor(a * 1.5);
      if (aItem === 'choiceband') a = Math.floor(a * 1.5);
      if (dAb === 'marvelscale' && def.status) d = Math.floor(d * 1.5);
      // Through Gen 4, Selfdestruct and Explosion halve the target's Defense.
      if (n === 'selfdestruct' || n === 'explosion') d = Math.max(1, Math.floor(d / 2));
    } else if (aItem === 'choicespecs') a = Math.floor(a * 1.5);
    let dmg = Math.floor(Math.floor((Math.floor((2 * att.level) / 5) + 2) * pow * a / Math.max(1, d)) / 50);
    if (physical && att.status & STATUS.BURN && aAb !== 'guts') dmg = Math.floor(dmg / 2);
    dmg += 2;
    if (crit) dmg *= aAb === 'sniper' ? 3 : 2;
    if (aItem === 'lifeorb') dmg = Math.floor((dmg * 13) / 10);
    const roll = (r: number) => {
      let x = Math.floor((dmg * r) / 100);
      if (!struggle && has(att, type)) x = Math.floor(x * (aAb === 'adaptability' ? 2 : 1.5));
      x = Math.floor(x * eff);
      if (eff > 1 && (dAb === 'solidrock' || dAb === 'filter')) x = Math.floor(x * 0.75);
      if (eff > 1 && aItem === 'expertbelt') x = Math.floor(x * 1.2);
      if (eff < 1 && aAb === 'tintedlens') x *= 2;
      return Math.max(1, x);
    };
    return [roll(85), roll(100)];
  };
  const [min, max] = hit(false);
  const [critMin, critMax] = hit(true);
  let hits: [number, number] = [1, 1];
  if (MULTI.has(n)) hits = aAb === 'skilllink' ? [5, 5] : [2, 5];
  else if (DOUBLE.has(n)) hits = [2, 2];
  return { kind: 'damage', min, max, critMin, critMax, hits, effectiveness: eff };
}

/** Speed as the battle compares it (priority aside). */
export function battleSpeed4(b: Battler4): number {
  let s = stage(b.spe, b.stages[STAGE.SPE] ?? 0);
  if (norm(b.item) === 'choicescarf') s = Math.floor(s * 1.5);
  if (norm(b.item) === 'ironball' || norm(b.item) === 'machobrace') s = Math.floor(s / 2);
  if (b.status & STATUS.PARALYSIS && norm(b.ability) !== 'quickfeet') s = Math.floor(s / 4);
  if (norm(b.ability) === 'quickfeet' && b.status) s = Math.floor(s * 1.5);
  return s;
}
