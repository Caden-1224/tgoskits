//! Standalone QEMU RV32 boot smoke test.
//!
//! Build with the workspace riscv32 target and run under qemu-system-riscv32
//! with -machine virt -cpu rv32 -bios none. The SiFive finisher exits QEMU
//! after the platform prints its success markers.

#![cfg_attr(target_arch = "riscv32", no_std)]
#![cfg_attr(target_arch = "riscv32", no_main)]

#[cfg(target_arch = "riscv32")]
use core::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_arch = "riscv32")]
use axplat_qemu_riscv32::{console, power};

#[cfg(target_arch = "riscv32")]
static COUNTER: AtomicU64 = AtomicU64::new(0x1_0000_0000);

#[cfg(target_arch = "riscv32")]
fn check_atomic64() {
    let old = COUNTER.fetch_add(1, Ordering::AcqRel);
    assert_eq!(old, 0x1_0000_0000);

    let old = COUNTER.swap(0x2_0000_0002, Ordering::AcqRel);
    assert_eq!(old, 0x1_0000_0001);

    let exchanged = COUNTER.compare_exchange(
        0x2_0000_0002,
        0x3_0000_0003,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    assert_eq!(exchanged, Ok(0x2_0000_0002));
    assert_eq!(COUNTER.load(Ordering::Acquire), 0x3_0000_0003);

    COUNTER.store(0x4_0000_0004, Ordering::Release);
    assert_eq!(COUNTER.load(Ordering::Acquire), 0x4_0000_0004);

    console::write_line("QEMU_RV32_ATOMIC_OK");
}

#[cfg(target_arch = "riscv32")]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    console::write_line("QEMU_RV32_BOOT_PANIC");
    power::system_off()
}

#[cfg(target_arch = "riscv32")]
#[unsafe(no_mangle)]
pub extern "Rust" fn __axplat_main(_cpu_id: usize, _arg: usize) -> ! {
    console::init();
    console::write_line("QEMU_RV32_BOOT_OK");
    check_atomic64();
    power::system_off()
}

#[cfg(not(target_arch = "riscv32"))]
fn main() {
    println!("qemu-rv32-boot example only runs on riscv32");
}
