#![cfg_attr(target_arch = "riscv32", no_std)]
#![cfg_attr(target_arch = "riscv32", no_main)]

#[cfg(not(target_arch = "riscv32"))]
fn main() {}

#[cfg(target_arch = "riscv32")]
mod bare {
    use core::{hint::spin_loop, panic::PanicInfo};

    use axplat_esp32p4::{probe_clic_timer, release_boot_watchdogs, write_bytes};

    // SAFETY: `_start` enters here on CPU0 with CPU1 parked and interrupts disabled.
    #[unsafe(no_mangle)]
    extern "C" fn p4_main() -> ! {
        assert!(unsafe { release_boot_watchdogs() });
        write_bytes(b"P4_CLIC_START\r\n");
        // SAFETY: This standalone v3.x image owns CPU0's interrupts and the SYSTIMER.
        match unsafe { probe_clic_timer() } {
            Ok(()) => write_bytes(b"P4_CLIC_OK masked=1 returned=2 repeats=0\r\n"),
            Err(reason) => {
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
