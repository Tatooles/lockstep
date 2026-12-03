# Lockstep DS core (spike)

A Nintendo DS core in Rust, compiled to `wasm32-unknown-unknown` with the same
small C ABI style as `wasm-gba/`. This is the spike for issue #9: can our own
interpreter run Gen 4/5 Pokémon fast enough on a phone?

It boots straight from the cartridge header. No Nintendo BIOS or firmware image
is needed or used.

## Status

Pokémon Platinum and HeartGold boot through their intros, and Platinum plays
from a new game into the overworld: 2D, 3D (the overworld, Rowan's scenes,
the title's Giratina), touch, sound and saves all work. Save states are the
raw machine (both CPUs and `Sys`), so they're tied to the core version.

## What's here

| File | What |
| --- | --- |
| `src/arm.rs` | ARM interpreter for both CPUs, copied from `wasm-gba/src/cpu.rs`. `Bus::V5` selects ARMv5TE for the ARM9 (CLZ, BLX, LDRD/STRD, QADD family, SMULxy family, interworking loads to PC, MRC/MCR) at compile time, so each CPU gets its own monomorphized interpreter. |
| `src/sys.rs` | Memory maps for both CPUs (main RAM, shared WRAM with WRAMCNT, ARM7 WRAM, ITCM/DTCM from CP15), IO, interrupts, timers, DMA (both sets, including card and GX FIFO modes), IPC sync and FIFOs, divider and square root, display timing, sound channel busy timing, CP15. |
| `src/vram.rs` | VRAM banks A–I and their mapping, in 16 KB pages (overlapping banks are ORed on read). |
| `src/gpu.rs` | Both 2D engines: text, affine and extended BGs (16-bit-entry affine tiles, 256-color and direct-color bitmaps, mode 6), extended palettes, tile and bitmap sprites with 1D boundaries, windows, blending, master brightness, VRAM display mode, screen swap, and the 3D layer as BG0 (with its per-pixel alpha). |
| `src/gx.rs` | The 3D geometry engine: command FIFO and ports, matrix stacks, lighting, texture coordinate transforms, strips, clipping, culling, viewport, box/position/vector tests, SWAP_BUFFERS at VBlank. |
| `src/r3d.rs` | Software rasterizer: perspective-correct scanline fill, all seven texture formats, modulate/decal/toon/highlight/shadow, alpha test and blending, translucent polygon IDs, Z and W buffers, edge marking, fog, clear color and depth. |
| `src/snd.rs` | The ARM7's 16 sound channels (PCM8, PCM16, IMA-ADPCM, PSG, noise) mixed into a stereo ring at 32768 Hz. |
| `src/cart.rs` | Card commands (0xB7 reads, chip ID), ROM transfer timing and card IRQ/DMA; 512 KB SPI flash save on AUXSPI. |
| `src/spi.rs` | Power management, a synthesized firmware image (header, Wi-Fi slots, user settings with English and a touchscreen calibration) whose flash takes writes, and the touchscreen controller. |
| `src/rtc.rs` | The ARM7's serial RTC. |
| `src/bios.rs` | HLE of both BIOSes' SWIs, plus a few words of real ARM code at the BIOS IRQ vectors. |
| `src/nds.rs` | Direct boot (loads both binaries, sets up what the BIOS and firmware leave in RAM) and the frame loop, which runs the CPUs in turn in 512-tick slices up to the next event. |
| `src/jit.rs` | The DS side of the ARM-to-Wasm JIT (`arm-jit/`): each CPU's memory map and timing for the translator, the helpers compiled code calls, and the dispatcher that replaces `run9`/`run7`'s interpreter loop when the JIT is on. Both CPUs share one code-line map (a bit each), so writes from either CPU or DMA drop what either compiled. Off by default (`set_jit`). |
| `src/lib.rs` | The C ABI. |
| `src/bin/run.rs` | Native runner: screenshots, scripted buttons and touches, save states (`--load`, `--save`), RAM dumps, WAV capture, PC profiler. |
| `src/bin/sst.rs` | SingleStepTests ARM7TDMI runner (ARMv4 path). |

Time is counted in ARM9 cycles. Memory timing is a rough model (about one
cycle per access on the ARM9, slower main RAM on the ARM7), not cycle-accurate.

## ROM access

The ROM can be copied into Wasm memory (`alloc` + `init(ptr, len)`) or left with
the host (`init(0, len)`): the core then asks for 4 KB pages through the
`env.nds_rom_read(offset, dst, len)` import. With Platinum's 128 MB ROM served
that way, the Wasm heap is 8.1 MB, so Black 2/White 2's 512 MB ROMs don't need
to fit in Wasm memory. In the browser the pages can come from the ROM's
IndexedDB blob with `FileReaderSync` in a worker, so the ROM needn't sit in
memory at all.

## Results

```sh
cargo run --release --bin run -- ../roms/platinum.nds 3000 --norender --keys 2000:start,2300:start
cargo run --release --bin sst -- <path>/test-roms/gba/sst/v1
node tools/build-wasm-nds.ts && node tools/bench-nds.ts roms/platinum.nds 3000 --norender
```

Platinum, power-on through the title into the intro (3000 frames), M-series Mac:

| | CPU only | With 2D rendering |
| --- | --- | --- |
| Native | 28–30× real time | 15× |
| Wasm in Node (V8), ROM served by host | 21.7× | 10.2× |

- Interpreter throughput: 170–186 MIPS natively across both CPUs. These scenes use
  only 6–12 M instructions per emulated second (the ARM9 is halted ~85% of the
  time), which is why they run so far above real time.
- A DS game pegging the ARM9 needs roughly 30–40 MIPS. At V8 Wasm's ~0.77× of
  native and the iPhone's ~0.45× of desktop V8 (from the GBA spike), that's about
  1.5× real time on an iPhone 17 in the worst case, around 3× for a game using
  half the ARM9, before any 3D rasterization cost. That sits between #9's
  thresholds (≥4×: interpreter; <2×: JIT first), so it needs measuring on the
  phone, in a busy scene.
- SingleStepTests ARM7TDMI: 2,247,268 / 2,250,000 (99.88%), the same as the GBA
  core. There's no equivalent ARMv5 suite run yet.
- The 2D renderer is unoptimized (per-pixel VRAM lookups) and costs about as
  much as the CPUs.

Platinum's overworld (Lucas's bedroom, 1200 frames, M-series Mac, native):
11.7× real time with the CPUs only, 6.6× with both screens and 3D drawn. The
3D rasterizer and the 2D renderer each cost about as much as the CPUs. At the
ratios above that's roughly 3–4× on an iPhone in fast-forward (which skips
drawing frames nobody sees). Much more than that needs a JIT.

## Not done

- Display capture, mosaic, 3D anti-aliasing, polygon/vertex RAM limits.
- Save types other than 512 KB flash (fine for Pokémon D/P/Pt/HG/SS/B/W/B2/W2).
- Speed work: page-table memory access, a cheaper 2D renderer and rasterizer,
  a JIT.
- Gen 5 (Black/White) hasn't been tried.
