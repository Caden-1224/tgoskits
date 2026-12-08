//! RISC-V RV32 M-mode CPU backend.
//!
//! This slice owns the machine-mode task context and the register image needed
//! by the runtime. Early boot, trap entry, and platform devices stay in
//! `axplat-qemu-riscv32`; ArceOS static-platform wiring arrives with ticket 13.
//! There is no Sv32 page-table metadata or user-space path yet, so the
//! corresponding features fail at compile time instead of silently degrading.

#[macro_use]
mod macros;

pub(crate) mod context;
mod local_state;
pub(crate) mod trap;

pub mod asm;
pub(crate) mod boot;

pub(crate) mod barrier;
pub(crate) mod cache;
pub(crate) mod interrupt;
pub(crate) mod registers;
pub(crate) mod timer;

// A bounded local invalidation turns into a full flush above this many pages.
pub(crate) const TLB_RANGE_PAGE_LIMIT: usize = 64;

#[cfg(feature = "exception-table")]
compile_error!("riscv32 M-mode exception-table support is not implemented yet");
#[cfg(feature = "uspace")]
compile_error!("riscv32 M-mode user-space support is not implemented yet");
#[cfg(feature = "virtualization")]
compile_error!("riscv32 M-mode virtualization support is not implemented yet");
#[cfg(all(feature = "fp-simd", not(target_feature = "f")))]
compile_error!("RV32 fp-simd requires an F-enabled hard-float target");
