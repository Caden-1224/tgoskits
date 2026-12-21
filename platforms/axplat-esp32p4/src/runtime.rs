//! ESP32-P4 static ArceOS platform.

use core::{
    arch::{asm, global_asm},
    mem::{offset_of, size_of},
};

use ax_plat::{
    console::{
        ConsoleDeviceIdError, ConsoleDeviceIdResult, ConsoleHandoffResult, ConsoleIf,
        ConsoleIrqEvent,
    },
    cpu::CpuTopologyIf,
    impl_plat_interface,
    init::InitIf,
    irq::{
        CPU_LOCAL_IRQ_DOMAIN, HwIrq, IpiTarget, IrqAffinity, IrqError, IrqId, IrqIf, IrqOrigin,
        IrqSource, IrqTrigger, TrapVector,
    },
    mem::{
        CpuSharedMemoryModel, DCacheOp, IomapAttrs, IomapDecision, IomapError, MemIf, PhysAddr,
        PhysMemRegion, StageOneTlbDomain, VirtAddr, VirtAddrRange, VirtualAddressSpaceError,
        VirtualAddressSpaceLayout,
    },
    platform::PlatformInfoIf,
    power::PowerIf,
    time::{SchedulerClockStability, TimeIf},
};

use crate::clic::{self, TIMER_IRQ};
#[cfg(feature = "smp")]
use crate::smp;

pub(crate) const CPU_COUNT: usize = if cfg!(feature = "smp") { 2 } else { 1 };
#[cfg(feature = "smp")]
static SYSTIMER: smp::IrqLock = smp::IrqLock::new();

struct PlatformInfoImpl;

#[impl_plat_interface]
impl PlatformInfoIf for PlatformInfoImpl {
    fn platform_name() -> &'static str {
        "esp32p4"
    }
}

struct InitIfImpl;

#[impl_plat_interface]
impl InitIf for InitIfImpl {
    fn init_early(cpu_id: usize, _arg: usize) {
        clic::setup_timer_route();
        crate::console_irq::route();
        #[cfg(feature = "smp")]
        smp::init_local_msip();
        init_scheduler_clock(cpu_id);
        crate::boot_probe::mark_init_early_end();
    }

    fn init_later(_cpu_id: usize, _arg: usize) {
        crate::boot_probe::mark_init_later_end();
    }

    #[cfg(feature = "smp")]
    fn init_early_secondary(cpu_id: usize) {
        clic::reset_local_lines();
        smp::init_local_msip();
        init_scheduler_clock(cpu_id);
    }

    #[cfg(feature = "smp")]
    fn init_later_secondary(_cpu_id: usize) {}
}

fn init_scheduler_clock(cpu_id: usize) {
    // SAFETY: ax-runtime bound this CPU area before init_early; the scheduler
    // and local IRQs are still offline.
    unsafe { ax_plat::time::init_scheduler_clock(cpu_id) }
        .unwrap_or_else(|error| panic!("failed to initialize scheduler clock: {error}"));
}

struct MemIfImpl;

#[impl_plat_interface]
impl MemIf for MemIfImpl {
    fn cpu_shared_memory_model() -> CpuSharedMemoryModel {
        CpuSharedMemoryModel::Coherent
    }

    fn stage_one_tlb_domain() -> StageOneTlbDomain {
        StageOneTlbDomain::Unavailable
    }

    fn phys_memory_regions() -> &'static [PhysMemRegion] {
        memory_regions()
    }

    fn prepare_iomap(
        addr: PhysAddr,
        size: usize,
        attrs: IomapAttrs,
    ) -> Result<IomapDecision, IomapError> {
        if size == 0 || addr.as_usize().checked_add(size).is_none() {
            return Err(IomapError::InvalidInput);
        }
        let supported = IomapAttrs::DEVICE | IomapAttrs::CACHEABLE;
        if attrs.bits() & !supported.bits() != 0 {
            return Err(IomapError::Unsupported);
        }
        // The bare-metal port has no page tables, so every valid address is
        // already reachable through the identity mapping.
        Ok(IomapDecision::UseGeneric(addr))
    }

    fn phys_to_virt(paddr: PhysAddr) -> VirtAddr {
        paddr.as_usize().into()
    }

    fn virt_to_phys(vaddr: VirtAddr) -> PhysAddr {
        vaddr.as_usize().into()
    }

    fn virtual_address_space() -> Result<VirtualAddressSpaceLayout, VirtualAddressSpaceError> {
        // This platform has no user address space; the kernel runs on the
        // identity-mapped RAM window. Keep the user range empty instead of
        // claiming the MMIO apertures as user memory.
        let user = VirtAddrRange::try_from(0usize..0usize)
            .map_err(|()| VirtualAddressSpaceError::InvalidRange)?;
        let kernel = VirtAddrRange::try_from(0x4000_0000usize..0x5020_0000usize)
            .map_err(|()| VirtualAddressSpaceError::InvalidRange)?;
        VirtualAddressSpaceLayout::try_new(user, kernel)
    }

    fn user_aspace_needs_kernel_mappings() -> bool {
        false
    }

    fn dcache_range(_op: DCacheOp, _addr: VirtAddr, _size: usize) {}

    fn dma_coherent_before_map_uncached(_addr: VirtAddr, _size: usize) {}

    fn dma_coherent_before_unmap_uncached(_addr: VirtAddr, _size: usize) {}

    fn dma_coherent_after_mapping_update() {}
}

