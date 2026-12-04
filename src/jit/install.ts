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
  /**
   * The browser runs Wasm tail calls, so compiled code can go straight on to
   * the next compiled region (the core's `jit_tail_calls`).
   */
  tailCalls: boolean;
  /** Debugging: sees each module's bytes before it's compiled. */
  onModule?: (bytes: Uint8Array) => void;
}

/** A module whose function tail-calls through a table (`return_call_indirect`). */
const TAIL_CALL_PROBE = Uint8Array.of(
  ...[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00],
  ...[0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f], // type 0: () -> i32
  ...[0x03, 0x02, 0x01, 0x00], // one function of type 0
  ...[0x04, 0x04, 0x01, 0x70, 0x00, 0x01], // a funcref table
  ...[0x0a, 0x09, 0x01, 0x07, 0x00, 0x41, 0x00, 0x13, 0x00, 0x00, 0x0b], // i32.const 0; return_call_indirect
);

let tailCalls: boolean | undefined;
function supportsTailCalls(): boolean {
  tailCalls ??= (() => {
    try {
      return WebAssembly.validate(TAIL_CALL_PROBE);
    } catch {
      return false;
    }
  })();
  return tailCalls;
}

export function jitHost(): JitHost {
  let x: CoreExports | null = null;
  let env: Record<string, unknown> | null = null;
  const host: JitHost = {
    compileMs: 0,
    tailCalls: supportsTailCalls(),
    attach(exports) {
      x = exports as unknown as CoreExports;
      env = { mem: x.memory, table: x.__indirect_function_table };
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
