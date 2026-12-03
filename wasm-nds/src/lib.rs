// Lockstep DS core: both CPUs, the DS memory map and peripherals, and the 2D
// engines, booted directly from the cartridge (no BIOS or firmware images).
//
// The C ABI follows wasm-gba/. The ROM can live in Wasm memory (`alloc` +
// `init(ptr, len)`) or stay with the host (`init(0, len)`), which then serves
// 4 KB pages through the `nds_rom_read(off, dst, len)` import, so a 512 MB
// Black 2/White 2 ROM never has to fit in the Wasm heap.

pub mod arm;
pub mod bios;
pub mod cart;
pub mod gpu;
pub mod gx;
pub mod nds;
pub mod png;
pub mod r3d;
pub mod rtc;
pub mod spi;
pub mod sys;
pub mod vram;

use nds::Nds;

static mut NDS: *mut Nds = core::ptr::null_mut();

#[inline(always)]
fn nds() -> &'static mut Nds {
    unsafe { &mut *NDS }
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
