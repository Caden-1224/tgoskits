//! Exercise the RT priority bounds and measure the live heap on RV32 QEMU.

use ax_std::{
    StdError,
    os::arceos::{
        api::{ApiError, time::ax_monotonic_time},
        diagnostics::{idle_clockevent_sample, timer_irq_count, with_scheduler_tick_paused},
        modules::{
            ax_alloc::global_allocator,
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

use super::{STACK_SIZE, fifo};

const PEERS: usize = 3;

pub(super) fn run() -> u8 {
    let heap_at_start = global_allocator().used_bytes();
    // Read the expected value independently, so the probe detects an ignored build setting.
    let configured_levels = option_env!("AX_TASK_RT_PRIORITY_LEVELS");
    let max = configured_levels.unwrap_or("99").parse::<u8>().unwrap();
    let initial_policy = SchedPolicy::Fifo { priority: 1 };
    thread::set_current_policy(initial_policy).unwrap();
    let peers_heap = fifo_heap_bytes();
    #[cfg(feature = "p4-cumulative")]
    // Leave room for the negative spawn cases, which prepare resources before validation.
    thread::sleep(Duration::from_millis(200));
    if configured_levels.is_some() {
        assert!(matches!(
            TaskSystem::new(TaskSystemConfig::new(2)),
            Err(TaskError::InvalidCpuCount(2))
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
    println!(
        "FIXED_SCHED_OK levels={max} startup_heap_bytes={heap_at_start} peers={PEERS} \
         peers_heap_bytes={peers_heap} stack_bytes={STACK_SIZE}"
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
        assert_eq!(fifo(1).policy(policy).spawn(|| {}).err(), Some(invalid));
    }
}

fn check_preemption(max: u8) {
    let ran = Arc::new(AtomicUsize::new(0));
    let child_ran = ran.clone();
    let high = with_scheduler_tick_paused(|| {
        let before = timer_irq_count();
        let high = fifo(max)
            .spawn(move || child_ran.store(1, Relaxed))
            .unwrap();
        assert_eq!(
            ran.load(Relaxed),
            1,
            "highest priority must run before spawn returns"
        );
        assert_eq!(
            timer_irq_count() - before,
            0,
            "preemption must not depend on a timer IRQ"
        );
        high
    })
    .unwrap();
    high.join().unwrap();
}

fn fifo_heap_bytes() -> usize {
    // Measure three live tasks before they can run, excluding the shared rank counter.
    let rank = Arc::new(AtomicUsize::new(0));
    let before = global_allocator().used_bytes();
    let peers: [_; PEERS] = core::array::from_fn(|_| {
        let rank = rank.clone();
        fifo(1).spawn(move || rank.fetch_add(1, Relaxed)).unwrap()
    });
    let peers_heap = global_allocator().used_bytes() - before;
    assert_eq!(
        rank.load(Relaxed),
        0,
        "equal priorities must not preempt the creator"
    );
    for (expected, peer) in peers.into_iter().enumerate() {
        assert_eq!(peer.join().unwrap(), expected, "same-priority ready order");
    }
    peers_heap
}
