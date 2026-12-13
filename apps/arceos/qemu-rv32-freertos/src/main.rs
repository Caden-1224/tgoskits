//! FreeRTOS C ABI demo on QEMU RV32.
//!
//! The `freertos-demo` feature compiles the upstream FreeRTOS `main_blinky.c`
//! demo against `freertos-shim` and runs the mutex/boundary probes first. With
//! the feature off the app builds without the shim or any C code.

#![no_std]
#![no_main]

#[cfg(feature = "freertos-demo")]
use freertos_shim as _;

#[cfg(all(feature = "freertos-demo", not(feature = "p4-freertos")))]
mod demo {
    use ax_std::{println, thread, time::Duration};
    const CONTEXT_STACK_BYTES: u32 = freertos_shim::MIN_TASK_STACK_BYTES as u32;

    unsafe extern "C" {
        fn main_blinky();
        fn freertos_probe_mutex();
        fn freertos_probe_boundaries();
        fn freertos_probe_context(stack_budget_bytes: u32);
        fn freertos_probe_ok() -> i32;
    }

    pub fn run() {
        // The probes create short-lived tasks; run them before the infinite
        // blinky tasks so their output is not interleaved with the demo.
        // SAFETY: both probe functions are compiled into this app.
        unsafe {
            freertos_probe_boundaries();
            freertos_probe_mutex();
            freertos_probe_context(CONTEXT_STACK_BYTES);
            main_blinky();
        }
        // main_blinky creates its two infinite tasks and returns because the
        // shim has no separate scheduler loop. Observe two one-second cycles.
        thread::sleep(Duration::from_millis(2500));
        // SAFETY: the status function only reads a probe-local flag.
        if unsafe { freertos_probe_ok() } != 0 {
            println!("QEMU_RV32_FREERTOS_OK");
        } else {
            println!("QEMU_RV32_FREERTOS_FAILED");
        }
    }
}

#[cfg(feature = "p4-freertos")]
mod p4_demo {
    use core::ffi::{CStr, c_char};

    use ax_std::{println, thread, time::Duration};
    const CONTEXT_STACK_BYTES: u32 = freertos_shim::MIN_TASK_STACK_BYTES as u32;

    unsafe extern "C" {
        fn main_blinky();
        fn freertos_probe_mutex();
        fn freertos_probe_boundaries();
        fn freertos_probe_context(stack_budget_bytes: u32);
        fn freertos_probe_ok() -> i32;
        fn freertos_shim_task_creations() -> u32;
        fn freertos_shim_task_spawn_failures() -> u32;
        fn freertos_shim_last_task_error() -> i32;
    }

    pub fn run() {
        println!("P4_FREERTOS_START");
        // Joined model tasks can leave their stacks queued for deferred reclamation.
        thread::sleep(Duration::from_millis(200));
        println!(
            "FREERTOS_HEAP available_bytes={} used_bytes={}",
            ax_alloc::global_allocator().available_bytes(),
            ax_alloc::global_allocator().used_bytes()
        );
        // Keep the historical order (boundaries, mutex) so a failure is
        // directly comparable with the pre-#46 records. The context probe
        // follows the mutex tasks, then the unmodified upstream blinky demo.
        // SAFETY: all probe functions and main_blinky are compiled into this app.
        unsafe {
            freertos_probe_boundaries();
            freertos_probe_mutex();
            freertos_probe_context(CONTEXT_STACK_BYTES);
            main_blinky();
        }
        thread::sleep(Duration::from_millis(2500));
        // SAFETY: these functions only read shim-local counters.
        let created = unsafe { freertos_shim_task_creations() };
        let spawn_failed = unsafe { freertos_shim_task_spawn_failures() };
        println!(
            "FREERTOS_TASKS created={created} spawn_failed={spawn_failed} last_error={}",
            unsafe { freertos_shim_last_task_error() }
        );
        // SAFETY: the status function only reads a probe-local flag.
        if spawn_failed == 0 && unsafe { freertos_probe_ok() } != 0 {
            println!("P4_FREERTOS_OK");
        } else {
            println!("P4_FREERTOS_FAILED");
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn freertos_p4_console_line(line: *const c_char) {
        if line.is_null() {
            return;
        }
        // SAFETY: C support passes a NUL-terminated static or stack buffer.
        let line = unsafe { CStr::from_ptr(line) };
        println!("{}", line.to_str().unwrap_or("<non-utf8>"));
    }
}

#[cfg(feature = "p4-freertos")]
#[unsafe(no_mangle)]
pub extern "C" fn main() {
    p4_demo::run();
}

#[cfg(all(feature = "freertos-demo", not(feature = "p4-freertos")))]
#[unsafe(no_mangle)]
pub extern "C" fn main() {
    demo::run();
}

#[cfg(not(feature = "freertos-demo"))]
#[unsafe(no_mangle)]
pub extern "C" fn main() {
    ax_std::println!("QEMU_RV32_FREERTOS_DISABLED_OK");
}

#[cfg(feature = "freertos-demo")]
#[unsafe(no_mangle)]
extern "C" fn freertos_probe_stack_top(budget: usize) -> usize {
    ax_std::os::arceos::api::modules::ax_runtime::thread::current_heap_stack_range()
        .filter(|range| range.len() == budget)
        .map_or(0, |range| range.end)
}
