// A Nintendo DS play session: emulator + frame loop + audio + touch +
// Nuzlocke tracker (Gen 4 and 5 Pokémon) + persistence. Exposes the same view
// and methods as platform/session.ts and gba/session.ts, so the play screen
// works with any of them.

import { Button, Face, Shoulder } from '../core/constants.ts';
import { RingResampler } from '../gba/resample.ts';
import { AudioOut } from '../platform/audio.ts';
import { SPEEDS, type GrindSettings, type SessionView } from '../platform/session.ts';
import { db, type RomRecord, type StateRecord } from '../platform/storage.ts';
import type { Dex } from '../run/dex.ts';
import type { Snapshot } from '../run/events.ts';
import type { Milestone } from '../run/milestones.ts';
import { Tracker } from '../run/tracker.ts';
import type { Rules, Run } from '../run/types.ts';
import { createNds } from './load.ts';
import { AUDIO_RATE, NDS_FPS, NDS_H, NDS_W, NdsKey, type Nds } from './nds.ts';

/** What a supported Pokémon game plugs in: its data and a RAM reader. */
export interface NdsTracking {
  data: Dex & { version: string; readMilestones(): Milestone[] };
  read(main: Uint8Array): Snapshot;
  /** Keep the repel counter topped up (Endless Repel); returns false if unsupported. */
  repel?(main: Uint8Array, poke16: (a: number, v: number) => void, on: boolean): void;
  /** Forget anything carried between reads (after a reset or a state load). */
  reset?(): void;
}

/** Plugged in by the Gen 4/5 modules (kept out of this file so they load only for DS). */
export type TrackingFactory = (rom: Uint8Array) => NdsTracking | null;
let trackingFactory: TrackingFactory | null = null;
export function registerTracking(f: TrackingFactory): void {
  trackingFactory = f;
}

const KEY_BIT: Record<number, number> = {
  [Button.Right]: NdsKey.Right,
  [Button.Left]: NdsKey.Left,
  [Button.Up]: NdsKey.Up,
  [Button.Down]: NdsKey.Down,
  [Button.A]: NdsKey.A,
  [Button.B]: NdsKey.B,
  [Button.Select]: NdsKey.Select,
  [Button.Start]: NdsKey.Start,
  [Shoulder.L]: NdsKey.L,
  [Shoulder.R]: NdsKey.R,
  [Face.X]: NdsKey.X,
  [Face.Y]: NdsKey.Y,
};

/** Save-state thumbnails: both screens at half size. */
export const THUMB_W = NDS_W / 2;
export const THUMB_H = NDS_H;

const FRAME_MS = 1000 / NDS_FPS;
const TRACK_EVERY = 4;
const BUDGET_MS = 13;
const VSYNC_TOLERANCE = 0.02;
export class NdsSession {
  readonly nds: Nds;
  readonly rom: RomRecord;
  readonly system = 'nds' as const;
  readonly data: NdsTracking['data'] | null;
  readonly tracker: Tracker;
  readonly audio = new AudioOut();
  private tracking: NdsTracking | null;
  private frameNo = 0;
  private resampler = new RingResampler();
  private audioWasOn: boolean | null = null;

  private canvas: CanvasRenderingContext2D | null = null;
  private image: ImageData | null = null;
  private canvasEl: HTMLCanvasElement | null = null;
  private touchPointer: number | null = null;

  private keys = 0;
  private raf = 0;
  private last = 0;
  private acc = 0;
  private paused = false;
  private hidden = false;
  private speed = 1;
  private muted = false;
  private fpsFrames = 0;
  private fpsAt = 0;
  private fps = 0;
  private emuTime = 0;
  private emuFrames = 0;
  private emuMs: number | null = null;
  private undrawn = false;
  private vsyncMs = 0;
  private clockAt = 0;
  private repel = false;
  /** Whether the cartridge save holds anything (a game that has never saved exports nothing useful). */
  private saved = false;
  /** In-game saves seen (the core's dirty bit is consumed when read) and the newest one in storage. */
  private saveGen = 0;
  private storedGen = 0;
  /** Emulation is held while the cartridge save is swapped (slot loads, imports), so the game can't write meanwhile. */
  private holds = 0;

  private view: SessionView;
  private listeners = new Set<() => void>();
  private publishAt = 0;
  private sramTimer = 0;
  private resumeTimer = 0;
  private rev = 0;
  private destroyed = false;
  private onHide = () => this.handleHide();
  private onVis = () => (document.visibilityState === 'hidden' ? this.handleHide() : this.handleShow());

