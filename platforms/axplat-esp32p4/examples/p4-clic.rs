#![cfg_attr(target_arch = "riscv32", no_std)]
#![cfg_attr(target_arch = "riscv32", no_main)]

#[cfg(not(target_arch = "riscv32"))]
fn main() {}

#[cfg(target_arch = "riscv32")]
mod bare {
    use core::{hint::spin_loop, panic::PanicInfo};

    use axplat_esp32p4::{ClicProbeError, probe_clic_timer, release_boot_watchdogs, write_bytes};

    // SAFETY: `_start` enters here on CPU0 with CPU1 parked and interrupts disabled.
    #[unsafe(no_mangle)]
    extern "C" fn p4_main() -> ! {
        // SAFETY: CPU1 is parked and the boot watchdogs are still exclusively owned here.
        assert!(unsafe { release_boot_watchdogs() });
        write_bytes(b"P4_CLIC_START\r\n");
        // SAFETY: This standalone image owns CPU0's interrupts and the SYSTIMER.
        match unsafe { probe_clic_timer() } {
            Ok(()) => write_bytes(b"P4_CLIC_OK masked=1 returned=2 repeats=0\r\n"),
            Err(error) => {
                let reason = match error {
                    ClicProbeError::UnsupportedRevision => "unsupported silicon revision",
                    ClicProbeError::MaskedAlarm => {
                        "alarm did not stay pending at the mask threshold"
                    }
                    ClicProbeError::FirstDelivery => "first alarm did not return exactly once",
                    ClicProbeError::SecondDelivery => "second alarm did not return exactly once",
                };
                write_bytes(b"P4_CLIC_FAILED: ");
                write_bytes(reason.as_bytes());
                write_bytes(b"\r\n");
            }
        }
        park();
    }

    #[panic_handler]
    fn panic(_info: &PanicInfo<'_>) -> ! {
        write_bytes(b"P4_CLIC_FAILED: panic\r\n");
        park();
    }

    fn park() -> ! {
        loop {
            spin_loop();
        }
    }
}
