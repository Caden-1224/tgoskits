//! Real-time scheduling demo for ArceOS on QEMU RV32 and ESP32-P4.
//!
//! [`PriorityWaitQueue`] in low-to-high order by a start
//! gate. After verifying wake order, a higher-priority monitor makes them
//! ready together in reverse priority order to exercise the run queue. The
//! monitor and timed worker wakeups then preempt the busy low-priority task.
//!
//! On QEMU, a second phase runs two equal-priority round-robin peers on the same CPU and
//! records which peer owns each sample, so the tick-driven quantum rotation is
//! observable instead of only being read back from the policy API.
//!
//! This is the bare-metal counterpart of `apps/arceos/rt-sched-demo` (riscv64
//! std build); keep the observable output in sync so the two runs stay comparable.
//! shortcut: the demo body is mirrored rather than shared until a no_std demo
//! crate exists; update both when the scheduling scenario changes.
//!
//! Enable `quiet-demo` to hide progress traces while retaining failures,
//! summaries, and interactive probe output.

#![no_std]

macro_rules! demo_trace {
    ($($arg:tt)*) => {
        if !cfg!(feature = "quiet-demo") {
            ax_std::println!($($arg)*);
        }
    };
}

#[cfg(feature = "p4-cumulative")]
mod m6_probe;
#[cfg(feature = "nohz-probe")]
mod nohz_probe;
#[cfg(all(target_arch = "riscv32", target_feature = "f", feature = "rv32f-probe"))]
mod rv32f_probe;
#[cfg(all(
    target_arch = "riscv32",
    not(target_feature = "f"),
    feature = "rv32f-probe"
))]
compile_error!("rv32f-probe requires the RV32F target");
#[cfg(all(
    target_arch = "riscv32",
    feature = "queue-irq-probe",
    not(feature = "esp32p4")
))]
mod notification_irq_probe;
#[cfg(all(
    target_arch = "riscv32",
    feature = "plic-probe",
    not(feature = "esp32p4")
))]
mod plic_probe;
#[cfg(all(
    target_arch = "riscv32",
    feature = "queue-irq-probe",
    not(feature = "esp32p4")
))]
mod queue_irq_probe;

use core::hint::spin_loop;

use ax_std::{
    os::arceos::{
        api::time::ax_monotonic_time, diagnostics::qperf_runtime_scheduler_metrics_snapshot,
    },
    println,
    string::String,
    sync::{
        Arc, Mutex, PriorityWaitQueue,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, SchedPolicy},
    time::{Duration, Instant},
    vec::Vec,
};

const HIGH_PRIORITY: u8 = 10;
const MID_PRIORITY: u8 = 5;
const LOW_PRIORITY: u8 = 1;
const MONITOR_PRIORITY: u8 = 20;
const MAIN_PRIORITY: u8 = 99;

const WORKER_COUNT: usize = 3;
/// Explicit stack budget for the demo workers and monitor.
#[cfg(feature = "esp32p4")]
const TASK_STACK_SIZE: usize = 8 * 1024;
#[cfg(not(feature = "esp32p4"))]
const TASK_STACK_SIZE: usize = 16 * 1024;

/// The low worker stays busy long enough to be preempted by every other task.
const LOW_BUSY_MS: u64 = if cfg!(feature = "esp32p4") { 400 } else { 120 };
/// Second sleeps, woken while the low worker is busy. ROM XIP at 40 MHz
/// needs more time to dispatch all the workers before these deadlines.
const HIGH_WAKE_DELAY_MS: u64 = if cfg!(feature = "esp32p4") { 120 } else { 40 };
const MID_WAKE_DELAY_MS: u64 = if cfg!(feature = "esp32p4") { 240 } else { 80 };
const MONITOR_TICK_MS: u64 = if cfg!(feature = "esp32p4") { 40 } else { 20 };

/// Round-robin peers share this RT priority; a peer with no equal-priority
/// companion keeps the CPU, so the pair is what proves rotation.
const RR_PRIORITY: u8 = 3;
// Use multiple ticks per quantum on P4 to leave room for XIP dispatch costs.
const RR_QUANTUM_MS: u64 = 10;
const RR_BUSY_MS: u64 = if cfg!(feature = "esp32p4") { 160 } else { 80 };
const RR_SAMPLE_SPINS: usize = 512;