  private constructor(rom: RomRecord, romData: Uint8Array, sav: Uint8Array | undefined, nds: Nds) {
    this.rom = rom;
    this.nds = nds;
    if (sav && sav.length >= nds.save.length) {
      nds.save.set(sav.subarray(0, nds.save.length));
      this.saved = nds.save.some((b) => b !== 0xff);
    }
    this.tracking = trackingFactory?.(romData) ?? null;
    this.data = this.tracking?.data ?? null;
    this.tracker = new Tracker(this.data, rom.key, this.data?.readMilestones() ?? [], () => this.publish(), { wildStartDelay: 2 });
    this.view = this.buildView();
  }

  /** The ROM bytes: DS ROMs are stored apart from the library record (they're large). */
  static async romBytes(rom: RomRecord): Promise<Uint8Array> {
    if (rom.data && rom.data.length > 0) return rom.data;
    const blob = await db.getKv<Blob | Uint8Array>(`romdata:${rom.key}`);
    if (!blob) throw new Error('That game is no longer on this device.');
    if (blob instanceof Uint8Array) return blob;
    return new Uint8Array(await blob.arrayBuffer());
  }

  static async open(rom: RomRecord): Promise<NdsSession> {
    const data = await NdsSession.romBytes(rom);
    const sav = await db.getSram(rom.key);
    const s = new NdsSession(rom, data, sav, await createNds(data));
    try {
      const resume = await db.getState<Uint8Array>(rom.key, 'resume');
      if (resume) {
        try {
          s.nds.loadState(resume.state);
          s.nds.setTime(new Date());
          s.updateSaved();
        } catch (err) {
          console.warn('Could not restore resume state', err);
          await db.deleteState(rom.key, 'resume');
        }
      }
      await s.tracker.restore();
      await db.putRom({ ...rom, data: new Uint8Array(0), version: s.data?.version ?? rom.version, lastPlayedAt: Date.now() });
      // The game may have been removed while it was loading (removal deletes the ROM data first).
      if (!(await db.hasKv(`romdata:${rom.key}`))) {
        await db.deleteRom(rom.key);
        throw new Error('That game is no longer on this device.');
      }
    } catch (err) {
      // A session that never opened writes nothing back.
      s.discard();
      throw err;
    }
    s.start();
    return s;
  }

  // ---- external store for React ----
  subscribe = (fn: () => void): (() => void) => {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  };

  getView = (): SessionView => this.view;

  private buildView(): SessionView {
    return {
      ...this.tracker.view(),
      paused: this.paused,
      speed: this.speed,
      fps: this.fps,
      muted: this.muted,
      version: this.data?.version ?? null,
      grind: null,
      grindEnd: null,
      emuMs: this.emuMs,
      rev: this.rev,
    };
  }

  private publish(): void {
    this.rev++;
    this.view = this.buildView();
    for (const l of this.listeners) l();
  }

  // ---- rendering and touch ----
  attachCanvas(canvas: HTMLCanvasElement | null): void {
    if (this.canvasEl) {
      this.canvasEl.removeEventListener('pointerdown', this.onPointer);
      this.canvasEl.removeEventListener('pointermove', this.onPointer);
      this.canvasEl.removeEventListener('pointerup', this.onPointerUp);
      this.canvasEl.removeEventListener('pointercancel', this.onPointerUp);
      this.canvasEl.removeEventListener('lostpointercapture', this.onPointerUp);
    }
    this.canvasEl = canvas;
    this.releaseTouch();
    if (!canvas) {
      this.canvas = null;
      return;
    }
    canvas.width = NDS_W;
    canvas.height = NDS_H * 2;
    canvas.style.touchAction = 'none';
    canvas.addEventListener('pointerdown', this.onPointer);
    canvas.addEventListener('pointermove', this.onPointer);
    canvas.addEventListener('pointerup', this.onPointerUp);
    canvas.addEventListener('pointercancel', this.onPointerUp);
    canvas.addEventListener('lostpointercapture', this.onPointerUp);
    const ctx = canvas.getContext('2d', { alpha: false });
    if (!ctx) return;
    this.canvas = ctx;
    this.image = ctx.createImageData(NDS_W, NDS_H * 2);
    this.present();
  }

