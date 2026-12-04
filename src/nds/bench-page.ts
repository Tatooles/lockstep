// bench-nds.html (dev server only): loads /roms/<name>.nds (+ <name>.ndsstate, a save state
// from tools/jit-check-nds.ts --save) from the dev server and measures
// uncapped CPU-only speed (rendering off) in chunks of 600 frames, walking
// left and right, without reloading: how speed settles as the JIT warms up.
// ?rom=<name>&chunks=<n>&jit=1&auto=1&label=<text> (the DS JIT is opt-in, as in
// the app). &render=1 draws every frame (what fast-forward costs); &cap=<MB>
// sets the JIT's compiled-code cap; &wasm=<url> loads another build of the
// core (e.g. main's, put next to the ROMs) for before/after runs.

import { Nds, NDS_FPS, NDS_H, NDS_W, NdsKey } from './nds.ts';
import wasmUrl from './lockstep_nds.wasm?url';

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const out = $<HTMLPreElement>('out');
const runBtn = $<HTMLButtonElement>('run');
const speedEl = $<HTMLDivElement>('speed');
const ctx = $<HTMLCanvasElement>('screen').getContext('2d')!;
const params = new URLSearchParams(location.search);
const name = params.get('rom') ?? 'platinum';
const chunks = Number(params.get('chunks') ?? 8);
const jit = params.get('jit') === '1';
const render = params.get('render') === '1';
const cap = Number(params.get('cap') ?? 0);

let nds: Nds | null = null;
let romLabel = '';
let lines: string[] = [];

function log(s: string) {
  lines.push(s);
  out.textContent = lines.join('\n');
}

async function fetchBytes(url: string): Promise<Uint8Array | null> {
  const res = await fetch(url);
  if (!res.ok) return null;
  const buf = new Uint8Array(await res.arrayBuffer());
  // Vite answers unknown paths with index.html.
  if (buf.length < 1024 || (buf[0] === 0x3c && buf[1] === 0x21)) return null;
  return buf;
}

async function load(rom: Uint8Array, st: Uint8Array | null, label: string) {
  const url = params.get('wasm') ?? wasmUrl;
  const module = await WebAssembly.compileStreaming(fetch(url)).catch(async () =>
    WebAssembly.compile(await (await fetch(url)).arrayBuffer()),
  );
  nds = await Nds.create(module, rom);
  nds.x.set_time(849571200);
  nds.audio = false;
  let loaded = false;
  if (st) {
    try {
      nds.loadState(st);
      loaded = true;
    } catch (e) {
      log(`state not loaded: ${(e as Error).message}`);
    }
  }
  nds.jitEnabled = jit;
  if (jit && cap) for (const cpu of [0, 1]) nds.x.jit_debug(cpu, 17, cap * 1048576);
  romLabel = `${label}${loaded ? ' (overworld state)' : ' (from power-on, no state)'}`;
  nds.runFrame();
  ctx.putImageData(new ImageData(new Uint8ClampedArray(nds.top), NDS_W, NDS_H), 0, 0);
  lines = [`ROM: ${romLabel}`, `JIT: ${jit ? 'on' : 'off (?jit=1 turns it on)'}`];
  out.textContent = lines.join('\n');
  runBtn.disabled = false;
  runBtn.textContent = `Run benchmark (${chunks} × 600 frames)`;
}

async function run() {
  if (!nds) return;
  runBtn.disabled = true;
  lines = [`ROM: ${romLabel}`, `JIT: ${jit ? 'on' : 'off (?jit=1 turns it on)'}`, `${render ? 'Drawing every frame' : 'CPU-only'}, ms/frame per 600 frames:`];
  nds.render = render;
  const per: number[] = [];
  for (let c = 0, f = 0; c < chunks; c++) {
    const t0 = performance.now();
    for (let i = 0; i < 600; i++, f++) {
      nds.setKeys(f % 120 < 60 ? NdsKey.Left : NdsKey.Right);
      nds.runFrame();
    }
    const ms = (performance.now() - t0) / 600;
    per.push(ms);
    log(`  ${ms.toFixed(3)} (${(1000 / NDS_FPS / ms).toFixed(1)}x)`);
    runBtn.textContent = `${c + 1}/${chunks}`;
    await new Promise((res) => setTimeout(res, 0));
  }
  nds.render = true;
  const best = Math.min(...per);
  speedEl.textContent = `${(1000 / NDS_FPS / best).toFixed(1)}× real time`;
  log(`UA: ${navigator.userAgent}`);
  // JIT counters per CPU (see jit_stat in wasm-nds/src/lib.rs).
  const stats = jit ? [0, 1].map((cpu) => [0, 2, 3, 5, 6, 8, 9, 10, 14, 15].map((i) => nds!.x.jit_stat(cpu, i))) : null;
  if (stats) log(`JIT stats [compiled, invalidated, bytes, calls, interp, asked, miss, negative, evicted, flushes]: ${JSON.stringify(stats)}`);
  // Report to the dev server (tools/out/bench-results.jsonl); harmless if absent.
  fetch('/__bench-result', {
    method: 'POST',
    body: JSON.stringify({ at: new Date().toISOString(), core: 'nds', rom: romLabel, ua: navigator.userAgent, label: params.get('label') ?? '', wasm: params.get('wasm') ?? '', jit, render, cap, steadyMsPerFrame: per, stats }),
  }).catch(() => {});
  runBtn.disabled = false;
  runBtn.textContent = 'Run again';
}

runBtn.onclick = run;
$<HTMLButtonElement>('copy').onclick = () => navigator.clipboard?.writeText(out.textContent ?? '');
$<HTMLInputElement>('file').onchange = async (e) => {
  const f = (e.target as HTMLInputElement).files?.[0];
  if (f) await load(new Uint8Array(await f.arrayBuffer()), null, f.name);
};

const rom = await fetchBytes(`/roms/${name}.nds`);
if (rom) {
  await load(rom, await fetchBytes(`/roms/${name}.ndsstate`), `${name}.nds`);
  if (params.has('auto')) run();
} else {
  runBtn.textContent = 'No ROM';
  log(`/roms/${name}.nds not found on the server. Pick a ROM file below.`);
}
