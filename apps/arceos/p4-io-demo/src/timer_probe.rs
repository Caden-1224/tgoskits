//! Software-timer acceptance in the cumulative P4 image.
//!
//! The timer core is shared with the QEMU probe. This module adds board-level
//! service-context records, explicit stop/reset handshakes and, on SMP,
//! a timer registered and expired on CPU1.

use core::{
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
    time::Duration,
};

use ax_std::{
    os::arceos::modules::{
        ax_hal::{irq, percpu::this_cpu_id, time::monotonic_time_nanos},
        ax_runtime::task::runtime::service::current_ktimer_service_thread,
    },
    println,
    sync::{Arc, EventGroup, EventGroupError, EventWaitMode},
    thread::{self, SchedPolicy},
    time::SoftwareTimer,
};

const SERVICE_FIFO: u32 = 1;
const ONE_SHOT_MS: u64 = 20;
const PERIOD_MS: u64 = 10;
const RESET_DELAY_MS: u64 = 200;
const RESET_ADVANCE_MS: u64 = 50;
const WAIT: Duration = Duration::from_secs(2);
const QUIET: Duration = Duration::from_millis(100);

fn task_id() -> u64 {
    thread::current().id().as_u64().get()
}

fn fifo_priority() -> u32 {
    match thread::get_current_policy() {
        Ok(SchedPolicy::Fifo { priority }) => u32::from(priority),
        _ => 0,
    }
}

struct CallbackRecord {
    task: AtomicU64,
    cpu: AtomicUsize,
    fifo: AtomicU32,
    in_irq: AtomicBool,
}

impl CallbackRecord {
    const fn new() -> Self {
        Self {
            task: AtomicU64::new(0),
            cpu: AtomicUsize::new(usize::MAX),
            fifo: AtomicU32::new(0),
            in_irq: AtomicBool::new(true),
        }
    }

    fn capture(&self) {
        let current = thread::current().id();
        let service = current_ktimer_service_thread().expect("installed ktimers service");
        assert_eq!(
            current.as_u64().get(),
            service.as_u64(),
            "callback must run in ktimers"
        );
        self.task.store(current.as_u64().get(), Ordering::Release);
        self.cpu.store(this_cpu_id(), Ordering::Release);
        self.fifo.store(fifo_priority(), Ordering::Release);
        self.in_irq.store(irq::in_irq_context(), Ordering::Release);
    }

    fn task(&self) -> u64 {
        self.task.load(Ordering::Acquire)
    }

    fn assert_service(&self, main_task: u64, expected_cpu: usize) {
        assert_ne!(
            self.task(),
            main_task,
            "software-timer callback must not run in the registering task"
        );
        assert_eq!(
            self.cpu.load(Ordering::Acquire),
            expected_cpu,
            "software-timer callback must run on the registering CPU"
        );
        assert_eq!(
            self.fifo.load(Ordering::Acquire),
            SERVICE_FIFO,
            "software-timer callback must run in the FIFO-1 ktimers service"
        );
        assert!(
            !self.in_irq.load(Ordering::Acquire),
            "software-timer callback must not run in hard IRQ context"
        );
    }
}

fn wait(group: &EventGroup, mask: u32, timeout: Duration) {
    group
        .wait(mask, EventWaitMode::Any, false, Some(timeout))
        .unwrap_or_else(|err| panic!("software-timer event wait failed: {err:?}"));
}

fn expect_quiet(group: &EventGroup, mask: u32) {
    match group.wait(mask, EventWaitMode::Any, false, Some(QUIET)) {
        Err(EventGroupError::Timeout) => {}
        other => panic!("software timer fired after stop or one-shot expiry: {other:?}"),
    }
}

