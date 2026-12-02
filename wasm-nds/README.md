# Lockstep DS core (spike)

A Nintendo DS core in Rust, compiled to `wasm32-unknown-unknown` with the same
small C ABI style as `wasm-gba/`. This is the spike for issue #9: can our own
interpreter run Gen 4/5 Pokémon fast enough on a phone?

It boots straight from the cartridge header. No Nintendo BIOS or firmware image
is needed or used.

## Status

Pokémon Platinum boots through the copyright screens, the Game Freak intro and
the title screen into Professor Rowan's new-game intro. Text, menus, touch
buttons and 2D sprites work. **3D isn't rendered yet**: the geometry engine is a
stub (its FIFO is always empty, its IRQ is level-triggered so the SDK's async
display-list sends finish), so 3D scenes (the overworld, battles, the title's
Giratina) are blank.

## What's here

| File | What |
| --- | --- |
| `src/arm.rs` | ARM interpreter for both CPUs, copied from `wasm-gba/src/cpu.rs`. `Bus::V5` selects ARMv5TE for the ARM9 (CLZ, BLX, LDRD/STRD, QADD family, SMULxy family, interworking loads to PC, MRC/MCR) at compile time, so each CPU gets its own monomorphized interpreter. |
| `src/sys.rs` | Memory maps for both CPUs (main RAM, shared WRAM with WRAMCNT, ARM7 WRAM, ITCM/DTCM from CP15), IO, interrupts, timers, DMA (both sets, including card and GX FIFO modes), IPC sync and FIFOs, divider and square root, display timing, sound channel busy timing, CP15. |
| `src/vram.rs` | VRAM banks A–I and their mapping, in 16 KB pages (overlapping banks are ORed on read). |
| `src/gpu.rs` | Both 2D engines: text, affine and extended BGs (16-bit-entry affine tiles, 256-color and direct-color bitmaps, mode 6), extended palettes, tile and bitmap sprites with 1D boundaries, windows, blending, master brightness, VRAM display mode, screen swap. 3D register stub. |
| `src/cart.rs` | Card commands (0xB7 reads, chip ID), ROM transfer timing and card IRQ/DMA; 512 KB SPI flash save on AUXSPI. |
| `src/spi.rs` | Power management, a synthesized firmware image (header, Wi-Fi slots, user settings with English and a touchscreen calibration), and the touchscreen controller. |
| `src/rtc.rs` | The ARM7's serial RTC. |
| `src/bios.rs` | HLE of both BIOSes' SWIs, plus a few words of real ARM code at the BIOS IRQ vectors. |
| `src/nds.rs` | Direct boot (loads both binaries, sets up what the BIOS and firmware leave in RAM) and the frame loop, which runs the CPUs in turn in 512-tick slices up to the next event. |
| `src/lib.rs` | The C ABI. |
| `src/bin/run.rs` | Native runner: screenshots, scripted buttons and touches, PC profiler, memory dumps. |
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

## Not done

- 3D (geometry engine and rasterizer), sound mixing, display capture, mosaic,
  the 3D layer's blending.
- Save types other than 512 KB flash (fine for Pokémon D/P/Pt/HG/SS/B/W/B2/W2).
- Measuring in browsers and on an iPhone; the overworld (blocked on 3D and on
  getting through the intro by hand).
- Speed work: page-table memory access, a cheaper renderer, idle-loop
  detection for ARM code (the SDK mostly halts properly, so both CPUs already
  idle 85–92% here).
