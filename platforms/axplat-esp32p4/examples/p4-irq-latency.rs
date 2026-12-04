#![cfg_attr(target_arch = "riscv32", no_std)]
#![cfg_attr(target_arch = "riscv32", no_main)]

#[cfg(not(target_arch = "riscv32"))]
fn main() {}

#[cfg(target_arch = "riscv32")]
mod bare {
    use core::{fmt, fmt::Write, hint::spin_loop, panic::PanicInfo};

    use axplat_esp32p4::{probe_timer_latency, release_boot_watchdogs, write_bytes};

    struct Console;

    impl fmt::Write for Console {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            write_bytes(text.as_bytes());
            Ok(())
        }
    }

    // SAFETY: `_start` enters on CPU0 with CPU1 parked and interrupts disabled.
    #[unsafe(no_mangle)]
    extern "C" fn p4_main() -> ! {
        // SAFETY: This standalone image exclusively owns the boot watchdogs and timer route.
        assert!(unsafe { release_boot_watchdogs() });
        write_bytes(b"P4_IRQ_LATENCY_START\r\n");
        match unsafe { probe_timer_latency() } {
            Ok(mut ticks) => {
                ticks.sort_unstable();
                let n = ticks.len();
                let sum: u32 = ticks.iter().sum();
                writeln!(
                    Console,
                    "PERF metric=alarm_to_isr_latch unit=systimer_ticks n={n} min={} sum={sum} \
                     p99={} max={}\r",
                    ticks[0],
                    ticks[(n * 99).div_ceil(100) - 1],
                    ticks[n - 1],
                )
                .unwrap();
                write_bytes(b"P4_IRQ_LATENCY_OK\r\n");
            }
            Err(err) => writeln!(Console, "P4_IRQ_LATENCY_FAILED: {err:?}\r").unwrap(),
        }
        park();
    }

    #[panic_handler]
    fn panic(_info: &PanicInfo<'_>) -> ! {
        write_bytes(b"P4_IRQ_LATENCY_FAILED: panic\r\n");
        park();
    }

    fn park() -> ! {
        loop {
            spin_loop();
        }
    }
}
