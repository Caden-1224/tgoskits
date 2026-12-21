//! ax-plat trait implementations for the QEMU RV32 platform.
//!
//! Compiled with the optional axplat feature. The implementations only depend
//! on the hardware primitives in this crate; they do not use dynamic platform
//! discovery or OpenSBI.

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
        IrqSource, IrqTrigger, RISCV_PLIC_DOMAIN, TrapVector,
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

use crate::{
    config::{EXTERNAL_IRQ_CAUSE, MAX_CPU_NUM, PLATFORM_NAME, UART_IRQ_NUMBER},
    console, mem, plic, power, time,
};

struct PlatformInfoImpl;

#[impl_plat_interface]
impl PlatformInfoIf for PlatformInfoImpl {
    fn platform_name() -> &'static str {
        PLATFORM_NAME
    }
}

struct InitIfImpl;

#[impl_plat_interface]
impl InitIf for InitIfImpl {
    fn init_early(cpu_id: usize, _arg: usize) {
        console::init();
        // SAFETY: platform entry bound this CPU area before ax-runtime calls
        // init_early; the scheduler and local IRQs are still offline.
        unsafe { ax_plat::time::init_scheduler_clock(cpu_id) }
            .unwrap_or_else(|error| panic!("failed to initialize scheduler clock: {error}"));
    }

    fn init_later(_cpu_id: usize, _arg: usize) {
        // Set up the static controller here: ax-runtime skips init_boot_irqs
        // when there is no rdrive instance. CLINT is configured separately.
        plic::init();
        // SAFETY: the M-mode trap vector is installed and PLIC lines start masked.
        unsafe {
            core::arch::asm!("csrs mie, {}", in(reg) 1usize << EXTERNAL_IRQ_CAUSE, options(nostack));
        }
    }

    #[cfg(feature = "smp")]
    fn init_early_secondary(_cpu_id: usize) {
        unreachable!("the RV32 QEMU platform is single-core")
    }

    #[cfg(feature = "smp")]
    fn init_later_secondary(_cpu_id: usize) {
        unreachable!("the RV32 QEMU platform is single-core")
    }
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
        static REGIONS: ax_lazyinit::OnceLock<
            [PhysMemRegion; crate::config::MMIO_RANGES.len() + 1],
        > = ax_lazyinit::OnceLock::new();
        REGIONS.call_once(|| {
            let (start, size) = mem::ram_ranges()[0];
            core::array::from_fn(|index| match mem::mmio_ranges().get(index) {
                Some(&(base, size)) => PhysMemRegion::new_mmio(base, size, "virt-mmio"),
                None => PhysMemRegion::new_ram(start, size, "heap"),
            })
        })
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
        mem::phys_to_virt(paddr.as_usize()).into()
    }

    fn virt_to_phys(vaddr: VirtAddr) -> PhysAddr {
        mem::virt_to_phys(vaddr.as_usize()).into()
    }

    fn virtual_address_space() -> Result<VirtualAddressSpaceLayout, VirtualAddressSpaceError> {
        // This platform has no user address space; the kernel runs on the
        // identity-mapped RAM window. Keep the user range empty instead of
        // claiming the MMIO apertures as user memory.
        let user = VirtAddrRange::try_from(0usize..0usize)
            .map_err(|()| VirtualAddressSpaceError::InvalidRange)?;
        let kernel = VirtAddrRange::try_from(0x8000_0000usize..0xa000_0000usize)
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
        console::write_bytes(bytes);
    }

    fn read_bytes(bytes: &mut [u8]) -> usize {
        let mut read = 0;
        while read < bytes.len() {
            let Some(byte) = console::read_byte() else {
                break;
            };
            bytes[read] = byte;
            read += 1;
        }
        read
    }

    fn device_id() -> ConsoleDeviceIdResult {
        Err(ConsoleDeviceIdError::NotSpecified)
    }

    fn early_serial_address() -> Option<ax_plat::console::SerialAddress> {
        Some(ax_plat::console::SerialAddress::Mmio(
            crate::config::UART_BASE,
        ))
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
        None
    }

    fn set_input_irq_enabled(_enabled: bool) {}

    fn handle_irq() -> ConsoleIrqEvent {
        ConsoleIrqEvent::empty()
    }
}

struct PowerIfImpl;

#[impl_plat_interface]
impl PowerIf for PowerIfImpl {
    fn system_off() -> ! {
        power::system_off()
    }

    fn system_reset() -> ! {
        power::system_reset()
    }

    fn cpu_num() -> usize {
        MAX_CPU_NUM
    }

    #[cfg(feature = "smp")]
    fn cpu_boot(_cpu_id: usize) {
        unreachable!("the RV32 QEMU platform is single-core")
    }
}

struct CpuTopologyImpl;

#[impl_plat_interface]
impl CpuTopologyIf for CpuTopologyImpl {
    fn resolve_cpu_index(hardware_id: usize) -> Option<usize> {
        (hardware_id == 0).then_some(0)
    }

