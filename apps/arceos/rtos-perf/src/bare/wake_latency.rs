//! Wake latency samples; UART output starts only after measurement.

use ax_runtime::task::diagnostics::{wake_latency, wake_lock};
use ax_std::{println, thread, time::Duration, vec};

use super::{WAKE_SAMPLES, ax_monotonic_time, now_ns, report_sorted};

#[inline(never)]
pub(super) fn run() {
    let wakee = thread::current().id().as_u64().get();
    assert_eq!(thread::available_parallelism().unwrap().get(), 1);
    let mut control = vec![0; WAKE_SAMPLES];
    let mut traced = vec![[0; 4]; WAKE_SAMPLES];
    let mut profiled = vec![([0; 4], wake_lock::LockTiming::default()); WAKE_SAMPLES];
    for ((control, traced), (profiled, locks)) in
        control.iter_mut().zip(&mut traced).zip(&mut profiled)
    {
        let deadline = ax_monotonic_time() + Duration::from_millis(4);
        thread::sleep_until(deadline);
        *control = now_ns() - deadline.as_nanos() as u64;

        *traced = traced_sleep(wakee);
        wake_lock::arm();
        *profiled = traced_sleep(wakee);
        *locks = wake_lock::finish();
    }

    for (i, [deadline, irq, ready, resume]) in traced.iter().copied().enumerate() {
        println!(
            "WAKE_SAMPLE trace {} {deadline} {irq} {ready} {resume}",
            i + 1
        );
    }
    for (i, late) in control.iter().enumerate() {
        println!("WAKE_CONTROL {} {late}", i + 1);
    }
    for (i, ([d, irq, q, r], locks)) in profiled.into_iter().enumerate() {
        let wake_lock::LockTiming {
            locks,
            contended,
            wait_max,
            hold_max,
            task_irq_max,
            hard_irq_max,
        } = locks;
        assert!(valid_sample([d, irq, q, r]), "invalid profiled sample {i}");
        println!(
            "WAKE_LOCK {} {d} {irq} {q} {r} {locks} {contended} {wait_max} {hold_max} \
             {task_irq_max} {hard_irq_max}",
            i + 1
        );
    }
    assert!(traced.iter().copied().all(valid_sample));
    let mut latencies: ax_std::vec::Vec<_> =
        control.iter().map(|&ns| ns.try_into().unwrap()).collect();
    report_sorted("deadline_to_resume_control", "ns", &mut latencies);
    for (latency, [d, _, _, r]) in latencies.iter_mut().zip(traced) {
        *latency = (r - d).try_into().unwrap();
    }
    report_sorted("deadline_to_resume", "ns", &mut latencies);
}

fn valid_sample([deadline, irq, ready, resume]: [u64; 4]) -> bool {
    // A periodic IRQ can enter just before the deadline and cross it before
    // the scheduler services timers. Readiness and return must not be early.
    irq != 0 && deadline <= ready && irq <= ready && ready <= resume
}

fn traced_sleep(wakee: u64) -> [u64; 4] {
    wake_latency::arm(wakee);
    let deadline = ax_monotonic_time() + Duration::from_millis(4);
    thread::sleep_until(deadline);
    let resume = now_ns();
    let (irq, ready) = wake_latency::finish();
    [deadline.as_nanos() as u64, irq, ready, resume]
}
