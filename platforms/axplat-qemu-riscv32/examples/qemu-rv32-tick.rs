//! QEMU RV32 M-mode trap and 1 kHz tick smoke test.
//!
//! The timer phase waits for 100 machine-timer interrupts, then exercises
//! ebreak and an illegal instruction before exiting through the SiFive test
//! finisher.

#![cfg_attr(target_arch = "riscv32", no_std)]
#![cfg_attr(target_arch = "riscv32", no_main)]

#[cfg(target_arch = "riscv32")]
use axplat_qemu_riscv32::{console, power, time, trap};

/// Timer interrupts to observe in the tick phase.
#[cfg(target_arch = "riscv32")]
const TICK_TARGET: u32 = 100;

#[cfg(target_arch = "riscv32")]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    console::write_line("QEMU_RV32_TICK_PANIC");
    power::system_off()
}

#[cfg(target_arch = "riscv32")]
#[unsafe(no_mangle)]
pub extern "Rust" fn __axplat_main(_cpu_id: usize, _arg: usize) -> ! {
    console::init();
    console::write_line("QEMU_RV32_TICK_START");

    trap::init();
    let start = time::current_ticks();
    trap::start_timer();
    trap::wait_for_timer_interrupts(TICK_TARGET);
    let elapsed = time::current_ticks() - start;
    trap::stop_timer();
    console::print(format_args!("TICK_ELAPSED ticks={elapsed}\r\n"));
    console::write_line("QEMU_RV32_TICK_OK");

    trap::trigger_breakpoint();
    trap::trigger_illegal();
    console::write_line("QEMU_RV32_TRAP_OK");
    power::system_off()
}

#[cfg(not(target_arch = "riscv32"))]
fn main() {
    println!("qemu-rv32-tick example only runs on riscv32");
}