struct ConsoleIfImpl;

#[impl_plat_interface]
impl ConsoleIf for ConsoleIfImpl {
    fn write_bytes(bytes: &[u8]) {
        crate::write_bytes(bytes);
    }

    fn read_bytes(bytes: &mut [u8]) -> usize {
        #[cfg(feature = "smp")]
        {
            let _guard = smp::UART_RX.lock();
            crate::read_bytes(bytes)
        }
        #[cfg(not(feature = "smp"))]
        with_irqs_masked(|| crate::read_bytes(bytes))
    }

    fn device_id() -> ConsoleDeviceIdResult {
        Err(ConsoleDeviceIdError::NotSpecified)
    }

    fn early_serial_address() -> Option<ax_plat::console::SerialAddress> {
        Some(ax_plat::console::SerialAddress::Mmio(crate::UART0))
    }

    fn begin_runtime_handoff() -> ConsoleHandoffResult {
        // The polling console has no runtime ownership transaction; reject the
        // handoff so the runtime keeps the early console instead of assuming
        // that a device-local interrupt owner exists.
        Err(ax_plat::console::ConsoleHandoffError::InvalidState)
    }

    fn commit_runtime_handoff() -> ConsoleHandoffResult {
        Err(ax_plat::console::ConsoleHandoffError::InvalidState)
    }

    fn rollback_runtime_handoff() -> ConsoleHandoffResult {
        Err(ax_plat::console::ConsoleHandoffError::InvalidState)
    }

    fn fail_runtime_handoff_closed() {
        // No handoff can be started, so there is no open early path to close.
    }

    fn irq_num() -> Option<IrqId> {
        Some(IrqId::new(
            CPU_LOCAL_IRQ_DOMAIN,
            HwIrq(crate::console_irq::UART_IRQ as u32),
        ))
    }

    fn set_input_irq_enabled(enabled: bool) {
        if enabled {
            crate::console_irq::enable();
        } else {
            crate::console_irq::disable();
        }
    }

    fn handle_irq() -> ConsoleIrqEvent {
        crate::console_irq::handle_irq()
    }
}

struct PowerIfImpl;

#[impl_plat_interface]
impl PowerIf for PowerIfImpl {
    fn system_off() -> ! {
        park()
    }

    fn system_reset() -> ! {
        park()
    }

    fn cpu_num() -> usize {
        CPU_COUNT
    }

    #[cfg(feature = "smp")]
    fn cpu_boot(cpu_id: usize) {
        smp::boot_secondary(cpu_id);
    }
}

struct CpuTopologyImpl;

#[impl_plat_interface]
impl CpuTopologyIf for CpuTopologyImpl {
    fn resolve_cpu_index(hardware_id: usize) -> Option<usize> {
        (hardware_id < CPU_COUNT).then_some(hardware_id)
    }

    fn cpu_capacity(cpu_index: usize) -> Option<u16> {
        (cpu_index < CPU_COUNT).then_some(1024)
    }
}

struct TimeIfImpl;

#[impl_plat_interface]
impl TimeIf for TimeIfImpl {
    fn current_ticks() -> u64 {
        current_ticks()
    }

    fn ticks_to_nanos(ticks: u64) -> u64 {
        ticks.saturating_mul(125) / 2
    }

    fn scheduler_clock_raw_nanos() -> u64 {
        Self::ticks_to_nanos(current_ticks())
    }

    fn nanos_to_ticks(nanos: u64) -> u64 {
        nanos / 125 * 2 + nanos % 125 * 2 / 125
    }

    fn scheduler_clock_stability() -> SchedulerClockStability {
        SchedulerClockStability::Stable
    }

    fn epochoffset_nanos() -> u64 {
        0
    }

    fn irq_num() -> IrqId {
        IrqId::new(CPU_LOCAL_IRQ_DOMAIN, HwIrq(TIMER_IRQ as u32))
    }

