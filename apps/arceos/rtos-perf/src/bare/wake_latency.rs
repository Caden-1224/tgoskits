//! Wake latency samples; UART output starts only after measurement.

use ax_runtime::task::diagnostics::{wake_latency, wake_lock};
use ax_std::{thread, time::Duration, vec};

use super::{WAKE_SAMPLES, ax_monotonic_time, now_ns, report_sorted};

// Leave enough lead time for the P4 to finish arming the sleep before expiry.
const SLEEP_LEAD: Duration = Duration::from_millis(12);

#[derive(Clone, Copy, Default)]
struct WakeSample {
    deadline: u64,
    irq: u64,
    ready: u64,
    scheduler: u64,
    switch_tail: u64,
    resume: u64,
}

impl WakeSample {
    fn is_ordered(self) -> bool {
        // A periodic IRQ can enter just before the deadline and cross it before
        // the scheduler services timers. Readiness and return must not be early.
        self.irq != 0
            && self.deadline <= self.ready
            && self.irq <= self.ready
            && self.ready <= self.scheduler
            && self.scheduler <= self.switch_tail
            && self.switch_tail <= self.resume
    }
}

#[inline(never)]
pub(super) fn run() {
    let wakee = thread::current().id().as_u64().get();
    // `run` pins this task to CPU0 before starting the benchmark. The trace
    // and lock probes only record events on the hart that armed the sample.
    let mut control = vec![0; WAKE_SAMPLES];
    let mut traced = vec![WakeSample::default(); WAKE_SAMPLES];
    let mut profiled =
        vec![(WakeSample::default(), wake_lock::LockTiming::default()); WAKE_SAMPLES];
    for ((control, traced), (profiled, locks)) in
        control.iter_mut().zip(&mut traced).zip(&mut profiled)
    {
        let deadline = ax_monotonic_time() + SLEEP_LEAD;
        thread::sleep_until(deadline);
        *control = now_ns() - deadline.as_nanos() as u64;

        *traced = traced_sleep(wakee);
        let lock_sample = wake_lock::arm();
        *profiled = traced_sleep(wakee);
        *locks = lock_sample.finish();
    }

    for (i, sample) in traced.iter().copied().enumerate() {
        let WakeSample {
            deadline,
            irq,
            ready,
            scheduler,
            switch_tail,
            resume,
        } = sample;
        detail_println!(
            "WAKE_SAMPLE trace {} {deadline} {irq} {ready} {scheduler} {switch_tail} {resume}",
            i + 1
        );
    }
    for (i, late) in control.iter().enumerate() {
        detail_println!("WAKE_CONTROL {} {late}", i + 1);
    }
    for (i, (sample, locks)) in profiled.iter().copied().enumerate() {
        let WakeSample {
            deadline,
            irq,
            ready,
            scheduler,
            switch_tail,
            resume,
        } = sample;
        let wake_lock::LockTiming {
            locks,
            contended,
            wait_max,
            hold_max,
            task_irq_max,
            hard_irq_max,
        } = locks;
        detail_println!(
            "WAKE_LOCK {} {deadline} {irq} {ready} {scheduler} {switch_tail} {resume} {locks} \
             {contended} {wait_max} {hold_max} {task_irq_max} {hard_irq_max}",
            i + 1
        );
    }
    assert!(
        traced.iter().copied().all(WakeSample::is_ordered),
        "incomplete trace samples"
    );
    assert!(
        profiled.iter().all(|(sample, _)| sample.is_ordered()),
        "incomplete lock-profile samples"
    );
    let mut latencies: ax_std::vec::Vec<_> =
        control.iter().map(|&ns| ns.try_into().unwrap()).collect();
    report_sorted("deadline_to_resume_control", "ns", &mut latencies);
    for (latency, sample) in latencies.iter_mut().zip(traced) {
        *latency = (sample.resume - sample.deadline).try_into().unwrap();
    }
    report_sorted("deadline_to_resume", "ns", &mut latencies);
}

fn traced_sleep(wakee: u64) -> WakeSample {
    let trace = wake_latency::arm(wakee);
    let deadline = ax_monotonic_time() + SLEEP_LEAD;
    thread::sleep_until(deadline);
    let resume = now_ns();
    let [irq, ready, scheduler, switch_tail] = trace.finish();
    WakeSample {
        deadline: deadline.as_nanos() as u64,
        irq,
        ready,
        scheduler,
        switch_tail,
        resume,
    }
}
