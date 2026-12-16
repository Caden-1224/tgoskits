//! P4 UART0 poll/IRQ real-time benchmark on the system timer.
//!
//! The observer is a high-priority FIFO task pinned to CPU0. It wakes on
//! 10 ms absolute deadlines for 1000 planned releases and keeps every latency
//! sample in static memory; sorting and reporting happen only after completion.
//! Host round-trip is measured separately by the serial script.

use core::{
    cell::UnsafeCell,
    sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering},
    time::Duration,
};

use ax_std::{
    os::arceos::api::time::ax_monotonic_time, println, thread, time::Duration as StdDuration,
};

use super::uart::respond;

pub(super) const PERIOD_MS: u64 = 10;
pub(super) const POINTS: usize = 1000;
const BENCH_PRIORITY: u8 = 1;

const STATE_IDLE: u8 = 0;
const STATE_RUNNING: u8 = 1;
const STATE_DONE: u8 = 2;

const CASE_IDLE: u8 = 1;
const CASE_STEADY: u8 = 2;
const CASE_BURST: u8 = 3;

struct SampleStore(UnsafeCell<[u32; POINTS]>);

// SAFETY: the observer writes samples before publishing STATE_DONE with release
// ordering. The UART task reads and sorts them only after observing DONE, and
// a new start is refused while the state is RUNNING.
unsafe impl Sync for SampleStore {}

static SAMPLES: SampleStore = SampleStore(UnsafeCell::new([0; POINTS]));
static STATE: AtomicU8 = AtomicU8::new(STATE_IDLE);
static OBSERVER_STARTED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static OBSERVER_READY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static CASE: AtomicU8 = AtomicU8::new(CASE_IDLE);
static OBSERVED: AtomicU32 = AtomicU32::new(0);
static SKIPPED: AtomicU32 = AtomicU32::new(0);
static LATE_OVER_PERIOD: AtomicU32 = AtomicU32::new(0);
static START_NS: AtomicU64 = AtomicU64::new(0);
static END_NS: AtomicU64 = AtomicU64::new(0);

// Input counters are sampled at the end of the 10 s observation window so the
// trailing report command is not part of the measured input.
static RX_BYTES: AtomicU32 = AtomicU32::new(0);
static DISCARDED_BYTES: AtomicU32 = AtomicU32::new(0);
static ECHO_OK: AtomicU32 = AtomicU32::new(0);
static OVERFLOWS: AtomicU32 = AtomicU32::new(0);
static SNAP_RX_BYTES: AtomicU32 = AtomicU32::new(0);
static SNAP_DISCARDED_BYTES: AtomicU32 = AtomicU32::new(0);
static SNAP_ECHO_OK: AtomicU32 = AtomicU32::new(0);
static SNAP_OVERFLOWS: AtomicU32 = AtomicU32::new(0);
fn monotonic_ns() -> u64 {
    ax_monotonic_time().as_nanos().min(u64::MAX as u128) as u64
}

fn case_code(name: &str) -> Option<u8> {
    match name {
        "idle" => Some(CASE_IDLE),
        "steady" => Some(CASE_STEADY),
        "burst" => Some(CASE_BURST),
        _ => None,
    }
}

fn case_name(code: u8) -> &'static str {
    match code {
        CASE_IDLE => "idle",
        CASE_STEADY => "steady",
        CASE_BURST => "burst",
        _ => "unknown",
    }
}

fn reset_counters() {
    RX_BYTES.store(0, Ordering::Relaxed);
    DISCARDED_BYTES.store(0, Ordering::Relaxed);
    ECHO_OK.store(0, Ordering::Relaxed);
    OVERFLOWS.store(0, Ordering::Relaxed);
    SNAP_RX_BYTES.store(0, Ordering::Relaxed);
    SNAP_DISCARDED_BYTES.store(0, Ordering::Relaxed);
    SNAP_ECHO_OK.store(0, Ordering::Relaxed);
    SNAP_OVERFLOWS.store(0, Ordering::Relaxed);
    OBSERVED.store(0, Ordering::Relaxed);
    SKIPPED.store(0, Ordering::Relaxed);
    LATE_OVER_PERIOD.store(0, Ordering::Relaxed);
}

pub(super) fn count_rx_byte() {
    RX_BYTES.fetch_add(1, Ordering::Relaxed);
}

pub(super) fn count_discarded_byte() {
    DISCARDED_BYTES.fetch_add(1, Ordering::Relaxed);
}

pub(super) fn count_echo_ok() {
    ECHO_OK.fetch_add(1, Ordering::Relaxed);
}

pub(super) fn count_overflow() {
    OVERFLOWS.fetch_add(1, Ordering::Relaxed);
}

