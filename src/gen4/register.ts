// Registers Gen 4 Pokémon tracking with the DS session (Gen 5 isn't supported yet).

import { registerTracking } from '../nds/session.ts';
import { endlessRepel, Gen4Reader, hasLayout } from './reader.ts';
import { detectGen4, Gen4Data } from './rom.ts';

registerTracking((rom) => {
  const game = detectGen4(rom);
  if (!game || !hasLayout(game.family)) return null;
  try {
    const data = new Gen4Data(rom, game);
    const reader = new Gen4Reader(data);
    const repel = endlessRepel(reader);
    const reset = () => {
      reader.reset();
      repel.forget();
    };
    return { data, read: (main) => reader.read(main), repel: repel.apply, reset };
  } catch (err) {
    console.warn('Gen 4 tracking unavailable', err);
    return null;
  }
});
