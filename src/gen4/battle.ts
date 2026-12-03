// The battle tab for Gen 4: damage both ways (physical/special split, STAB,
// abilities, held items, stat stages), the trainer's team, and how your other
// Pokémon's moves would fare.

import { effOf, type BattleInfo, type DamageRow } from '../run/battle.ts';
import type { BattleExtras, Snapshot, Stats } from '../run/events.ts';
import { battleSpeed4, calcDamage4, resolve, STAGE, type Battler4 } from './damage.ts';
import type { Gen4Data } from './rom.ts';

const STAGE_LABELS: [number, string][] = [
  [STAGE.ATK, 'Atk'], [STAGE.DEF, 'Def'], [STAGE.SPA, 'SpA'], [STAGE.SPD, 'SpD'], [STAGE.SPE, 'Spe'], [STAGE.ACC, 'accuracy'], [STAGE.EVA, 'evasion'],
];
const NO_STAGES = [0, 0, 0, 0, 0, 0, 0, 0];

interface MonLike {
  species: number;
  level: number;
  hp: number;
  maxHp: number;
  types: [number, number];
  stats: Stats | null;
}

function toBattler(data: Gen4Data, m: MonLike, extra: BattleExtras): Battler4 {
  const s = m.stats ?? { atk: 0, def: 0, spd: 0, spc: 0, spdef: 0 };
  return {
    species: m.species,
    level: m.level,
    hp: m.hp,
    maxHp: m.maxHp,
    types: m.types,
    atk: s.atk,
    def: s.def,
    spe: s.spd,
    spa: s.spc,
    spd: s.spdef ?? s.spc,
    stages: extra.stages,
    ability: data.abilityName(extra.ability),
    item: data.itemName(extra.item) ?? '',
    status: extra.status,
    ivs: extra.ivs,
    friendship: extra.friendship,
  };
}

const sign = (n: number) => (n > 0 ? `+${n}` : `−${-n}`);
const stageText = (stages: number[]) =>
  STAGE_LABELS.filter(([i]) => stages[i])
    .map(([i, l]) => `${l} ${sign(stages[i])}`)
    .join(', ');

export function gen4Battle(data: Gen4Data, snap: Snapshot): BattleInfo | null {
  const enemy = snap.enemy;
  if (!enemy) return null;
  const sp = data.species[enemy.species];
  const foeExtra = enemy.extra ?? { ability: 0, item: 0, stages: NO_STAGES, status: 0, status2: 0, ivs: 0, friendship: 0 };
  const foe = toBattler(data, enemy, foeExtra);
  const rows = (moves: number[], att: Battler4, def: Battler4): DamageRow[] =>
    moves
      .filter((id) => id > 0 && data.moves[id])
      .map((id) => {
        const mv = data.moves[id];
        // Hidden Power shows the type it really has.
        return { move: id, name: mv.name, type: resolve(mv, att).type, result: calcDamage4(mv, att, def) };
      });

  const facts: string[] = [];
  if (foeExtra.ability) facts.push(`Ability: ${data.abilityName(foeExtra.ability)}`);
  if (foeExtra.item) facts.push(`Holding ${data.itemName(foeExtra.item) ?? `item ${foeExtra.item}`}`);
  const st = stageText(foeExtra.stages);
  if (st) facts.push(st);

  let danger: BattleInfo['danger'] = null;
  const bm = snap.battleMon;
  if (bm?.extra) {
    const me = toBattler(data, bm, bm.extra);
    const myName = snap.party[snap.activeSlot]?.nickname ?? data.speciesName(bm.species);
    const foeName = data.speciesName(enemy.species);
    const mySpeed = battleSpeed4(me);
    const foeSpeed = battleSpeed4(foe);
    const myStages = stageText(bm.extra.stages);
    danger = {
      myName,
      foeName,
      myHp: bm.hp,
      myMaxHp: bm.maxHp,
      theirs: rows(enemy.moves, foe, me),
      mine: rows(bm.moves, me, foe),
      note:
        'Ranges count stat changes, the physical/special split, common abilities and held items; not weather, Reflect or Light Screen. ' +
        (myStages ? `${myName}: ${myStages}. ` : '') +
        (mySpeed > foeSpeed ? `${myName} is faster.` : mySpeed < foeSpeed ? `${foeName} is faster.` : 'Speed tie.') +
        (snap.field?.double ? ' Double battle: only the first foe is shown.' : ''),
    };
  }

  const t = enemy.trainerNo ? data.trainer(enemy.trainerNo) : null;
  const cls = t ? data.trainerClassName(t.cls) : undefined;
  return {
    baseStats: sp
      ? [
          { label: 'HP', value: sp.base.hp },
          { label: 'Atk', value: sp.base.atk },
          { label: 'Def', value: sp.base.def },
          { label: 'SpA', value: sp.base.spa },
          { label: 'SpD', value: sp.base.spd },
          { label: 'Spe', value: sp.base.spe },
        ]
      : [],
    owner: t ? `${[cls, enemy.trainerName || t.name].filter(Boolean).join(' ')}'s Pokémon` : null,
    team: t?.party ?? [],
    facts,
    danger,
    bench: snap.party
      .map((m, i) => ({ m, i }))
      .filter(({ m, i }) => i !== snap.activeSlot && m.hp > 0)
      .map(({ m }) => {
        const extra: BattleExtras = { ability: m.ability ?? 0, item: m.item ?? 0, stages: NO_STAGES, status: m.status, status2: 0, ivs: m.ivs ?? 0, friendship: m.friendship ?? 0 };
        const b = toBattler(data, m, extra);
        return {
          key: m.key,
          species: m.species,
          nickname: m.nickname,
          moves: rows(m.moves, b, foe).map((r) => ({ name: r.name, type: r.type, eff: effOf(r.result) })),
        };
      }),
  };
}
