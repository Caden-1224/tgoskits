//! Minimal ArceOS application for QEMU RISC-V virt in bare M-mode.
//!
//! The freestanding build has no Rust std, paging, SMP or TLS: the platform
//! boot stub enters axruntime, which initializes the scheduler and calls this
//! crate's `main`.

#![no_std]
#![no_main]

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    ax_std::println!("QEMU_RV32_HELLO_OK");
}
