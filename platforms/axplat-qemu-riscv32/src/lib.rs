//! Minimal ax-plat platform implementation for QEMU RISC-V virt in bare M-mode.
//!
//! This crate owns the first boot slice: the _head/_start entry, boot stack,
//! BSS clearing, NS16550 console, identity memory map and SiFive test device
//! poweroff. It has no dependency on OpenSBI or a supervisor-mode runtime.
//!
//! The axplat feature compiles the ax-plat trait implementations. axhal
//! selects this crate for riscv32; the full ArceOS link arrives with the
//! riscv32 CPU backend and static-platform wiring (tickets 10/11/13). The
//! standalone qemu-rv32-boot example exercises the same boot path now.

#![no_std]

pub mod config;

#[cfg(target_arch = "riscv32")]
#[path = "../../rv32-m-atomic.rs"]
mod atomic;
mod boot;
pub mod console;
pub mod mem;
pub mod power;
pub mod time;
#[cfg(target_arch = "riscv32")]
pub mod trap;

#[cfg(feature = "axplat")]
mod axplat_impl;
#[cfg(feature = "axplat")]
mod plic;

#[cfg(target_arch = "riscv32")]
pub use boot::rust_entry;
#[cfg(feature = "axplat")]
pub use boot::{
    Initramfs, InitramfsRange, InitramfsReclaim, boot_entropy, boot_stack_bounds, bootargs,
    initramfs_range, take_initramfs_range,
};
#[cfg(feature = "axplat")]
pub use time::try_init_epoch_offset;
#[cfg(all(feature = "axplat", target_arch = "riscv32"))]
pub use trap::init as init_trap;