    fn set_oneshot_timer(deadline_ns: u64) {
        // A fractional SYSTIMER tick must not make the comparator fire before its deadline.
        let ticks = deadline_ns / 125 * 2 + (deadline_ns % 125 * 2).div_ceil(125);
        #[cfg(not(feature = "smp"))]
        with_irqs_masked(|| clic::program_oneshot(ticks));
        #[cfg(feature = "smp")]
        {
            let _guard = SYSTIMER.lock();
            clic::update_oneshot(ax_plat::percpu::this_cpu_id(), Some(ticks));
        }
    }

    fn oneshot_timer_requires_irq_quiesce() -> bool {
        true
    }

    fn resume_oneshot_timer(deadline_ns: u64) {
        Self::set_oneshot_timer(deadline_ns);
    }

    fn cancel_oneshot_timer() {
        #[cfg(not(feature = "smp"))]
        with_irqs_masked(clic::cancel_oneshot);
        #[cfg(feature = "smp")]
        {
            let _guard = SYSTIMER.lock();
            clic::update_oneshot(ax_plat::percpu::this_cpu_id(), None);
        }
    }
}

struct IrqIfImpl;

#[impl_plat_interface]
impl IrqIf for IrqIfImpl {
    fn prepare(_vector: TrapVector) {}

    fn init_boot_irqs(_cpu_id: usize) -> Result<(), IrqError> {
        Ok(())
    }

    #[cfg(feature = "smp")]
    fn init_secondary_boot_irqs(_cpu_id: usize) -> Result<(), IrqError> {
        // The local controller was reset before initializing the scheduler clock.
        Ok(())
    }

    fn set_enable(irq: IrqId, enabled: bool) -> Result<(), IrqError> {
        #[cfg(feature = "smp")]
        if irq == Self::ipi_irq() {
            clic::set_local_line(smp::MSIP_IRQ, enabled);
            return Ok(());
        }
        if irq == TimeIfImpl::irq_num() {
            clic::set_local_line(TIMER_IRQ, enabled);
            return Ok(());
        }
        if irq == ConsoleIfImpl::irq_num().expect("console IRQ is declared") {
            clic::set_local_line(crate::console_irq::UART_IRQ, enabled);
            return Ok(());
        }
        Err(IrqError::Unsupported)
    }

    fn set_trigger(_irq: IrqId, _trigger: IrqTrigger) -> Result<(), IrqError> {
        Err(IrqError::Unsupported)
    }

    fn set_affinity(irq: IrqId, affinity: IrqAffinity) -> Result<(), IrqError> {
        // UART0 is routed to CPU0's local CLIC line. A fixed CPU0 affinity
        // request is already satisfied by that route; other CPUs would require
        // reprogramming the Interrupt Matrix and are not supported.
        if irq == ConsoleIfImpl::irq_num().expect("console IRQ is declared")
            && affinity == IrqAffinity::Fixed(ax_plat::irq::CpuId(0))
            && ax_plat::percpu::this_cpu_id() == 0
        {
            return Ok(());
        }
        Err(IrqError::Unsupported)
    }

    fn handle(vector: TrapVector, origin: IrqOrigin) -> Option<IrqId> {
        let cpu = ax_plat::irq::CpuId(ax_plat::percpu::this_cpu_id());
        #[cfg(feature = "smp")]
        if vector.0 == smp::MSIP_IRQ {
            let irq = Self::ipi_irq();
            ax_plat::irq::dispatch_ipi_irq_on(irq, cpu, origin, smp::acknowledge_msip);
            return Some(irq);
        }
        if vector.0 == TIMER_IRQ {
            let irq = TimeIfImpl::irq_num();
            ax_plat::irq::dispatch_irq_on(irq, cpu, origin);
            return Some(irq);
        }
        if vector.0 == crate::console_irq::UART_IRQ {
            let irq = ConsoleIfImpl::irq_num().expect("console IRQ is declared");
            ax_plat::irq::dispatch_irq_on(irq, cpu, origin);
            return Some(irq);
        }
        None
    }

    fn send_ipi(irq_num: IrqId, target: IpiTarget) -> Result<(), IrqError> {
        #[cfg(feature = "smp")]
        if irq_num == Self::ipi_irq() {
            let to_self = match target {
                IpiTarget::Current => true,
                IpiTarget::Cpu(cpu) if cpu.0 < CPU_COUNT => cpu.0 == ax_plat::percpu::this_cpu_id(),
                _ => return Err(IrqError::Unsupported),
            };
            smp::send_msip(to_self);
            return Ok(());
        }
        let _ = (irq_num, target);
        Err(IrqError::Unsupported)
    }