fn run_one_shot(main_task: u64) {
    let timer = SoftwareTimer::new();
    let done = Arc::new(EventGroup::new(0));
    let late = Arc::new(EventGroup::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let record = Arc::new(CallbackRecord::new());
    let callback_done = Arc::clone(&done);
    let callback_late = Arc::clone(&late);
    let callback_calls = Arc::clone(&calls);
    let callback_record = Arc::clone(&record);
    timer
        .start_once(
            Duration::from_millis(ONE_SHOT_MS),
            Arc::new(move || {
                callback_record.capture();
                let call = callback_calls.fetch_add(1, Ordering::AcqRel) + 1;
                if call == 1 {
                    callback_done.set(1);
                } else {
                    callback_late.set(1);
                }
            }),
        )
        .expect("start one-shot timer");
    assert!(timer.is_active(), "one-shot must be active after start");
    wait(&done, 1, WAIT);
    assert_eq!(calls.load(Ordering::Acquire), 1);
    // Main can preempt ktimers as soon as the callback signals done. Check
    // retirement after the quiet wait has let the service finish that arm.
    expect_quiet(&late, 1);
    assert_eq!(timer.deadline(), None);
    record.assert_service(main_task, 0);
    boot_detail!(
        "P4_TIMER_ONESHOT main_task={main_task} cb_task={} cb_cpu=0 cb_fifo={SERVICE_FIFO} \
         in_irq=0 calls=1 late=0",
        record.task()
    );
}

fn run_periodic(main_task: u64) -> usize {
    let timer = SoftwareTimer::new();
    let done = Arc::new(EventGroup::new(0));
    let fired = Arc::new(EventGroup::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let last_ns = Arc::new(AtomicU64::new(0));
    let min_ns = Arc::new(AtomicU64::new(u64::MAX));
    let max_ns = Arc::new(AtomicU64::new(0));
    let record = Arc::new(CallbackRecord::new());
    let callback_done = Arc::clone(&done);
    let callback_fired = Arc::clone(&fired);
    let callback_calls = Arc::clone(&calls);
    let callback_last = Arc::clone(&last_ns);
    let callback_min = Arc::clone(&min_ns);
    let callback_max = Arc::clone(&max_ns);
    let callback_record = Arc::clone(&record);
    timer
        .start_periodic(
            Duration::from_millis(PERIOD_MS),
            Arc::new(move || {
                callback_record.capture();
                let call = callback_calls.fetch_add(1, Ordering::AcqRel) + 1;
                let now = monotonic_time_nanos();
                let previous = callback_last.swap(now, Ordering::AcqRel);
                if previous != 0 {
                    let interval = now - previous;
                    let _ = callback_min.try_update(Ordering::AcqRel, Ordering::Acquire, |min| {
                        Some(min.min(interval))
                    });
                    let _ = callback_max.try_update(Ordering::AcqRel, Ordering::Acquire, |max| {
                        Some(max.max(interval))
                    });
                }
                callback_fired.set(1);
                if call >= 3 {
                    callback_done.set(1);
                }
            }),
        )
        .expect("start periodic timer");
    wait(&done, 1, WAIT);
    let stopped_calls = calls.load(Ordering::Acquire);
    assert!(stopped_calls >= 3, "periodic timer must repeat");
    assert!(timer.stop().expect("stop periodic timer"));
    assert!(!timer.is_active());
    // Drain observations made before stop, then require silence. A callback
    // may still be returning from the event publication that woke main.
    let _ = fired.wait(1, EventWaitMode::Any, true, Some(Duration::ZERO));
    expect_quiet(&fired, 1);
    assert_eq!(calls.load(Ordering::Acquire), stopped_calls);
    let min_ns = min_ns.load(Ordering::Acquire);
    let max_ns = max_ns.load(Ordering::Acquire);
    assert_ne!(min_ns, u64::MAX, "periodic timer recorded no interval");
    assert!(min_ns > 0, "periodic interval must be nonzero");
    assert!(
        max_ns <= 200_000_000,
        "periodic timer stalled for more than 200 ms"
    );
    record.assert_service(main_task, 0);
    boot_detail!(
        "P4_TIMER_PERIODIC main_task={main_task} cb_task={} cb_cpu=0 cb_fifo={SERVICE_FIFO} \
         in_irq=0 calls={stopped_calls} min_us={} max_us={} late=0",
        record.task(),
        min_ns / 1_000,
        max_ns / 1_000
    );
    stopped_calls
}

fn run_reset(main_task: u64) {
    let timer = SoftwareTimer::new();
    let done = Arc::new(EventGroup::new(0));
    let fired = Arc::new(AtomicU32::new(0));
    let fired_at = Arc::new(AtomicU64::new(0));
    let record = Arc::new(CallbackRecord::new());
    let callback_done = Arc::clone(&done);
    let callback_fired = Arc::clone(&fired);
    let callback_fired_at = Arc::clone(&fired_at);
    let callback_record = Arc::clone(&record);
    timer
        .start_once(
            Duration::from_millis(RESET_DELAY_MS),
            Arc::new(move || {
                callback_record.capture();
                callback_fired.fetch_add(1, Ordering::AcqRel);
                callback_fired_at.store(monotonic_time_nanos(), Ordering::Release);
                callback_done.set(1);
            }),
        )
        .expect("start timer before reset");
    let old_deadline = timer.deadline().expect("armed timer has a deadline");
    // Advance the clock so the replacement deadline is distinguishable. This
    // is not used to order the reset against the callback.
    thread::sleep(Duration::from_millis(RESET_ADVANCE_MS));
    timer.reset().expect("reset one-shot timer");
    let new_deadline = timer.deadline().expect("reset timer has a deadline");
    assert!(
        new_deadline.as_nanos() > old_deadline.as_nanos(),
        "reset must arm a later deadline"
    );
    wait(&done, 1, WAIT);
    let fired_at = fired_at.load(Ordering::Acquire);
    assert!(
        fired_at >= new_deadline.as_nanos(),
        "reset callback ran before the replacement deadline: fired_at={fired_at} new_deadline={}",
        new_deadline.as_nanos()
    );
    assert_eq!(fired.load(Ordering::Acquire), 1);
    thread::sleep(Duration::from_millis(ONE_SHOT_MS));
    assert_eq!(
        fired.load(Ordering::Acquire),
        1,
        "reset one-shot must not fire twice"
    );
    record.assert_service(main_task, 0);
    run_reset_running();
    boot_detail!(
        "P4_TIMER_RESET old_ns={} new_ns={} fired_at_ns={fired_at} fired=1 running=1 \
         running_calls=2",
        old_deadline.as_nanos(),
        new_deadline.as_nanos()
    );
}

fn run_reset_running() {
    let timer = SoftwareTimer::new();
    let events = Arc::new(EventGroup::new(0));
    let calls = Arc::new(AtomicU32::new(0));
    let fired_at = Arc::new(AtomicU64::new(0));
    let callback_events = Arc::clone(&events);
    let callback_calls = Arc::clone(&calls);
    let callback_fired_at = Arc::clone(&fired_at);
    const ENTERED: u32 = 1;
    const RELEASE: u32 = 2;
    const REARMED: u32 = 4;
    const LATE: u32 = 8;
    timer
        .start_once(
            Duration::from_millis(ONE_SHOT_MS),
            Arc::new(
                move || match callback_calls.fetch_add(1, Ordering::AcqRel) {
                    0 => {
                        callback_events.set(ENTERED);
                        wait(&callback_events, RELEASE, WAIT);
                    }
                    1 => {
                        callback_fired_at.store(monotonic_time_nanos(), Ordering::Release);
                        callback_events.set(REARMED);
                    }
                    _ => {
                        callback_events.set(LATE);
                    }
                },
            ),
        )
        .expect("start one-shot timer for running reset");
    wait(&events, ENTERED, WAIT);
    assert_eq!(calls.load(Ordering::Acquire), 1);
    timer.reset().expect("reset while callback is in flight");
    let replacement = timer
        .deadline()
        .expect("running reset lost its replacement arm");
    events.set(RELEASE);
    wait(&events, REARMED, WAIT);
    assert!(fired_at.load(Ordering::Acquire) >= replacement.as_nanos());
    expect_quiet(&events, LATE);
    assert_eq!(calls.load(Ordering::Acquire), 2);
    assert!(!timer.is_active());
}

fn run_drop(main_task: u64) {
    let timer = SoftwareTimer::new();
    let done = Arc::new(EventGroup::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let record = Arc::new(CallbackRecord::new());
    let callback_done = Arc::clone(&done);
    let callback_calls = Arc::clone(&calls);
    let callback_record = Arc::clone(&record);
    timer
        .start_once(
            Duration::from_millis(ONE_SHOT_MS),
            Arc::new(move || {
                callback_record.capture();
                callback_calls.fetch_add(1, Ordering::AcqRel);
                callback_done.set(1);
            }),
        )
        .expect("start timer before drop");
    // The documented contract is that dropping the last handle does not cancel
    // an armed timer. A one-shot timer also leaves no live arm behind.
    drop(timer);
    wait(&done, 1, WAIT);
    assert_eq!(calls.load(Ordering::Acquire), 1);
    thread::sleep(Duration::from_millis(ONE_SHOT_MS));
    assert_eq!(calls.load(Ordering::Acquire), 1);
    record.assert_service(main_task, 0);
    boot_detail!("P4_TIMER_DROP fired_after_drop=1 calls=1");
}

fn run_stop_running(main_task: u64) {
    let timer = SoftwareTimer::new();
    let entered = Arc::new(EventGroup::new(0));
    let release = Arc::new(EventGroup::new(0));
    let finished = Arc::new(EventGroup::new(0));
    let late = Arc::new(EventGroup::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let elapsed_ns = Arc::new(AtomicU64::new(0));
    let record = Arc::new(CallbackRecord::new());
    let callback_entered = Arc::clone(&entered);
    let callback_release = Arc::clone(&release);
    let callback_finished = Arc::clone(&finished);
    let callback_late = Arc::clone(&late);
    let callback_calls = Arc::clone(&calls);
    let callback_elapsed = Arc::clone(&elapsed_ns);
    let callback_record = Arc::clone(&record);
    timer
        .start_periodic(
            Duration::from_millis(PERIOD_MS),
            Arc::new(move || {
                callback_record.capture();
                let start = monotonic_time_nanos();
                let call = callback_calls.fetch_add(1, Ordering::AcqRel) + 1;
                if call > 1 {
                    callback_late.set(1);
                }
                callback_entered.set(1);
                wait(&callback_release, 1, WAIT);
                callback_elapsed.store(monotonic_time_nanos() - start, Ordering::Release);
                callback_finished.set(1);
            }),
        )
        .expect("start periodic timer");
    wait(&entered, 1, WAIT);
    // The callback cannot finish until main releases it. Stop must observe
    // the active arm and prevent the post-callback rearm.
    assert!(
        timer.stop().expect("stop running callback"),
        "stop must report the executing arm"
    );
    release.set(1);
    wait(&finished, 1, WAIT);
    assert_eq!(calls.load(Ordering::Acquire), 1);
    expect_quiet(&late, 1);
    let elapsed_ns = elapsed_ns.load(Ordering::Acquire);
    assert!(elapsed_ns > 0, "callback handshake measured no time");
    record.assert_service(main_task, 0);
    boot_detail!("P4_TIMER_STOP_RUNNING calls=1 stop=1 cb_elapsed_ns={elapsed_ns} late=0");
}

#[cfg(feature = "smp")]
fn run_cross_core() {
    use ax_runtime::{
        task::sched::{CpuId, CpuSet, RtPriority, SchedulePolicy},
        thread::builder,
    };
    use ax_std::string::String;

    const WORKER_PRIORITY: u8 = 24;
    const WORKER_CPU: usize = 1;

    let mut affinity = CpuSet::empty(2);
    assert!(affinity.insert(CpuId::new(WORKER_CPU as u32)));
    let worker = builder(String::from("timer-cpu1"))
        .stack_size(8 * 1024)
        .affinity(affinity)
        .policy(SchedulePolicy::Fifo {
            priority: RtPriority::new(WORKER_PRIORITY).unwrap(),
        })
        .spawn(move || {
            assert_eq!(this_cpu_id(), WORKER_CPU);
            let worker_task = task_id();
            assert_eq!(fifo_priority(), u32::from(WORKER_PRIORITY));
            let timer = SoftwareTimer::new();
            let done = Arc::new(EventGroup::new(0));
            let calls = Arc::new(AtomicUsize::new(0));
            let record = Arc::new(CallbackRecord::new());
            let callback_done = Arc::clone(&done);
            let callback_calls = Arc::clone(&calls);
            let callback_record = Arc::clone(&record);
            timer
                .start_once(
                    Duration::from_millis(ONE_SHOT_MS),
                    Arc::new(move || {
                        callback_record.capture();
                        callback_calls.fetch_add(1, Ordering::AcqRel);
                        callback_done.set(1);
                    }),
                )
                .expect("start CPU1 one-shot timer");
            wait(&done, 1, WAIT);
            assert_eq!(calls.load(Ordering::Acquire), 1);
            record.assert_service(worker_task, WORKER_CPU);
            assert_ne!(
                record.task(),
                worker_task,
                "CPU1 timer callback must run in a service task"
            );
            boot_detail!(
                "P4_TIMER_CROSS worker_task={worker_task} worker_cpu={WORKER_CPU} \
                 worker_fifo={WORKER_PRIORITY} cb_task={} cb_cpu={WORKER_CPU} \
                 cb_fifo={SERVICE_FIFO} in_irq=0",
                record.task()
            );
        })
        .expect("spawn CPU1 timer task");
    worker.join().expect("join CPU1 timer task");
}

#[cfg(not(feature = "smp"))]
fn run_cross_core() {
    println!("P4_TIMER_CROSS_SKIPPED cpus=1");
}

pub(super) fn run() {
    let main_task = task_id();
    let main_fifo = fifo_priority();
    assert_eq!(this_cpu_id(), 0, "timer probe must start on CPU0");
    assert!(main_fifo > SERVICE_FIFO, "timer probe must preempt ktimers");
    run_one_shot(main_task);
    let periodic_calls = run_periodic(main_task);
    #[cfg(feature = "p4-demo-console")]
    super::demo::set_periodic_calls(periodic_calls);
    #[cfg(not(feature = "p4-demo-console"))]
    let _ = periodic_calls;
    run_reset(main_task);
    run_drop(main_task);
    run_stop_running(main_task);
    run_cross_core();
    let cross_core = if cfg!(feature = "smp") { 1 } else { 0 };
    println!(
        "P4_TIMER_OK main_task={main_task} main_cpu=0 main_fifo={main_fifo} same_core=1 \
         cross_core={cross_core}"
    );
}
