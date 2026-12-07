#![no_std]

#[cfg(target_arch = "riscv32")]
mod bare;
#[cfg(target_arch = "riscv32")]
pub use bare::run;
