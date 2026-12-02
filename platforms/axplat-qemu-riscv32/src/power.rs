//! Power control through the QEMU SiFive test finisher.
//!
//! QEMU's virt machine exposes the SiFive test device at 0x0010_0000. A write
//! of 0x5555 exits the emulator successfully; 0x3333 signals a failure. The
//! finisher is only used by the standalone boot slice; ArceOS reaches the same
//! code through PowerIf.

use crate::config::TEST_DEVICE_BASE;

const FINISHER_PASS: u16 = 0x5555;
const FINISHER_RESET: u16 = 0x7777;

/// Requests QEMU to exit with success.
pub fn system_off() -> ! {
    write_finisher(FINISHER_PASS);
    halt()
}

/// Requests a platform reset.
pub fn system_reset() -> ! {
    write_finisher(FINISHER_RESET);
    halt()
}

fn write_finisher(value: u16) {
    // SAFETY: the platform owns the test-device MMIO aperture.
    unsafe {
        core::ptr::write_volatile(TEST_DEVICE_BASE as *mut u16, value);
    }
}

fn halt() -> ! {
    loop {
        #[cfg(target_arch = "riscv32")]
        // SAFETY: wfi is a valid M-mode instruction on this target.
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
        #[cfg(not(target_arch = "riscv32"))]
        core::hint::spin_loop();
    }
}
