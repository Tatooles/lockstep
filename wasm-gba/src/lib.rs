// Lockstep's Game Boy Advance core, compiled to Wasm with a small C ABI
// in the same style as wasm-core/. No BIOS image: SWIs are emulated in Rust.
//
// Memory is allocated in `alloc` and `init`, and by the JIT as it compiles, so
// the Wasm heap can grow at any frame: hosts must re-take typed-array views
// over it when `memory.buffer` changes (src/gba/gba.ts does).

pub mod apu;
pub mod bios;
pub mod cpu;
pub mod gba;
pub mod jit;
pub mod ppu;
pub mod rtc;
pub mod save;
pub mod sys;

use gba::Gba;

static mut GBA: *mut Gba = core::ptr::null_mut();
static mut STATE: *mut u8 = core::ptr::null_mut();

#[inline(always)]
fn gba() -> &'static mut Gba {
    unsafe { &mut *GBA }
}

pub(crate) fn gba_mut() -> &'static mut Gba {
    gba()
}

/// Points the helpers' `gba_mut()` at `g` (always the same machine). Called
/// right before compiled code runs, so the pointer the helpers use is derived
/// from the caller's `&mut` and the compiler can't assume the call leaves
/// the machine untouched.
#[inline(always)]
pub(crate) fn lend(g: &mut Gba) {
    unsafe { GBA = g as *mut Gba };
}

/// Run hot code through the ARM-to-Wasm JIT (1) or only the interpreter (0).
#[no_mangle]
pub extern "C" fn set_jit(on: u32) {
    gba().set_jit(on != 0);
}

/// JIT debugging (tools/jit-check.ts, tools/bench-gba.ts). `op`:
/// - 0: compile at most `v` regions (bisecting a divergence); 1: the entry of
///   the last region translated.
/// - 2: check `v` calls per entry against the interpreter (see jit::verify);
///   3 mismatches, 4 calls checked, 5 and 6 the first mismatching entry and
///   block, 7 its buffers (v: 0 before, 1 compiled, 2 interpreted, 3 and 4
///   the (pc, time) traces), 8 the buffers' size, 9 jit_offsets()[v],
///   10 trace v's length, 11 a trace record's size.
/// - 12: compile entries reached `v` times (1 = every entry, for tests).
/// - 13: start the histogram; 14 its top 24 (pc, count) pairs (v: 0
///   interpreted steps, 4 compiled calls, 2 compiled cycles).
/// - 15: the v-th entry that didn't compile (bit 31: installing failed).
/// - 16: name functions after their entry for profilers (v = 1).
/// - 17: drop all code past v module bytes (arm_jit::MAX_LIVE_BYTES).
#[no_mangle]
pub extern "C" fn jit_debug(op: u32, v: u32) -> u32 {
    let j = jit::jit();
    match op {
        0 => {
            j.max_compiles = v;
            0
        }
        1 => j.last_pc,
        2 => {
            jit::verify::set(v);
            0
        }
        3 => jit::verify::v().mismatches,
        4 => jit::verify::v().checked,
        5 => jit::verify::v().key,
        6 => jit::verify::v().block,
        7 => jit::verify::ptr(v),
        8 => core::mem::size_of::<gba::Gba>() as u32,
        9 => cpu::jit_offsets()[v as usize] as u32,
        10 => jit::verify::trace_len(v),
        11 => core::mem::size_of::<(u32, u64)>() as u32,
        12 => {
            j.hot_threshold = v.clamp(1, 0xFFFF) as u16;
            unsafe { jit::HEAT_ALL = v == 1 };
            0
        }
        13 => {
            unsafe { jit::verify::HISTO = Some(Default::default()) };
            0
        }
        14 => {
            static mut TOP: Vec<u32> = Vec::new();
            #[allow(static_mut_refs)]
            unsafe {
                jit::verify::histo_top(&mut TOP, v);
                TOP.as_ptr() as u32
            }
        }
        15 => j.failed_pcs.get(v as usize).copied().unwrap_or(0),
        16 => {
            j.tr.names = v != 0;
            0
        }
        17 => {
            j.max_live_bytes = v as u64;
            0
        }
        _ => 0,
    }
}

