//! Real-time scheduling demo for QEMU RV64.
//!
//! Three FIFO workers (priority 10 / 5 / 1) are parked on a
//! [`PriorityWaitQueue`] in low-to-high order by a start gate, so the wake
//! order proves priority handoff rather than arrival order. A monitor task
//! then preempts the busy low-priority worker while the higher workers wake
//! from staged sleeps.

use std::{
    hint::spin_loop,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(feature = "arceos")]
use ax_std as _;
use ax_std::{
    sync::PriorityWaitQueue,
    thread::{self, SchedPolicy},
};

const HIGH_PRIORITY: u8 = 10;
const MID_PRIORITY: u8 = 5;
const LOW_PRIORITY: u8 = 1;
const MONITOR_PRIORITY: u8 = 20;
const MAIN_PRIORITY: u8 = 99;

const WORKER_COUNT: usize = 3;

/// The low worker stays busy long enough to be preempted by every other task.
const LOW_BUSY_MS: u64 = 120;
/// Second sleeps, woken while the low worker is busy.
const HIGH_WAKE_DELAY_MS: u64 = 40;
const MID_WAKE_DELAY_MS: u64 = 80;
const MONITOR_TICK_MS: u64 = 20;

struct TaskStats {
    runs: AtomicUsize,
    /// Wall-clock time from task entry to exit, including time spent preempted.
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
        println!("PREEMPT low_by={name}");
    }
}

struct DemoShared {
    stats: DemoStats,
    start: PriorityWaitQueue,
    wake: PriorityWaitQueue,
    turn: AtomicUsize,
    generation: AtomicUsize,
}

impl DemoShared {
    fn new() -> Self {
        Self {
            stats: DemoStats::new(),
            start: PriorityWaitQueue::new(),
            wake: PriorityWaitQueue::new(),
            turn: AtomicUsize::new(0),
            generation: AtomicUsize::new(0),
        }
    }
}

