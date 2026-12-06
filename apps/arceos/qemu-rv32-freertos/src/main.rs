//! FreeRTOS C ABI demo on QEMU RV32.
//!
//! The `freertos-demo` feature compiles the upstream FreeRTOS `main_blinky.c`
//! demo against `freertos-shim` and runs the mutex/boundary probes first. With
//! the feature off the app builds without the shim or any C code.

#![no_std]
#![no_main]

#[cfg(feature = "freertos-demo")]
use freertos_shim as _;

#[cfg(feature = "freertos-demo")]
mod demo {
    use ax_std::{println, thread, time::Duration};

    unsafe extern "C" {
        fn main_blinky();
        fn freertos_probe_mutex();
        fn freertos_probe_boundaries();
    }

    pub fn run() {
        // The probes create short-lived tasks; run them before the infinite
        // blinky tasks so their output is not interleaved with the demo.
        // SAFETY: both probe functions are compiled into this app.
        unsafe {
            freertos_probe_boundaries();
            freertos_probe_mutex();
            main_blinky();
        }
        // main_blinky creates its two infinite tasks and returns because the
        // shim has no separate scheduler loop. Observe two one-second cycles.
        thread::sleep(Duration::from_millis(2500));
        println!("QEMU_RV32_FREERTOS_OK");
    }
}

#[cfg(feature = "freertos-demo")]
#[unsafe(no_mangle)]
pub extern "C" fn main() {
    demo::run();
}

#[cfg(not(feature = "freertos-demo"))]
#[unsafe(no_mangle)]
pub extern "C" fn main() {
    ax_std::println!("QEMU_RV32_FREERTOS_DISABLED_OK");
}
