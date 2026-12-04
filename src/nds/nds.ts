// Nintendo DS core: a thin wrapper over the Rust core in wasm-nds/, compiled
// to lockstep_nds.wasm. The ROM stays in JavaScript memory: the core asks for
// 4 KB pages through the nds_rom_read import, so a 512 MB cartridge never has
// to fit in the Wasm heap.

import { jitHost, type JitHost } from '../jit/install.ts';

export const NDS_W = 256;
export const NDS_H = 192;
/** 33.51 MHz ARM7 / (355 dots x 263 lines x 6 cycles). */
export const NDS_FPS = 33513982 / (355 * 263 * 6);

/** Bit per button, pressed = 1 (the core's set_keys order). */
export const NdsKey = {
  A: 1,
  B: 2,
  Select: 4,
  Start: 8,
  Right: 16,
  Left: 32,
  Up: 64,
  Down: 128,
  R: 256,
  L: 512,
  X: 1024,
  Y: 2048,
} as const;

interface Exports {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  init(ptr: number, len: number): void;
  reset(): void;
  run_frame(): void;
  top_ptr(): number;
  bottom_ptr(): number;
  set_keys(mask: number): void;
  set_touch(down: number, x: number, y: number): void;
  set_render(on: number): void;
  set_time(secs: number): void;
  save_ptr(): number;
  save_len(): number;
  save_dirty(): number;
  peek32(addr: number): number;
  idle_permille(): number;
  set_audio(on: number): void;
  audio_ptr(): number;
  audio_write_pos(): number;
  audio_read_pos(): number;
  audio_set_read_pos(p: number): void;
  state_version(): number;
  state_size(): number;
  state_ptr(): number;
  save_state(): void;
  load_state(): void;
  main_ptr(): number;
  poke8(a: number, v: number): void;
  poke16(a: number, v: number): void;
  poke32(a: number, v: number): void;
  set_jit(on: number): void;
  /** Absent from builds before tail-call chaining (`?wasm=` runs of older cores). */
  jit_tail_calls?(on: number): void;
  jit_stat(cpu: number, i: number): number;
  jit_debug(cpu: number, op: number, v: number): number;
}

/** Floats in the core's audio ring: interleaved stereo at AUDIO_RATE. */
export const AUDIO_LEN = 16384;
export const AUDIO_RATE = 32768;

/** Views into the core's memory, for the Wasm buffer they were made on. */
interface Views {
  buf: ArrayBuffer;
  top: Uint8ClampedArray;
  bottom: Uint8ClampedArray;
  main: Uint8Array;
  save: Uint8Array;
  audio: Float32Array;
}

/** Save states start with "LNDS", the core's state version, the machine size and the game's header ID. */
const STATE_MAGIC = 0x53444e4c;
const STATE_HEADER = 32;
/** Seconds from 1970 to 2000. */
const EPOCH_2000 = 946684800;

export class Nds {
  readonly x: Exports;
  private readonly romId: Uint8Array;
  /** Compiles the JIT's code (see src/jit/install.ts). */
  readonly jit: JitHost = jitHost();
  private v: Views | null = null;

  static async create(module: WebAssembly.Module, rom: Uint8Array): Promise<Nds> {
    const nds = new Nds(rom);
    const inst = await WebAssembly.instantiate(module, nds.imports(rom));
    nds.attach(inst);
    return nds;
  }

  static createSync(module: WebAssembly.Module, rom: Uint8Array): Nds {
    const nds = new Nds(rom);
    nds.attach(new WebAssembly.Instance(module, nds.imports(rom)));
    return nds;
  }

  private readonly romLength: number;

  private constructor(rom: Uint8Array) {
    this.x = null as unknown as Exports;
    this.romLength = rom.length;
    // Game code, maker code, unit code, version and header checksum.
    this.romId = Uint8Array.of(...rom.subarray(0x0c, 0x14), rom[0x1e], rom[0x15e], rom[0x15f], rom[0x12], 0, 0, 0, 0);
  }

  private imports(rom: Uint8Array): WebAssembly.Imports {
    return {
      env: {
        nds_rom_read: (off: number, dst: number, len: number) => {
          const mem = new Uint8Array(this.x.memory.buffer, dst, len);
          mem.set(rom.subarray(off, off + len));
        },
        jit_install: (ptr: number, len: number, slot: number) => this.jit.install(ptr, len, slot),
      },
    };
  }

  private attach(inst: WebAssembly.Instance): void {
    (this as { x: Exports }).x = inst.exports as unknown as Exports;
    this.jit.attach(inst.exports);
    this.x.jit_tail_calls?.(this.jit.tailCalls ? 1 : 0);
    this.x.init(0, this.romLength);
    this.setTime(new Date());
  }