    fn cpu_capacity(cpu_index: usize) -> Option<u16> {
        (cpu_index == 0).then_some(1024)
    }
}

struct TimeIfImpl;

#[impl_plat_interface]
impl TimeIf for TimeIfImpl {
    fn current_ticks() -> u64 {
        time::current_ticks()
    }

    fn ticks_to_nanos(ticks: u64) -> u64 {
        time::ticks_to_nanos(ticks)
    }

    fn scheduler_clock_raw_nanos() -> u64 {
        time::ticks_to_nanos(time::current_ticks())
    }

    fn nanos_to_ticks(nanos: u64) -> u64 {
        time::nanos_to_ticks(nanos)
    }

    fn scheduler_clock_stability() -> SchedulerClockStability {
        SchedulerClockStability::Stable
    }

    fn epochoffset_nanos() -> u64 {
        0
    }

    fn irq_num() -> IrqId {
        IrqId::new(CPU_LOCAL_IRQ_DOMAIN, HwIrq(crate::config::TIMER_IRQ_NUMBER))
    }

    fn set_oneshot_timer(deadline_ns: u64) {
        time::set_oneshot(deadline_ns);
    }

    fn oneshot_timer_requires_irq_quiesce() -> bool {
        true
    }

    fn resume_oneshot_timer(deadline_ns: u64) {
        time::set_oneshot(deadline_ns);
    }

    fn cancel_oneshot_timer() {
        time::cancel_oneshot();
    }
}

struct IrqIfImpl;

const UART_IRQ: IrqId = IrqId::new(RISCV_PLIC_DOMAIN, HwIrq(UART_IRQ_NUMBER));

#[impl_plat_interface]
impl IrqIf for IrqIfImpl {
    fn prepare(_vector: TrapVector) {}

    fn init_boot_irqs(_cpu_id: usize) -> Result<(), IrqError> {
        // Static routing was established in InitIf::init_later.
        Ok(())
    }

    #[cfg(feature = "smp")]
    fn init_secondary_boot_irqs(_cpu_id: usize) -> Result<(), IrqError> {
        Err(IrqError::Unsupported)
    }

    fn set_enable(irq: IrqId, enabled: bool) -> Result<(), IrqError> {
        if irq == UART_IRQ {
            plic::set_uart_enabled(enabled);
            return Ok(());
        }
        if irq != <TimeIfImpl as ax_plat::time::TimeIf>::irq_num() {
            return Err(IrqError::Unsupported);
        }
        // SAFETY: only the local machine-timer enable bit is changed; the trap
        // vector is installed and the source is owned by this platform.
        let timer_irq_bit = crate::config::TIMER_IRQ_BIT;
        unsafe {
            if enabled {
                core::arch::asm!("csrs mie, {}", in(reg) timer_irq_bit, options(nostack));
            } else {
                core::arch::asm!("csrc mie, {}", in(reg) timer_irq_bit, options(nostack));
            }
        }
        Ok(())
    }

    fn set_trigger(_irq: IrqId, _trigger: IrqTrigger) -> Result<(), IrqError> {
        Err(IrqError::Unsupported)
    }

    fn set_affinity(_irq: IrqId, _affinity: IrqAffinity) -> Result<(), IrqError> {
        Err(IrqError::Unsupported)
    }

    fn handle(vector: TrapVector, origin: IrqOrigin) -> Option<IrqId> {
        let cpu = ax_plat::irq::CpuId(ax_plat::percpu::this_cpu_id());
        let timer = <TimeIfImpl as ax_plat::time::TimeIf>::irq_num();
        match vector.0 {
            vector if vector == timer.hwirq.0 as usize => {
                ax_plat::irq::dispatch_irq_on(timer, cpu, origin);
                Some(timer)
            }
            EXTERNAL_IRQ_CAUSE => {
                let token = plic::claim();
                let irq = if token == UART_IRQ_NUMBER {
                    ax_plat::irq::dispatch_irq_on(UART_IRQ, cpu, origin);
                    Some(UART_IRQ)
                } else {
                    None
                };
                if token != 0 {
                    plic::complete(token);
                }
                irq
            }
            _ => None,
        }
    }

    fn send_ipi(_irq_num: IrqId, _target: IpiTarget) -> Result<(), IrqError> {
        Err(IrqError::Unsupported)
    }

    fn ipi_irq() -> IrqId {
        IrqId::new(CPU_LOCAL_IRQ_DOMAIN, HwIrq(3))
    }

    fn resolve_source(source: IrqSource) -> Result<IrqId, IrqError> {
        match source {
            IrqSource::ControllerLine {
                domain: RISCV_PLIC_DOMAIN,
                hwirq: HwIrq(UART_IRQ_NUMBER),
            } => Ok(UART_IRQ),
            _ => Err(IrqError::Unsupported),
        }
    }

    fn resolve_percpu(hwirq: HwIrq) -> Result<IrqId, IrqError> {
        Ok(IrqId::new(CPU_LOCAL_IRQ_DOMAIN, hwirq))
    }
}
