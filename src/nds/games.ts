// Pokémon DS games by cartridge game code (first three letters; the fourth is the region).

export type NdsPokemonVersion = 'diamond' | 'pearl' | 'platinum' | 'heartgold' | 'soulsilver' | 'black' | 'white' | 'black2' | 'white2';

const BY_CODE: Record<string, NdsPokemonVersion> = {
  ADA: 'diamond',
  APA: 'pearl',
  CPU: 'platinum',
  IPK: 'heartgold',
  IPG: 'soulsilver',
  IRB: 'black',
  IRA: 'white',
  IRE: 'black2',
  IRD: 'white2',
};

export const NDS_VERSION_LABEL: Record<NdsPokemonVersion, string> = {
  diamond: 'Diamond version',
  pearl: 'Pearl version',
  platinum: 'Platinum version',
  heartgold: 'HeartGold version',
  soulsilver: 'SoulSilver version',
  black: 'Black version',
  white: 'White version',
  black2: 'Black 2 version',
  white2: 'White 2 version',
};

/** The Pokémon game a DS game code belongs to, any region. */
export function ndsPokemonVersion(code: string): NdsPokemonVersion | null {
  return BY_CODE[code.slice(0, 3)] ?? null;
}

/** English cartridges: E (Americas), O (international English, Gen 5), P (Europe, English). */
export function isEnglishCode(code: string): boolean {
  return /[EOP]$/.test(code);
}
