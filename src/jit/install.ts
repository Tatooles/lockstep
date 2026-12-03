// Host side of the ARM-to-Wasm JIT (arm-jit/ in Rust). The core translates hot
// ARM code into WebAssembly module bytes and calls the `jit_install` import;
// we compile them, link them to the core's memory and helper functions, and
// put the function in the core's function table, where the core calls it.

const HELPERS = ['r8', 'r16', 'r32', 'w8', 'w16', 'w32', 'mulc', 'mulch', 'idle', 'trace', 'psr'] as const;

interface CoreExports {
  memory: WebAssembly.Memory;
  __indirect_function_table: WebAssembly.Table;
}

export interface JitHost {
  /** The `env.jit_install` import for the core. */
  install(ptr: number, len: number, slot: number): number;
  /** Call once the core is instantiated. */
  attach(exports: WebAssembly.Exports): void;
  /** Wall time spent compiling, ms. */
  compileMs: number;
  /** Debugging: sees each module's bytes before it's compiled. */
  onModule?: (bytes: Uint8Array) => void;
}

export function jitHost(): JitHost {
  let x: CoreExports | null = null;
  let env: Record<string, unknown> | null = null;
  const host: JitHost = {
    compileMs: 0,
    attach(exports) {
      x = exports as unknown as CoreExports;
      env = { mem: x.memory };
      for (const h of HELPERS) env[h] = (exports as Record<string, unknown>)[`jit_${h}`];
    },
    install(ptr, len, slot) {
      if (!x || !env) return 0;
      if (len === 0) {
        // The core dropped this slot's function: let the browser free it.
        x.__indirect_function_table.set(slot, null);
        return slot;
      }
      const t0 = performance.now();
      try {
        const bytes = new Uint8Array(x.memory.buffer, ptr, len).slice();
        host.onModule?.(bytes);
        const inst = new WebAssembly.Instance(new WebAssembly.Module(bytes), { env } as WebAssembly.Imports);
        const table = x.__indirect_function_table;
        const idx = slot !== 0 ? slot : table.grow(1);
        table.set(idx, inst.exports.f0 as WebAssembly.ExportValue);
        return idx;
      } catch (e) {
        if (typeof process !== 'undefined' && process.env?.JIT_DEBUG) console.error('jit install failed', e);
        return 0;
      } finally {
        host.compileMs += performance.now() - t0;
      }
    },
  };
  return host;
}
