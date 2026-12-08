//! Exercise the RT priority bounds and measure the live heap on RV32 QEMU.

use ax_runtime::diagnostics::local_clockevent_count;
use ax_std::{
    StdError,
    os::arceos::{
        api::{ApiError, time::ax_monotonic_time},
        diagnostics::{idle_clockevent_sample, with_scheduler_tick_paused},
        modules::{
            ax_alloc::global_allocator,
            ax_hal::{irq, time},
            ax_task::{
                runtime::{TaskSystem, config::TaskSystemConfig},
                sched::RtPriority,
                thread::TaskError,
            },
        },
    },
    println,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread::{self, SchedPolicy},
    time::Duration,
};

use super::{STACK_SIZE, spawn_fifo};

const PEERS: usize = 3;

pub(super) fn run() -> u8 {
    let heap_at_start = global_allocator().used_bytes();
    // Read the expected value independently, so the probe detects an ignored build setting.
    let configured_levels = option_env!("AX_TASK_RT_PRIORITY_LEVELS");
    let max = configured_levels.unwrap_or("99").parse::<u8>().unwrap();
    let initial_policy = SchedPolicy::Fifo { priority: 1 };
    thread::set_current_policy(initial_policy).unwrap();
    let peers_heap = fifo_heap_delta();
    #[cfg(feature = "p4-cumulative")]
    // Leave room for the negative spawn cases, which prepare resources before validation.
    thread::sleep(Duration::from_millis(200));
    if configured_levels.is_some() {
        let unsupported_cpus = if ax_runtime::CPU_CAPACITY == 1 { 2 } else { 0 };
        assert!(matches!(
            TaskSystem::new(TaskSystemConfig::new(unsupported_cpus)),
            Err(TaskError::InvalidCpuCount(count)) if count == unsupported_cpus
        ));
    }
    check_priority_bounds(initial_policy, max);
    if max > 1 {
        check_preemption(max);
    }

    let previous_idle = idle_clockevent_sample().map_or(0, |sample| sample.sequence);
    let deadline = ax_monotonic_time() + Duration::from_millis(100);
    thread::sleep_until(deadline);
    assert!(ax_monotonic_time() >= deadline);
    assert!(
        idle_clockevent_sample().unwrap().sequence > previous_idle,
        "empty ready queues must enter idle"
    );
    let heap_metric = if ax_runtime::CPU_CAPACITY == 1 {
        "peers_heap_bytes"
    } else {
        "global_heap_delta_bytes"
    };
    println!(
        "FIXED_SCHED_OK levels={max} startup_heap_bytes={heap_at_start} peers={PEERS} \
         {heap_metric}={peers_heap} stack_bytes={STACK_SIZE}"
    );
    max
}

fn check_priority_bounds(initial_policy: SchedPolicy, max: u8) {
    let top_rr = SchedPolicy::RoundRobin {
        priority: max,
        quantum_ms: 10,
    };
    thread::set_current_policy(top_rr).unwrap();
    thread::set_current_policy(initial_policy).unwrap();

    let above_max = max + 1;
    let rejected_priority = if RtPriority::new(above_max).is_ok() {
        ApiError::Task(TaskError::InvalidRtPriority(above_max))
    } else {
        ApiError::InvalidInput
    };
    for (policy, error) in [
        (SchedPolicy::Fifo { priority: 0 }, ApiError::InvalidInput),
        (
            SchedPolicy::Fifo {
                priority: above_max,
            },
            rejected_priority,
        ),
        (
            SchedPolicy::RoundRobin {
                priority: above_max,
                quantum_ms: 10,
            },
            rejected_priority,
        ),
    ] {
        let invalid = StdError::Api(error);
        assert_eq!(thread::set_current_policy(policy), Err(invalid));
        assert_eq!(thread::get_current_policy().unwrap(), initial_policy);
        assert_eq!(
            thread::Builder::new()
                .stack_size(STACK_SIZE)
                .policy(policy)
                .spawn(|| {})
                .err(),
            Some(invalid)
        );
    }
}

fn check_preemption(max: u8) {
    let ran = Arc::new(AtomicUsize::new(0));
    let child_ran = ran.clone();
    let check = || {
        let before = local_clockevent_count();
        let high = spawn_fifo(max, move || child_ran.store(1, Relaxed));
        assert_eq!(
            ran.load(Relaxed),
            1,
            "highest priority must run before spawn returns"
        );
        assert_eq!(
            local_clockevent_count() - before,
            0,
            "preemption must not depend on a serviced clockevent"
        );
        high
    };
    let high = if cfg!(feature = "p4-cumulative") && ax_runtime::CPU_CAPACITY > 1 {
        // Both contenders are pinned to CPU0. Mask only its timer line, not
        // all interrupts; CPU1 keeps its clockevent throughout the probe.
        struct RestoreTimer;
        impl Drop for RestoreTimer {
            fn drop(&mut self) {
                irq::set_enable(time::irq_num(), true).expect("restore local timer IRQ");
            }
        }
        irq::set_enable(time::irq_num(), false).expect("mask local timer IRQ");
        let _restore = RestoreTimer;
        check()
    } else {
        with_scheduler_tick_paused(check).unwrap()
    };
    assert_eq!(high.join().unwrap(), 0);
}

fn fifo_heap_delta() -> i64 {
    // The rank counter is allocated before the baseline. On SMP the global
    // delta can also include remote scheduler activity; it is not per-task usage.
    let rank = Arc::new(AtomicUsize::new(0));
    let before = global_allocator().used_bytes();
    let peers: [_; PEERS] = core::array::from_fn(|expected| {
        let rank = rank.clone();
        spawn_fifo(1, move || {
            assert_eq!(
                rank.fetch_add(1, Relaxed),
                expected,
                "same-priority ready order"
            );
        })
    });
    let peers_heap = global_allocator().used_bytes() as i64 - before as i64;
    assert_eq!(
        rank.load(Relaxed),
        0,
        "equal priorities must not preempt the creator"
    );
    for peer in peers {
        assert_eq!(peer.join().unwrap(), 0);
    }
    assert_eq!(rank.load(Relaxed), PEERS);
    peers_heap
}
