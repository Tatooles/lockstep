// Lockstep DS core: both CPUs, the DS memory map and peripherals, and the 2D
// engines, booted directly from the cartridge (no BIOS or firmware images).
//
// The C ABI follows wasm-gba/. The ROM can live in Wasm memory (`alloc` +
// `init(ptr, len)`) or stay with the host (`init(0, len)`), which then serves
// 4 KB pages through the `nds_rom_read(off, dst, len)` import, so a 512 MB
// Black 2/White 2 ROM never has to fit in the Wasm heap.

pub mod arm;
/// Wall-clock time per subsystem (native profiling, `prof` feature).
pub mod prof {
    pub const NAMES: [&str; 8] = ["arm9", "arm7", "events", "render2d", "render3d", "gx", "dma", "snd"];
    pub static mut NS: [u64; 8] = [0; 8];
    #[cfg(feature = "prof")]
    pub struct Guard(usize, std::time::Instant);
    #[cfg(feature = "prof")]
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { NS[self.0] += self.1.elapsed().as_nanos() as u64 };
        }
    }
    #[cfg(feature = "prof")]
    #[inline(always)]
    pub fn time(i: usize) -> Guard {
        Guard(i, std::time::Instant::now())
    }
    #[cfg(not(feature = "prof"))]
    #[inline(always)]
    pub fn time(_i: usize) {}
}
pub mod bios;
pub mod cart;
pub mod gpu;
pub mod gx;
pub mod jit;
pub mod nds;
pub mod png;
pub mod r3d;
pub mod rtc;
pub mod snd;
pub mod spi;
pub mod sys;
pub mod vram;

use nds::Nds;

static mut NDS: *mut Nds = core::ptr::null_mut();

#[inline(always)]
fn nds() -> &'static mut Nds {
    unsafe { &mut *NDS }
}

/// The machine, for the JIT's helpers (compiled code calls them).
#[inline(always)]
pub(crate) fn nds_mut() -> &'static mut Nds {
    nds()
}

/// Points the helpers' `nds_mut()` at `n` (always the same machine). Called
/// right before compiled code runs, so the pointer the helpers use is derived
/// from the caller's `&mut` and the compiler can't assume the call leaves the
/// machine untouched.
#[inline(always)]
pub(crate) fn lend(n: &mut Nds) {
    unsafe { NDS = n as *mut Nds };
}

/// Run hot code through the ARM-to-Wasm JIT (1) or only the interpreter (0),
/// on both CPUs.
#[no_mangle]
pub extern "C" fn set_jit(on: u32) {
    nds().set_jit(on != 0);
}

/// The host supports Wasm tail calls and passes the function table to
/// compiled code as "env"."table" (1), or not (0, the default). Takes effect
/// at the next set_jit.
#[no_mangle]
pub extern "C" fn jit_tail_calls(on: u32) {
    jit::set_tail_calls(on != 0);
}

