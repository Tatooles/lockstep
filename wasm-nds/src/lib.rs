// Lockstep DS core: both CPUs, the DS memory map and peripherals, and the 2D
// engines, booted directly from the cartridge (no BIOS or firmware images).

pub mod arm;
pub mod bios;
pub mod cart;
pub mod gpu;
pub mod nds;
pub mod png;
pub mod rtc;
pub mod spi;
pub mod sys;
pub mod vram;
