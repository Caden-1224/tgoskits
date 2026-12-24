//! ESP32-P4 HP CPU0 boot and early UART0 console.
#![no_std]
#![cfg(target_arch = "riscv32")]

mod clic;
#[cfg(feature = "arceos")]
mod console_irq;
#[cfg(feature = "arceos")]
pub mod gdma;
#[cfg(feature = "arceos")]
mod gdma_plan;
#[cfg(feature = "arceos")]
mod peripheral_irq;
#[cfg(feature = "arceos")]
pub mod sdmmc;
#[cfg(feature = "arceos")]
mod sdmmc_model;

use core::{hint::spin_loop, ptr::without_provenance_mut};

pub use clic::{
    ClicProbeError, IrqLatencyError, TickProbeError, TickReport,
    nested::{ClicNestedError, probe_clic_nested},
    probe_clic_timer, probe_periodic_tick, probe_timer_latency,
};

#[cfg(not(feature = "arceos"))]
core::arch::global_asm!(include_str!("boot.S"));

#[cfg(feature = "arceos")]
#[path = "../../rv32-m-atomic.rs"]
mod atomic;
pub mod boot_probe;
#[cfg(feature = "arceos")]
mod kernel_boot;
#[cfg(feature = "arceos")]
mod runtime;
#[cfg(feature = "smp")]
mod smp;
#[cfg(feature = "arceos")]
pub use kernel_boot::*;

/// This platform has no persistent epoch clock.
#[cfg(feature = "arceos")]
pub fn try_init_epoch_offset(_epoch_time_nanos: u64) -> bool {
    false
}

fn supported_revision() -> bool {
    // ESP-IDF efuse_ll_get_chip_wafer_version_major: identical read-only layout before v3.
    let revision = read_reg(0x5012_d04c);
    ((revision >> 21) & 4) | ((revision >> 4) & 3) == 3
}

#[cfg(feature = "arceos")]
fn optional_l2_ram_available() -> bool {
    // ESP32-P4 TRM Fig. 9.3-2. The 128 KiB and 256 KiB cache modes both
    // expose the bank immediately below 0x4ff8_0000 as RAM.
    const CACHE_PARTITION: usize = 0x3ff1_0278;
    const CACHE_128_KIB: u32 = 1 << 9;
    const CACHE_256_KIB: u32 = 1 << 10;
    matches!(read_reg(CACHE_PARTITION), CACHE_128_KIB | CACHE_256_KIB)
}

/// Optional, linker-reserved L2 heap for the cumulative I/O console.
#[cfg(feature = "arceos")]
pub fn io_heap_region() -> Option<core::ops::Range<usize>> {
    unsafe extern "C" {
        static __io_heap_start: u8;
        static __io_heap_end: u8;
    }
    if !supported_revision() || !optional_l2_ram_available() {
        return None;
    }
    Some(core::ptr::addr_of!(__io_heap_start).addr()..core::ptr::addr_of!(__io_heap_end).addr())
}

// ESP32-P4 TRM: UART, Timer Group and Low-Power Watchdog registers.
const UART0: usize = 0x500c_a000;
const UART_STATUS: usize = UART0 + 0x1c;
const TIMG0: usize = 0x500c_2000;
const LP_WDT: usize = 0x5011_6000;
const WDT_KEY: u32 = 0x50d8_3aa1;

fn read_reg(addr: usize) -> u32 {
    // SAFETY: All callers use aligned, readable 32-bit device registers outside Rust memory.
    unsafe { without_provenance_mut::<u32>(addr).read_volatile() }
}

fn write_reg(addr: usize, value: u32) {
    // SAFETY: All callers use aligned, writable 32-bit device registers outside Rust memory.
    unsafe { without_provenance_mut::<u32>(addr).write_volatile(value) }
}

#[cfg(feature = "arceos")]
pub use peripheral_irq::{claim_uart_irq, set_peripheral_irq_target, set_uart_irq_target};
#[cfg(all(target_arch = "riscv32", feature = "smp"))]
pub use smp::msip_ack_count;

/// Poll and acknowledge a latched UART0 receive overflow for the polling
/// console baseline. IRQ-mode console reports overflow through `handle_irq`.
#[cfg(feature = "arceos")]
pub fn poll_rx_overflow() -> bool {
    console_irq::poll_overflow()
}

/// Print to the polling UART0 TX console configured by the bootloader.
pub fn write_bytes(mut bytes: &[u8]) {
    // Drop the device lock and restore MIE between FIFO fills. Waiting for
    // the wire must not mask the local timer or MSIP for an entire record.
    while !bytes.is_empty() {
        while (read_reg(UART_STATUS) >> 16) & 0xff >= 128 {
            spin_loop();
        }
        #[cfg(feature = "smp")]
        let _guard = smp::UART_TX.lock();
        let room = 128usize.saturating_sub(((read_reg(UART_STATUS) >> 16) & 0xff) as usize);
        let (chunk, rest) = bytes.split_at(room.min(bytes.len()));
        for &byte in chunk {
            write_reg(UART0, byte.into());
        }
        bytes = rest;
    }
}

/// Drain only bytes already present in the polling UART0 RX FIFO.
/// The caller serializes the FIFO count and drain across readers.
#[cfg(feature = "arceos")]
fn read_bytes(bytes: &mut [u8]) -> usize {
    // ESP-IDF P4 UART_STATUS.RXFIFO_CNT [7:0], UART_FIFO.RXFIFO_RD_BYTE [7:0].
    let count = bytes.len().min((read_reg(UART_STATUS) & 0xff) as usize);
    for byte in &mut bytes[..count] {
        *byte = read_reg(UART0) as u8;
    }
    count
}

/// Stop the watchdogs inherited from boot and verify the new state.
///
/// # Safety
/// Call only from HP CPU0 before enabling interrupts or taking ownership of
/// the watchdog peripherals elsewhere. They must still be in their boot configuration.
pub unsafe fn release_boot_watchdogs() -> bool {
    const MWDT_CFG: usize = TIMG0 + 0x48;
    const MWDT_PROTECT: usize = TIMG0 + 0x64;
    const RWDT_CFG: usize = LP_WDT;
    const RWDT_PROTECT: usize = LP_WDT + 0x18;
    const SWD_CFG: usize = LP_WDT + 0x1c;
    const SWD_PROTECT: usize = LP_WDT + 0x20;
    const ENABLE: u32 = 1 << 31;
    const MWDT_BOOT: u32 = 1 << 14;
    const RWDT_BOOT: u32 = 1 << 12;
    const SWD_AUTO_FEED: u32 = 1 << 18;

    for (cfg, protect, boot) in [
        (MWDT_CFG, MWDT_PROTECT, MWDT_BOOT),
        (RWDT_CFG, RWDT_PROTECT, RWDT_BOOT),
    ] {
        write_reg(protect, WDT_KEY);
        write_reg(cfg, read_reg(cfg) & !(ENABLE | boot));
        write_reg(protect, 0);
        if read_reg(cfg) & (ENABLE | boot) != 0 {
            return false;
        }
    }
    write_reg(SWD_PROTECT, WDT_KEY);
    write_reg(SWD_CFG, read_reg(SWD_CFG) | SWD_AUTO_FEED);
    write_reg(SWD_PROTECT, 0);
    read_reg(SWD_CFG) & SWD_AUTO_FEED != 0
}
