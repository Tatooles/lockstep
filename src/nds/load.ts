// Fetches and compiles the DS core (lockstep_nds.wasm) in the browser.

import { Nds } from './nds.ts';
import wasmUrl from './lockstep_nds.wasm?url';

let compiled: Promise<WebAssembly.Module> | null = null;

function wasmModule(): Promise<WebAssembly.Module> {
  compiled ??= (async () => {
    try {
      return await WebAssembly.compileStreaming(fetch(wasmUrl));
    } catch {
      const res = await fetch(wasmUrl);
      return WebAssembly.compile(await res.arrayBuffer());
    }
  })();
  return compiled;
}

export async function createNds(rom: Uint8Array): Promise<Nds> {
  if (typeof WebAssembly !== 'object') {
    throw new Error("This browser can't run WebAssembly, which the emulator needs. On iPhone, Lockdown Mode can turn it off.");
  }
  try {
    const nds = await Nds.create(await wasmModule(), rom);
    // The DS JIT is opt-in (?jit=1): it's about 1.3× in Chromium, no faster
    // in Safari, and its compiled code costs memory.
    if (typeof location !== 'undefined' && new URLSearchParams(location.search).get('jit') === '1') nds.jitEnabled = true;
    return nds;
  } catch (err) {
    compiled = null;
    throw new Error(`The emulator failed to load: ${err instanceof Error ? err.message : String(err)}`);
  }
}
