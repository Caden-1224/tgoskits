//! Boot-time placement of ESP32-P4 peripheral sources on CPU-local CLIC lines.

use core::{
    arch::asm,
    sync::atomic::{AtomicUsize, Ordering},
};

use ax_plat::irq::{CPU_LOCAL_IRQ_DOMAIN, HwIrq, IrqError, IrqId, is_cpu_online};

use crate::{runtime::CPU_COUNT, write_reg};

const UART0: u32 = 31;
pub(crate) const UART0_LINE: usize = 17;
const MATRIX: usize = 0x500d_6000;
const CORE_STRIDE: usize = 0x800;
const CLAIMED: usize = 1 << (usize::BITS - 1);
static UART0_ROUTE: AtomicUsize = AtomicUsize::new(0);

fn route(source: u32) -> Result<(&'static AtomicUsize, usize), IrqError> {
    match source {
        UART0 => Ok((&UART0_ROUTE, UART0_LINE)),
        _ => Err(IrqError::Unsupported),
    }
}

fn check_cpu(cpu: usize) -> Result<(), IrqError> {
    if cpu >= CPU_COUNT {
        return Err(IrqError::InvalidCpu);
    }
    if !is_cpu_online(cpu) {
        return Err(IrqError::CpuOffline);
    }
    Ok(())
}

/// Selects an online CPU for a supported peripheral matrix source before its driver claims it.
/// Only UART0 (matrix source 31) is currently supported. Once claimed, the route cannot migrate.
pub fn set_peripheral_irq_target(source: u32, cpu: usize) -> Result<(), IrqError> {
    let (target, _) = route(source)?;
    check_cpu(cpu)?;
    target
        .try_update(Ordering::AcqRel, Ordering::Acquire, |old| {
            (old & CLAIMED == 0 || old == (cpu | CLAIMED)).then_some(cpu | (old & CLAIMED))
        })
        .map(|_| ())
        .map_err(|_| IrqError::Busy)
}

/// The driver must mask its device source before claiming the matrix route.
fn claim(source: u32) -> Result<usize, IrqError> {
    let (target, line) = route(source)?;
    let mut old = target.load(Ordering::Acquire);
    loop {
        let cpu = old & !CLAIMED;
        if old & CLAIMED != 0 {
            return Err(IrqError::Busy);
        }
        check_cpu(cpu)?;
        match target.compare_exchange_weak(old, cpu | CLAIMED, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => {
                let slot = MATRIX + 4 * source as usize;
                write_reg(slot + CORE_STRIDE * (1 - cpu), 0);
                write_reg(slot + CORE_STRIDE * cpu, line as u32);
                // Order matrix writes before IRQ registration can enable its CLIC line.
                // SAFETY: This only orders the calling hart's memory and MMIO accesses.
                unsafe { asm!("fence iorw, iorw", options(nostack)) };
                return Ok(cpu);
            }
            Err(value) => old = value,
        }
    }
}

/// Selects the UART0 receive interrupt's initial CPU. Defaults to CPU0.
pub fn set_uart_irq_target(cpu: usize) -> Result<(), IrqError> {
    set_peripheral_irq_target(UART0, cpu)
}

/// Claims the UART0 route once for the raw console, with the device source masked.
pub fn claim_uart_irq() -> Result<usize, IrqError> {
    claim(UART0)
}

pub(crate) const UART0_IRQ: IrqId = IrqId::new(CPU_LOCAL_IRQ_DOMAIN, HwIrq(UART0_LINE as u32));

pub(crate) fn check_uart_target(cpu: usize) -> Result<(), IrqError> {
    check_cpu(cpu)?;
    (UART0_ROUTE.load(Ordering::Acquire) == (cpu | CLAIMED))
        .then_some(())
        .ok_or(IrqError::Busy)
}
