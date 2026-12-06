//! Fixed board facts for QEMU virt with the rv32 CPU profile.
//!
//! Address values come from QEMU's RISC-V virt machine memory map:
//! RAM starts at 0x8000_0000, the NS16550 UART is at 0x1000_0000, the CLINT
//! is at 0x0200_0000 and the SiFive test finisher is at 0x0010_0000.

/// Human-readable platform name reported through PlatformInfoIf.
pub const PLATFORM_NAME: &str = "qemu-riscv32";

/// Base physical address of the QEMU virt RAM.
///
/// Keep in sync with VM_LOAD_ADDRESS in axplat.x; the linker script cannot
/// consume a Rust constant.
pub const PHYS_MEMORY_BASE: usize = 0x8000_0000;
/// Size of the RAM configured by the QEMU command line (-m 512M).
pub const PHYS_MEMORY_SIZE: usize = 0x2000_0000;

/// Base address of the NS16550 console.
pub const UART_BASE: usize = 0x1000_0000;
/// Base address of the CLINT timer block.
pub const CLINT_BASE: usize = 0x0200_0000;
/// Base address of the platform-level interrupt controller.
pub(crate) const PLIC_BASE: usize = 0x0c00_0000;
/// NS16550 receive interrupt source on QEMU virt's PLIC.
#[cfg(feature = "axplat")]
pub const UART_IRQ_NUMBER: u32 = 10;
/// Machine external interrupt cause number (`mcause`).
#[cfg(feature = "axplat")]
pub(crate) const EXTERNAL_IRQ_CAUSE: usize = 11;
/// Base address of the SiFive test finisher.
pub const TEST_DEVICE_BASE: usize = 0x0010_0000;

/// Machine timer interrupt cause number (`mcause`) and its `mie` enable bit.
pub const TIMER_IRQ_NUMBER: u32 = 7;
/// Machine timer interrupt-enable bit in `mie` / `mip`.
pub const TIMER_IRQ_BIT: usize = 1 << 7;

/// CLINT mtime frequency on QEMU virt, in Hz.
pub const TIMER_FREQUENCY: u64 = 10_000_000;
/// Single-core platform used by this slice.
pub const MAX_CPU_NUM: usize = 1;

/// QEMU virt device apertures exposed through MemIf::mmio_ranges.
pub const MMIO_RANGES: &[(usize, usize)] = &[
    (TEST_DEVICE_BASE, 0x1000),
    (CLINT_BASE, 0x1_0000),
    (PLIC_BASE, 0x0400_0000),
    (UART_BASE, 0x1000),
    (0x1000_1000, 0x8000),      // virtio-mmio
    (0x3000_0000, 0x1000_0000), // PCI config space
];