struct TaskStats {
    /// Task-body entries; actual context switches are reported by SCHED_SWITCHES.
    runs: AtomicUsize,
    /// Wall-clock time this task spent executing its body, excluding explicit
    /// `sleep`; for the busy low worker this includes time spent preempted.
    run_wall_ns: AtomicU64,
    wake_latency_ns: AtomicU64,
}

impl TaskStats {
    const fn new() -> Self {
        Self {
            runs: AtomicUsize::new(0),
            run_wall_ns: AtomicU64::new(0),
            wake_latency_ns: AtomicU64::new(0),
        }
    }
}

struct DemoStats {
    high: TaskStats,
    mid: TaskStats,
    low: TaskStats,
    monitor: TaskStats,
    wait_order: Mutex<Vec<&'static str>>,
    wake_order: Mutex<Vec<&'static str>>,
    run_order: Mutex<Vec<&'static str>>,
    low_busy: AtomicBool,
    low_preempted_by_high: AtomicUsize,
    low_preempted_by_mid: AtomicUsize,
    low_preempted_by_monitor: AtomicUsize,
    workers_done: AtomicUsize,
}

impl DemoStats {
    fn new() -> Self {
        Self {
            high: TaskStats::new(),
            mid: TaskStats::new(),
            low: TaskStats::new(),
            monitor: TaskStats::new(),
            wait_order: Mutex::new(Vec::new()),
            wake_order: Mutex::new(Vec::new()),
            run_order: Mutex::new(Vec::new()),
            low_busy: AtomicBool::new(false),
            low_preempted_by_high: AtomicUsize::new(0),
            low_preempted_by_mid: AtomicUsize::new(0),
            low_preempted_by_monitor: AtomicUsize::new(0),
            workers_done: AtomicUsize::new(0),
        }
    }

    fn task(&self, name: &str) -> &TaskStats {
        match name {
            "high" => &self.high,
            "mid" => &self.mid,
            "low" => &self.low,
            "monitor" => &self.monitor,
            other => unreachable!("unknown task {other}"),
        }
    }

    fn record_preemption(&self, name: &str) {
        if !self.low_busy.load(Ordering::Acquire) {
            return;
        }
        match name {
            "high" => self.low_preempted_by_high.fetch_add(1, Ordering::Relaxed),
            "mid" => self.low_preempted_by_mid.fetch_add(1, Ordering::Relaxed),
            "monitor" => self
                .low_preempted_by_monitor
                .fetch_add(1, Ordering::Relaxed),
            other => unreachable!("unknown task {other}"),
        };
        demo_trace!("PREEMPT low_by={name}");
    }
}

struct DemoShared {
    stats: DemoStats,
    start: PriorityWaitQueue,
    wake: PriorityWaitQueue,
    dispatch: [PriorityWaitQueue; WORKER_COUNT],
    busy_started: PriorityWaitQueue,
    start_turn: AtomicUsize,
}

impl DemoShared {
    fn new() -> Self {
        Self {
            stats: DemoStats::new(),
            start: PriorityWaitQueue::new(),
            wake: PriorityWaitQueue::new(),
            dispatch: core::array::from_fn(|_| PriorityWaitQueue::new()),
            busy_started: PriorityWaitQueue::new(),
            start_turn: AtomicUsize::new(0),
        }
    }
}