  /** Canvas pixel under a pointer, in bottom-screen coordinates, or null above it. */
  private touchPoint(e: PointerEvent): { x: number; y: number } | null {
    const c = this.canvasEl;
    if (!c) return null;
    const r = c.getBoundingClientRect();
    // The canvas may be letterboxed by object-fit: contain.
    const scale = Math.min(r.width / NDS_W, r.height / (NDS_H * 2));
    const w = NDS_W * scale;
    const h = NDS_H * 2 * scale;
    const left = r.left + (r.width - w) / 2;
    const top = r.top + (r.height - h) / 2;
    const x = (e.clientX - left) / scale;
    const y = (e.clientY - top) / scale - NDS_H;
    if (x < 0 || x >= NDS_W || y < 0 || y >= NDS_H) return null;
    return { x, y };
  }

  private onPointer = (e: PointerEvent): void => {
    if (e.type === 'pointermove' && this.touchPointer !== e.pointerId) return;
    const p = this.touchPoint(e);
    if (e.type === 'pointerdown') {
      if (!p) return;
      e.preventDefault();
      this.touchPointer = e.pointerId;
      this.canvasEl?.setPointerCapture(e.pointerId);
      void this.audio.unlock();
    }
    if (p) this.nds.setTouch(true, p.x, p.y);
  };

  private onPointerUp = (e: PointerEvent): void => {
    if (this.touchPointer !== e.pointerId) return;
    this.releaseTouch();
  };

  private releaseTouch(): void {
    this.touchPointer = null;
    this.nds.setTouch(false);
  }

  private present(): void {
    if (!this.canvas || !this.image) return;
    const n = NDS_W * NDS_H * 4;
    this.image.data.set(this.nds.top, 0);
    this.image.data.set(this.nds.bottom, n);
    this.canvas.putImageData(this.image, 0, 0);
  }

  // ---- loop ----
  private start(): void {
    this.last = performance.now();
    this.fpsAt = this.last;
    const loop = (now: number) => {
      if (this.destroyed) return;
      this.raf = requestAnimationFrame(loop);
      this.tick(now);
    };
    this.raf = requestAnimationFrame(loop);
    this.sramTimer = window.setInterval(() => this.persistSave().catch(warnStorage), 2000);
    this.resumeTimer = window.setInterval(() => this.saveResume().catch(warnStorage), 30000);
    document.addEventListener('visibilitychange', this.onVis);
    window.addEventListener('pagehide', this.onHide);
  }

  private tick(now: number): void {
    let dt = now - this.last;
    this.last = now;
    if (dt > 100) dt = FRAME_MS;
    else if (dt > 0) this.vsyncMs = this.vsyncMs ? this.vsyncMs * 0.95 + dt * 0.05 : dt;
    if (this.paused || this.hidden || this.holds) return;
    const nds = this.nds;
    if (now - this.clockAt > 1000) {
      this.clockAt = now;
      nds.setTime(new Date());
    }
    const audioOn = this.speed === 1 && !this.muted && this.audio.ready;
    if (audioOn !== this.audioWasOn) {
      nds.audio = audioOn;
      nds.discardAudio();
      this.resampler.reset();
      this.audioWasOn = audioOn;
    }
    const budget = Math.min(Math.max(BUDGET_MS, this.vsyncMs * 0.8), 40);
    const perRefresh = Math.round(this.vsyncMs / FRAME_MS);
    const locked = this.speed === 1 && perRefresh >= 1 && Math.abs(this.vsyncMs - perRefresh * FRAME_MS) <= perRefresh * FRAME_MS * VSYNC_TOLERANCE;
    let due: number;
    let n: number;
    if (locked) {
      due = Math.min(Math.max(1, Math.round(dt / FRAME_MS)), perRefresh * 3);
      n = due;
      this.acc = 0;
    } else {
      this.acc += dt * this.speed;
      due = Math.floor(this.acc / FRAME_MS);
      n = Math.min(due, Math.max(1, Math.floor(budget / Math.max(this.emuMs ?? 1, 0.05))));
    }
    const t0 = performance.now();
    nds.setKeys(this.keys);
    let frames = 0;
    let cost = this.emuMs ?? 0;
    while (frames < n) {
      const start = performance.now();
      const draw = frames === n - 1 || this.undrawn || start - t0 + cost > budget;
      nds.render = draw;
      nds.runFrame();
      if (draw) this.undrawn = false;
      cost = performance.now() - start;
      if (!locked) this.acc -= FRAME_MS;
      frames++;
      if (++this.frameNo % TRACK_EVERY === 0) this.track();
      if (performance.now() - t0 > budget) {
        if (!draw) this.undrawn = true;
        break;
      }
    }
    if (!locked && frames < due) this.acc = Math.min(this.acc, FRAME_MS);
    if (frames > 0) {
      this.emuTime += performance.now() - t0;
      this.emuFrames += frames;
      this.present();
      this.fpsFrames += frames;
      if (audioOn) this.flushAudio();
    }
    this.stats(now);
    if (now - this.publishAt > 250) {
      this.publishAt = now;
      this.tracker.expireToasts(now);
      this.publish();
    }
  }