    fn ipi_irq() -> IrqId {
        IrqId::new(CPU_LOCAL_IRQ_DOMAIN, HwIrq(3))
    }

    fn resolve_source(_source: IrqSource) -> Result<IrqId, IrqError> {
        Err(IrqError::Unsupported)
    }

    fn resolve_percpu(hwirq: HwIrq) -> Result<IrqId, IrqError> {
        Ok(IrqId::new(CPU_LOCAL_IRQ_DOMAIN, hwirq))
    }
}

fn memory_regions() -> &'static [PhysMemRegion] {
    static REGIONS: ax_lazyinit::OnceLock<[PhysMemRegion; 3]> = ax_lazyinit::OnceLock::new();
    unsafe extern "C" {
        static __kernel_code_end: u8;
        static __heap_limit: u8;
    }
    REGIONS.call_once(|| {
        let start = core::ptr::addr_of!(__kernel_code_end) as usize;
        let end = core::ptr::addr_of!(__heap_limit) as usize;
        [
            PhysMemRegion::new_mmio(0x2080_0000, 0x20_000, "cpu-mmio"),
            PhysMemRegion::new_ram(start, end - start, "heap"),
            PhysMemRegion::new_mmio(0x5000_0000, 0x20_0000, "peripheral-mmio"),
        ]
    })
}

pub(crate) fn current_ticks() -> u64 {
    #[cfg(feature = "smp")]
    {
        let _guard = SYSTIMER.lock();
        clic::counter()
    }
    #[cfg(not(feature = "smp"))]
    with_irqs_masked(clic::counter)
}

#[cfg(not(feature = "smp"))]
fn with_irqs_masked<T>(f: impl FnOnce() -> T) -> T {
    let status: usize;
    // SAFETY: Save and clear only this hart's MIE bit, with a compiler memory barrier.
    unsafe { asm!("csrrci {}, mstatus, 8", out(reg) status, options(nostack)) };
    let result = f();
    if status & 8 != 0 {
        // SAFETY: Release the IRQ exclusion only if the caller owned enabled IRQs.
        unsafe { asm!("fence iorw, iorw", "csrsi mstatus, 8", options(nostack)) };
    }
    result
}

fn park() -> ! {
    // SAFETY: Terminal path; prevent further IRQ delivery.
    unsafe { asm!("csrci mstatus, 8", options(nostack)) };
    loop {
        // SAFETY: CPU0 is no longer servicing work.
        unsafe { asm!("wfi", options(nostack)) };
    }
}

use ax_cpu::context::UserRegisters as TrapFrame;
const _: () = {
    assert!(size_of::<TrapFrame>() == 144);
    assert!(offset_of!(TrapFrame, regs) == 0);
    assert!(offset_of!(TrapFrame, mstatus) == 128);
    assert!(offset_of!(TrapFrame, mepc) == 132);
    assert!(offset_of!(TrapFrame, mcause) == 136);
    assert!(offset_of!(TrapFrame, mtval) == 140);
};

global_asm!(
    include_str!("../../rv32-f-trap.S"),
    include_str!("kernel_trap.S"),
    ".purgem save_trap_fp", ".purgem restore_trap_fp",
    fp_enabled = const cfg!(target_feature = "f") as usize,
    trap_handler = sym trap_handler,
);
unsafe extern "C" {
    fn __axplat_trap_vector();
}

/// Install this hart's CLIC non-vectored machine trap entry.
///
/// # Safety
/// The calling hart must own its boot trap state and have MIE off. CPU0 may
/// reinstall the entry after an isolated boot experiment before runtime IRQ init.
pub(super) unsafe fn init_trap() {
    let entry = __axplat_trap_vector as *const () as usize | 3;
    // SAFETY: This hart owns mtvec and mintthresh; MIE is off and the vector is aligned.
    unsafe { asm!("csrw mtvec, {}", "csrwi 0x347, 31", in(reg) entry, options(nostack)) };
}

extern "C" fn trap_handler(frame: &TrapFrame) {
    let irq = frame.mcause & 0x3f;
    let known = irq == TIMER_IRQ || irq == crate::console_irq::UART_IRQ;
    #[cfg(feature = "smp")]
    let known = known || irq == smp::MSIP_IRQ;
    if frame.mcause >> 31 != 0 && known {
        ax_cpu::trap::dispatch_irq(irq, frame.origin(), Some(frame.interrupted_context()));
    } else {
        panic!(
            "P4 trap: cause={:#x} pc={:#x} mtval={:#x}",
            frame.mcause,
            frame.ip(),
            frame.mtval
        );
    }
}