fn worker(shared: Arc<DemoShared>, name: &'static str, index: usize, priority: u8) {
    shared
        .start
        .wait_until(|| shared.start_turn.load(Ordering::Acquire) == index);
    shared.stats.wait_order.lock().push(name);
    shared.wake.wait();

    let stats = &shared.stats;
    stats.wake_order.lock().push(name);
    shared.dispatch[index].wait();
    let task = stats.task(name);
    let entry = Instant::now();
    task.runs.fetch_add(1, Ordering::Relaxed);
    stats.run_order.lock().push(name);
    demo_trace!("RUN task={name} priority={priority}");

    if name == "low" {
        stats.low_busy.store(true, Ordering::Release);
        shared.busy_started.notify_all();
        while entry.elapsed() < Duration::from_millis(LOW_BUSY_MS) {
            spin_loop();
        }
        stats.low_busy.store(false, Ordering::Release);
        task.run_wall_ns
            .fetch_add(entry.elapsed().as_nanos() as u64, Ordering::Relaxed);
    } else {
        task.run_wall_ns
            .fetch_add(entry.elapsed().as_nanos() as u64, Ordering::Relaxed);

        // Arm the timed wakeups only after the low worker starts. On XIP the
        // start gate itself can take longer than the first sleep interval.
        shared
            .busy_started
            .wait_until(|| stats.low_busy.load(Ordering::Acquire));
        let wake_after = Duration::from_millis(if name == "high" {
            HIGH_WAKE_DELAY_MS
        } else {
            MID_WAKE_DELAY_MS
        });
        let deadline = ax_monotonic_time() + wake_after;
        thread::sleep_until(deadline);
        let resumed = ax_monotonic_time();
        task.wake_latency_ns.store(
            resumed.saturating_sub(deadline).as_nanos() as u64,
            Ordering::Relaxed,
        );
        stats.record_preemption(name);
        task.run_wall_ns.fetch_add(
            ax_monotonic_time().saturating_sub(resumed).as_nanos() as u64,
            Ordering::Relaxed,
        );
    }

    stats.workers_done.fetch_add(1, Ordering::Release);
}

fn monitor(shared: Arc<DemoShared>) {
    // Let the workers park on `wake` one at a time: low, mid, high. The
    // monitor runs at Fair priority, so it cannot resume until the FIFO
    // worker it just released has actually parked.
    for next in 1..WORKER_COUNT {
        while shared.stats.wait_order.lock().len() < next {
            thread::yield_now();
        }
        shared.start_turn.store(next, Ordering::Release);
        shared.start.notify_all();
    }
    while shared.stats.wait_order.lock().len() < WORKER_COUNT {
        thread::yield_now();
    }

    // Fair monitor cannot resume until each selected FIFO worker has parked on
    // its second queue. That lets us verify wake order independently of run order.
    for expected in 1..=WORKER_COUNT {
        assert!(shared.wake.notify_one(), "wake queue must have a waiter");
        while shared.stats.wake_order.lock().len() < expected {
            thread::yield_now();
        }
    }

    // A FIFO monitor above every worker makes all three runnable, low first,
    // without letting any run until it sleeps. The run queue must pick high first.
    thread::set_current_policy(SchedPolicy::Fifo {
        priority: MONITOR_PRIORITY,
    })
    .expect("set monitor FIFO policy");
    for gate in &shared.dispatch {
        assert!(gate.notify_one(), "dispatch queue must have its worker");
        assert!(
            shared.stats.run_order.lock().is_empty(),
            "worker ran before monitor blocked"
        );
    }
    demo_trace!("READY_ORDER=low,mid,high");

    let mut tick = 0;
    loop {
        let deadline = ax_monotonic_time() + Duration::from_millis(MONITOR_TICK_MS);
        thread::sleep_until(deadline);
        let tick_start = ax_monotonic_time();
        tick += 1;
        shared.stats.monitor.runs.fetch_add(1, Ordering::Relaxed);
        shared.stats.monitor.wake_latency_ns.store(
            tick_start.saturating_sub(deadline).as_nanos() as u64,
            Ordering::Relaxed,
        );
        demo_trace!("MONITOR tick={tick}");
        shared.stats.record_preemption("monitor");
        let done = shared.stats.workers_done.load(Ordering::Acquire) == WORKER_COUNT;
        shared.stats.monitor.run_wall_ns.fetch_add(
            ax_monotonic_time().saturating_sub(tick_start).as_nanos() as u64,
            Ordering::Relaxed,
        );
        if done {
            break;
        }
    }
}

fn spawn_worker(
    shared: &Arc<DemoShared>,
    name: &'static str,
    index: usize,
    priority: u8,
) -> thread::JoinHandle<()> {
    let shared = Arc::clone(shared);
    thread::Builder::new()
        .name(String::from(name))
        .stack_size(TASK_STACK_SIZE)
        .policy(SchedPolicy::Fifo { priority })
        .spawn(move || worker(shared, name, index, priority))
        .expect("spawn FIFO worker")
}

#[cfg(feature = "nohz-probe")]
fn cpu0_affinity() -> ax_runtime::task::sched::CpuSet {
    use ax_runtime::task::sched::{CpuId, CpuSet};

    let mut affinity = CpuSet::empty(ax_runtime::CPU_CAPACITY);
    assert!(affinity.insert(CpuId::new(0)));
    affinity
}