  private stats(now: number): void {
    if (now - this.fpsAt <= 1000) return;
    this.fps = Math.round((this.fpsFrames * 1000) / (now - this.fpsAt));
    this.fpsFrames = 0;
    this.fpsAt = now;
    if (this.emuFrames > 0) this.emuMs = this.emuTime / this.emuFrames;
    this.emuTime = this.emuFrames = 0;
  }

  // ---- auto-grind (Game Boy and GBA only for now) ----
  grindProblem(_targetLevel: number): string | null {
    return 'Auto-grind is not available for DS games yet.';
  }

  startGrind(_settings: GrindSettings): string | null {
    return this.grindProblem(0);
  }

  stopGrind(): void {}

  dismissGrindEnd(): void {
    this.setPaused(false);
  }

  get grinding(): boolean {
    return false;
  }

  // ---- tracker ----
  private track(): void {
    const t = this.tracking;
    if (!t) return;
    t.repel?.(this.nds.main, (a, v) => this.nds.x.poke16(a, v), this.repel);
    const snap = t.read(this.nds.main);
    if (!snap.valid) return;
    if (this.tracker.observe(snap)) this.publish();
  }

  dismissToast(id: number): void {
    this.tracker.dismissToast(id);
    this.publish();
  }

  startRun(name: string, rules: Partial<Rules>): Promise<Run> {
    return this.tracker.startRun(name, rules);
  }

  endRun(): Promise<void> {
    return this.tracker.endRun();
  }

  updateRun(mut: (run: Run) => void): void {
    this.tracker.updateRun(mut);
  }

  setPalette(_id: string): void {}

  setRepel(on: boolean): void {
    this.repel = on;
  }

  private flushAudio(): void {
    const x = this.nds.x;
    const read = x.audio_read_pos();
    const write = x.audio_write_pos();
    if (read === write) return;
    const sr = this.audio.sampleRate;
    const target = sr * 0.06;
    const err = (target - this.audio.buffered) / target;
    const outRate = sr * (1 + Math.max(-0.006, Math.min(0.006, err * 0.012)));
    const { l, r } = this.resampler.drain(this.nds.audioRing, read, write, AUDIO_RATE / outRate);
    x.audio_set_read_pos(write);
    if (l.length) this.audio.push(l, r);
  }

  private clearAudio(): void {
    this.audio.clear();
    this.nds.discardAudio();
    this.resampler.reset();
    this.audioWasOn = null;
  }

  // ---- input & controls ----
  press(button: number, down: boolean): void {
    const bit = KEY_BIT[button];
    if (bit === undefined) return;
    this.keys = down ? this.keys | bit : this.keys & ~bit;
    this.nds.setKeys(this.keys);
    if (down) void this.audio.unlock();
  }

  setSpeed(speed: number): void {
    this.speed = speed;
    this.acc = 0;
    this.clearAudio();
    this.publish();
  }

  cycleSpeed(): void {
    const i = SPEEDS.indexOf(this.speed as (typeof SPEEDS)[number]);
    this.setSpeed(SPEEDS[(i + 1) % SPEEDS.length]);
  }

  setPaused(p: boolean): void {
    this.paused = p;
    if (p) {
      this.clearAudio();
      this.releaseTouch();
    }
    this.last = performance.now();
    this.acc = 0;
    this.publish();
  }

  setMuted(m: boolean): void {
    this.muted = m;
    this.clearAudio();
    this.publish();
  }

  reset(): void {
    this.nds.reset();
    this.nds.setTime(new Date());
    this.tracking?.reset?.();
    this.tracker.resync();
    this.clearAudio();
    this.present();
  }

  // ---- save states ----
  private thumb(): Uint8Array {
    const out = new Uint32Array(THUMB_W * THUMB_H);
    const screens = [this.nds.top, this.nds.bottom];
    for (let s = 0; s < 2; s++) {
      const f = screens[s];
      const src = new Uint32Array(f.buffer, f.byteOffset, NDS_W * NDS_H);
      for (let y = 0; y < NDS_H / 2; y++) {
        for (let x = 0; x < THUMB_W; x++) out[(s * (NDS_H / 2) + y) * THUMB_W + x] = src[y * 2 * NDS_W + x * 2];
      }
    }
    return new Uint8Array(out.buffer);
  }

