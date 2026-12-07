//! End-to-end idle tick suppression and absolute wake probe for single-core RV32.

use ax_runtime::task::thread::{WakeResult, current::current_thread_handle};
use ax_std::{
    os::arceos::{
        api::time::ax_monotonic_time,
        diagnostics::{idle_clockevent_sample, periodic_scheduler_tick_count},
    },
    println, thread,
    time::Duration,
    vec::Vec,
};

const SAMPLE_COUNT: usize = 128;
const P4: bool = cfg!(feature = "esp32p4");
const TARGET: &str = if P4 { "p4" } else { "qemu-rv32" };
const SLEEP_NS: u64 = if P4 { 32_500_000 } else { 85_000_000 };
const P99_LIMIT_NS: u64 = if P4 { 25_000_000 } else { 5_000_000 };
const SAMPLE_LIMIT_NS: u64 = if P4 { 30_000_000 } else { 10_000_000 };

fn periodic_ticks() -> u64 {
    periodic_scheduler_tick_count().expect("NOHZ probe requires periodic tick counting")
}

pub(super) fn run() {
    assert_eq!(ax_runtime::CPU_CAPACITY, 1, "NOHZ probe requires one CPU");
    println!(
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

        println!(
            "RV32_NOHZ_WAKE sample={sample} deadline_ns={} resumed_ns={} armed_ns={armed_ns} \
             entered_ns={} exited_ns={} idle_ns={idle_ns} periodic_ticks={} clockevents={} \
             waits={}",
            deadline.as_nanos(),
            resumed.as_nanos(),
            wait.entered_ns,
            wait.exited_ns,
            wait.periodic_ticks,
            wait.clockevents,
            wait.sequence - previous_wait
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
    // Main has strictly higher FIFO priority on this single CPU. The helper
    // cannot send its notification until main blocks, regardless of the tick.
    let notifier = thread::Builder::new()
        .policy(thread::SchedPolicy::Fifo {
            priority: super::LOW_PRIORITY,
        })
        .spawn(move || {
            let result = wake.wake();
            (result, ax_monotonic_time())
        })
        .unwrap();
    // Only the actual sleep needs deadline headroom, not helper creation.
    let deadline = ax_monotonic_time() + Duration::from_secs(1);
    thread::sleep_until(deadline);
    let resumed = ax_monotonic_time();
    assert!(resumed >= deadline, "notification ended sleep early");
    let (result, notified_by) = notifier.join().unwrap();
    assert_eq!(result, WakeResult::Notified);
    assert!(
        notified_by < deadline,
        "test setup: helper did not notify before the deadline"
    );
}
