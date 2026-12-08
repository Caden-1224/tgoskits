//! ROM direct boot handoff to ArceOS.

core::arch::global_asm!(
    include_str!("kernel_boot.S"),
    rust_entry = sym rust_entry,
    fp_enabled = const cfg!(target_feature = "f") as usize,
);

extern "C" fn rust_entry() -> ! {
    assert!(crate::supported_revision(), "ESP32-P4 v3.x required");
    // SAFETY: The ROM entry has masked MIE and only CPU0 has entered the image.
    unsafe { crate::runtime::init_trap() };
    // SAFETY: Only CPU0 is active and no watchdog consumer has been started.
    assert!(unsafe { crate::release_boot_watchdogs() });
    #[cfg(feature = "cumulative-nested-probe")]
    {
        // SAFETY: CPU0 alone owns the peripherals before runtime initialization;
        // the experiment leaves MIE disabled and setup_timer_route resets its timer state.
        unsafe { crate::clic::nested::run_boot_probe() };
        // SAFETY: Restore the runtime vector and threshold before entering ArceOS.
        unsafe { crate::runtime::init_trap() };
    }
    init_percpu_layout();
    unsafe extern "Rust" {
        fn __axplat_main(cpu_id: usize, arg: usize) -> !;
    }
    // SAFETY: CPU0 enters once after the stack, BSS and CPU area are ready.
    unsafe { __axplat_main(0, 0) }
}

/// Publishes the runtime CPU areas and binds the boot CPU before the scheduler
/// starts. The secondary binds its own area before entering ax-runtime.
fn init_percpu_layout() {
    use core::{num::NonZeroU32, ptr::NonNull};

    unsafe extern "C" {
        static __percpu_runtime_start: u8;
        static __percpu_runtime_end: u8;
    }
    let start = core::ptr::addr_of!(__percpu_runtime_start) as usize;
    let end = core::ptr::addr_of!(__percpu_runtime_end) as usize;
    let stride = end
        .checked_sub(start)
        .expect("per-CPU runtime area bounds must be ordered");
    let region = ax_percpu::PerCpuRegion::new(
        NonNull::new(start as *mut u8).expect("per-CPU runtime area must not be null"),
        stride,
        NonZeroU32::new(crate::runtime::CPU_COUNT as u32).unwrap(),
    );
    // SAFETY: the linker script reserves this exclusively owned, writable and
    // template-aligned area for the image lifetime; no CPU has bound it yet.
    unsafe { ax_percpu::initialize_layout(region) }
        .expect("per-CPU layout initialization must succeed");
    // SAFETY: CPU0 is still booting with local IRQs masked.
    unsafe { bind_boot_cpu(0) };
}

/// # Safety
/// The caller must be the named boot hart with IRQs masked and no scheduler.
pub(super) unsafe fn bind_boot_cpu(cpu_id: usize) {
    let index = ax_percpu::CpuIndex::try_from(cpu_id).expect("boot CPU index must fit");
    let area = ax_percpu::area(index).expect("boot CPU must have a reserved area");
    // SAFETY: verified by the caller; the layout owns the area for the image lifetime.
    unsafe { cpu_local::install_cpu_area(area.cpu_area().expect("CPU area prefix must be valid")) }
        .expect("CPU-local area installation must succeed");
}

mod boot_info {
    use ax_plat::mem::VirtAddr;

    /// A boot payload physical range reported to axhal.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct PhysicalRange {
        /// Physical start address of the range.
        pub start: u64,
        /// Length of the range in bytes.
        pub len: u64,
    }

    /// Returns the requested CPU's boot stack reserved by the linker script.
    pub fn boot_stack_bounds(cpu_idx: usize) -> (VirtAddr, usize) {
        unsafe extern "C" {
            fn __cpu0_stack();
            fn __cpu0_stack_top();
            #[cfg(feature = "smp")]
            fn __cpu1_stack();
            #[cfg(feature = "smp")]
            fn __cpu1_stack_top();
        }
        let (start, end): (unsafe extern "C" fn(), unsafe extern "C" fn()) = match cpu_idx {
            0 => (__cpu0_stack, __cpu0_stack_top),
            #[cfg(feature = "smp")]
            1 => (__cpu1_stack, __cpu1_stack_top),
            _ => panic!("invalid ESP32-P4 boot CPU {cpu_idx}"),
        };
        let start = start as *const () as usize;
        let end = end as *const () as usize;
        (VirtAddr::from(start), end - start)
    }

    /// This platform has no firmware-provided boot arguments.
    pub fn bootargs() -> Option<&'static str> {
        None
    }

    /// No external boot payload is installed by the ROM direct boot path.
    pub fn initramfs_range() -> Option<super::InitramfsRange> {
        None
    }

    /// No external boot payload is installed by the ROM direct boot path.
    pub fn take_initramfs_range() -> Option<super::Initramfs> {
        None
    }

    /// No trusted firmware entropy source exists on this boot path.
    pub fn boot_entropy() -> Option<[u8; 32]> {
        None
    }
}

pub use boot_info::{PhysicalRange, boot_entropy, boot_stack_bounds, bootargs};

/// The validated, reserved physical range of a boot payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InitramfsRange {
    /// Physical start address of the payload.
    pub start: usize,
    /// Physical end address of the payload.
    pub end: usize,
    /// Whether the payload pages may be returned to the allocator after use.
    pub reclaimable: bool,
}

pub use boot_info::initramfs_range;

/// Unique boot payload ownership.
///
/// The boot path does not install a payload, so this type cannot
/// be constructed outside the platform crate.
#[derive(Debug)]
pub struct Initramfs(());

impl Initramfs {
    /// Returns the immutable payload bytes.
    pub fn bytes(&self) -> &[u8] {
        &[]
    }

    /// Consumes the owner and hands over reclaimable pages.
    pub fn finish(self) -> Option<InitramfsReclaim> {
        None
    }
}

pub use boot_info::take_initramfs_range;

/// One-shot transfer of boot payload pages to the allocator.
///
/// The boot path does not install a payload, so this type cannot
/// be constructed outside the platform crate.
#[derive(Debug)]
pub struct InitramfsReclaim(());

impl InitramfsReclaim {
    /// Returns the physical range owned by this transfer.
    pub fn range(&self) -> PhysicalRange {
        unreachable!("ESP32-P4 has no boot payload to reclaim")
    }

    /// # Safety
    /// The complete range must have been successfully transferred to the
    /// allocator. This platform never constructs the value, so a future boot
    /// payload path must uphold that contract before calling this method.
    pub unsafe fn complete(self) {
        unreachable!("ESP32-P4 has no boot payload to complete")
    }
}
