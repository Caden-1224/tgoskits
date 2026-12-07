#![cfg_attr(target_arch = "riscv32", no_std)]
#![cfg_attr(target_arch = "riscv32", no_main)]

#[cfg(target_arch = "riscv32")]
#[unsafe(no_mangle)]
fn main() {
    rtos_perf::run();
}

#[cfg(not(target_arch = "riscv32"))]
fn main() {
    eprintln!("rtos-perf requires an ArceOS riscv32 M-mode target");
}