fn worker(shared: Arc<DemoShared>, name: &'static str, index: usize, priority: u8) {
    shared
        .start
        .wait_until(|| shared.turn.load(Ordering::Acquire) == index);
    shared
        .stats
        .wait_order
        .lock()
        .expect("lock wait order")
        .push(name);
    shared
        .wake
        .wait_until(|| shared.generation.load(Ordering::Acquire) > 0);

    let stats = &shared.stats;
    let task = stats.task(name);
    let entry = Instant::now();
    task.runs.fetch_add(1, Ordering::Relaxed);
    stats.run_order.lock().expect("lock run order").push(name);
    println!("RUN task={name} priority={priority}");

    if name == "low" {
        stats.low_busy.store(true, Ordering::Release);
        while entry.elapsed() < Duration::from_millis(LOW_BUSY_MS) {
            spin_loop();
        }
        stats.low_busy.store(false, Ordering::Release);
        task.run_wall_ns
            .fetch_add(entry.elapsed().as_nanos() as u64, Ordering::Relaxed);
    } else {
        task.run_wall_ns
            .fetch_add(entry.elapsed().as_nanos() as u64, Ordering::Relaxed);

        let wake_after = Duration::from_millis(if name == "high" {
            HIGH_WAKE_DELAY_MS
        } else {
            MID_WAKE_DELAY_MS
        });
        let deadline = Instant::now() + wake_after;
        thread::sleep(wake_after);
        let resumed = Instant::now();
        task.wake_latency_ns.store(
            resumed.saturating_duration_since(deadline).as_nanos() as u64,
            Ordering::Relaxed,
        );
        stats.record_preemption(name);
        task.run_wall_ns
            .fetch_add(resumed.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }

    stats.workers_done.fetch_add(1, Ordering::Release);
}

fn monitor(shared: Arc<DemoShared>) {
    // Let the workers park on `wake` one at a time: low, mid, high. The
    // monitor runs at Fair priority, so it cannot resume until the FIFO
    // worker it just released has actually parked.
    for next in 1..WORKER_COUNT {
        while shared
            .stats
            .wait_order
            .lock()
            .expect("lock wait order")
            .len()
            < next
        {
            thread::yield_now();
        }
        shared.turn.store(next, Ordering::Release);
        shared.start.notify_all();
    }
    while shared
        .stats
        .wait_order
        .lock()
        .expect("lock wait order")
        .len()
        < WORKER_COUNT
    {
        thread::yield_now();
    }

    // All three are queued. notify_one must pick high, then mid, regardless
    // of their low-to-high arrival order.
    for expected in 1..WORKER_COUNT {
        shared.generation.store(expected, Ordering::Release);
        assert!(shared.wake.notify_one(), "wake queue must have a waiter");
        while shared.stats.run_order.lock().expect("lock run order").len() < expected {
            thread::yield_now();
        }
    }

    // High and mid are sleeping. Raise the monitor above the low worker so
    // its periodic ticks preempt the busy low-priority workload.
    thread::set_current_policy(SchedPolicy::Fifo {
        priority: MONITOR_PRIORITY,
    })
    .expect("set monitor FIFO policy");
    shared.generation.store(WORKER_COUNT, Ordering::Release);
    assert!(shared.wake.notify_one(), "wake queue must have low waiter");

    let mut tick = 0;
    while shared.stats.workers_done.load(Ordering::Acquire) < WORKER_COUNT {
        let deadline = Instant::now() + Duration::from_millis(MONITOR_TICK_MS);
        thread::sleep(Duration::from_millis(MONITOR_TICK_MS));
        tick += 1;
        let tick_start = Instant::now();
        shared.stats.monitor.runs.fetch_add(1, Ordering::Relaxed);
        shared
            .stats
            .monitor
            .run_wall_ns
            .fetch_add(tick_start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        shared.stats.monitor.wake_latency_ns.store(
            Instant::now()
                .saturating_duration_since(deadline)
                .as_nanos() as u64,
            Ordering::Relaxed,
        );
        println!("MONITOR tick={tick}");
        shared.stats.record_preemption("monitor");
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
        .policy(SchedPolicy::Fifo { priority })
        .spawn(move || worker(shared, name, index, priority))
        .expect("spawn FIFO worker")
}

fn print_summary(name: &str, task: &TaskStats) {
    println!(
        "SUMMARY task={name} runs={} run_wall_ns={} wake_latency_ns={}",
        task.runs.load(Ordering::Acquire),
        task.run_wall_ns.load(Ordering::Acquire),
        task.wake_latency_ns.load(Ordering::Acquire),
    );
}

fn main() {
    thread::set_current_policy(SchedPolicy::Fifo {
        priority: MAIN_PRIORITY,
    })
    .expect("set main FIFO policy");

    let shared = Arc::new(DemoShared::new());

    let low = spawn_worker(&shared, "low", 0, LOW_PRIORITY);
    let mid = spawn_worker(&shared, "mid", 1, MID_PRIORITY);
    let high = spawn_worker(&shared, "high", 2, HIGH_PRIORITY);
    let monitor_shared = Arc::clone(&shared);
    let monitor_task = thread::Builder::new()
        .name(String::from("monitor"))
        .policy(SchedPolicy::Fair { nice: 0 })
        .spawn(move || monitor(monitor_shared))
        .expect("spawn monitor");

    for handle in [high, mid, low, monitor_task] {
        handle.join().expect("join demo task");
    }

    let stats = &shared.stats;
    let wait_order = stats.wait_order.lock().expect("lock wait order").clone();
    let run_order = stats.run_order.lock().expect("lock run order").clone();
    let low_by_high = stats.low_preempted_by_high.load(Ordering::Acquire);
    let low_by_mid = stats.low_preempted_by_mid.load(Ordering::Acquire);
    let low_by_monitor = stats.low_preempted_by_monitor.load(Ordering::Acquire);

    println!("WAIT_ORDER={}", wait_order.join(","));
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
        "PREEMPTIONS low_by_high={low_by_high} low_by_mid={low_by_mid} \
         low_by_monitor={low_by_monitor}"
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
    assert_eq!(
        run_order,
        ["high", "mid", "low"],
        "priority handoff must wake high first"
    );
    assert!(low_by_high >= 1, "high worker must preempt the low worker");
    assert!(low_by_mid >= 1, "mid worker must preempt the low worker");
    assert!(
        low_by_monitor >= 2,
        "monitor ticks must preempt the low worker"
    );
    println!("RT_SCHED_DEMO_OK");
}