  /**
   * Views into Wasm memory, rebuilt whenever it has grown (the JIT allocates
   * when it compiles, flushes, drops code a write landed on, or loads a
   * state), so read them through the getters rather than keeping them.
   */
  private views(): Views {
    const x = this.x;
    const buf = x.memory.buffer;
    if (this.v?.buf !== buf) {
      this.v = {
        buf,
        top: new Uint8ClampedArray(buf, x.top_ptr(), NDS_W * NDS_H * 4),
        bottom: new Uint8ClampedArray(buf, x.bottom_ptr(), NDS_W * NDS_H * 4),
        main: new Uint8Array(buf, x.main_ptr(), 0x400000),
        save: new Uint8Array(buf, x.save_ptr(), x.save_len()),
        audio: new Float32Array(buf, x.audio_ptr(), AUDIO_LEN),
      };
    }
    return this.v;
  }

  /** RGBA8888, 256×192. */
  get top(): Uint8ClampedArray {
    return this.views().top;
  }

  /** RGBA8888, 256×192. */
  get bottom(): Uint8ClampedArray {
    return this.views().bottom;
  }

  /** 4 MB main RAM (0x02000000). Read it here; write with x.poke8/16/32, which drop compiled code. */
  get main(): Uint8Array {
    return this.views().main;
  }

  /** Cartridge save (512 KB flash), writable in place. */
  get save(): Uint8Array {
    return this.views().save;
  }

  /** The core's audio ring (see AUDIO_LEN). */
  get audioRing(): Float32Array {
    return this.views().audio;
  }

  /** Run to the next VBlank. */
  runFrame(): void {
    this.x.run_frame();
  }

  setKeys(mask: number): void {
    this.x.set_keys(mask);
  }

  /** Touch the bottom screen at (x, y) pixels, or release. */
  setTouch(down: boolean, x = 0, y = 0): void {
    this.x.set_touch(down ? 1 : 0, Math.max(0, Math.min(255, x | 0)), Math.max(0, Math.min(191, y | 0)));
  }

  set render(on: boolean) {
    this.x.set_render(on ? 1 : 0);
  }

  /**
   * Run hot ARM9 and ARM7 code compiled to WebAssembly (src/jit) instead of
   * interpreting it. Off by default.
   */
  set jitEnabled(on: boolean) {
    this.x.set_jit(on ? 1 : 0);
  }

  set audio(on: boolean) {
    this.x.set_audio(on ? 1 : 0);
  }

  /** Local wall-clock time for the DS clock. */
  setTime(d: Date): void {
    this.x.set_time(d.getTime() / 1000 - d.getTimezoneOffset() * 60 - EPOCH_2000);
  }

  get saveDirty(): boolean {
    return this.x.save_dirty() === 1;
  }

  reset(): void {
    this.x.reset();
  }

  discardAudio(): void {
    this.x.audio_set_read_pos(this.x.audio_write_pos());
  }

  get idle(): { arm9: number; arm7: number } {
    const v = this.x.idle_permille();
    return { arm9: (v >>> 16) / 1000, arm7: (v & 0xffff) / 1000 };
  }

  saveState(): Uint8Array {
    const x = this.x;
    x.save_state();
    const size = x.state_size();
    const out = new Uint8Array(STATE_HEADER + size);
    const dv = new DataView(out.buffer);
    dv.setUint32(0, STATE_MAGIC, true);
    dv.setUint32(4, x.state_version(), true);
    dv.setUint32(8, size, true);
    out.set(this.romId, 12);
    out.set(new Uint8Array(x.memory.buffer, x.state_ptr(), size), STATE_HEADER);
    return out;
  }

  /** Throws (leaving the machine untouched) if the state is from another core version or game. */
  loadState(state: Uint8Array): void {
    const x = this.x;
    const size = x.state_size();
    if (state.length < STATE_HEADER) throw new Error('Not a save state');
    const dv = new DataView(state.buffer, state.byteOffset, state.byteLength);
    if (dv.getUint32(0, true) !== STATE_MAGIC) throw new Error('Not a Nintendo DS save state');
    if (dv.getUint32(4, true) !== x.state_version() || dv.getUint32(8, true) !== size || state.length !== STATE_HEADER + size) {
      throw new Error('This save state is from an older version of Lockstep and can no longer be loaded');
    }
    for (let i = 0; i < this.romId.length; i++) {
      if (this.romId[i] !== state[12 + i]) throw new Error('This save state is for a different game');
    }
    const ptr = x.state_ptr();
    new Uint8Array(x.memory.buffer, ptr, size).set(state.subarray(STATE_HEADER));
    x.load_state();
    // The state may have been taken mid-touch; the pen follows the pointer, not the state.
    this.setTouch(false);
    // The state's flash goes to storage only when the game next saves, so loading
    // an older state never overwrites a newer in-game save by itself.
    x.save_dirty();
  }
}