/// JIT counters for benchmarks: 0 compiled regions, 1 failed, 2 invalidated,
/// 3 module bytes, 4 translated instructions, 5 calls into compiled code,
/// 6 interpreter steps (of which 8 after compiled code asked for one, 9 at
/// pcs with no entry, 10 at interpret-only entries, 11 where the prefetch
/// didn't match), 7 translations dropped for a cost-accounting bug, 12 and 13
/// cycles run compiled and interpreted, 14 cache entries evicted, 15 times
/// all code was dropped for size (arm_jit::MAX_LIVE_BYTES).
#[no_mangle]
pub extern "C" fn jit_stat(i: u32) -> f64 {
    let s = jit::jit().stats;
    (match i {
        0 => s.compiled as u64,
        1 => s.failed as u64,
        2 => s.invalidated as u64,
        3 => s.bytes,
        4 => s.insns,
        5 => s.calls,
        6 => s.interp_steps,
        7 => jit::jit().tr.bad_flow as u64,
        8 => s.after_interp,
        9 => s.miss,
        10 => s.negative,
        11 => s.pipe_mismatch,
        12 => s.cycles_jit,
        13 => s.cycles_interp,
        14 => s.evicted,
        15 => s.flushes as u64,
        _ => 0,
    }) as f64
}

/// Reserve `len` bytes for the host to copy a ROM into.
#[no_mangle]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    Box::into_raw(vec![0u8; len].into_boxed_slice()) as *mut u8
}

/// Build a GBA from a ROM previously copied into `alloc(len)`. The ROM buffer
/// is kept for the life of the module.
#[no_mangle]
pub extern "C" fn init(ptr: *mut u8, len: usize) {
    let rom: &'static [u8] = unsafe { core::slice::from_raw_parts(ptr, len) };
    unsafe {
        if GBA.is_null() {
            GBA = Box::into_raw(Gba::new_boxed(rom));
            STATE = Box::into_raw(vec![0u8; core::mem::size_of::<Gba>()].into_boxed_slice()) as *mut u8;
        } else {
            (*GBA).power_on(rom);
        }
    }
}

/// Power cycle, keeping save memory.
#[no_mangle]
pub extern "C" fn reset() {
    let g = gba();
    let rom = g.sys.rom_slice();
    g.power_on(rom);
}

/// Run to the next VBlank. Returns 1 if stopped at a hook address instead
/// (call again to continue the frame), 0 when the frame is done.
#[no_mangle]
pub extern "C" fn run_frame() -> u32 {
    gba().run_frame()
}

#[no_mangle]
pub extern "C" fn frame_ptr() -> *const u32 {
    gba().sys.ppu.frame.as_ptr()
}

/// Buttons, active high: A B Select Start Right Left Up Down R L (bits 0..9).
#[no_mangle]
pub extern "C" fn set_keys(mask: u32) {
    gba().sys.set_keys(mask as u16);
}

#[no_mangle]
pub extern "C" fn cycles() -> f64 {
    gba().sys.now as f64
}

// ---- CPU ----

/// 0..15 = r0..r15 (r15 = next instruction), 16 = CPSR.
#[no_mangle]
pub extern "C" fn reg(i: u32) -> u32 {
    let c = &gba().cpu;
    match i {
        15 => c.next_pc(),
        0..=14 => c.r[i as usize],
        16 => c.get_cpsr(),
        _ => 0,
    }
}

#[no_mangle]
pub extern "C" fn set_reg(i: u32, v: u32) {
    if i < 15 {
        gba().cpu.r[i as usize] = v;
    }
}

// ---- hooks ----

#[no_mangle]
pub extern "C" fn hook_add(addr: u32) -> u32 {
    gba().hooks.add(addr) as u32
}

#[no_mangle]
pub extern "C" fn hook_clear() {
    gba().hooks.clear();
}

