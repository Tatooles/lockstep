import { useEffect, useState } from 'react';
import { GbaSession } from '../gba/session.ts';
import { NdsSession } from '../nds/session.ts';
import { Session } from '../platform/session.ts';
import { db, type RomRecord } from '../platform/storage.ts';
import { Library } from './Library.tsx';
import { Play } from './Play.tsx';

export function App() {
  const [session, setSession] = useState<Session | GbaSession | NdsSession | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [opening, setOpening] = useState(false);

  const open = async (rom: RomRecord) => {
    setOpening(true);
    setError(null);
    try {
      const full = rom.data ? rom : await db.getRom(rom.key);
      if (!full) throw new Error('That game is no longer on this device.');
      if (full.system === 'nds') {
        await import('../gen4/register.ts');
        setSession(await NdsSession.open(full));
      } else {
        setSession(full.system === 'gba' ? await GbaSession.open(full) : await Session.open(full));
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setOpening(false);
    }
  };

  const close = async () => {
    try {
      if (session) await session.destroy();
    } catch (err) {
      // Leave anyway: a failed final write (storage full) must not strand the player.
      console.warn('Saving on exit failed', err);
      setError(`Your latest progress couldn’t be saved on this device: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setSession(null);
    }
  };

  useEffect(() => {
    if (!session) document.title = 'Lockstep';
  }, [session]);

  if (session) return <Play session={session} onExit={close} />;
  return <Library onOpen={open} opening={opening} error={error} />;
}
