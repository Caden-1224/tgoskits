#![cfg_attr(target_arch = "riscv32", no_std)]
#![cfg_attr(target_arch = "riscv32", no_main)]

#[cfg(not(target_arch = "riscv32"))]
fn main() {}

#[cfg(target_arch = "riscv32")]
mod bare {
    use core::{
        fmt::{self, Write},
        hint::spin_loop,
        panic::PanicInfo,
    };

    use axplat_esp32p4::{probe_clic_nested, release_boot_watchdogs, write_bytes};

    struct Uart;

    impl Write for Uart {
        fn write_str(&mut self, message: &str) -> fmt::Result {
            write_bytes(message.as_bytes());
            Ok(())
        }
    }

    // SAFETY: `_start` enters here on CPU0 with CPU1 parked and interrupts disabled.
    #[unsafe(no_mangle)]
    extern "C" fn p4_main() -> ! {
        // SAFETY: CPU1 is parked and the boot watchdogs are still exclusively owned here.
        assert!(unsafe { release_boot_watchdogs() });
        write_bytes(b"P4_CLIC_NESTED_START\r\n");
        // SAFETY: This standalone image owns the stack, CPU0's interrupts, and the SYSTIMER.
        match unsafe { probe_clic_nested(&mut Uart) } {
            Ok(()) => write_bytes(b"P4_CLIC_NESTED_OK\r\n"),
            Err(error) => {
                let _ = writeln!(Uart, "P4_CLIC_NESTED_FAILED: {error:?}\r");
            }
        }
        park();
    }

    #[panic_handler]
    fn panic(_info: &PanicInfo<'_>) -> ! {
        write_bytes(b"P4_CLIC_NESTED_FAILED: panic\r\n");
        park();
    }

    fn park() -> ! {
        loop {
            spin_loop();
        }
    }
}