fn run_fifo_workers(shared: &Arc<DemoShared>) {
    #[cfg(feature = "p4-cumulative")]
    if ax_runtime::CPU_CAPACITY > 1 {
        use ax_runtime::task::{
            sched::{RtPriority, SchedulePolicy},
            thread::current::set_current_thread_affinity,
        };

        // Keep every contender on one run queue. Running monitor on the
        // bootstrap stack avoids a fourth 8 KiB allocation on the P4.
        let affinity = cpu0_affinity();
        set_current_thread_affinity(affinity.clone()).expect("pin scheduling demo to CPU0");
        let handles = [
            ("low", 0, LOW_PRIORITY),
            ("mid", 1, MID_PRIORITY),
            ("high", 2, HIGH_PRIORITY),
        ]
        .map(|(name, index, priority)| {
            let shared = Arc::clone(shared);
            ax_runtime::thread::builder(String::from(name))
                .stack_size(TASK_STACK_SIZE)
                .affinity(affinity.clone())
                .policy(SchedulePolicy::fifo(RtPriority::new(priority).unwrap()))
                .spawn(move || worker(shared, name, index, priority))
                .expect("spawn FIFO worker")
        });
        let saved = thread::get_current_policy().expect("read main policy");
        thread::set_current_policy(SchedPolicy::Fair { nice: 0 }).expect("set monitor Fair policy");
        monitor(Arc::clone(shared));
        thread::set_current_policy(saved).expect("restore main policy");
        for handle in handles.into_iter().rev() {
            assert_eq!(handle.join().expect("join demo task"), 0);
        }
        return;
    }

    let low = spawn_worker(shared, "low", 0, LOW_PRIORITY);
    let mid = spawn_worker(shared, "mid", 1, MID_PRIORITY);
    let high = spawn_worker(shared, "high", 2, HIGH_PRIORITY);
    let monitor_shared = Arc::clone(shared);
    let monitor_task = thread::Builder::new()
        .name(String::from("monitor"))
        .stack_size(TASK_STACK_SIZE)
        .policy(SchedPolicy::Fair { nice: 0 })
        .spawn(move || monitor(monitor_shared))
        .expect("spawn monitor");

    for handle in [high, mid, low, monitor_task] {
        handle.join().expect("join demo task");
    }
}

/// Runs two equal-priority round-robin peers and reports how many non-adjacent
/// slices each one owned.
///
/// Both peers sample a shared log while they busy-wait; the log is then cut
/// into maximal runs of one peer. Without quantum rotation the second peer
/// would only run after the first one finished, so it would own zero or one
/// slice; with rotation each peer owns several.
fn round_robin_phase() {
    let run_peer = |id, samples: Arc<Mutex<Vec<u8>>>| {
        move || {
            let entry = Instant::now();
            while entry.elapsed() < Duration::from_millis(RR_BUSY_MS) {
                for _ in 0..RR_SAMPLE_SPINS {
                    spin_loop();
                }
                samples.lock().push(id);
            }
        }
    };
    let samples: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let names = ["rr-a", "rr-b"];
    #[cfg(feature = "p4-cumulative")]
    if ax_runtime::CPU_CAPACITY > 1 {
        use ax_runtime::task::sched::{RtPriority, SchedulePolicy};

        let policy = SchedulePolicy::round_robin_with_quantum(
            RtPriority::new(RR_PRIORITY).unwrap(),
            RR_QUANTUM_MS * 1_000_000,
        )
        .unwrap();
        let peer = ax_runtime::thread::builder(String::from(names[1]))
            .stack_size(TASK_STACK_SIZE)
            .affinity(cpu0_affinity())
            .policy(policy)
            .spawn(run_peer(1, Arc::clone(&samples)))
            .expect("spawn pinned round-robin peer");
        // The current task is the second equal-priority contender. Reusing its
        // stack leaves room in the on-chip heap without reducing the workload.
        let saved = thread::get_current_policy().expect("read main policy");
        thread::set_current_policy(SchedPolicy::RoundRobin {
            priority: RR_PRIORITY,
            quantum_ms: RR_QUANTUM_MS,
        })
        .expect("set main round-robin policy");
        run_peer(0, Arc::clone(&samples))();
        thread::set_current_policy(saved).expect("restore main policy");
        assert_eq!(peer.join().expect("join round-robin peer"), 0);
        check_round_robin_samples(&samples.lock());
        return;
    }

    let handles = names.map(|name| {
        let id = u8::from(name == "rr-b");
        thread::Builder::new()
            .name(String::from(name))
            .stack_size(TASK_STACK_SIZE)
            .policy(SchedPolicy::RoundRobin {
                priority: RR_PRIORITY,
                quantum_ms: RR_QUANTUM_MS,
            })
            .spawn(run_peer(id, Arc::clone(&samples)))
            .expect("spawn round-robin peer")
    });
    for handle in handles {
        handle.join().expect("join round-robin peer");
    }
    check_round_robin_samples(&samples.lock());
}