  canUseStates(): boolean {
    return !this.tracker.run?.rules.noSaveStates;
  }

  async saveSlot(slot: string): Promise<void> {
    if (!this.canUseStates()) throw new Error('Save states are disabled for this run');
    await db.putState({
      key: `${this.rom.key}:${slot}`,
      romKey: this.rom.key,
      slot,
      savedAt: Date.now(),
      state: this.nds.saveState(),
      thumb: this.thumb(),
      runId: this.tracker.run?.id ?? null,
    });
  }

  async loadSlot(slot: string): Promise<boolean> {
    if (!this.canUseStates()) throw new Error('Save states are disabled for this run');
    const rec = await db.getState<Uint8Array>(this.rom.key, slot);
    if (!rec) return false;
    this.holds++;
    try {
      // Keep a pending in-game save before the state replaces it in memory (a failed write stops the load).
      await this.persistSave();
      this.nds.loadState(rec.state);
    } finally {
      this.holds--;
    }
    this.updateSaved();
    this.nds.setTime(new Date());
    this.tracking?.reset?.();
    this.tracker.resync();
    this.clearAudio();
    this.present();
    return true;
  }

  listSlots(): Promise<StateRecord<Uint8Array>[]> {
    return db.listStates<Uint8Array>(this.rom.key);
  }

  // ---- persistence ----
  private async persistSave(): Promise<void> {
    const n = this.nds;
    if (n.saveDirty) {
      this.saveGen++;
      this.updateSaved();
    }
    const gen = this.saveGen;
    if (gen === this.storedGen) return;
    await db.putSram(this.rom.key, n.save.slice());
    // Writes commit in order, so this one holds every save up to `gen` (a newer failed one stays pending).
    this.storedGen = Math.max(this.storedGen, gen);
  }

  private async saveResume(): Promise<void> {
    await db.putState({
      key: `${this.rom.key}:resume`,
      romKey: this.rom.key,
      slot: 'resume',
      savedAt: Date.now(),
      state: this.nds.saveState(),
      runId: this.tracker.run?.id ?? null,
    });
  }

  async flush(): Promise<void> {
    await Promise.all([this.persistSave(), this.saveResume(), this.tracker.save()]);
  }

  private handleHide(): void {
    this.hidden = true;
    this.audio.suspend();
    this.releaseTouch();
    this.flush().catch(warnStorage);
  }

  private handleShow(): void {
    this.hidden = false;
    this.last = performance.now();
    this.acc = 0;
    this.clearAudio();
    this.audio.resume();
  }

  get hasSave(): boolean {
    return this.saved;
  }

  private updateSaved(): void {
    const saved = this.nds.save.some((b) => b !== 0xff);
    if (saved !== this.saved) {
      this.saved = saved;
      this.publish();
    }
  }

  exportSave(): Blob {
    return new Blob([this.nds.save.slice()], { type: 'application/octet-stream' });
  }

  async importSave(data: Uint8Array): Promise<void> {
    const len = this.nds.save.length;
    // Other emulators' .sav files may carry a footer after the flash contents.
    if (data.length < len) throw new Error(`Save file is ${data.length} bytes; expected ${len}`);
    this.holds++;
    try {
      // Store any pending in-game save first, so a failed import can put it back.
      await this.persistSave();
      const before = this.nds.save.slice();
      this.nds.save.set(data.subarray(0, len));
      this.saveGen++;
      try {
        await this.persistSave();
      } catch (err) {
        this.nds.save.set(before);
        this.storedGen = this.saveGen;
        throw err;
      } finally {
        this.updateSaved();
      }
      await db.deleteState(this.rom.key, 'resume');
      this.reset();
    } finally {
      this.holds--;
    }
  }

  async destroy(): Promise<void> {
    this.discard();
    await this.flush();
  }

  /** Stop and release everything without writing anything back. */
  private discard(): void {
    this.destroyed = true;
    cancelAnimationFrame(this.raf);
    clearInterval(this.sramTimer);
    clearInterval(this.resumeTimer);
    this.attachCanvas(null);
    this.tracker.dispose();
    document.removeEventListener('visibilitychange', this.onVis);
    window.removeEventListener('pagehide', this.onHide);
    void this.audio.ctx?.close();
  }
}

function warnStorage(err: unknown): void {
  console.warn('Saving to storage failed', err);
}