#[no_mangle]
pub extern "C" fn hook_hit() -> u32 {
    gba().hooks.hit
}

// ---- memory ----

/// Side-effect-free reads (IO reads are plain register reads).
#[no_mangle]
pub extern "C" fn peek8(addr: u32) -> u32 {
    gba().sys.read8_raw(addr)
}

#[no_mangle]
pub extern "C" fn peek16(addr: u32) -> u32 {
    gba().sys.read16_raw(addr)
}

#[no_mangle]
pub extern "C" fn peek32(addr: u32) -> u32 {
    gba().sys.read32_raw(addr)
}

#[no_mangle]
pub extern "C" fn poke8(addr: u32, v: u32) {
    gba().sys.write8_raw(addr, v as u8);
}

#[no_mangle]
pub extern "C" fn poke16(addr: u32, v: u32) {
    gba().sys.write16_raw(addr, v as u16);
}

#[no_mangle]
pub extern "C" fn poke32(addr: u32, v: u32) {
    gba().sys.write32_raw(addr, v);
}

#[no_mangle]
pub extern "C" fn ewram_ptr() -> *mut u8 {
    gba().sys.ewram.as_mut_ptr()
}

#[no_mangle]
pub extern "C" fn iwram_ptr() -> *mut u8 {
    gba().sys.iwram.as_mut_ptr()
}

#[no_mangle]
pub extern "C" fn vram_ptr() -> *mut u8 {
    gba().sys.vram.as_mut_ptr()
}

#[no_mangle]
pub extern "C" fn palette_ptr() -> *mut u8 {
    gba().sys.palette.as_mut_ptr()
}

#[no_mangle]
pub extern "C" fn oam_ptr() -> *mut u8 {
    gba().sys.oam.as_mut_ptr()
}

// ---- cartridge save ----

#[no_mangle]
pub extern "C" fn save_ptr() -> *mut u8 {
    gba().sys.save.data.as_mut_ptr()
}

#[no_mangle]
pub extern "C" fn save_len() -> u32 {
    gba().sys.save.len() as u32
}

#[no_mangle]
pub extern "C" fn save_kind() -> u32 {
    gba().sys.save.kind as u32
}

#[no_mangle]
pub extern "C" fn save_dirty() -> u32 {
    gba().sys.save.dirty as u32
}

#[no_mangle]
pub extern "C" fn set_save_dirty(v: u32) {
    gba().sys.save.dirty = v != 0;
}

/// Local wall-clock time for the cartridge RTC, in seconds since 1970.
#[no_mangle]
pub extern "C" fn set_time(unix_local: f64) {
    gba().sys.rtc.unix = unix_local;
}

// ---- audio ----

#[no_mangle]
pub extern "C" fn set_audio(enabled: u32) {
    gba().sys.set_audio(enabled != 0);
}

#[no_mangle]
pub extern "C" fn audio_ptr() -> *const f32 {
    gba().sys.apu.buffer.as_ptr()
}

#[no_mangle]
pub extern "C" fn audio_write_pos() -> u32 {
    gba().sys.apu.write_pos
}

#[no_mangle]
pub extern "C" fn audio_read_pos() -> u32 {
    gba().sys.apu.read_pos
}

#[no_mangle]
pub extern "C" fn audio_set_read_pos(p: u32) {
    gba().sys.apu.read_pos = p;
}

// ---- save states ----
// A state is the machine's bytes: the struct holds no pointers but the ROM's,
// which load_state keeps. Only valid for the same layout: the host prefixes
// each state with STATE_VERSION and the size and checks both on load.

/// Bump whenever `Gba`'s layout or meaning changes, so hosts reject states
/// saved by an older core even when the size happens to match.
pub const STATE_VERSION: u32 = 1;

#[no_mangle]
pub extern "C" fn state_version() -> u32 {
    STATE_VERSION
}

#[no_mangle]
pub extern "C" fn state_size() -> u32 {
    core::mem::size_of::<Gba>() as u32
}