fn check_round_robin_samples(samples: &[u8]) {
    let mut slices: Vec<(u8, usize)> = Vec::new();
    for &id in samples {
        match slices.last_mut() {
            Some((last, count)) if *last == id => *count += 1,
            _ => slices.push((id, 1)),
        }
    }
    let peer_a = slices.iter().filter(|(id, _)| *id == 0).count();
    let peer_b = slices.iter().filter(|(id, _)| *id == 1).count();
    println!(
        "ROUND_ROBIN_SLICES peer_a={peer_a} peer_b={peer_b} samples={}",
        samples.len()
    );
    assert!(
        peer_a >= 2,
        "round-robin peer a must own at least two slices"
    );
    assert!(
        peer_b >= 2,
        "round-robin peer b must own at least two slices"
    );
}

#[cfg(all(feature = "fifo-spawn-probe", not(feature = "esp32p4")))]
fn fifo_spawn_phase() {
    use ax_std::os::arceos::diagnostics::{timer_irq_count, with_scheduler_tick_paused};

    thread::set_current_policy(SchedPolicy::Fifo {
        priority: LOW_PRIORITY,
    })
    .expect("set FIFO creator policy");

    for (case, priority, expected_order) in [
        ("higher", HIGH_PRIORITY, (1, 0)),
        ("equal", LOW_PRIORITY, (0, 1)),
    ] {
        let order = Arc::new(AtomicUsize::new(0));
        let child_order = Arc::clone(&order);
        let (child_join_handle, creator_rank, timer_irqs) = with_scheduler_tick_paused(|| {
            let before = timer_irq_count();
            let child_join_handle = thread::Builder::new()
                .stack_size(TASK_STACK_SIZE)
                .policy(SchedPolicy::Fifo { priority })
                .spawn(move || child_order.fetch_add(1, Ordering::SeqCst));
            // Record the first observation after spawn, before any blocking or logging.
            let creator_rank = order.fetch_add(1, Ordering::SeqCst);
            (child_join_handle, creator_rank, timer_irq_count() - before)
        })
        .expect("pause periodic scheduler ticks");

        let child_rank = child_join_handle
            .expect("spawn FIFO child")
            .join()
            .expect("join FIFO child");
        demo_trace!(
            "FIFO_SPAWN case={case} creator={creator_rank} child={child_rank} \
             timer_irqs={timer_irqs}"
        );
        assert_eq!(timer_irqs, 0, "timer IRQ during FIFO spawn observation");
        assert_eq!(
            (creator_rank, child_rank),
            expected_order,
            "FIFO spawn order: {case}"
        );
    }
    println!("FIFO_SPAWN_OK");
}

fn print_summary(name: &str, task: &TaskStats) {
    let wake_latency = task.wake_latency_ns.load(Ordering::Acquire);
    let wake_latency: &dyn core::fmt::Display = if name == "low" { &"N/A" } else { &wake_latency };
    println!(
        "SUMMARY task={name} runs={} run_wall_ns={} wake_latency_ns={wake_latency}",
        task.runs.load(Ordering::Acquire),
        task.run_wall_ns.load(Ordering::Acquire),
    );
}

