//! Boot entry and handoff to the kernel main function.

#[cfg(target_arch = "riscv32")]
core::arch::global_asm!(include_str!("boot.S"), rust_entry = sym rust_entry);

/// Enters the kernel main function after the boot stub has cleared BSS and
/// installed the boot stack.
///
/// The symbol is provided by #[ax_plat::main] in ArceOS builds. A standalone
/// image may define the same symbol directly.
///
/// # Safety
/// This function is called exactly once from _start on the boot CPU, with a
/// valid boot stack and cleared BSS.
#[cfg(target_arch = "riscv32")]
pub extern "C" fn rust_entry(cpu_id: usize, arg: usize) -> ! {
    unsafe extern "Rust" {
        fn __axplat_main(cpu_id: usize, arg: usize) -> !;
    }
    // SAFETY: the platform boot stub is the only caller and runs exactly once
    // on the boot CPU with the architecture state documented by the platform
    // contract.
    unsafe { __axplat_main(cpu_id, arg) }
}