#[no_mangle]
pub extern "C" fn state_ptr() -> *mut u8 {
    unsafe { STATE }
}

#[no_mangle]
pub extern "C" fn save_state() {
    unsafe {
        core::ptr::copy_nonoverlapping(GBA as *const u8, STATE, core::mem::size_of::<Gba>());
    }
}

#[no_mangle]
pub extern "C" fn load_state() {
    let g = gba();
    let (rom, rom_len) = (g.sys.rom, g.sys.rom_len);
    unsafe {
        core::ptr::copy_nonoverlapping(STATE as *const u8, GBA as *mut u8, core::mem::size_of::<Gba>());
    }
    let g = gba();
    g.sys.rom = rom;
    g.sys.rom_len = rom_len;
    jit::retime(&g.sys);
}

/// Turn scanline rendering off to measure the CPU and system alone.
#[no_mangle]
pub extern "C" fn set_render(enabled: u32) {
    gba().sys.render = enabled != 0;
}

/// Cycles the CPU has spent halted since power-on (compare with `cycles`).
#[no_mangle]
pub extern "C" fn idle_cycles() -> f64 {
    gba().sys.idle_cycles as f64
}

/// Debugging (tools/jit-check.ts): field offsets and sizes in the machine
/// state, to name the bytes where compiled code and the interpreter differ.
#[no_mangle]
pub extern "C" fn debug_offset(i: u32) -> u32 {
    use core::mem::offset_of;
    (match i {
        0 => offset_of!(gba::Gba, cpu),
        1 => offset_of!(gba::Gba, sys),
        2 => offset_of!(gba::Gba, hooks),
        3 => core::mem::size_of::<gba::Gba>(),
        4 => core::mem::size_of::<sys::Sys>(),
        5 => offset_of!(sys::Sys, ewram),
        6 => offset_of!(sys::Sys, iwram),
        7 => offset_of!(sys::Sys, vram),
        8 => offset_of!(sys::Sys, io),
        9 => offset_of!(sys::Sys, bios),
        10 => offset_of!(sys::Sys, ppu),
        11 => offset_of!(sys::Sys, apu),
        12 => offset_of!(sys::Sys, save),
        13 => offset_of!(sys::Sys, rtc),
        14 => offset_of!(sys::Sys, timers),
        15 => offset_of!(sys::Sys, dmas),
        16 => offset_of!(sys::Sys, palette),
        17 => offset_of!(sys::Sys, oam),
        18 => core::mem::size_of::<ppu::Ppu>(),
        19 => core::mem::size_of::<apu::Apu>(),
        20 => core::mem::size_of::<save::Save>(),
        21 => core::mem::size_of::<sys::Dma>(),
        22 => offset_of!(sys::Dma, src),
        23 => offset_of!(sys::Dma, dst),
        24 => offset_of!(sys::Dma, count),
        25 => offset_of!(sys::Dma, ctrl),
        26 => offset_of!(sys::Dma, isrc),
        27 => offset_of!(sys::Dma, idst),
        28 => offset_of!(sys::Dma, icount),
        29 => offset_of!(sys::Sys, dma_active),
        30 => offset_of!(sys::Sys, frame_done),
        31 => offset_of!(sys::Sys, ime),
        32 => offset_of!(sys::Sys, halted),
        33 => offset_of!(sys::Sys, irq_line),
        34 => offset_of!(sys::Sys, intr_wait),
        35 => offset_of!(sys::Sys, prefetch),
        36 => offset_of!(sys::Sys, idle_skip),
        37 => offset_of!(sys::Sys, render),
        38 => offset_of!(sys::Sys, ie),
        39 => offset_of!(sys::Sys, if_),
        40 => offset_of!(sys::Sys, keys),
        41 => offset_of!(sys::Sys, bios_latch),
        42 => offset_of!(sys::Sys, frames),
        43 => offset_of!(sys::Sys, idle_cycles),
        44 => offset_of!(sys::Sys, wait16),
        45 => offset_of!(sys::Sys, now),
        _ => 0,
    }) as u32
}