/// Run the FIFO demo and the configured RR/NOHZ regression phases.
pub fn run() {
    #[cfg(all(target_arch = "riscv32", target_feature = "f", feature = "rv32f-probe"))]
    rv32f_probe::run();

    // RV32 bare boot has no guest command line; the gate selects the probe at build time.
    #[cfg(all(feature = "fifo-spawn-probe", not(feature = "esp32p4")))]
    if matches!(option_env!("QEMU_RV32_FIFO_SPAWN_PROBE"), Some("1")) {
        fifo_spawn_phase();
    }

    thread::set_current_policy(SchedPolicy::Fifo {
        // This is the configured upper bound in the cumulative P4 build.
        priority: if cfg!(feature = "p4-cumulative") {
            32
        } else {
            MAIN_PRIORITY
        },
    })
    .expect("set main FIFO policy");

    #[cfg(all(
        target_arch = "riscv32",
        feature = "plic-probe",
        not(feature = "esp32p4")
    ))]
    plic_probe::run();

    #[cfg(all(
        target_arch = "riscv32",
        feature = "queue-irq-probe",
        not(feature = "esp32p4")
    ))]
    {
        queue_irq_probe::run();
        notification_irq_probe::run();
    }

    #[cfg(feature = "p4-cumulative")]
    {
        m6_probe::run();
        // join observes exit, not reclamation of both 8 KiB stacks.
        thread::sleep(Duration::from_millis(200));
    }

    let shared = Arc::new(DemoShared::new());
    run_fifo_workers(&shared);

    let stats = &shared.stats;
    let wait_order = stats.wait_order.lock().clone();
    let wake_order = stats.wake_order.lock().clone();
    let run_order = stats.run_order.lock().clone();
    let low_by_high = stats.low_preempted_by_high.load(Ordering::Acquire);
    let low_by_mid = stats.low_preempted_by_mid.load(Ordering::Acquire);
    let low_by_monitor = stats.low_preempted_by_monitor.load(Ordering::Acquire);

    println!("WAIT_ORDER={}", wait_order.join(","));
    println!("WAKE_ORDER={}", wake_order.join(","));
    println!("TASK_ORDER={}", run_order.join(","));
    for (name, task) in [
        ("high", &stats.high),
        ("mid", &stats.mid),
        ("low", &stats.low),
        ("monitor", &stats.monitor),
    ] {
        print_summary(name, task);
    }
    println!(
        "PREEMPTIONS low_by_high={} low_by_mid={} low_by_monitor={}",
        low_by_high, low_by_mid, low_by_monitor
    );
    println!(
        "TASK_RUNS total={}",
        stats.high.runs.load(Ordering::Acquire)
            + stats.mid.runs.load(Ordering::Acquire)
            + stats.low.runs.load(Ordering::Acquire)
            + stats.monitor.runs.load(Ordering::Acquire)
    );

    assert_eq!(
        wait_order,
        ["low", "mid", "high"],
        "workers must queue low to high"
    );
    assert_eq!(wake_order, ["high", "mid", "low"], "priority handoff");
    assert_eq!(
        run_order,
        ["high", "mid", "low"],
        "FIFO run queue must choose by priority, not enqueue order"
    );
    assert!(low_by_high >= 1, "high worker must preempt the low worker");
    assert!(low_by_mid >= 1, "mid worker must preempt the low worker");
    assert!(
        low_by_monitor >= 2,
        "monitor ticks must preempt the low worker"
    );

    #[cfg(feature = "nohz-probe")]
    let run_nohz_probe =
        cfg!(feature = "p4-cumulative") || matches!(option_env!("RV32_NOHZ_PROBE"), Some("1"));
    #[cfg(not(feature = "nohz-probe"))]
    let run_nohz_probe = false;

    #[cfg(feature = "nohz-probe")]
    if run_nohz_probe {
        nohz_probe::run();
    }
    if !cfg!(feature = "esp32p4") && !run_nohz_probe {
        round_robin_phase();
    }

    let metrics = qperf_runtime_scheduler_metrics_snapshot();
    println!(
        "SCHED_SWITCHES total={} preempted={} yield={} blocked={} exited={}",
        metrics.task.context_switches,
        metrics.task.context_switches_preempted,
        metrics.task.context_switches_yield,
        metrics.task.context_switches_blocked,
        metrics.task.context_switches_exited,
    );
    assert!(
        metrics.task.context_switches > 0,
        "scheduler must report context switches"
    );
    assert!(
        metrics.task.context_switches_preempted > 0,
        "timer-driven preemption must be observable"
    );
    if cfg!(feature = "esp32p4") {
        println!("P4_SCHED_OK");
    } else {
        println!("QEMU_RV32_SCHED_OK");
    }
}
