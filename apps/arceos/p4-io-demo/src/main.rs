//! ArceOS P4 cumulative checks and UART console.

#![no_std]
#![no_main]

// Keep the cumulative acceptance records in the default image.
#[cfg(all(
    target_arch = "riscv32",
    feature = "p4-cumulative",
    not(feature = "p4-uart-bench")
))]
macro_rules! boot_detail {
    ($($arg:tt)*) => {
        if !cfg!(feature = "p4-quiet-demo") {
            ax_std::println!($($arg)*);
        }
    };
}

#[cfg(all(feature = "p4-uart-bench", target_arch = "riscv32"))]
mod bench;
#[cfg(all(
    target_arch = "riscv32",
    feature = "p4-cumulative",
    not(feature = "smp"),
    not(feature = "p4-uart-bench")
))]
mod deadline;
#[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
mod demo;
#[cfg(all(
    target_arch = "riscv32",
    feature = "p4-demo-console",
    not(feature = "p4-uart-bench")
))]
mod dma;
#[cfg(all(
    target_arch = "riscv32",
    feature = "smp",
    feature = "p4-demo-console",
    not(feature = "p4-uart-bench")
))]
mod experiment;
#[cfg(all(
    target_arch = "riscv32",
    feature = "p4-demo-console",
    not(feature = "p4-uart-bench")
))]
mod integrated_io;
#[cfg(feature = "esp32p4")]
mod line;
#[cfg(all(
    target_arch = "riscv32",
    feature = "p4-cumulative",
    not(feature = "p4-uart-bench")
))]
mod primitives;
#[cfg(feature = "p4-freertos")]
use freertos_shim as _;

#[cfg(all(target_arch = "riscv32", feature = "p4-freertos"))]
mod freertos_probe;
#[cfg(all(
    target_arch = "riscv32",
    feature = "smp",
    not(feature = "p4-uart-bench")
))]
mod smp_probe;
#[cfg(all(
    target_arch = "riscv32",
    feature = "smp",
    not(feature = "p4-uart-bench")
))]
mod static_pool_probe;
#[cfg(all(
    target_arch = "riscv32",
    feature = "p4-cumulative",
    not(feature = "p4-uart-bench")
))]
mod timer_probe;
#[cfg(feature = "esp32p4")]
mod uart;

use ax_std::println;
#[cfg(all(
    target_arch = "riscv32",
    feature = "p4-cumulative",
    not(feature = "p4-uart-bench")
))]
use ax_std::{
    thread::{self, SchedPolicy},
    time::Duration,
};

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    if cfg!(feature = "p4-uart-bench") {
        println!("Firmware: P4 UART0 latency benchmark");
    } else if cfg!(feature = "p4-quiet-demo") {
        println!("Firmware: P4 RTOS / FreeRTOS C ABI Demo (#47)");
        println!("ESP32-P4: running boot checks. Please wait.");
    } else if cfg!(feature = "p4-demo-console") {
        println!("Firmware: P4 RTOS / FreeRTOS C ABI Demo (#47)");
        println!("ESP32-P4: running boot checks. Console opens after all checks (about 90 s).");
    }
    #[cfg(all(target_arch = "riscv32", feature = "p4-cumulative"))]
    {
        let at_ns = axplat_esp32p4::boot_probe::boot_elapsed_ns();
        let early_ns = axplat_esp32p4::boot_probe::boot_init_early_ns().unwrap_or(0);
        let later_ns = axplat_esp32p4::boot_probe::boot_init_later_ns().unwrap_or(0);
        println!(
            "P4_BOOT_PHASE phase=app_main at_ns={at_ns} platform_init_ns={later_ns} \
             init_early_ns={early_ns} init_later_ns={later_ns}"
        );
    }
    #[cfg(all(target_arch = "riscv32", feature = "p4-demo-console"))]
    let checks_ran;
    #[cfg(all(target_arch = "riscv32", feature = "p4-demo-console"))]
    let freertos_ok: Option<bool>;
    #[cfg(all(
        target_arch = "riscv32",
        feature = "p4-quiet-demo",
        feature = "p4-uart-bench"
    ))]
    {
        checks_ran = false;
        freertos_ok = None;
        println!("P4_BOOT_PHASE phase=self_check result=skipped");
    }
    #[cfg(all(
        target_arch = "riscv32",
        feature = "p4-cumulative",
        not(feature = "p4-uart-bench")
    ))]
    {
        let self_start_ns = axplat_esp32p4::boot_probe::boot_elapsed_ns();
        boot_detail!("P4_CUMULATIVE_START");
        boot_detail!("P4_BOOT_PROGRESS step=1/7 smp_and_static_pool");
        #[cfg(feature = "smp")]
        {
            smp_probe::run();
            thread::sleep(Duration::from_millis(200));
            static_pool_probe::run();
        }
        boot_detail!("P4_BOOT_PROGRESS step=2/7 scheduler_and_m6");
        qemu_rv32_sched::run();
        #[cfg(not(feature = "smp"))]
        {
            thread::sleep(Duration::from_millis(200));
            deadline::run();
            thread::sleep(Duration::from_millis(200));
        }
        boot_detail!("P4_BOOT_PROGRESS step=3/7 timers");
        timer_probe::run();
        boot_detail!("P4_BOOT_PROGRESS step=4/7 rtos_primitives");
        primitives::run();
        // Joined tasks can still have stacks queued for deferred reclamation.
        thread::sleep(Duration::from_millis(200));
        if cfg!(feature = "p4-quiet-demo") {
            println!("Running timing and latency checks. Serial commands are not ready yet.");
        }
        boot_detail!("P4_BOOT_PROGRESS step=5/7 perf_and_wake_latency");
        rtos_perf::run();
        thread::sleep(Duration::from_millis(200));
        thread::set_current_policy(SchedPolicy::Fifo { priority: 32 })
            .expect("set main FIFO policy");
        #[cfg(feature = "p4-demo-console")]
        {
            checks_ran = true;
        }
        boot_detail!("P4_BOOT_PROGRESS step=6/7 freertos_c_abi");
        #[cfg(feature = "p4-freertos")]
        let freertos_result = Some(freertos_probe::run());
        #[cfg(not(feature = "p4-freertos"))]
        let freertos_result: Option<bool> = None;
        #[cfg(feature = "p4-demo-console")]
        {
            freertos_ok = freertos_result;
        }
        let self_end_ns = axplat_esp32p4::boot_probe::boot_elapsed_ns();
        println!(
            "P4_BOOT_PHASE phase=self_check start_ns={self_start_ns} end_ns={self_end_ns} \
             result=ran freertos={}",
            match freertos_result {
                Some(true) => "pass",
                Some(false) => "fail",
                None => "not_run",
            }
        );
    }
    #[cfg(all(target_arch = "riscv32", feature = "p4-demo-console"))]
    demo::set_boot_result(checks_ran, freertos_ok);
    #[cfg(feature = "esp32p4")]
    uart::serve();
    #[cfg(not(feature = "esp32p4"))]
    println!("UART console requires esp32p4");
}
