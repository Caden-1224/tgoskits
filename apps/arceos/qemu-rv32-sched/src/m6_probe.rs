//! Measure local periodic ticks while two CPU0 tasks contend without yielding.

use ax_runtime::{
    diagnostics::local_periodic_scheduler_tick_count,
    task::{
        sched::{RtPriority, SchedulePolicy},
        thread::current::set_current_thread_affinity,
    },
};
use ax_std::{
    os::arceos::api::time::ax_monotonic_time,
    println,
    string::String,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use super::{RR_PRIORITY, RR_QUANTUM_MS, TASK_STACK_SIZE, cpu0_affinity};

pub(super) fn run() {
    // The higher-priority FIFO observer preempts both writers during each snapshot.
    set_current_thread_affinity(cpu0_affinity()).expect("pin M6 observer");
    let counts = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
    let stop = Arc::new(AtomicBool::new(false));
    let workers = [(0, "m6-a"), (1, "m6-b")].map(|(id, name)| {
        let counts = Arc::clone(&counts);
        let stop = Arc::clone(&stop);
        ax_runtime::thread::builder(String::from(name))
            .stack_size(TASK_STACK_SIZE)
            .affinity(cpu0_affinity())
            .policy(
                SchedulePolicy::round_robin_with_quantum(
                    RtPriority::new(RR_PRIORITY).unwrap(),
                    RR_QUANTUM_MS * 1_000_000,
                )
                .unwrap(),
            )
            .spawn(move || {
                // Each counter has one writer; neither it nor stop publishes other data.
                while !stop.load(Ordering::Relaxed) {
                    counts[id].fetch_add(1, Ordering::Relaxed);
                }
            })
            .expect("spawn M6 worker")
    });

    let snapshot = || {
        (
            ax_monotonic_time().as_nanos() as u64,
            local_periodic_scheduler_tick_count(),
            counts[0].load(Ordering::Relaxed),
            counts[1].load(Ordering::Relaxed),
        )
    };
    // Exclude first dispatch and cold XIP paths. Amortize observer wakeups over two seconds.
    thread::sleep(Duration::from_millis(250));
    let mut samples = [snapshot(); 5];
    for sample in &mut samples[1..] {
        thread::sleep(Duration::from_secs(2));
        *sample = snapshot();
    }
    stop.store(true, Ordering::Relaxed);
    for worker in workers {
        assert_eq!(worker.join().expect("join M6 worker"), 0);
    }
    for (i, (ns, ticks, a, b)) in samples.iter().enumerate() {
        println!("P4_M6_SAMPLE i={i} ns={ns} ticks={ticks} a={a} b={b}");
    }
    for pair in samples.windows(2) {
        let [(start, before, a0, b0), (end, after, a1, b1)] = pair else {
            unreachable!()
        };
        assert!(a1 > a0 && b1 > b0, "M6 worker stalled");
        assert!(end > start && after > before, "M6 clock or tick stalled");
        let elapsed = u128::from(end - start);
        let ticks = u128::from(after - before);
        assert!(
            elapsed >= 2_000_000_000 && (ticks * 1_000_000).abs_diff(elapsed) * 100 <= elapsed,
            "M6 interval outside 1 kHz tolerance"
        );
    }
    println!("P4_M6_OK");
}
