#![cfg_attr(target_arch = "riscv32", no_std)]
#![cfg_attr(target_arch = "riscv32", no_main)]

#[cfg(not(target_arch = "riscv32"))]
fn main() {}

#[cfg(target_arch = "riscv32")]
mod bare {
    use core::{fmt, fmt::Write, hint::spin_loop, panic::PanicInfo};

    use axplat_esp32p4::{probe_periodic_tick, release_boot_watchdogs, write_bytes};

    struct Console;

    impl fmt::Write for Console {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            write_bytes(text.as_bytes());
            Ok(())
        }
    }

    // SAFETY: `_start` enters here on CPU0 with CPU1 parked and interrupts disabled.
    #[unsafe(no_mangle)]
    extern "C" fn p4_main() -> ! {
        // SAFETY: The boot watchdogs are still exclusively owned here.
        assert!(unsafe { release_boot_watchdogs() });
        write_bytes(b"P4_TICK_START\r\n");
        // SAFETY: This standalone image owns CPU0's interrupts and the SYSTIMER.
        match unsafe { probe_periodic_tick() } {
            Ok(report) => {
                writeln!(
                    Console,
                    "P4_TICK intervals={} cpu_hz={} elapsed_timer_ticks={} min_ns={} mean_ns={} \
                     max_ns={} jitter_pp_ns={}\r",
                    report.intervals,
                    report.cpu_hz,
                    report.elapsed_timer_ticks,
                    report.min_ns,
                    report.mean_ns,
                    report.max_ns,
                    report.max_ns - report.min_ns,
                )
                .unwrap();
                writeln!(
                    Console,
                    "P4_TICK_JITTER_ABS_NS le250={} le500={} le1000={} le5000={} gt5000={}\r",
                    report.jitter_bins[0],
                    report.jitter_bins[1],
                    report.jitter_bins[2],
                    report.jitter_bins[3],
                    report.jitter_bins[4],
                )
                .unwrap();
                if report.is_stable() {
                    write_bytes(b"P4_TICK_OK\r\n");
                } else {
                    write_bytes(b"P4_TICK_FAILED: period outside tolerance\r\n");
                }
            }
            Err(error) => writeln!(Console, "P4_TICK_FAILED: {error:?}\r").unwrap(),
        }
        park();
    }

    #[panic_handler]
    fn panic(_info: &PanicInfo<'_>) -> ! {
        write_bytes(b"P4_TICK_FAILED: panic\r\n");
        park();
    }

    fn park() -> ! {
        loop {
            spin_loop();
        }
    }
}
