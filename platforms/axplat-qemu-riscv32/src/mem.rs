//! Identity physical/virtual address model for the bare-metal slice.

use ax_lazyinit::OnceLock;

use crate::config::{MMIO_RANGES, PHYS_MEMORY_BASE, PHYS_MEMORY_SIZE};

static RAM_RANGES: OnceLock<[(usize, usize); 1]> = OnceLock::new();

unsafe extern "C" {
    fn __kernel_code_end();
}

/// Returns the first page after the loaded kernel image.
fn kernel_end_aligned() -> usize {
    // The linker script defines this symbol at the end of the image.
    let end = __kernel_code_end as *const () as usize;
    end.saturating_add(0xfff) & !0xfff
}

/// RAM ranges available to the eventual kernel allocator.
pub fn ram_ranges() -> &'static [(usize, usize)] {
    RAM_RANGES.call_once(|| {
        let start = kernel_end_aligned();
        let end = PHYS_MEMORY_BASE + PHYS_MEMORY_SIZE;
        [(start, end.saturating_sub(start))]
    })
}

/// Device apertures on the QEMU virt board.
pub const fn mmio_ranges() -> &'static [(usize, usize)] {
    MMIO_RANGES
}

/// Identity translation: a physical address is directly addressable.
pub const fn phys_to_virt(paddr: usize) -> usize {
    paddr
}

/// Identity translation: a virtual address is its physical address.
pub const fn virt_to_phys(vaddr: usize) -> usize {
    vaddr
}
