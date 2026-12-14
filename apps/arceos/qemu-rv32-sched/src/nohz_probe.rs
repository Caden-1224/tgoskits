//! End-to-end idle tick suppression and absolute wake probe on one RV32 run queue.

use ax_runtime::{
    diagnostics::{idle_clockevent_sample, local_periodic_scheduler_tick_count as periodic_ticks},
    task::{
        sched::{RtPriority, SchedulePolicy},
        thread::{
            WakeResult,
            current::{current_thread_handle, set_current_thread_affinity},
        },
    },
};
use ax_std::{
    os::arceos::api::time::ax_monotonic_time,
    println,
    string::String,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
    vec::Vec,
};

const SAMPLE_COUNT: usize = 128;
const P4: bool = cfg!(feature = "esp32p4");
const TARGET: &str = if P4 { "p4" } else { "qemu-rv32" };
const SLEEP_NS: u64 = if P4 { 32_500_000 } else { 85_000_000 };
const P99_LIMIT_NS: u64 = if P4 { 25_000_000 } else { 5_000_000 };
const SAMPLE_LIMIT_NS: u64 = if P4 { 30_000_000 } else { 10_000_000 };

pub(super) fn run() {
    set_current_thread_affinity(super::cpu0_affinity()).expect("pin NOHZ probe to CPU0");
    demo_trace!(
        "RV32_NOHZ_START target={TARGET} samples={SAMPLE_COUNT} sleep_ns={SLEEP_NS} \
         p99_limit_ns={P99_LIMIT_NS} sample_limit_ns={SAMPLE_LIMIT_NS}"
    );
    // Give deferred work from the preceding FIFO phase time to drain on both targets.
    thread::sleep(Duration::from_millis(200));
    let mut lateness_ns = Vec::with_capacity(SAMPLE_COUNT);
    for sample in 1..=SAMPLE_COUNT {
        // Begin just after a tick so entry into idle doesn't race a periodic deadline.
        let previous_tick = periodic_ticks();
        let wait_limit = ax_monotonic_time() + Duration::from_millis(250);
        loop {
            if periodic_ticks() != previous_tick {
                break;
            }
            assert!(
                ax_monotonic_time() < wait_limit,
                "active tick not delivered"
            );
            core::hint::spin_loop();
        }
        let previous_wait = idle_clockevent_sample().map_or(0, |wait| wait.sequence);
        let deadline = ax_monotonic_time() + Duration::from_nanos(SLEEP_NS);
        thread::sleep_until(deadline);
        let resumed = ax_monotonic_time();
        let wait = idle_clockevent_sample().expect("sleep must enter idle");
        let armed_ns = wait
            .armed_deadline_ns
            .expect("idle clockevent must remain armed");
        let idle_ns = wait.exited_ns - wait.entered_ns;

        demo_trace!(
            "RV32_NOHZ_WAKE sample={sample} deadline_ns={} resumed_ns={} armed_ns={armed_ns} \
             entered_ns={} exited_ns={} idle_ns={idle_ns} periodic_ticks={} clockevents={} \
             waits={} irq_entry_ns={}",
            deadline.as_nanos(),
            resumed.as_nanos(),
            wait.entered_ns,
            wait.exited_ns,
            wait.periodic_ticks,
            wait.clockevents,
            wait.sequence - previous_wait,
            wait.irq_entry_ns.expect("idle timer IRQ entry")
        );
        assert_eq!(wait.sequence - previous_wait, 1, "expected one idle wait");
        assert_eq!(wait.periodic_ticks, 0, "periodic tick during idle sleep");
        assert_eq!(wait.clockevents, 1, "expected one idle clockevent");
        assert_eq!(
            u128::from(armed_ns),
            deadline.as_nanos(),
            "incorrect idle comparator deadline"
        );
        let min_idle_ns = if P4 { 4_000_000 } else { 40_000_000 };
        assert!(
            idle_ns >= min_idle_ns,
            "idle must span multiple tick periods"
        );
        assert!(
            u128::from(wait.exited_ns) >= deadline.as_nanos(),
            "idle event delivered before deadline"
        );
        assert!(resumed >= deadline, "resumed before the absolute deadline");
        lateness_ns.push(u64::try_from((resumed - deadline).as_nanos()).expect("finite lateness"));
    }

    lateness_ns.sort_unstable();
    let percentile = |percent: usize| lateness_ns[(SAMPLE_COUNT * percent).div_ceil(100) - 1];
    let p50_ns = percentile(50);
    let p99_ns = percentile(99);
    let max_ns = lateness_ns[SAMPLE_COUNT - 1];
    let overruns = lateness_ns.partition_point(|&ns| ns <= SAMPLE_LIMIT_NS);
    let overruns = SAMPLE_COUNT - overruns;
    println!(
        "RV32_NOHZ_LATENCY target={TARGET} samples={SAMPLE_COUNT} p50_ns={p50_ns} p99_ns={p99_ns} \
         max_ns={max_ns} overruns={overruns}"
    );
    let ticks_before_load = periodic_ticks();
    super::round_robin_phase();
    let load_ticks = periodic_ticks() - ticks_before_load;
    println!("RV32_NOHZ_RESUME periodic_ticks={load_ticks}");
    assert!(load_ticks >= 2, "periodic tick did not resume for RR load");
    check_sleep_retries_after_notification();
    println!("RV32_NOHZ_OK");
    if p99_ns <= P99_LIMIT_NS && overruns == 0 {
        println!("RV32_NOHZ_LATENCY_OK");
    }
}

fn check_sleep_retries_after_notification() {
    let wake = current_thread_handle().unwrap().wake_handle();
    let notified_ns = Arc::new(AtomicU64::new(0));
    let helper_ns = Arc::clone(&notified_ns);
    // Main has strictly higher FIFO priority on the shared run queue, so
    // the helper cannot notify until main blocks, regardless of the tick.
    let notifier = ax_runtime::thread::builder(String::from("nohz-notify"))
        .stack_size(super::TASK_STACK_SIZE)
        .affinity(super::cpu0_affinity())
        .policy(SchedulePolicy::fifo(
            RtPriority::new(super::LOW_PRIORITY).unwrap(),
        ))
        .spawn(move || {
            assert_eq!(wake.wake(), WakeResult::Notified);
            helper_ns.store(
                ax_monotonic_time().as_nanos().try_into().unwrap(),
                Ordering::Relaxed,
            );
        })
        .unwrap();
    // Only the actual sleep needs deadline headroom, not helper creation.
    let deadline = ax_monotonic_time() + Duration::from_secs(1);
    thread::sleep_until(deadline);
    let resumed = ax_monotonic_time();
    assert!(resumed >= deadline, "notification ended sleep early");
    assert_eq!(notifier.join().unwrap(), 0);
    let notified_by = u128::from(notified_ns.load(Ordering::Relaxed));
    assert!(
        notified_by != 0 && notified_by < deadline.as_nanos(),
        "test setup: helper did not notify before the deadline"
    );
}
