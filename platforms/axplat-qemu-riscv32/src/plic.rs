//! PLIC access for hart 0's machine context on QEMU virt.

use core::sync::atomic::{AtomicBool, Ordering};

use ax_cpu::interrupt::{disable_irqs, enable_irqs, irqs_enabled};

use crate::config::{PLIC_BASE, UART_IRQ_NUMBER};

const UART_PRIORITY: usize = PLIC_BASE + UART_IRQ_NUMBER as usize * 4;
const M_ENABLE: usize = PLIC_BASE + 0x2000;
const M_THRESHOLD: usize = PLIC_BASE + 0x20_0000;
const M_CLAIM_COMPLETE: usize = M_THRESHOLD + 4;

// Single hart: local IRQ exclusion serializes the claim/complete transaction
// and the hardware enable state, including calls made by the UART action.
static UART_CLAIMED: AtomicBool = AtomicBool::new(false);
static UART_MASK_DEFERRED: AtomicBool = AtomicBool::new(false);

fn write(reg: usize, value: u32) {
    // SAFETY: callers use aligned registers in the platform-owned PLIC mapping.
    unsafe { (reg as *mut u32).write_volatile(value) }
}

fn fence_io() {
    // SAFETY: orders MMIO across the controller/device boundary.
    unsafe { core::arch::asm!("fence io, io", options(nostack)) }
}

pub(super) fn init() {
    // Other enable words are left at reset (masked); UART is the only line
    // this platform enables. CLINT does not go through this controller.
    write(UART_PRIORITY, 1);
    set_uart_enabled(false);
}

pub(super) fn set_uart_enabled(enabled: bool) {
    let restore_irqs = irqs_enabled();
    disable_irqs();
    if UART_CLAIMED.load(Ordering::Relaxed) {
        // A completion for a source disabled in this context can be ignored.
        UART_MASK_DEFERRED.store(!enabled, Ordering::Relaxed);
    } else {
        write_uart_enable(enabled);
    }
    if restore_irqs {
        enable_irqs();
    }
}

fn write_uart_enable(enabled: bool) {
    write(M_ENABLE, if enabled { 1 << UART_IRQ_NUMBER } else { 0 });
    fence_io();
    // QEMU 8.2 does not recompute MEIP on an enable write. Reapply the
    // threshold so a source already pending while masked is signalled.
    write(M_THRESHOLD, 0);
    fence_io();
}

pub(super) fn claim() -> u32 {
    // SAFETY: this is the aligned, platform-owned claim register for hart 0.
    let token = unsafe { (M_CLAIM_COMPLETE as *const u32).read_volatile() };
    fence_io();
    if token == UART_IRQ_NUMBER {
        UART_CLAIMED.store(true, Ordering::Relaxed);
    }
    token
}

pub(super) fn complete(token: u32) {
    // Order the device acknowledge (UART RBR reads) before gateway rearm.
    fence_io();
    write(M_CLAIM_COMPLETE, token);
    fence_io();
    if token == UART_IRQ_NUMBER {
        UART_CLAIMED.store(false, Ordering::Relaxed);
        if UART_MASK_DEFERRED.swap(false, Ordering::Relaxed) {
            write_uart_enable(false);
        }
    }
}