fn run_observer() {
    let start = ax_monotonic_time();
    let period = Duration::from_millis(PERIOD_MS);
    START_NS.store(monotonic_ns(), Ordering::Relaxed);
    let mut index = 0usize;
    let mut observed = 0usize;
    let mut skipped = 0u32;
    let mut late = 0u32;
    while index < POINTS {
        let planned_offset = period.saturating_mul((index + 1) as u32);
        let deadline = start + planned_offset;
        thread::sleep_until(deadline);
        let resumed = ax_monotonic_time();
        let latency = resumed.saturating_sub(deadline);
        // SAFETY: the observer is the sole writer while STATE is RUNNING.
        unsafe {
            (&mut *SAMPLES.0.get())[observed] = latency.as_micros().min(u32::MAX as u128) as u32;
        }
        observed += 1;
        if latency > period {
            late += 1;
        }
        let mut next = index + 1;
        while next < POINTS {
            let next_deadline = start + period.saturating_mul((next + 1) as u32);
            if next_deadline < resumed {
                skipped += 1;
                next += 1;
            } else {
                break;
            }
        }
        index = next;
    }
    END_NS.store(monotonic_ns(), Ordering::Relaxed);
    OBSERVED.store(observed as u32, Ordering::Relaxed);
    SKIPPED.store(skipped, Ordering::Relaxed);
    LATE_OVER_PERIOD.store(late, Ordering::Relaxed);
    SNAP_RX_BYTES.store(RX_BYTES.load(Ordering::Relaxed), Ordering::Relaxed);
    SNAP_DISCARDED_BYTES.store(DISCARDED_BYTES.load(Ordering::Relaxed), Ordering::Relaxed);
    SNAP_ECHO_OK.store(ECHO_OK.load(Ordering::Relaxed), Ordering::Relaxed);
    SNAP_OVERFLOWS.store(OVERFLOWS.load(Ordering::Relaxed), Ordering::Relaxed);
    STATE.store(STATE_DONE, Ordering::Release);
}

// A persistent observer avoids returning from the single static-pool slot.
// It polls the request state at low frequency while idle; during a case it
// sleeps only on absolute 10 ms deadlines.
fn observer_loop() {
    loop {
        if STATE.load(Ordering::Acquire) == STATE_RUNNING {
            run_observer();
        } else {
            thread::sleep(StdDuration::from_millis(10));
        }
    }
}

pub(super) fn init() {
    if OBSERVER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    use ax_runtime::task::sched::{CpuId, RtPriority};
    let priority = RtPriority::new(BENCH_PRIORITY).expect("bench priority");
    if let Ok(handle) =
        ax_runtime::thread::spawn_static("uart-bench", CpuId::new(0), priority, observer_loop)
    {
        core::mem::forget(handle);
        OBSERVER_READY.store(true, Ordering::Release);
    }
}

fn start(code: u8) -> Result<(), &'static str> {
    if STATE.load(Ordering::Acquire) == STATE_RUNNING {
        return Err("BENCH_BUSY");
    }
    if !OBSERVER_READY.load(Ordering::Acquire) {
        return Err("BENCH_UNAVAILABLE");
    }
    reset_counters();
    CASE.store(code, Ordering::Relaxed);
    STATE.store(STATE_RUNNING, Ordering::Release);
    Ok(())
}

fn percentile(sorted: &[u32], p: usize) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (sorted.len() * p).div_ceil(100).clamp(1, sorted.len());
    sorted[rank - 1]
}

fn report(mode: &str) {
    let mut waited = 0u32;
    while STATE.load(Ordering::Acquire) == STATE_RUNNING && waited < 3_000 {
        thread::sleep(StdDuration::from_millis(1));
        waited += 1;
    }
    if STATE.load(Ordering::Acquire) != STATE_DONE {
        let state = if STATE.load(Ordering::Acquire) == STATE_RUNNING {
            "running"
        } else {
            "idle"
        };
        println!("ERR BENCH_STATE state={state}");
        return;
    }
    let observed = OBSERVED.load(Ordering::Relaxed) as usize;
    let count = observed.min(POINTS);
    // SAFETY: STATE is DONE and no observer is running. The UART task is the
    // only reader at this point.
    let samples = unsafe { &mut *SAMPLES.0.get() };
    let slice = &mut samples[..count];
    slice.sort_unstable();
    let p50 = percentile(slice, 50);
    let p99 = percentile(slice, 99);
    let max = slice.last().copied().unwrap_or(0);
    let start = START_NS.load(Ordering::Relaxed);
    let end = END_NS.load(Ordering::Relaxed);
    let window_ms = end.saturating_sub(start) / 1_000_000;
    let case = case_name(CASE.load(Ordering::Relaxed));
    println!(
        "P4_BENCH_REPORT mode={mode} case={case} period_ms={PERIOD_MS} planned={POINTS} \
         observed={} skipped={} late_over_period={} p50_us={p50} p99_us={p99} max_us={max} \
         window_ms={window_ms}",
        OBSERVED.load(Ordering::Relaxed),
        SKIPPED.load(Ordering::Relaxed),
        LATE_OVER_PERIOD.load(Ordering::Relaxed),
    );
    println!(
        "P4_BENCH_RX mode={mode} case={case} rx_bytes={} echo_ok={} overflows={} \
         discarded_bytes={} window_ms={window_ms}",
        SNAP_RX_BYTES.load(Ordering::Relaxed),
        SNAP_ECHO_OK.load(Ordering::Relaxed),
        SNAP_OVERFLOWS.load(Ordering::Relaxed),
        SNAP_DISCARDED_BYTES.load(Ordering::Relaxed),
    );
    println!("P4_BENCH_REPORT_OK mode={mode} case={case}");
    STATE.store(STATE_IDLE, Ordering::Release);
}

pub(super) fn handle(arg: &str, received: StdDuration) {
    let mut parts = arg.split_whitespace();
    match (parts.next(), parts.next(), parts.next()) {
        (Some("start"), Some(name), None) => match case_code(name) {
            Some(code) => match start(code) {
                Ok(()) => respond("OK ", format_args!("bench=start case={name}"), received),
                Err(error) => respond("ERR ", format_args!("{error}"), received),
            },
            None => respond("ERR ", format_args!("BENCH_CASE"), received),
        },
        (Some("report"), None, None) => {
            let mode = if cfg!(feature = "p4-uart-bench-poll") {
                "poll"
            } else {
                "irq"
            };
            report(mode);
        }
        _ => respond("ERR ", format_args!("USE_BENCH_START_OR_REPORT"), received),
    }
}
