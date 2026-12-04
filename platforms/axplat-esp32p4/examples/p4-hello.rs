#![cfg_attr(target_arch = "riscv32", no_std)]
#![cfg_attr(target_arch = "riscv32", no_main)]

#[cfg(not(target_arch = "riscv32"))]
fn main() {}

#[cfg(target_arch = "riscv32")]
mod bare {
    use core::{
        hint::spin_loop,
        panic::PanicInfo,
        sync::atomic::{AtomicU32, Ordering::Relaxed},
    };

    use axplat_esp32p4::{release_boot_watchdogs, write_bytes};

    static DATA_PROBE: AtomicU32 = AtomicU32::new(0x1234_5678);
    static BSS_PROBE: AtomicU32 = AtomicU32::new(0);

    // SAFETY: `_start` is the only caller, after establishing the HP CPU0 ABI.
    #[unsafe(no_mangle)]
    extern "C" fn p4_main() -> ! {
        // Keep real RAM loads even in the LTO build.
        assert_eq!(
            core::hint::black_box(&DATA_PROBE).load(Relaxed),
            0x1234_5678
        );
        assert_eq!(core::hint::black_box(&BSS_PROBE).load(Relaxed), 0);
        // SAFETY: CPU1 is parked, and neither interrupts nor watchdog drivers are enabled.
        assert!(unsafe { release_boot_watchdogs() });
        write_bytes(b"P4_HELLO_OK\r\n");
        park();
    }

    #[panic_handler]
    fn panic(_info: &PanicInfo<'_>) -> ! {
        write_bytes(b"P4_HELLO_FAILED\r\n");
        park();
    }

    fn park() -> ! {
        loop {
            spin_loop();
        }
    }
}
