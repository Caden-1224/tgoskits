//! Boot entry and handoff to the kernel main function.

#[cfg(target_arch = "riscv32")]
core::arch::global_asm!(include_str!("boot.S"), rust_entry = sym rust_entry);

/// Enters the kernel main function after the boot stub has cleared BSS and
/// installed the boot stack.
///
/// The symbol is provided by #[ax_plat::main] in ArceOS builds. A standalone
/// image may define the same symbol directly.
///
/// # Safety
/// This function is called exactly once from _start on the boot CPU, with a
/// valid boot stack and cleared BSS.
#[cfg(target_arch = "riscv32")]
pub extern "C" fn rust_entry(cpu_id: usize, arg: usize) -> ! {
    unsafe extern "Rust" {
        fn __axplat_main(cpu_id: usize, arg: usize) -> !;
    }
    // SAFETY: the platform boot stub is the only caller and runs exactly once
    // on the boot CPU with the architecture state documented by the platform
    // contract.
    unsafe { __axplat_main(cpu_id, arg) }
}

#[cfg(feature = "axplat")]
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

    /// Returns the boot stack reserved by the platform linker script.
    ///
    /// The QEMU RV32 platform is single-core, so only CPU 0 has a boot stack.
    pub fn boot_stack_bounds(cpu_idx: usize) -> (VirtAddr, usize) {
        assert_eq!(cpu_idx, 0, "qemu-riscv32 has exactly one boot CPU");
        unsafe extern "C" {
            fn boot_stack();
            fn boot_stack_top();
        }
        let start = boot_stack as *const () as usize;
        let end = boot_stack_top as *const () as usize;
        (VirtAddr::from(start), end.saturating_sub(start))
    }

    /// This platform has no firmware-provided boot arguments.
    pub fn bootargs() -> Option<&'static str> {
        None
    }

    /// No external boot payload is installed by the bare QEMU boot path.
    pub fn initramfs_range() -> Option<super::InitramfsRange> {
        None
    }

    /// No external boot payload is installed by the bare QEMU boot path.
    pub fn take_initramfs_range() -> Option<super::Initramfs> {
        None
    }

    /// No trusted firmware entropy source exists on this boot path.
    pub fn boot_entropy() -> Option<[u8; 32]> {
        None
    }
}

#[cfg(feature = "axplat")]
pub use boot_info::{PhysicalRange, boot_entropy, boot_stack_bounds, bootargs};

/// The validated, reserved physical range of a boot payload.
#[cfg(feature = "axplat")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InitramfsRange {
    /// Physical start address of the payload.
    pub start: usize,
    /// Physical end address of the payload.
    pub end: usize,
    /// Whether the payload pages may be returned to the allocator after use.
    pub reclaimable: bool,
}

#[cfg(feature = "axplat")]
pub use boot_info::initramfs_range;

/// Unique boot payload ownership.
///
/// The bare QEMU RV32 boot path never installs a payload, so this type cannot
/// be constructed outside the platform crate.
#[cfg(feature = "axplat")]
#[derive(Debug)]
pub struct Initramfs(());

#[cfg(feature = "axplat")]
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

#[cfg(feature = "axplat")]
pub use boot_info::take_initramfs_range;

/// One-shot transfer of boot payload pages to the allocator.
///
/// The bare QEMU RV32 boot path never installs a payload, so this type cannot
/// be constructed outside the platform crate.
#[cfg(feature = "axplat")]
#[derive(Debug)]
pub struct InitramfsReclaim(());

#[cfg(feature = "axplat")]
impl InitramfsReclaim {
    /// Returns the physical range owned by this transfer.
    pub fn range(&self) -> PhysicalRange {
        unreachable!("qemu-riscv32 has no boot payload to reclaim")
    }

    /// # Safety
    /// The complete range must have been successfully transferred to the
    /// allocator. This platform never constructs the value, so a future boot
    /// payload path must uphold that contract before calling this method.
    pub unsafe fn complete(self) {
        unreachable!("qemu-riscv32 has no boot payload to complete")
    }
}