/// JIT counters for CPU `cpu` (0 ARM9, 1 ARM7), numbered as in the GBA
/// core's jit_stat: 0 compiled regions, 1 failed, 2 invalidated, 3 module
/// bytes, 4 translated instructions, 5 calls into compiled code, 6
/// interpreter steps (8 after compiled code asked for one, 9 at pcs with no
/// entry, 10 at interpret-only entries, 11 where the prefetch didn't match),
/// 7 translations dropped for a cost-accounting bug, 12 and 13 cycles run
/// compiled and interpreted, 14 cache entries evicted, 15 size flushes.
#[no_mangle]
pub extern "C" fn jit_stat(cpu: u32, i: u32) -> f64 {
    // Reading stats mustn't allocate a JIT that was never turned on.
    if !jit::exists(cpu as usize & 1) {
        return 0.0;
    }
    let j = jit::jit(cpu as usize & 1);
    let s = j.stats;
    (match i {
        0 => s.compiled as u64,
        1 => s.failed as u64,
        2 => s.invalidated as u64,
        3 => s.bytes,
        4 => s.insns,
        5 => s.calls,
        6 => s.interp_steps,
        7 => j.tr.bad_flow as u64,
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

/// Debugging and tests, for CPU `cpu`: op 0 stops compiling after `v`
/// regions (bisecting), 1 returns the last compiled entry, 12 compiles a pc
/// after `v` visits, 16 names generated functions (for profilers), 17 sets
/// the module-byte cap, 18 turns chaining on or off (and drops the code; on
/// only if the host enabled tail calls, and set_jit resets it).
#[no_mangle]
pub extern "C" fn jit_debug(cpu: u32, op: u32, v: u32) -> u32 {
    let j = jit::jit(cpu as usize & 1);
    match op {
        0 => j.max_compiles = v,
        1 => return j.last_pc,
        12 => j.hot_threshold = v as u16,
        16 => j.tr.names = v != 0,
        17 => j.max_live_bytes = v as u64,
        18 => {
            j.chain = v != 0 && jit::tail_calls();
            j.flush();
        }
        _ => {}
    }
    0
}

/// Reserve `len` bytes for the host to copy a ROM into.
#[no_mangle]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    Box::into_raw(vec![0u8; len].into_boxed_slice()) as *mut u8
}

/// Power on with a ROM at `ptr` (from `alloc`), or with `ptr` = 0 to have the
/// host serve ROM reads.
#[no_mangle]
pub extern "C" fn init(ptr: *const u8, len: u32) {
    unsafe {
        if NDS.is_null() {
            NDS = Box::into_raw(Nds::new_empty());
        }
    }
    nds().power_on(ptr, len);
}

/// Power cycle, keeping save memory.
#[no_mangle]
pub extern "C" fn reset() {
    let n = nds();
    let (rom, len) = (n.sys.rom, n.sys.rom_len);
    n.power_on(rom, len);
}

/// Run to the next VBlank.
#[no_mangle]
pub extern "C" fn run_frame() {
    nds().run_frame()
}

/// RGBA framebuffers, 256x192 each.
#[no_mangle]
pub extern "C" fn top_ptr() -> *const u32 {
    nds().sys.gpu.top.as_ptr()
}

#[no_mangle]
pub extern "C" fn bottom_ptr() -> *const u32 {
    nds().sys.gpu.bottom.as_ptr()
}

/// Bit per button, pressed = 1: A B Select Start Right Left Up Down R L X Y.
#[no_mangle]
pub extern "C" fn set_keys(mask: u32) {
    nds().sys.set_keys(mask)
}

/// Touch on the bottom screen, in pixels.
#[no_mangle]
pub extern "C" fn set_touch(down: u32, x: u32, y: u32) {
    nds().sys.set_touch(down != 0, x as u16, y as u16)
}

/// Skip drawing (frames nobody sees).
#[no_mangle]
pub extern "C" fn set_render(on: u32) {
    nds().sys.gpu.render = on != 0
}

/// Local time for the cartridge clock, as seconds since 2000-01-01.
#[no_mangle]
pub extern "C" fn set_time(secs: f64) {
    nds().sys.rtc.secs = secs.max(0.0) as u64
}

#[no_mangle]
pub extern "C" fn save_ptr() -> *mut u8 {
    nds().sys.cart.save.as_mut_ptr()
}

#[no_mangle]
pub extern "C" fn save_len() -> u32 {
    cart::SAVE_SIZE as u32
}

/// 1 if the save changed since the last call.
#[no_mangle]
pub extern "C" fn save_dirty() -> u32 {
    let c = &mut nds().sys.cart;
    let d = c.save_dirty;
    c.save_dirty = false;
    d as u32
}

/// ARM9 address space reads for the tracker (memory only, no IO side effects).
#[no_mangle]
pub extern "C" fn peek32(addr: u32) -> u32 {
    if addr >> 24 == 4 {
        return 0;
    }
    nds().sys.read9_32(addr, false)
}

/// Fraction of time each CPU spent halted, x1000 (ARM9 << 16 | ARM7).
#[no_mangle]
pub extern "C" fn idle_permille() -> u32 {
    let s = &nds().sys;
    let now = s.now.max(1);
    let a = (s.idle_ticks[0] * 1000 / now) as u32;
    let b = (s.idle_ticks[1] * 1000 / now) as u32;
    (a << 16) | b
}

/// Mix sound (off by default; costs time).
#[no_mangle]
pub extern "C" fn set_audio(on: u32) {
    nds().sys.snd.enabled = on != 0
}

/// Interleaved stereo f32 ring of snd::AUDIO_LEN floats at 32768 Hz.
#[no_mangle]
pub extern "C" fn audio_ptr() -> *const f32 {
    nds().sys.snd.ring.as_ptr()
}

#[no_mangle]
pub extern "C" fn audio_write_pos() -> u32 {
    nds().sys.snd.write
}

#[no_mangle]
pub extern "C" fn audio_read_pos() -> u32 {
    nds().sys.snd.read
}

#[no_mangle]
pub extern "C" fn audio_set_read_pos(p: u32) {
    nds().sys.snd.read = p % snd::AUDIO_LEN as u32
}

// ---- save states: the CPUs and the whole system, as raw bytes ----

/// Bump when the machine's layout or meaning changes.
const STATE_VERSION: u32 = 1;

static mut STATE: Vec<u8> = Vec::new();

fn state_parts() -> [(*mut u8, usize); 3] {
    let n = nds();
    [
        (&mut n.arm9 as *mut _ as *mut u8, core::mem::size_of::<arm::Cpu>()),
        (&mut n.arm7 as *mut _ as *mut u8, core::mem::size_of::<arm::Cpu>()),
        (&mut n.sys as *mut _ as *mut u8, core::mem::size_of::<sys::Sys>()),
    ]
}

#[no_mangle]
pub extern "C" fn state_version() -> u32 {
    STATE_VERSION
}

#[no_mangle]
pub extern "C" fn state_size() -> u32 {
    state_parts().iter().map(|p| p.1).sum::<usize>() as u32
}

#[allow(static_mut_refs)]
#[no_mangle]
pub extern "C" fn state_ptr() -> *mut u8 {
    unsafe {
        let size = state_size() as usize;
        if STATE.len() != size {
            STATE = vec![0; size];
        }
        STATE.as_mut_ptr()
    }
}

/// Copy the machine into the state buffer.
#[no_mangle]
pub extern "C" fn save_state() {
    let p = state_ptr();
    let mut off = 0;
    for (src, len) in state_parts() {
        unsafe { core::ptr::copy_nonoverlapping(src, p.add(off), len) };
        off += len;
    }
}

/// Restore the machine from the state buffer (same core version and ROM).
#[no_mangle]
pub extern "C" fn load_state() {
    let size = state_size() as usize;
    let b = unsafe { core::slice::from_raw_parts(state_ptr(), size) };
    nds().load_state_bytes(b);
}

/// Main RAM (4 MB at 0x02000000), for the tracker to read without side effects.
#[no_mangle]
pub extern "C" fn main_ptr() -> *const u8 {
    nds().sys.main.as_ptr()
}

#[no_mangle]
pub extern "C" fn poke8(addr: u32, v: u32) {
    if addr >> 24 == 2 {
        jit::note_main(addr);
        nds().sys.main[(addr & 0x3F_FFFF) as usize] = v as u8;
    }
}

#[no_mangle]
pub extern "C" fn poke16(addr: u32, v: u32) {
    poke8(addr, v & 0xFF);
    poke8(addr + 1, (v >> 8) & 0xFF);
}

#[no_mangle]
pub extern "C" fn poke32(addr: u32, v: u32) {
    poke16(addr, v & 0xFFFF);
    poke16(addr + 2, v >> 16);
}
