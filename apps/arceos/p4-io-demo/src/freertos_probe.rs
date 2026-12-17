//! ESP32-P4 C ABI acceptance stage.
//!
//! Runs the vendored FreeRTOS blinky demo and the shim probes in the cumulative
//! image after the scheduling checks, before the UART console starts.

use core::ffi::{CStr, c_char};
#[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use ax_std::println;
#[cfg(not(feature = "p4-uart-bench"))]
use ax_std::{thread, time::Duration};

#[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
static BLINKS: AtomicUsize = AtomicUsize::new(0);
#[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
static BLINKY_STARTED: AtomicBool = AtomicBool::new(false);
#[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
static LIVE_QUIET: AtomicBool = AtomicBool::new(false);

#[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
pub(super) fn blinks() -> usize {
    BLINKS.load(Ordering::Relaxed)
}

#[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
pub(super) fn blinky_started() -> bool {
    BLINKY_STARTED.load(Ordering::Relaxed)
}

#[cfg(not(feature = "p4-uart-bench"))]
const CONTEXT_STACK_BYTES: u32 = freertos_shim::MIN_TASK_STACK_BYTES as u32;

#[cfg(not(feature = "p4-uart-bench"))]
unsafe extern "C" {
    fn main_blinky();
    fn freertos_probe_boundaries();
    fn freertos_probe_mutex();
    fn freertos_probe_context(stack_budget_bytes: u32);
    fn freertos_probe_ok() -> i32;
    fn freertos_shim_task_creations() -> u32;
    fn freertos_shim_task_spawn_failures() -> u32;
    fn freertos_shim_last_task_error() -> i32;
    #[cfg(feature = "smp")]
    fn freertos_shim_set_default_cpu(cpu: u32);
}

/// Probe completion precedes thread exit. Require two empty passes and
/// yield to the background consumer if it already owns the queue.
#[cfg(not(feature = "p4-uart-bench"))]
fn drain_exited_c_tasks() {
    let mut empty = false;
    for _ in 0..100 {
        match freertos_shim::reap_exited(32).expect("task-context reap") {
            Some(0) if empty => return,
            Some(0) => {
                empty = true;
                thread::sleep(Duration::from_millis(10));
            }
            Some(_) => empty = false,
            None => {
                empty = false;
                thread::yield_now();
            }
        }
    }
    panic!("C task reap did not settle");
}

#[cfg(not(feature = "p4-uart-bench"))]
pub fn run() -> bool {
    boot_detail!("P4_FREERTOS_START");
    // Joined benchmark tasks can leave their stacks queued for deferred reclamation.
    // Let the reaper run before reserving the two C task stacks.
    thread::sleep(Duration::from_millis(1000));
    boot_detail!(
        "FREERTOS_HEAP available_bytes={} used_bytes={}",
        ax_alloc::global_allocator().available_bytes(),
        ax_alloc::global_allocator().used_bytes()
    );
    // Keep the historical order: boundary probes, then the mutex counter that
    // exposed the #47 failures. The context probe records the actual C task
    // hart and its SP-sampling lower bound.
    // SAFETY: all probe functions and main_blinky are compiled into this image.
    unsafe {
        freertos_probe_boundaries();
    }
    thread::sleep(Duration::from_millis(500));
    drain_exited_c_tasks();
    unsafe {
        freertos_probe_mutex();
    }
    thread::sleep(Duration::from_millis(1000));
    drain_exited_c_tasks();
    unsafe {
        freertos_probe_context(CONTEXT_STACK_BYTES);
    }
    // Let the short-lived probe tasks exit and release their stacks before the
    // two infinite blinky tasks take their place.
    thread::sleep(Duration::from_millis(1000));
    drain_exited_c_tasks();
    boot_detail!(
        "FREERTOS_HEAP_DRAIN available_bytes={} used_bytes={}",
        ax_alloc::global_allocator().available_bytes(),
        ax_alloc::global_allocator().used_bytes()
    );
    // Keep the endless C demo tasks on CPU0 so the CPU1 UART ticker sees a
    // quiet core. Single-core builds must not pin: the affinity set rejected
    // the two blinky spawns there. The UART ticker starts in the UART stage.
    boot_detail!(
        "FREERTOS_PRE_BLINKY available_bytes={} used_bytes={}",
        ax_alloc::global_allocator().available_bytes(),
        ax_alloc::global_allocator().used_bytes()
    );
    #[cfg(feature = "smp")]
    unsafe {
        freertos_shim_set_default_cpu(0)
    };
    // SAFETY: the upstream demo is compiled into this image.
    unsafe {
        main_blinky();
    }
    #[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
    BLINKY_STARTED.store(true, Ordering::Relaxed);
    // main_blinky returns after creating its two tasks; observe two 1 s cycles.
    thread::sleep(Duration::from_millis(2500));
    // SAFETY: these functions only read shim-local counters.
    let created = unsafe { freertos_shim_task_creations() };
    let spawn_failed = unsafe { freertos_shim_task_spawn_failures() };
    boot_detail!(
        "FREERTOS_TASKS created={created} spawn_failed={spawn_failed} last_error={}",
        unsafe { freertos_shim_last_task_error() }
    );
    // Leave the two infinite demo tasks so the UART stage can reuse their stacks.
    // SAFETY: the status function only reads a probe-local flag.
    let passed = spawn_failed == 0 && unsafe { freertos_probe_ok() } != 0;
    if passed {
        println!("P4_FREERTOS_OK");
    } else {
        println!("P4_FREERTOS_FAILED");
    }
    // Blinky's two tasks are intentionally infinite. Keep counting received
    // messages in the console hook, but stop printing their boot trace once
    // the interactive console owns UART0.
    #[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
    LIVE_QUIET.store(true, Ordering::Release);
    passed
}

#[unsafe(no_mangle)]
pub extern "C" fn freertos_p4_console_line(line: *const c_char) {
    if line.is_null() {
        return;
    }
    // SAFETY: C support passes a NUL-terminated static or stack buffer.
    let line = unsafe { CStr::from_ptr(line) };
    let line = line.to_str().unwrap_or("<non-utf8>");
    #[cfg(all(feature = "p4-demo-console", target_arch = "riscv32"))]
    {
        // The unchanged C receiver only prints Blink after checking the queued value.
        if line.ends_with(": Rx: Blink1") || line.ends_with(": Rx: Blink2") {
            BLINKS.fetch_add(1, Ordering::Relaxed);
        }
        let failure = line.contains("_FAIL") || line.starts_with("Unexpected value");
        if cfg!(feature = "p4-quiet-demo") {
            if !failure {
                return;
            }
        } else if LIVE_QUIET.load(Ordering::Acquire) && !failure {
            return;
        }
    }
    println!("{line}");
}

#[unsafe(no_mangle)]
extern "C" fn freertos_probe_stack_top(budget: usize) -> usize {
    ax_std::os::arceos::api::modules::ax_runtime::thread::current_heap_stack_range()
        .filter(|range| range.len() == budget)
        .map_or(0, |range| range.end)
}
